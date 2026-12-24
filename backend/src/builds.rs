use crate::access::{self, Action};
use crate::{
    auth::AuthUser,
    docker::GitCheckout,
    error::AppError,
    handlers::repo::{parse_repo, repo_of, repos_of, start_deploy, valid_branch},
    models::{build, deployment, instance, repo},
    AppState,
};
use axum::{
    extract::{Path, State},
    Json,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set};
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;
use uuid::Uuid;

const BUILD_TIMEOUT: Duration = Duration::from_secs(25 * 60);
// The start of an Odoo log lists the modules and addons paths; the end holds the result.
const LOG_HEAD_CHARS: usize = 2_000;
const LOG_TAIL_CHARS: usize = 10_000;
const MAX_EXCERPT_CHARS: usize = 4_000;

pub struct Analysis {
    pub ok: bool,
    pub summary: String,
    pub excerpt: String,
}

fn failed(summary: impl Into<String>) -> Analysis {
    Analysis {
        ok: false,
        summary: summary.into(),
        excerpt: String::new(),
    }
}

pub(crate) fn is_log_start(line: &str) -> bool {
    let b = line.as_bytes();
    b.len() >= 10 && b[4] == b'-' && b[7] == b'-' && b[..4].iter().all(u8::is_ascii_digit)
}

pub(crate) fn is_error_line(line: &str) -> bool {
    is_log_start(line) && matches!(line.split_whitespace().nth(3), Some("ERROR" | "CRITICAL"))
}

fn tail_chars(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n > max {
        s.chars().skip(n - max).collect()
    } else {
        s.to_string()
    }
}

fn head_tail(s: &str, head: usize, tail: usize) -> String {
    let n = s.chars().count();
    if n <= head + tail {
        return s.to_string();
    }
    let start: String = s.chars().take(head).collect();
    format!(
        "{start}\n[... {} caracteres omitidos ...]\n{}",
        n - head - tail,
        tail_chars(s, tail)
    )
}

/// Ids inserted twice by one data file, read from the batch Odoo logs when Postgres rejects it.
fn repeated_ids(log: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut repeated = Vec::new();
    let Some(batch) = log.lines().find(|l| l.contains("INSERT INTO ir_model_data")) else {
        return repeated;
    };
    for row in batch.split("('").skip(1) {
        let mut parts = row.split("','");
        if let (Some(module), Some(name)) = (parts.next(), parts.next()) {
            let id = format!("{module}.{name}");
            if !seen.insert(id.clone()) && !repeated.contains(&id) {
                repeated.push(id);
            }
        }
    }
    repeated
}

/// Plain-language reason for failures whose own message does not say what to fix.
fn explain(log: &str) -> Option<String> {
    if log.contains("cannot affect row a second time") {
        let ids = repeated_ids(log);
        let which = if ids.is_empty() {
            String::new()
        } else {
            format!(": {}", ids.join(", "))
        };
        return Some(format!(
            "ID repetido en un archivo de datos (normalmente security/ir.model.access.csv){which}. Deja una sola linea."
        ));
    }
    if log.contains("does not exist in registry") {
        return log
            .lines()
            .rev()
            .find(|l| l.contains("does not exist in registry"))
            .map(|l| {
                format!(
                    "{} Revisa 'depends' en el manifest y que el modulo sea para esta version de Odoo.",
                    l.trim()
                )
            });
    }
    None
}

