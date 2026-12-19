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
