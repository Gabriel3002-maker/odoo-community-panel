use super::instances::random_secret;
use crate::{
    access::{self, Action, Role},
    auth::AuthUser,
    branches, builds,
    docker::{addons_volume, GitCheckout},
    error::AppError,
    models::{deployment, instance, repo},
    AppState,
};
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use hmac::{Hmac, Mac};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::Sha256;
use uuid::Uuid;

const MAX_LOG_CHARS: usize = 8000;

/// Accepts only `https://github.com/<owner>/<repo>[.git]`; returns (clone url, directory name).
pub(crate) fn parse_repo(url: &str) -> Result<(String, String), AppError> {
    let bad = || AppError::BadRequest("repo_url debe ser https://github.com/<owner>/<repo>".into());
    let path = url.trim().strip_prefix("https://github.com/").ok_or_else(bad)?;
    let path = path.strip_suffix(".git").unwrap_or(path);
    let mut parts = path.split('/');
    let (owner, repo) = (parts.next().ok_or_else(bad)?, parts.next().ok_or_else(bad)?);
    let ok = |s: &str| {
        !s.is_empty()
            && !s.starts_with(['.', '-'])
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    if parts.next().is_some() || !ok(owner) || !ok(repo) {
        return Err(bad());
    }
    Ok((format!("https://github.com/{owner}/{repo}.git"), repo.to_string()))
}

pub(crate) fn valid_branch(b: &str) -> bool {
    (1..=100).contains(&b.len())
        && !b.starts_with('-')
        && !b.contains("..")
        && b.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
}

fn repo_json(s: &AppState, r: &repo::Model) -> Value {
    let dir = parse_repo(&r.repo_url).map(|(_, d)| d).unwrap_or_default();
    json!({
        "id": r.id,
        "repo_url": r.repo_url,
        "dir": dir,
        "branch": r.branch,
        "has_token": r.token.is_some(),
        "run_tests": r.run_tests,
        "addons_dir": r.addons_dir.clone().unwrap_or_default(),
        "webhook_url": format!("{}/webhooks/github/{}", s.config.public_url.trim_end_matches('/'), r.id),
        "webhook_secret": r.webhook_secret,
    })
}

pub(crate) async fn repos_of(s: &AppState, project_id: Uuid) -> Result<Vec<repo::Model>, AppError> {
    Ok(repo::Entity::find()
        .filter(repo::Column::ProjectId.eq(project_id))
        .order_by_asc(repo::Column::CreatedAt)
        .all(&s.db)
        .await?)
}

pub(crate) async fn repo_of(s: &AppState, project_id: Uuid, repo_id: Uuid) -> Result<repo::Model, AppError> {
    repo::Entity::find_by_id(repo_id)
        .filter(repo::Column::ProjectId.eq(project_id))
        .one(&s.db)
        .await?
        .ok_or(AppError::NotFound)
}

fn clean_token(t: Option<String>) -> Option<String> {
    t.map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

fn checked_branch(b: Option<String>) -> Result<Option<String>, AppError> {
    let b = b.map(|b| b.trim().to_string()).filter(|b| !b.is_empty());
    match b {
        Some(b) if !valid_branch(&b) => Err(AppError::BadRequest("branch invalida".into())),
        other => Ok(other),
    }
}

/// The folder of a repo that holds its modules, as a clean relative path ("apps/odoo/addons").
/// Empty means "look everywhere", which is `None`.
fn checked_addons_dir(dir: Option<String>) -> Result<Option<String>, AppError> {
    let Some(dir) = dir else {
        return Ok(None);
    };
    let dir = dir.trim().trim_start_matches("./").trim_matches('/');
    if dir.is_empty() {
        return Ok(None);
    }
    let segment_ok = |s: &str| {
        !s.is_empty()
            && !s.starts_with('.')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    if dir.len() > 200 || !dir.split('/').all(segment_ok) {
        return Err(AppError::BadRequest(
            "carpeta de modulos invalida: usa una ruta dentro del repo como apps/odoo/addons".into(),
        ));
    }
    Ok(Some(dir.to_string()))
}

#[derive(Deserialize)]
pub struct AddRepo {
    pub repo_url: String,
    pub branch: Option<String>,
    pub token: Option<String>,
    pub run_tests: Option<bool>,
    pub addons_dir: Option<String>,
}

#[derive(Deserialize)]
pub struct UpdateRepo {
    pub branch: Option<String>,
    /// None keeps the stored token, "" removes it.
    pub token: Option<String>,
    pub run_tests: Option<bool>,
    /// None keeps the folder, "" goes back to looking everywhere.
    pub addons_dir: Option<String>,
}

pub async fn list_repos(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<Value>>, AppError> {
    let (_, role) = access::project(&s, user, id, Action::CreateDev).await?;
    let repos = repos_of(&s, id).await?;
    Ok(Json(
        repos
            .iter()
            .map(|r| {
                let mut v = repo_json(&s, r);
                // The webhook secret is for whoever sets the repository up.
                if role != Role::Lead {
                    if let Some(o) = v.as_object_mut() {
                        o.remove("webhook_secret");
                        o.remove("webhook_url");
                    }
                }
                v
            })
            .collect(),
    ))
}

pub async fn add_repo(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<AddRepo>,
) -> Result<Json<Value>, AppError> {
    access::project(&s, user, id, Action::Manage).await?;
    let (clone_url, dir) = parse_repo(&req.repo_url)?;
    let branch = checked_branch(req.branch)?.unwrap_or_else(|| "main".into());
    let addons_dir = checked_addons_dir(req.addons_dir)?;
    // Single-module repos are installed in a folder named after the repo, so names must be unique.
    for r in repos_of(&s, id).await? {
        let (url, d) = parse_repo(&r.repo_url)?;
        if url == clone_url || d == dir {
            return Err(AppError::Conflict(format!("ya hay un repositorio enlazado como '{d}'")));
        }
    }
    let saved = repo::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(id),
        repo_url: Set(clone_url),
        branch: Set(branch),
        token: Set(clean_token(req.token)),
        webhook_secret: Set(random_secret()),
        run_tests: Set(req.run_tests.unwrap_or(false)),
        addons_dir: Set(addons_dir),
        hook_at: Set(None),
        hook_event: Set(None),
        created_at: Set(chrono::Utc::now()),
    }
    .insert(&s.db)
    .await?;
    Ok(Json(repo_json(&s, &saved)))
}

pub async fn update_repo(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path((id, repo_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<UpdateRepo>,
) -> Result<Json<Value>, AppError> {
    access::project(&s, user, id, Action::Manage).await?;
    let existing = repo_of(&s, id, repo_id).await?;
    let branch = checked_branch(req.branch)?;
    let addons_dir = req.addons_dir.map(|d| checked_addons_dir(Some(d))).transpose()?;
    let mut m: repo::ActiveModel = existing.clone().into();
    if let Some(b) = branch {
        m.branch = Set(b);
    }
    if let Some(dir) = addons_dir {
        m.addons_dir = Set(dir);
    }
    if let Some(t) = req.token {
        m.token = Set(clean_token(Some(t)));
    }
    if let Some(rt) = req.run_tests {
        m.run_tests = Set(rt);
    }
    let saved = m.update(&s.db).await?;
    Ok(Json(repo_json(&s, &saved)))
}

pub async fn delete_repo(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path((id, repo_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, AppError> {
    access::project(&s, user, id, Action::Manage).await?;
    repo_of(&s, id, repo_id).await?;
    repo::Entity::delete_by_id(repo_id).exec(&s.db).await?;
    Ok(Json(json!({ "deleted": true })))
}

fn truncate(log: String) -> String {
    let n = log.chars().count();
    if n > MAX_LOG_CHARS {
        log.chars().skip(n - MAX_LOG_CHARS).collect()
    } else {
        log
    }
}

/// Whether no repository of the project has this branch. Unreadable repositories count as "no".
async fn branch_is_gone(s: &AppState, project_id: Uuid, branch: &str) -> bool {
    let Ok(all) = repos_of(s, project_id).await else {
        return false;
    };
    branches::heads_of(&all)
        .await
        .is_ok_and(|heads| !heads.iter().any(|h| h.contains_key(branch)))
}

/// Updates the given repos in the instance's addons volume (one deployment, one Odoo restart).
pub(crate) async fn start_deploy(
    s: &AppState,
    inst: &instance::Model,
    repos: Vec<repo::Model>,
    trigger: &str,
) -> Result<deployment::Model, AppError> {
    if repos.is_empty() {
        return Err(AppError::BadRequest("primero enlaza un repositorio".into()));
    }
    let running = deployment::Entity::find()
        .filter(deployment::Column::InstanceId.eq(inst.id))
        .filter(deployment::Column::Status.eq("running"))
        .one(&s.db)
        .await?;
    if running.is_some() {
        return Err(AppError::Conflict("ya hay un despliegue en curso".into()));
    }
    for r in &repos {
        parse_repo(&r.repo_url)?;
    }
    let dep = deployment::ActiveModel {
        id: Set(Uuid::new_v4()),
        instance_id: Set(inst.id),
        repo_id: Set(if repos.len() == 1 { Some(repos[0].id) } else { None }),
        trigger: Set(trigger.into()),
        status: Set("running".into()),
        commit_sha: Set(None),
        commit_message: Set(None),
        commit_author: Set(None),
        log: Set(String::new()),
        created_at: Set(chrono::Utc::now()),
        finished_at: Set(None),
    }
    .insert(&s.db)
    .await?;

    let (st, name, dep_id, env_branch) = (s.clone(), inst.name.clone(), dep.id, inst.branch.clone());
    let notice_env = inst.clone();
    let (version, db_password) = (inst.odoo_version.clone(), inst.db_password.clone());
    let instance_id = inst.id;
    let (project_id, production) = (inst.project_id, inst.stage == "production");
    // A quick environment also gets new modules on push; production only ever updates on its own.
    let mode = if trigger == "push" && inst.stage != "production" {
        "sync"
    } else {
        "upgrade"
    };
    tokio::spawn(async move {
        let volume = addons_volume(&name);
        // Code as it was before this deploy, to go back to if anything fails.
        let snapshot = format!("{volume}-prev");
        let mut log = String::new();
        let mut sha = None;
        let mut info: Option<(String, String)> = None;
        let mut failure: Option<String> = None;
        match st.orchestrator.mirror_volume(&name, &volume, &snapshot).await {
            Ok((0, _)) => {}
            Ok((_, out)) => failure = Some(format!("no se pudo respaldar el codigo: {out}")),
            Err(e) => failure = Some(format!("no se pudo respaldar el codigo: {e}")),
        }
        let saved = failure.is_none();
        // A switched-off environment is updated and left switched off.
        let was_off = st.orchestrator.status(&name).await == "exited";
        // With its branch in no repository, staging and development keep the code they have.
        let keep_cloned = !production && branch_is_gone(&st, project_id, &env_branch).await;
        let mut dirs = Vec::new();
        for r in &repos {
            if failure.is_some() {
                break;
            }
            let Ok((clone_url, dir)) = parse_repo(&r.repo_url) else {
                continue;
            };
            log.push_str(&format!("== {dir} @ {env_branch} ==\n"));
            // The environment's branch, or the repo's default branch if the repo has no such branch.
            match st
                .orchestrator
                .run_git_deploy(&GitCheckout {
                    volume: &volume,
                    name: &name,
                    repo_url: &clone_url,
                    branch: &env_branch,
                    fallback: Some(&r.branch),
                    keep_cloned,
                    dir: &dir,
                    token: r.token.as_deref(),
                    addons_dir: r.addons_dir.as_deref(),
                })
                .await
            {
                Ok((0, out)) => {
                    sha = builds::sha_from(&out);
                    info = builds::commit_info(&out);
                    log.push_str(&out);
                    log.push('\n');
                    dirs.push(dir.clone());
                }
                Ok((code, out)) => {
                    log.push_str(&out);
                    failure = Some(format!("git termino con codigo {code} en {dir}"));
                    break;
                }
                Err(e) => {
                    failure = Some(format!("error de docker en {dir}: {e}"));
                    break;
                }
            }
        }
        if failure.is_none() {
            log.push_str("== actualizando modulos instalados ==\n");
            // The update needs the database; Odoo itself must not be running.
            let ready = if was_off {
                log.push_str("el entorno estaba apagado: se actualiza y se deja apagado\n");
                st.orchestrator.start_db(&name).await
            } else {
                st.orchestrator.stop_odoo(&name).await
            };
            match ready {
                Ok(()) => match st
                    .orchestrator
                    .upgrade_modules(&name, &version, &db_password, &dirs, mode)
                    .await
                {
                    Ok((code, out)) => {
                        log.push_str(&out);
                        if code != 0 {
                            failure = Some(format!("la actualizacion de modulos termino con codigo {code}"));
                        }
                    }
                    Err(e) => failure = Some(format!("error de docker al actualizar modulos: {e}")),
                },
                Err(e) => failure = Some(format!("error preparando el entorno: {e}")),
            }
        }
        if failure.is_some() && saved {
            log.push_str("\nse vuelve al codigo anterior\n");
            match st.orchestrator.mirror_volume(&name, &snapshot, &volume).await {
                Ok((0, _)) => {}
                _ => log.push_str("NO SE PUDO restaurar el codigo anterior\n"),
            }
        }
        // Also brings Odoo back after a failed update.
        if was_off {
            st.orchestrator.stop_db(&name).await.ok();
        } else if let Err(e) = st.orchestrator.restart_odoo(&name).await {
            failure.get_or_insert(format!("error reiniciando Odoo: {e}"));
        }
        st.orchestrator.remove_volume(&snapshot).await;
        if let Some(f) = &failure {
            log.push_str(&format!("\n{f}"));
        }
        for r in &repos {
            if let Some(t) = &r.token {
                log = log.replace(t.as_str(), "***");
            }
        }
        crate::reports::save(&st.db, dep_id, instance_id, &log).await;
        let update = deployment::ActiveModel {
            id: Set(dep_id),
            status: Set(if failure.is_some() { "failed" } else { "success" }.into()),
            commit_sha: Set(if repos.len() == 1 { sha } else { None }),
            commit_author: Set(info.as_ref().filter(|_| repos.len() == 1).map(|i| i.0.clone())),
            commit_message: Set(info.filter(|_| repos.len() == 1).map(|i| i.1)),
            log: Set(truncate(log)),
            finished_at: Set(Some(chrono::Utc::now())),
            ..Default::default()
        };
        if let Err(e) = update.update(&st.db).await {
            log::error!("no se pudo guardar el despliegue {dep_id}: {e}");
        }
        if let Some(why) = failure {
            crate::mail::failure(&st, &notice_env, "un despliegue", why);
        }
    });
    Ok(dep)
}

#[derive(Deserialize, Default)]
pub struct DeployRequest {
    /// None = deploy every linked repo.
    pub repo_id: Option<Uuid>,
}

pub async fn deploy(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
    body: Option<Json<DeployRequest>>,
) -> Result<Json<deployment::Model>, AppError> {
    let inst = access::env(&s, user, id, Action::Develop).await?;
    let repos = match body.and_then(|Json(b)| b.repo_id) {
        Some(rid) => vec![repo_of(&s, inst.project_id, rid).await?],
        None => repos_of(&s, inst.project_id).await?,
    };
    let dep = start_deploy(&s, &inst, repos, "manual").await?;
    crate::activity::record(
        &s,
        inst.project_id,
        Some(&inst),
        Some(user),
        "deploy",
        "desplego a mano",
    )
    .await;
    Ok(Json(dep))
}

pub async fn deployments(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<deployment::Model>>, AppError> {
    access::env(&s, user, id, Action::Logs).await?;
    let items = deployment::Entity::find()
        .filter(deployment::Column::InstanceId.eq(id))
        .order_by_desc(deployment::Column::CreatedAt)
        .limit(20)
        .all(&s.db)
        .await?;
    Ok(Json(items))
}

/// "hace 5 min", for how long ago something happened.
fn ago(secs: i64) -> String {
    match secs {
        ..=59 => "hace unos segundos".into(),
        60..=3599 => format!("hace {} min", secs / 60),
        3600..=86399 => format!("hace {} h", secs / 3600),
        _ => format!("hace {} dias", secs / 86400),
    }
}

fn check(name: &str, ok: Option<bool>, detail: impl Into<String>) -> Value {
    json!({ "name": name, "ok": ok, "detail": detail.into() })
}

/// Tries the repository with its token and says what works, without changing anything: reading,
/// the branch, writing, and whether GitHub has ever called the webhook. `ok: null` is a warning.
pub async fn test_repo(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path((id, repo_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, AppError> {
    access::project(&s, user, id, Action::Manage).await?;
    let r = repo_of(&s, id, repo_id).await?;
    let token = r.token.as_deref();
    let mut checks = Vec::new();

    match crate::github::branches(&r.repo_url, token).await {
        Ok(heads) => {
            checks.push(check(
                "Lectura",
                Some(true),
                format!("el repositorio responde y tiene {} ramas", heads.len()),
            ));
            if heads.contains_key(&r.branch) {
                checks.push(check(
                    &format!("Rama {}", r.branch),
                    Some(true),
                    "existe en el repositorio",
                ));
            } else {
                let some: Vec<&str> = heads.keys().take(6).map(String::as_str).collect();
                checks.push(check(
                    &format!("Rama {}", r.branch),
                    Some(false),
                    format!("no existe en el repositorio; las que hay son: {}", some.join(", ")),
                ));
            }
        }
        Err(e) => checks.push(check("Lectura", Some(false), e)),
    }

    checks.push(match token {
        None => check(
            "Escritura",
            None,
            "sin token solo se leen repositorios publicos, y el panel no podra crear ramas ni fusionar",
        ),
        Some(t) => match crate::github::access(&r.repo_url, t).await {
            Ok(crate::github::Access::Write) => check(
                "Escritura",
                Some(true),
                "GitHub indica que se puede escribir (con un token de permisos finos, solo se confirma al crear una rama)",
            ),
            Ok(crate::github::Access::ReadOnly) => check(
                "Escritura",
                Some(false),
                "el token solo puede leer: para commit, ramas y fusiones necesita Contents: Read and write",
            ),
            Ok(crate::github::Access::Unknown) => check("Escritura", None, "GitHub no informa de los permisos del token"),
            Ok(crate::github::Access::Refused(why)) => check("Escritura", Some(false), why),
            Err(e) => check("Escritura", Some(false), e),
        },
    });

    checks.push(match (r.hook_at, r.hook_event) {
        (Some(at), event) => check(
            "Webhook",
            Some(true),
            format!(
                "GitHub aviso {} ({})",
                ago((chrono::Utc::now() - at).num_seconds().max(0)),
                event.unwrap_or_default()
            ),
        ),
        (None, _) => check(
            "Webhook",
            None,
            "GitHub no ha avisado todavia. Sin webhook el panel igual revisa el repositorio cada poco, solo que con retraso",
        ),
    });

    let ok = checks.iter().all(|c| c["ok"] != json!(false));
    Ok(Json(json!({ "ok": ok, "checks": checks })))
}

fn valid_signature(secret: &str, headers: &HeaderMap, body: &[u8]) -> bool {
    let Some(sig) = headers
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("sha256="))
        .and_then(|v| hex::decode(v).ok())
    else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&sig).is_ok()
}

pub async fn github_webhook(
    State(s): State<AppState>,
    Path(repo_id): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, AppError> {
    let target = repo::Entity::find_by_id(repo_id)
        .one(&s.db)
        .await?
        .ok_or(AppError::NotFound)?;
    if !valid_signature(&target.webhook_secret, &headers, &body) {
        return Err(AppError::Unauthorized);
    }
    let event = headers
        .get("x-github-event")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    // Only a call with the right signature counts: it is what the "Probar" button reports.
    repo::ActiveModel {
        id: Set(target.id),
        hook_at: Set(Some(chrono::Utc::now())),
        hook_event: Set(Some(event.chars().take(40).collect())),
        ..Default::default()
    }
    .update(&s.db)
    .await
    .ok();
    match event {
        "ping" => Ok(Json(json!({ "ok": true, "event": "ping" }))),
        "push" => {
            let payload: Value =
                serde_json::from_slice(&body).map_err(|_| AppError::BadRequest("payload invalido".into()))?;
            let Some(branch) = payload["ref"].as_str().and_then(|r| r.strip_prefix("refs/heads/")) else {
                return Ok(Json(json!({ "ignored": "no es una rama" })));
            };
            if payload["deleted"].as_bool() == Some(true) || !valid_branch(branch) {
                return Ok(Json(json!({ "ignored": "rama eliminada o invalida" })));
            }
            let all = repos_of(&s, target.project_id).await?;
            let envs = instance::Entity::find()
                .filter(instance::Column::ProjectId.eq(target.project_id))
                .filter(instance::Column::Status.eq("running"))
                .all(&s.db)
                .await?;
            // Environments tracking this branch are built and, if the build passes, deployed. Same
            // rule as the watcher; if the repositories cannot be read, only an exact name counts.
            let heads = if envs.iter().any(|e| e.branch != branch) {
                branches::heads_of(&all).await.ok()
            } else {
                None
            };
            let follows = |env: &instance::Model| {
                if env.branch == branch {
                    return true;
                }
                let Some(heads) = &heads else {
                    return false;
                };
                let mine = all.iter().zip(heads).find(|(r, _)| r.id == target.id);
                let in_this = mine.is_some_and(|(_, h)| h.contains_key(&env.branch));
                let in_any = heads.iter().any(|h| h.contains_key(&env.branch));
                branches::followed(&env.branch, env.stage == "production", &target.branch, in_this, in_any)
                    == Some(branch)
            };
            let tracking: Vec<&instance::Model> = envs.iter().filter(|e| follows(e)).collect();
            let mut started = Vec::new();
            if tracking.is_empty() {
                // No environment follows this branch: still verify it, hosted on production.
                if let Some(prod) = envs.iter().find(|e| e.stage == "production") {
                    let b = builds::start_build(&s, prod, all, Some(&target), branch, "webhook", false).await?;
                    started.push(json!({ "build": b.id, "environment": prod.name, "deploy_if_ok": false }));
                }
            } else {
                for env in tracking {
                    if env.quick_update {
                        let d = start_deploy(&s, env, vec![target.clone()], "push").await?;
                        started.push(json!({ "deployment": d.id, "environment": env.name }));
                        continue;
                    }
                    let b = builds::start_build(&s, env, all.clone(), Some(&target), branch, "webhook", true).await?;
                    started.push(json!({ "build": b.id, "environment": env.name, "deploy_if_ok": true }));
                }
            }
            Ok(Json(json!({ "builds": started })))
        }
        _ => Ok(Json(json!({ "ignored": event }))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_modules_folder_is_a_clean_relative_path() {
        let ok = |s: &str| checked_addons_dir(Some(s.into())).unwrap();
        assert_eq!(ok("apps/odoo/addons"), Some("apps/odoo/addons".into()));
        assert_eq!(ok("  /apps/odoo/addons/ "), Some("apps/odoo/addons".into()));
        assert_eq!(ok("./addons"), Some("addons".into()));
        assert_eq!(ok(""), None);
        assert_eq!(ok("  "), None);
        assert_eq!(ok("/"), None);
        assert_eq!(checked_addons_dir(None).unwrap(), None);
        for bad in [
            "../x",
            "a/../b",
            "a//b",
            ".git/x",
            "a/.hidden",
            "a b",
            "a;rm -rf",
            "~/x",
            &"a/".repeat(120),
        ] {
            assert!(checked_addons_dir(Some(bad.into())).is_err(), "{bad}");
        }
    }

    #[test]
    fn says_how_long_ago() {
        assert_eq!(ago(0), "hace unos segundos");
        assert_eq!(ago(59), "hace unos segundos");
        assert_eq!(ago(60), "hace 1 min");
        assert_eq!(ago(3599), "hace 59 min");
        assert_eq!(ago(3600), "hace 1 h");
        assert_eq!(ago(86399), "hace 23 h");
        assert_eq!(ago(86400 * 3), "hace 3 dias");
    }

    #[test]
    fn repo_urls() {
        let ok = parse_repo("https://github.com/OCA/server-ux.git").unwrap();
        assert_eq!(ok, ("https://github.com/OCA/server-ux.git".into(), "server-ux".into()));
        assert!(parse_repo("https://github.com/OCA/server-ux").is_ok());
        for bad in [
            "http://github.com/OCA/x",
            "https://evil.com/OCA/x",
            "https://github.com/OCA",
            "https://github.com/OCA/x/y",
            "https://github.com/OCA/..",
            "https://github.com/-OCA/x",
            "https://github.com//x",
        ] {
            assert!(parse_repo(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn branches() {
        for ok in ["main", "17.0", "feature/new-thing", "fix_1"] {
            assert!(valid_branch(ok), "{ok}");
        }
        for bad in ["", "--upload-pack=x", "a;b", "a b", "../x", "a..b"] {
            assert!(!valid_branch(bad), "{bad}");
        }
    }
}