/// Decides whether a build passed and, if not, extracts the first error with its traceback.
pub fn analyze(exit: i64, log: &str) -> Analysis {
    let lines: Vec<&str> = log.lines().collect();

    for marker in ["NO_MODULES:", "DB_UNAVAILABLE:", "MANIFEST_ERROR", "TIMEOUT:"] {
        let hits: Vec<&&str> = lines.iter().filter(|l| l.starts_with(marker)).collect();
        if let Some(first) = hits.first() {
            let excerpt = hits.iter().map(|l| **l).collect::<Vec<_>>().join("\n");
            return Analysis {
                ok: false,
                summary: first.chars().take(300).collect(),
                excerpt,
            };
        }
    }

    let errors: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| is_error_line(l))
        .map(|(i, _)| i)
        .collect();
    if let Some(&first) = errors.first() {
        let mut end = first + 1;
        while end < lines.len() && !is_log_start(lines[end]) && end - first < 60 {
            end += 1;
        }
        let block = &lines[first..end];
        // The final exception of a traceback is the real reason; the log line itself is usually generic.
        let exception = block
            .iter()
            .rev()
            .find(|l| {
                !l.trim().is_empty()
                    && !l.starts_with(char::is_whitespace)
                    && !["Traceback", "During handling", "The above exception"]
                        .iter()
                        .any(|p| l.starts_with(p))
            })
            .filter(|_| block.iter().any(|l| l.starts_with("Traceback")));
        let message = match exception {
            Some(e) => *e,
            None => lines[first].splitn(4, ' ').nth(3).unwrap_or(lines[first]),
        };
        let message = explain(log).unwrap_or_else(|| message.chars().take(400).collect());
        let summary = if errors.len() > 1 {
            format!("{} errores. Primero: {message}", errors.len())
        } else {
            message
        };
        let excerpt = tail_chars(&lines[first..end].join("\n"), MAX_EXCERPT_CHARS);
        return Analysis {
            ok: false,
            summary,
            excerpt,
        };
    }

    if exit != 0 {
        let start = lines.len().saturating_sub(30);
        return Analysis {
            ok: false,
            summary: format!("Odoo termino con codigo {exit}"),
            excerpt: tail_chars(&lines[start..].join("\n"), MAX_EXCERPT_CHARS),
        };
    }

    let count = lines
        .iter()
        .find_map(|l| l.strip_prefix("Modulos a instalar: "))
        .map(|m| m.split(',').count())
        .unwrap_or(0);
    Analysis {
        ok: true,
        summary: format!("Instalacion OK ({count} modulos)"),
        excerpt: String::new(),
    }
}

/// Turns the output of a failed clone/fetch into a short reason a developer can act on.
fn git_failure(branch: &str, out: &str, code: i64) -> String {
    let fatal = out.lines().rev().find(|l| l.starts_with("fatal:")).unwrap_or("");
    if fatal.contains("not found in upstream origin") {
        format!("La rama '{branch}' no existe en el repositorio")
    } else if fatal.contains("could not read Username")
        || fatal.contains("Authentication failed")
        || fatal.contains("Repository not found")
    {
        "Repositorio no encontrado o sin acceso (si es privado, configura un token)".to_string()
    } else if fatal.contains("Could not resolve host") {
        "Sin conectividad con GitHub (fallo de DNS)".to_string()
    } else {
        format!("No se pudo clonar la rama '{branch}' (git codigo {code})")
    }
}

pub(crate) fn sha_from(out: &str) -> Option<String> {
    out.lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .filter(|l| l.len() == 40 && l.chars().all(|c| c.is_ascii_hexdigit()))
        .map(String::from)
}

/// (author, subject) as printed by the git helper.
pub(crate) fn commit_info(out: &str) -> Option<(String, String)> {
    let (author, subject) = out
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("COMMIT_INFO "))?
        .split_once('\t')?;
    Some((author.to_string(), subject.chars().take(200).collect()))
}

/// Best-effort commit status on GitHub (needs a token with repo:status); never fails the build.
async fn post_status(link: &repo::Model, sha: &str, state: &str, description: &str) {
    let Some(token) = &link.token else { return };
    let Ok((clone_url, _)) = parse_repo(&link.repo_url) else {
        return;
    };
    let path = clone_url
        .trim_start_matches("https://github.com/")
        .trim_end_matches(".git");
    let description: String = description.chars().take(140).collect();
    let res = reqwest::Client::new()
        .post(format!("https://api.github.com/repos/{path}/statuses/{sha}"))
        .bearer_auth(token)
        .header("User-Agent", "odoo-community")
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(10))
        .json(&json!({ "state": state, "context": "odoo-community/build", "description": description }))
        .send()
        .await;
    match res {
        Ok(r) if !r.status().is_success() => {
            log::warn!("GitHub status {path}@{sha}: HTTP {}", r.status())
        }
        Err(e) => log::warn!("GitHub status {path}@{sha}: {e}"),
        _ => {}
    }
}

