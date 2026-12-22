//! Monitor, shell and code editor of one environment.

use crate::access::{self, Action};
use crate::{
    auth::AuthUser,
    docker::{exec::Shell, git::Commit},
    error::AppError,
    handlers::{
        instances::ensure_idle,
        repo::{parse_repo, repos_of},
    },
    models::{deployment, instance, user},
    AppState,
};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, Query, State,
    },
    response::Response,
    Json,
};
use chrono::Utc;
use futures_util::StreamExt;
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

const MAX_FILE: usize = 512 * 1024;

fn docker_error(e: bollard::errors::Error) -> AppError {
    log::warn!("docker: {e}");
    AppError::BadRequest("no se pudo ejecutar en el contenedor".into())
}

async fn running(s: &AppState, user: Uuid, id: Uuid) -> Result<instance::Model, AppError> {
    let env = access::env(s, user, id, Action::Develop).await?;
    if s.orchestrator.status(&env.name).await != "running" {
        return Err(AppError::BadRequest("el entorno no esta en ejecucion".into()));
    }
    Ok(env)
}

// ---- monitor ----

pub async fn stats(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let env = access::env(&s, user, id, Action::Logs).await?;
    let o = &s.orchestrator;
    const PROBE: &str = r#"du -sk /var/lib/odoo/filestore 2>/dev/null | cut -f1 || true
echo ---
python3 -c 'import time, urllib.request
t = time.time()
try:
    urllib.request.urlopen("http://127.0.0.1:8069/web/health", timeout=10).read()
    print(int((time.time() - t) * 1000))
except Exception:
    print("")'"#;
    let (odoo, db, database_bytes, probe) = tokio::join!(
        o.odoo_usage(&env.name),
        o.db_usage(&env.name),
        o.database_bytes(&env.name),
        o.odoo_exec(&env.name, PROBE, &[], None, None),
    );
    let text = probe
        .map(|(_, out, _)| String::from_utf8_lossy(&out).into_owned())
        .unwrap_or_default();
    let (files, latency) = text.split_once("---").unwrap_or(("", ""));
    Ok(Json(json!({
        "odoo": odoo,
        "postgres": db,
        "database_bytes": database_bytes,
        "filestore_bytes": files.trim().parse::<u64>().ok().map(|kb| kb * 1024),
        "http_ms": latency.trim().parse::<u64>().ok(),
    })))
}

// ---- shell ----

/// Browsers cannot send headers on a WebSocket, so a single-use ticket opens it.
pub async fn shell_ticket(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let env = running(&s, user, id).await?;
    let ticket = crate::handlers::instances::random_secret();
    let mut tickets = s.tickets.lock().unwrap();
    tickets.retain(|_, (_, _, at)| at.elapsed() < Duration::from_secs(30));
    tickets.insert(ticket.clone(), (env.id, user, Instant::now()));
    Ok(Json(json!({ "ticket": ticket })))
}

#[derive(Deserialize)]
pub struct Ticket {
    ticket: String,
}

pub async fn shell(
    State(s): State<AppState>,
    Path(id): Path<Uuid>,
    Query(q): Query<Ticket>,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    let asked_by = s
        .tickets
        .lock()
        .unwrap()
        .remove(&q.ticket)
        .filter(|(env, _, at)| *env == id && at.elapsed() < Duration::from_secs(30))
        .map(|(_, user, _)| user)
        .ok_or(AppError::Unauthorized)?;
    let env = access::env(&s, asked_by, id, Action::Develop).await?;
    let shell = s
        .orchestrator
        .open_shell(&env.name, &env.db_password)
        .await
        .map_err(docker_error)?;
    crate::activity::record(
        &s,
        env.project_id,
        Some(&env),
        Some(asked_by),
        "shell",
        "abrio una terminal",
    )
    .await;
    Ok(ws.on_upgrade(move |socket| terminal(s, socket, shell, asked_by, id)))
}

/// From the browser: `{"i": "typed text"}` or `{"r": [cols, rows]}`.
#[derive(Deserialize)]
struct Input {
    i: Option<String>,
    r: Option<(u16, u16)>,
}

/// How often an open terminal checks that its user may still be there.
const RECHECK: Duration = Duration::from_secs(15);

