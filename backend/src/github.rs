//! Reads a repo's branches over git's own HTTP protocol: works with the same token used to clone
//! and does not consume the REST API rate limit.

use std::{collections::BTreeMap, time::Duration};

/// branch name -> head commit sha
pub type Branches = BTreeMap<String, String>;

pub async fn branches(repo_url: &str, token: Option<&str>) -> Result<Branches, String> {
    let url = format!(
        "{}.git/info/refs?service=git-upload-pack",
        repo_url.trim_end_matches(".git")
    );
    let mut req = reqwest::Client::new()
        .get(url)
        .header("User-Agent", "git/2.0 (odoo-community)")
        .timeout(Duration::from_secs(20));
    if let Some(t) = token {
        req = req.basic_auth("x-access-token", Some(t));
    }
    let res = req
        .send()
        .await
        .map_err(|e| format!("no se pudo contactar GitHub: {e}"))?;
    if !res.status().is_success() {
        return Err(format!(
            "GitHub respondio {} (revisa la URL y el token)",
            res.status().as_u16()
        ));
    }
    let body = res
        .bytes()
        .await
        .map_err(|e| format!("respuesta de GitHub incompleta: {e}"))?;
    Ok(parse_refs(&body))
}

/// "owner/repo" of a GitHub URL, as the REST API wants it.
pub fn api_path(repo_url: &str) -> Option<String> {
    let rest = repo_url
        .trim()
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .strip_prefix("https://github.com/")?;
    let mut parts = rest.split('/');
    let (owner, repo) = (parts.next()?, parts.next()?);
    let clean = |p: &str| {
        !p.is_empty()
            && !p.starts_with('.')
            && p.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    (clean(owner) && clean(repo) && parts.next().is_none()).then(|| format!("{owner}/{repo}"))
}

/// What GitHub says the token can do on a repository.
#[derive(Debug, PartialEq, Eq)]
pub enum Access {
    Write,
    ReadOnly,
    /// GitHub answered but did not say.
    Unknown,
    Refused(String),
}

/// Asks the REST API about the repository with the token, without changing anything.
pub async fn access(repo_url: &str, token: &str) -> Result<Access, String> {
    let path = api_path(repo_url).ok_or("solo se pueden usar repositorios de github.com")?;
    let res = reqwest::Client::new()
        .get(format!("https://api.github.com/repos/{path}"))
        .bearer_auth(token)
        .header("User-Agent", "odoo-community")
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("no se pudo contactar GitHub: {e}"))?;
    let status = res.status().as_u16();
    let text = res.text().await.unwrap_or_default();
    Ok(access_from(status, &text))
}

fn access_from(status: u16, body: &str) -> Access {
    match status {
        200 => {
            let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
            match v["permissions"]["push"].as_bool() {
                Some(true) => Access::Write,
                Some(false) => Access::ReadOnly,
                None => Access::Unknown,
            }
        }
        401 => Access::Refused("GitHub no acepta el token (vencido o mal copiado)".into()),
        403 | 404 => Access::Refused("el token no tiene acceso a este repositorio".into()),
        _ => Access::Refused(format!("GitHub respondio {status}")),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Merged {
    /// The branch took the other's commits.
    Done,
    /// It already had them.
    Nothing,
    /// The two changed the same lines: someone has to settle it with git.
    Conflict,
}

async fn api_post(
    repo_url: &str,
    token: Option<&str>,
    route: &str,
    body: serde_json::Value,
) -> Result<(u16, String), String> {
    let path = api_path(repo_url).ok_or("solo se pueden usar repositorios de github.com")?;
    let token = token.ok_or("el repositorio no tiene token; GitHub lo exige para escribir")?;
    let res = reqwest::Client::new()
        .post(format!("https://api.github.com/repos/{path}/{route}"))
        .bearer_auth(token)
        .header("User-Agent", "odoo-community")
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(20))
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("no se pudo contactar GitHub: {e}"))?;
    let status = res.status().as_u16();
    let text = res.text().await.unwrap_or_default();
    Ok((status, text))
}

/// What to tell the user when GitHub refuses a write.
fn refused(status: u16, body: &str) -> String {
    let said = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["message"].as_str().map(String::from))
        .unwrap_or_default();
    match status {
        401 => "GitHub no acepta el token (vencido o mal copiado)".into(),
        403 | 404 => {
            "GitHub no deja escribir: el token necesita permiso de escritura en el contenido del repositorio".into()
        }
        _ => format!("GitHub respondio {status}: {said}"),
    }
}

/// A new branch pointing at `sha`.
pub async fn create_branch(repo_url: &str, token: Option<&str>, name: &str, sha: &str) -> Result<(), String> {
    let body = serde_json::json!({ "ref": format!("refs/heads/{name}"), "sha": sha });
    let (status, text) = api_post(repo_url, token, "git/refs", body).await?;
    branch_outcome(status, &text)
}

fn branch_outcome(status: u16, body: &str) -> Result<(), String> {
    match status {
        201 => Ok(()),
        422 if body.contains("already exists") => Err("la rama ya existe".into()),
        _ => Err(refused(status, body)),
    }
}