pub async fn start_build(
    s: &AppState,
    inst: &instance::Model,
    repos: Vec<repo::Model>,
    target: Option<&repo::Model>,
    branch: &str,
    trigger: &str,
    deploy_on_success: bool,
) -> Result<build::Model, AppError> {
    if repos.is_empty() {
        return Err(AppError::BadRequest("primero enlaza un repositorio".into()));
    }
    for r in &repos {
        parse_repo(&r.repo_url)?;
    }
    let run_tests = match target {
        Some(t) => t.run_tests,
        None => repos.iter().any(|r| r.run_tests),
    };
    let row = build::ActiveModel {
        id: Set(Uuid::new_v4()),
        instance_id: Set(inst.id),
        repo_id: Set(target.map(|t| t.id)),
        branch: Set(branch.to_string()),
        commit_sha: Set(None),
        commit_message: Set(None),
        commit_author: Set(None),
        trigger: Set(trigger.to_string()),
        status: Set("queued".into()),
        run_tests: Set(run_tests),
        summary: Set(String::new()),
        excerpt: Set(String::new()),
        log: Set(String::new()),
        created_at: Set(chrono::Utc::now()),
        finished_at: Set(None),
    }
    .insert(&s.db)
    .await?;

    tokio::spawn(run_build_task(
        s.clone(),
        inst.clone(),
        repos,
        target.cloned(),
        branch.to_string(),
        row.id,
        deploy_on_success,
        run_tests,
    ));
    Ok(row)
}

/// Deploys after any deployment already running, and reports how it ended.
async fn deploy_and_wait(st: &AppState, inst: &instance::Model, repo: &repo::Model) -> Result<(), String> {
    let pause = Duration::from_secs(3);
    let give_up = tokio::time::Instant::now() + Duration::from_secs(3600);
    let id = loop {
        match start_deploy(st, inst, vec![repo.clone()], "build").await {
            Ok(d) => break d.id,
            Err(AppError::Conflict(_)) if tokio::time::Instant::now() < give_up => tokio::time::sleep(pause).await,
            Err(e) => return Err(format!("no se pudo iniciar ({e:?})")),
        }
    };
    loop {
        tokio::time::sleep(pause).await;
        match deployment::Entity::find_by_id(id).one(&st.db).await {
            Ok(Some(d)) if d.status == "running" && tokio::time::Instant::now() < give_up => continue,
            Ok(Some(d)) if d.status == "success" => return Ok(()),
            _ => return Err("mira el log del despliegue en el historial".into()),
        }
    }
}