async fn terminal(s: AppState, mut socket: WebSocket, mut shell: Shell, user: Uuid, env_id: Uuid) {
    let idle = Duration::from_secs(30 * 60);
    let mut deadline = tokio::time::Instant::now() + idle;
    let mut recheck = tokio::time::interval(RECHECK);
    loop {
        tokio::select! {
            _ = recheck.tick() => {
                // Taken off the project or switched off: the terminal closes, it does not linger.
                if access::env(&s, user, env_id, Action::Develop).await.is_err() { break; }
            },
            out = shell.output.next() => match out {
                Some(Ok(chunk)) => {
                    if socket.send(Message::Binary(chunk.into_bytes().to_vec())).await.is_err() { break; }
                }
                _ => break,
            },
            msg = socket.recv() => match msg {
                Some(Ok(Message::Text(text))) => {
                    let Ok(input) = serde_json::from_str::<Input>(&text) else { continue };
                    if let Some((cols, rows)) = input.r {
                        s.orchestrator.resize_shell(&shell.exec_id, cols, rows).await;
                    }
                    if let Some(data) = input.i {
                        deadline = tokio::time::Instant::now() + idle;
                        if shell.input.write_all(data.as_bytes()).await.is_err() { break; }
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                _ => {}
            },
            _ = tokio::time::sleep_until(deadline) => break,
        }
    }
    // Dropping the connection does not end bash: interrupt whatever runs and leave.
    shell.input.write_all(b"\x03\nexit\n").await.ok();
    shell.input.flush().await.ok();
    socket.close().await.ok();
}

async fn open_job(s: &AppState, env: &instance::Model, trigger: &str) -> Result<Uuid, AppError> {
    let row = deployment::ActiveModel {
        id: Set(Uuid::new_v4()),
        instance_id: Set(env.id),
        repo_id: Set(None),
        trigger: Set(trigger.into()),
        status: Set("running".into()),
        commit_sha: Set(None),
        commit_message: Set(None),
        commit_author: Set(None),
        log: Set(String::new()),
        created_at: Set(Utc::now()),
        finished_at: Set(None),
    }
    .insert(&s.db)
    .await?;
    Ok(row.id)
}

async fn close_job(s: &AppState, id: Uuid, env_id: Uuid, ok: bool, log: String) {
    crate::reports::save(&s.db, id, env_id, &log).await;
    let skip = log.chars().count().saturating_sub(8000);
    let update = deployment::ActiveModel {
        id: Set(id),
        status: Set(if ok { "success" } else { "failed" }.into()),
        log: Set(log.chars().skip(skip).collect()),
        finished_at: Set(Some(Utc::now())),
        ..Default::default()
    };
    if let Err(e) = update.update(&s.db).await {
        log::error!("no se pudo guardar el trabajo {id}: {e}");
    }
}

// ---- upgrade ----

fn next_version(version: &str) -> Option<&'static str> {
    match version {
        "16.0" => Some("17.0"),
        "17.0" => Some("18.0"),
        "18.0" => Some("19.0"),
        "19.0" => Some("20.0"),
        _ => None,
    }
}

pub async fn upgrade_test(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let env = running(&s, user, id).await?;
    let Some(target) = next_version(&env.odoo_version) else {
        return Err(AppError::BadRequest(
            "no hay una version mas nueva a la que probar".into(),
        ));
    };
    ensure_idle(&s, &env).await?;
    let job = open_job(&s, &env, "upgrade").await?;
    tokio::spawn(async move {
        // Heavy like a build, so it takes the same turn.
        let queue = s.instance_lock(Uuid::nil());
        let _turn = queue.lock().await;
        let result = s.orchestrator.upgrade_test(&env.name, target, &env.db_password).await;
        let (ok, log) = match result {
            Ok((code, out)) => (code == 0, out),
            Err(e) => (false, format!("error de docker: {e}")),
        };
        let header = format!("Prueba de upgrade {} -> {target} (sobre una copia)\n", env.odoo_version);
        close_job(&s, job, env.id, ok, header + &log).await;
    });
    Ok(Json(json!({ "testing": target })))
}

// ---- editor ----

/// A path relative to the addons folder that cannot step outside it or into git metadata.
fn safe_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\0')
        && path
            .split('/')
            .all(|p| !p.is_empty() && p != "." && p != ".." && p != ".git")
}