fn merge_outcome(status: u16, body: &str) -> Result<Merged, String> {
    match status {
        201 => Ok(Merged::Done),
        204 => Ok(Merged::Nothing),
        409 => Ok(Merged::Conflict),
        404 if body.contains("Branch not found") || body.contains("Base does not exist") => {
            Err("una de las ramas no existe en este repositorio".into())
        }
        _ => Err(refused(status, body)),
    }
}

/// Merges `head` into `base` on GitHub.
pub async fn merge(repo_url: &str, token: Option<&str>, base: &str, head: &str) -> Result<Merged, String> {
    let body = serde_json::json!({
        "base": base,
        "head": head,
        "commit_message": format!("Fusion de {head} en {base} desde el panel"),
    });
    let (status, text) = api_post(repo_url, token, "merges", body).await?;
    merge_outcome(status, &text)
}

/// The body is a list of pkt-lines: 4 hex digits of length (itself included), then the payload.
fn parse_refs(mut body: &[u8]) -> Branches {
    let mut out = Branches::new();
    while body.len() >= 4 {
        let Some(len) = std::str::from_utf8(&body[..4])
            .ok()
            .and_then(|h| usize::from_str_radix(h, 16).ok())
        else {
            break;
        };
        if len < 4 {
            body = &body[4..]; // flush packet
            continue;
        }
        if len > body.len() {
            break;
        }
        let line = String::from_utf8_lossy(&body[4..len]);
        // The first ref carries the server's capabilities after a NUL.
        let line = line.split('\0').next().unwrap_or_default().trim_end();
        if let Some((sha, name)) = line.split_once(" refs/heads/") {
            if sha.len() == 40 {
                out.insert(name.to_string(), sha.to_string());
            }
        }
        body = &body[len..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkt(s: &str) -> String {
        format!("{:04x}{s}", s.len() + 4)
    }

    #[test]
    fn api_path_reads_github_urls_only() {
        for url in [
            "https://github.com/acme/app",
            "https://github.com/acme/app.git",
            "https://github.com/acme/app/",
        ] {
            assert_eq!(api_path(url).as_deref(), Some("acme/app"), "{url}");
        }
        for url in [
            "https://gitlab.com/acme/app",
            "https://github.com/acme",
            "https://github.com/acme/app/tree/x",
            "https://github.com/acme/ap p",
            "https://github.com/../app",
        ] {
            assert_eq!(api_path(url), None, "{url}");
        }
    }

    #[test]
    fn github_answers_become_outcomes() {
        assert_eq!(branch_outcome(201, ""), Ok(()));
        assert_eq!(
            branch_outcome(422, r#"{"message":"Reference already exists"}"#),
            Err("la rama ya existe".into())
        );
        assert!(branch_outcome(403, "{}").is_err());
        assert_eq!(merge_outcome(201, ""), Ok(Merged::Done));
        assert_eq!(merge_outcome(204, ""), Ok(Merged::Nothing));
        assert_eq!(
            merge_outcome(409, r#"{"message":"Merge conflict"}"#),
            Ok(Merged::Conflict)
        );
        assert!(merge_outcome(404, r#"{"message":"Branch not found"}"#)
            .unwrap_err()
            .contains("no existe"));
        // A 404 with no such message is how GitHub says the token cannot write.
        assert!(merge_outcome(404, r#"{"message":"Not Found"}"#)
            .unwrap_err()
            .contains("permiso de escritura"));
    }

    #[test]
    fn access_comes_from_the_permissions_github_reports() {
        assert_eq!(
            access_from(200, r#"{"permissions":{"push":true,"pull":true}}"#),
            Access::Write
        );
        assert_eq!(
            access_from(200, r#"{"permissions":{"push":false,"pull":true}}"#),
            Access::ReadOnly
        );
        assert_eq!(access_from(200, r#"{"name":"x"}"#), Access::Unknown);
        assert_eq!(access_from(200, "no es json"), Access::Unknown);
        assert!(matches!(access_from(401, "{}"), Access::Refused(m) if m.contains("token")));
        assert!(matches!(access_from(404, "{}"), Access::Refused(m) if m.contains("acceso")));
        assert!(matches!(access_from(500, "{}"), Access::Refused(m) if m.contains("500")));
    }

    #[test]
    fn refusals_name_the_missing_permission() {
        assert!(refused(404, "{}").contains("permiso de escritura"));
        assert!(refused(401, "{}").contains("token"));
        assert!(refused(500, r#"{"message":"boom"}"#).contains("boom"));
    }

    #[test]
    fn reads_branch_heads() {
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        let body = [
            pkt("# service=git-upload-pack\n"),
            "0000".into(),
            pkt(&format!("{a} HEAD\0multi_ack\n")),
            pkt(&format!("{a} refs/heads/main\n")),
            pkt(&format!("{b} refs/heads/feature/x\n")),
            pkt(&format!("{b} refs/tags/v1\n")),
            "0000".into(),
        ]
        .concat();
        let got = parse_refs(body.as_bytes());
        assert_eq!(got.len(), 2);
        assert_eq!(got["main"], a);
        assert_eq!(got["feature/x"], b);
    }
}