/// Checks out every linked repo (the target one on `branch`, the rest on their own branch) so
/// cross-repo dependencies resolve, then installs the modules of the target repo (or all of them).
#[allow(clippy::too_many_arguments)]
async fn run_build_task(
    st: AppState,
    inst: instance::Model,
    repos: Vec<repo::Model>,
    target: Option<repo::Model>,
    branch: String,
    build_id: Uuid,
    deploy_on_success: bool,
    run_tests: bool,
) {
    // One build at a time for the whole panel, in arrival order (the lock is fair). It is held until
    // the deploy that follows ends, so the next build never collides with it.
    let lock = st.instance_lock(Uuid::nil());
    let _guard = lock.lock().await;

    let mark = build::ActiveModel {
        id: Set(build_id),
        status: Set("running".into()),
        ..Default::default()
    };
    if let Err(e) = mark.update(&st.db).await {
        log::error!("build {build_id}: {e}");
    }

    let short = build_id.simple().to_string()[..8].to_string();
    let volume = format!("odoo-{}-build-{short}", inst.name);
    let dbn = format!("build_{short}");
    let target_id = target.as_ref().map(|t| t.id);
    let mut commit: Option<String> = None;
    let mut info: Option<(String, String)> = None;
    let mut checkout_failure: Option<(Analysis, String)> = None;

    for r in &repos {
        let Ok((clone_url, dir)) = parse_repo(&r.repo_url) else {
            continue;
        };
        let is_target = Some(r.id) == target_id;
        // The target repo is built exactly at the pushed branch; the others follow the environment's
        // branch, falling back to their default branch.
        let (b, fallback) = if is_target {
            (branch.as_str(), None)
        } else {
            (inst.branch.as_str(), Some(r.branch.as_str()))
        };
        match st
            .orchestrator
            .run_git_deploy(&GitCheckout {
                volume: &volume,
                name: &inst.name,
                repo_url: &clone_url,
                branch: b,
                fallback,
                keep_cloned: false,
                dir: &dir,
                token: r.token.as_deref(),
                addons_dir: r.addons_dir.as_deref(),
            })
            .await
        {
            Ok((0, out)) => {
                // A rebuild has no target repo: it is labelled with the only one there is.
                if is_target || (target_id.is_none() && repos.len() == 1) {
                    commit = sha_from(&out);
                    info = commit_info(&out);
                }
            }
            Ok((code, out)) => {
                let analysis = Analysis {
                    ok: false,
                    summary: format!("{dir}: {}", git_failure(b, &out, code)),
                    excerpt: out.clone(),
                };
                checkout_failure = Some((analysis, out));
                break;
            }
            Err(e) => {
                checkout_failure = Some((failed(format!("error de docker clonando {dir}: {e}")), String::new()));
                break;
            }
        }
    }

    let (mut analysis, mut log) = match checkout_failure {
        Some(f) => f,
        None => {
            if let (Some(t), Some(sha)) = (&target, &commit) {
                post_status(t, sha, "pending", "Build en curso").await;
            }
            if let Some(sha) = &commit {
                let early = build::ActiveModel {
                    id: Set(build_id),
                    commit_sha: Set(Some(sha.clone())),
                    commit_author: Set(info.as_ref().map(|i| i.0.clone())),
                    commit_message: Set(info.as_ref().map(|i| i.1.clone())),
                    ..Default::default()
                };
                if let Err(e) = early.update(&st.db).await {
                    log::error!("build {build_id}: {e}");
                }
            }
            let scope = target
                .as_ref()
                .and_then(|t| parse_repo(&t.repo_url).ok())
                .map(|(_, d)| d);
            match st
                .orchestrator
                .run_build(
                    &inst.name,
                    &inst.odoo_version,
                    &volume,
                    &dbn,
                    scope.as_deref(),
                    run_tests,
                    BUILD_TIMEOUT,
                )
                .await
            {
                Ok((exit, log)) => (analyze(exit, &log), log),
                Err(e) => (failed(format!("error de docker durante el build: {e}")), String::new()),
            }
        }
    };
    st.orchestrator.remove_volume(&volume).await;

    if analysis.ok && run_tests {
        analysis.summary.push_str(" + tests");
    }
    if analysis.ok && deploy_on_success {
        if let Some(t) = &target {
            match deploy_and_wait(&st, &inst, t).await {
                Ok(()) => analysis.summary.push_str(" · desplegado"),
                Err(reason) => {
                    analysis.ok = false;
                    analysis.summary = format!("El build paso pero el despliegue fallo: {reason}");
                }
            }
        }
    }

    for t in repos.iter().filter_map(|r| r.token.as_deref()) {
        log = log.replace(t, "***");
        analysis.excerpt = analysis.excerpt.replace(t, "***");
        analysis.summary = analysis.summary.replace(t, "***");
    }

    if let (Some(t), Some(sha)) = (&target, &commit) {
        let state = if analysis.ok { "success" } else { "failure" };
        post_status(t, sha, state, &analysis.summary).await;
    }

    crate::reports::save(&st.db, build_id, inst.id, &log).await;

    let failed_note = (!analysis.ok).then(|| analysis.summary.clone());
    let done = build::ActiveModel {
        id: Set(build_id),
        status: Set(if analysis.ok { "success" } else { "failed" }.into()),
        commit_sha: Set(commit),
        commit_author: Set(info.as_ref().map(|i| i.0.clone())),
        commit_message: Set(info.map(|i| i.1)),
        summary: Set(analysis.summary),
        excerpt: Set(analysis.excerpt),
        log: Set(head_tail(&log, LOG_HEAD_CHARS, LOG_TAIL_CHARS)),
        finished_at: Set(Some(chrono::Utc::now())),
        ..Default::default()
    };
    if let Err(e) = done.update(&st.db).await {
        log::error!("no se pudo guardar el build {build_id}: {e}");
    }
    if let Some(note) = failed_note {
        crate::mail::failure(&st, &inst, "un build", note);
    }
}