pub async fn files(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<String>>, AppError> {
    let env = running(&s, user, id).await?;
    const LIST: &str = r#"cd /mnt/extra-addons && find . -name .git -prune -o -name __pycache__ -prune -o -type f \
 \( -name '*.py' -o -name '*.xml' -o -name '*.csv' -o -name '*.js' -o -name '*.scss' -o -name '*.css' -o -name '*.po' \
    -o -name '*.pot' -o -name '*.md' -o -name '*.rst' -o -name '*.txt' -o -name '*.json' -o -name '*.yml' -o -name '*.yaml' \) \
 -print | cut -c3- | sort | head -n 5000"#;
    let (code, out, err) = s
        .orchestrator
        .odoo_exec(&env.name, LIST, &[], None, None)
        .await
        .map_err(docker_error)?;
    if code != 0 {
        return Err(AppError::BadRequest(format!(
            "no se pudieron listar los archivos: {err}"
        )));
    }
    Ok(Json(String::from_utf8_lossy(&out).lines().map(String::from).collect()))
}

#[derive(Deserialize)]
pub struct FileQuery {
    path: String,
}

// Symlinks in a repo must not lead outside the addons folder.
const RESOLVE: &str = r#"p=$(realpath -e -- "/mnt/extra-addons/$1" 2>/dev/null) || exit 2
case "$p" in /mnt/extra-addons/*) ;; *) exit 3;; esac
[ -f "$p" ] || exit 2
"#;

fn file_error(code: i64) -> AppError {
    match code {
        2 => AppError::NotFound,
        3 => AppError::BadRequest("el archivo apunta fuera de la carpeta de modulos".into()),
        4 => AppError::BadRequest("el archivo es demasiado grande para el editor".into()),
        _ => AppError::BadRequest("no se pudo acceder al archivo".into()),
    }
}

pub async fn read_file(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
    Query(q): Query<FileQuery>,
) -> Result<Json<Value>, AppError> {
    let env = running(&s, user, id).await?;
    if !safe_path(&q.path) {
        return Err(AppError::BadRequest("ruta invalida".into()));
    }
    let script = format!("{RESOLVE}[ $(stat -c %s \"$p\") -le {MAX_FILE} ] || exit 4\ncat \"$p\"");
    let (code, out, _) = s
        .orchestrator
        .odoo_exec(&env.name, &script, &[&q.path], None, None)
        .await
        .map_err(docker_error)?;
    if code != 0 {
        return Err(file_error(code));
    }
    let content = String::from_utf8(out).map_err(|_| AppError::BadRequest("el archivo no es texto".into()))?;
    Ok(Json(json!({ "path": q.path, "content": content })))
}

#[derive(Deserialize)]
pub struct Save {
    path: String,
    content: String,
}

pub async fn write_file(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<Save>,
) -> Result<Json<Value>, AppError> {
    let env = running(&s, user, id).await?;
    if !safe_path(&req.path) {
        return Err(AppError::BadRequest("ruta invalida".into()));
    }
    if req.content.len() > MAX_FILE {
        return Err(file_error(4));
    }
    ensure_idle(&s, &env).await?;
    // Read into a temporary file first: a cut connection must not leave a truncated module.
    let script = format!(
        "{RESOLVE}t=$(mktemp)\ntrap 'rm -f \"$t\"' EXIT\nhead -c \"$2\" > \"$t\"\n\
         [ $(stat -c %s \"$t\") -eq \"$2\" ] || exit 5\ncat \"$t\" > \"$p\""
    );
    let size = req.content.len().to_string();
    let (code, _, _) = s
        .orchestrator
        .odoo_exec(
            &env.name,
            &script,
            &[&req.path, &size],
            Some(req.content.as_bytes()),
            Some("root"),
        )
        .await
        .map_err(docker_error)?;
    if code != 0 {
        return Err(file_error(code));
    }
    Ok(Json(json!({ "saved": true })))
}

/// Loads what was edited: restarts Odoo after updating the repo modules installed in each database.
/// Unlike a deploy it does not fetch from git, so the edits stay.
pub async fn apply(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let env = running(&s, user, id).await?;
    ensure_idle(&s, &env).await?;
    let repos = repos_of(&s, env.project_id).await?;
    let dirs: Vec<String> = repos
        .iter()
        .filter_map(|r| parse_repo(&r.repo_url).ok())
        .map(|(_, d)| d)
        .collect();
    let job = open_job(&s, &env, "editor").await?;
    tokio::spawn(async move {
        let o = &s.orchestrator;
        let result = async {
            o.stop_odoo(&env.name).await?;
            o.upgrade_modules(&env.name, &env.odoo_version, &env.db_password, &dirs, "upgrade")
                .await
        }
        .await;
        let (mut ok, mut log) = match result {
            Ok((code, out)) => (code == 0, out),
            Err(e) => (false, format!("error de docker: {e}")),
        };
        if let Err(e) = o.restart_odoo(&env.name).await {
            ok = false;
            log.push_str(&format!("\nno se pudo iniciar Odoo: {e}"));
        }
        close_job(&s, job, env.id, ok, log).await;
    });
    Ok(Json(json!({ "applying": true })))
}

// ---- commit and push ----

pub async fn git_changes(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let env = running(&s, user, id).await?;
    let mut repos = Vec::new();
    for r in repos_of(&s, env.project_id).await? {
        let Ok((_, dir)) = parse_repo(&r.repo_url) else {
            continue;
        };
        let Some(changes) = s
            .orchestrator
            .git_changes(&env.name, &dir)
            .await
            .map_err(docker_error)?
        else {
            continue;
        };
        repos.push(json!({
            "repo_id": r.id,
            "dir": dir,
            "branch": env.branch,
            "has_token": r.token.is_some(),
            "changes": changes.iter().map(|(status, path)| json!({ "status": status, "path": path })).collect::<Vec<_>>(),
        }));
    }
    Ok(Json(json!(repos)))
}

#[derive(Deserialize)]
pub struct CommitRequest {
    repo_id: Uuid,
    message: String,
    /// Relative to the repository.
    files: Vec<String>,
}

pub async fn git_commit(
    State(s): State<AppState>,
    AuthUser(user_id): AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<CommitRequest>,
) -> Result<Json<Value>, AppError> {
    let env = running(&s, user_id, id).await?;
    let bad = |m: &str| AppError::BadRequest(m.into());
    let message = req.message.trim().to_string();
    if message.is_empty() || message.len() > 2000 || message.contains('\0') {
        return Err(bad("escribe un mensaje de commit (maximo 2000 caracteres)"));
    }
    if req.files.is_empty() || req.files.len() > 500 || !req.files.iter().all(|f| safe_path(f) && !f.contains('\n')) {
        return Err(bad("elige los archivos a incluir"));
    }
    let repo = repos_of(&s, env.project_id)
        .await?
        .into_iter()
        .find(|r| r.id == req.repo_id)
        .ok_or(AppError::NotFound)?;
    let (url, dir) = parse_repo(&repo.repo_url)?;
    let Some(token) = repo.token.clone() else {
        return Err(bad(
            "este repositorio no tiene token: agrega en Settings uno con permiso de escritura",
        ));
    };
    let author = user::Entity::find_by_id(user_id)
        .one(&s.db)
        .await?
        .ok_or(AppError::Unauthorized)?
        .email;

    // A running job keeps deploys and builds away from the checkout meanwhile.
    ensure_idle(&s, &env).await?;
    let job = open_job(&s, &env, "commit").await?;
    let commit = Commit {
        dir: &dir,
        repo_url: &url,
        branch: &env.branch,
        token: &token,
        files: &req.files,
        message: &message,
        author_name: author.split('@').next().unwrap_or("panel"),
        author_email: &author,
    };
    let (code, out) = match s.orchestrator.git_commit(&env.name, commit).await {
        Ok(r) => r,
        Err(e) => (1, format!("error de docker: {e}")),
    };
    let sha = out
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("SHA "))
        .map(str::to_string);
    let ok = code == 0 && sha.is_some();
    let error = if ok {
        String::new()
    } else {
        commit_error(code, &out, &env.branch)
    };
    let log = format!(
        "Commit y push a {dir} ({})\nArchivos:\n{}\n{out}\n{error}",
        env.branch,
        req.files.join("\n")
    );
    close_job(&s, job, env.id, ok, log).await;
    // No repo_id: the watcher must still see the new commit as pending and build or deploy it.
    let info = deployment::ActiveModel {
        id: Set(job),
        commit_sha: Set(sha.clone()),
        commit_message: Set(Some(message)),
        commit_author: Set(Some(author.clone())),
        ..Default::default()
    };
    info.update(&s.db).await?;
    if !ok {
        return Err(AppError::BadRequest(error));
    }
    Ok(Json(json!({ "sha": sha, "branch": env.branch })))
}

fn commit_error(code: i64, out: &str, branch: &str) -> String {
    let denied =
        out.contains("403") || out.contains("401") || out.contains("denied") || out.contains("Authentication failed");
    match code {
        5 => {
            let file = out.lines().find_map(|l| l.strip_prefix("CONFLICT ")).unwrap_or("un archivo");
            format!("{file} cambio en GitHub desde el ultimo despliegue; no se subio nada. Copia tu cambio, despliega y vuelve a aplicarlo")
        }
        6 | 8 if denied => "GitHub rechazo el token: necesita permiso 'Contents: read and write' sobre este repositorio".into(),
        6 => format!("no se pudo leer la rama '{branch}' en GitHub; comprueba que exista y que el token tenga acceso al repositorio"),
        7 => "no hay nada que confirmar en esos archivos".into(),
        8 => "GitHub rechazo el push (rama protegida o cambios nuevos); no se subio nada".into(),
        _ => "no se pudo hacer el commit; revisa el historial".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::safe_path;

    #[test]
    fn editor_paths_stay_inside_the_addons_folder() {
        assert!(safe_path("repo/modulo/models/a.py"));
        for bad in ["", "/etc/passwd", "../x", "a/../../x", "a//b", "a/.git/config", "./a"] {
            assert!(!safe_path(bad), "{bad}");
        }
    }
}