#[derive(Deserialize, Default)]
pub struct NewBuild {
    /// None = install the modules of every linked repo (integration build).
    pub repo_id: Option<Uuid>,
    pub branch: Option<String>,
}

pub async fn create_build(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
    body: Option<Json<NewBuild>>,
) -> Result<Json<build::Model>, AppError> {
    let inst = access::env(&s, user, id, Action::Develop).await?;
    let repos = repos_of(&s, inst.project_id).await?;
    let req = body.map(|Json(b)| b).unwrap_or_default();
    let branch = req.branch.map(|b| b.trim().to_string()).filter(|b| !b.is_empty());
    let target = match req.repo_id {
        Some(rid) => Some(repo_of(&s, inst.project_id, rid).await?),
        None => None,
    };
    let branch = match (&target, branch) {
        (Some(t), b) => b.unwrap_or_else(|| t.branch.clone()),
        (None, None) => "*".to_string(),
        (None, Some(_)) => {
            return Err(AppError::BadRequest(
                "indica repo_id para construir una rama concreta".into(),
            ))
        }
    };
    if target.is_some() && !valid_branch(&branch) {
        return Err(AppError::BadRequest("branch invalida".into()));
    }
    Ok(Json(
        start_build(&s, &inst, repos, target.as_ref(), &branch, "manual", false).await?,
    ))
}

pub async fn list_builds(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<build::Model>>, AppError> {
    access::env(&s, user, id, Action::Logs).await?;
    let items = build::Entity::find()
        .filter(build::Column::InstanceId.eq(id))
        .order_by_desc(build::Column::CreatedAt)
        .limit(15)
        .all(&s.db)
        .await?;
    Ok(Json(items))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK_LOG: &str = "Modulos a instalar: a,b,c\n\
2026-12-13 03:12:50,250 1 INFO build_x odoo: database: odoo@db:5432\n\
2026-12-13 03:12:51,000 1 WARNING build_x odoo.modules.loading: something minor\n\
2026-12-13 03:12:52,000 1 INFO build_x odoo.modules.loading: Modules loaded.\n";

    #[test]
    fn clean_log_passes() {
        let a = analyze(0, OK_LOG);
        assert!(a.ok, "{}", a.summary);
        assert_eq!(a.summary, "Instalacion OK (3 modulos)");
    }

    #[test]
    fn traceback_is_extracted() {
        let log = "Modulos a instalar: my_mod\n\
2026-12-13 03:12:50,250 1 INFO build_x odoo: start\n\
2026-12-13 03:12:51,000 1 ERROR build_x odoo.modules.loading: Failed to load module my_mod\n\
Traceback (most recent call last):\n\
  File \"/mnt/extra-addons/my_mod/models/a.py\", line 3, in <module>\n\
    import nonexistent_lib\n\
ModuleNotFoundError: No module named 'nonexistent_lib'\n\
2026-12-13 03:12:52,000 1 INFO build_x odoo: done\n";
        let a = analyze(0, log);
        assert!(!a.ok);
        assert_eq!(a.summary, "ModuleNotFoundError: No module named 'nonexistent_lib'");
        assert!(a.excerpt.contains("Failed to load module my_mod"));
        assert!(a.excerpt.contains("ModuleNotFoundError"));
        assert!(!a.excerpt.contains("odoo: done"));
    }

    #[test]
    fn chained_traceback_reports_final_exception() {
        let log = "2026-12-13 03:54:13,797 18 ERROR build_x odoo.modules.registry: Failed to load registry\n\
Traceback (most recent call last):\n\
  File \"a.py\", line 1, in f\n\
Exception: Python library not installed: pyzbar\n\
\n\
During handling of the above exception, another exception occurred:\n\
\n\
Traceback (most recent call last):\n\
  File \"b.py\", line 2, in g\n\
odoo.exceptions.UserError: Unable to install module \"m\" because an external dependency is not met\n";
        let a = analyze(1, log);
        assert_eq!(
            a.summary,
            "odoo.exceptions.UserError: Unable to install module \"m\" because an external dependency is not met"
        );
    }

    #[test]
    fn git_failures_are_readable() {
        let flaky = "fatal: unable to access 'x': Could not resolve host: github.com\nreintentando (1/2)...\nfatal: Remote branch zz not found in upstream origin\n";
        assert_eq!(git_failure("zz", flaky, 1), "La rama 'zz' no existe en el repositorio");
        let private = "fatal: could not read Username for 'https://github.com': terminal prompts disabled\n";
        assert!(git_failure("main", private, 1).contains("configura un token"));
        assert!(git_failure(
            "main",
            "fatal: unable to access: Could not resolve host: github.com\n",
            1
        )
        .contains("DNS"));
        assert_eq!(
            git_failure("main", "boom\n", 7),
            "No se pudo clonar la rama 'main' (git codigo 7)"
        );
    }

    #[test]
    fn counts_multiple_errors() {
        let log = "2026-12-13 03:12:51,000 1 ERROR d l: one\n2026-12-13 03:12:52,000 1 CRITICAL d l: two\n";
        let a = analyze(1, log);
        assert_eq!(a.summary, "2 errores. Primero: ERROR d l: one");
    }

    #[test]
    fn script_markers_win() {
        let a = analyze(
            3,
            "NO_MODULES: no se encontro ningun modulo instalable (__manifest__.py) en la rama\n",
        );
        assert!(!a.ok);
        assert!(a.summary.starts_with("NO_MODULES"));
        let b = analyze(
            124,
            "2026-12-13 03:12:51,000 1 INFO d l: x\nTIMEOUT: el build supero 25 minutos y fue cancelado",
        );
        assert!(b.summary.starts_with("TIMEOUT"));
    }

    #[test]
    fn nonzero_exit_without_error_lines_fails() {
        let a = analyze(2, "algo raro\n");
        assert!(!a.ok);
        assert_eq!(a.summary, "Odoo termino con codigo 2");
    }

    #[test]
    fn long_logs_keep_head_and_tail() {
        let log = format!("HEAD{}TAIL", "x".repeat(100));
        assert_eq!(head_tail(&log, 4, 4), "HEAD\n[... 100 caracteres omitidos ...]\nTAIL");
        assert_eq!(head_tail("short", 10, 10), "short");
    }

    #[test]
    fn sha_is_last_hex_line() {
        let sha = "d347355ed8ea9166b22d1eff880787e9eec6cb8b";
        assert_eq!(sha_from(&format!("Cloning into 'x'...\n{sha}\n")).as_deref(), Some(sha));
        assert_eq!(sha_from("fatal: nope\n"), None);
    }
}
