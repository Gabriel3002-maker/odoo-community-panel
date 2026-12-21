use super::repo::{parse_repo, repos_of};
use crate::access::{self, Action};
use crate::{
    auth::AuthUser,
    error::AppError,
    models::{build, deployment, full_log, instance, watch},
    AppState,
};
use axum::{
    extract::{Path, Query, State},
    Json,
};
use hmac::{Hmac, Mac};
use rand::{distributions::Alphanumeric, Rng};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, ModelTrait, QueryFilter, Set};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::Sha256;
use uuid::Uuid;

pub fn random_secret() -> String {
    rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(24)
        .map(char::from)
        .collect()
}

/// Per-environment key that signs CONNECT links; derived, so nothing extra is stored.
pub(crate) fn panel_secret(s: &AppState, env_id: Uuid) -> String {
    hex::encode(mac(s.config.jwt_secret.as_bytes(), &format!("connect:{env_id}")))
}

fn mac(key: &[u8], msg: &str) -> Vec<u8> {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("hmac accepts any key length");
    m.update(msg.as_bytes());
    m.finalize().into_bytes().to_vec()
}

#[derive(Deserialize)]
pub struct NewDatabase {
    pub email: String,
    pub password: String,
    pub lang: Option<String>,
}

impl NewDatabase {
    pub(crate) fn validate(&self) -> Result<(), AppError> {
        if !self.email.contains('@') || self.email.len() > 120 || self.email.contains(char::is_whitespace) {
            return Err(AppError::BadRequest("email de administrador no valido".into()));
        }
        if self.password.len() < 8 {
            return Err(AppError::BadRequest(
                "la contrasena debe tener al menos 8 caracteres".into(),
            ));
        }
        if !["es_ES", "es_EC", "en_US"].contains(&self.lang()) {
            return Err(AppError::BadRequest("idioma soportado: es_ES, es_EC, en_US".into()));
        }
        Ok(())
    }

    fn lang(&self) -> &str {
        self.lang.as_deref().unwrap_or("es_ES")
    }
}

/// Creates the environment's database in the background; progress is a deployment entry.
pub(crate) async fn start_database_job(s: &AppState, env: instance::Model, req: NewDatabase) -> Result<(), AppError> {
    ensure_idle(s, &env).await?;
    let job = open_job(s, &env, "database").await?;
    let dirs = repo_dirs(s, &env).await?;
    let s = s.clone();
    tokio::spawn(async move {
        let o = &s.orchestrator;
        let result = o
            .create_database(
                &env.name,
                &env.odoo_version,
                &env.db_password,
                &req.email,
                &req.password,
                req.lang(),
            )
            .await;
        let (mut ok, mut log) = match result {
            Ok((code, out)) => (code == 0, out),
            Err(e) => (false, format!("error de docker: {e}")),
        };
        if ok {
            let secret = panel_secret(&s, env.id);
            match o
                .ensure_connect(
                    &env.name,
                    &env.odoo_version,
                    &env.db_password,
                    &env.admin_password,
                    &secret,
                )
                .await
            {
                // Recreated, so it starts now and sees the finished database.
                Ok(true) => {}
                // Anyone who opened the address while the database was being made left Odoo
                // holding it empty (error 500 until a restart), so it always restarts.
                Ok(false) => {
                    if let Err(e) = o.restart_odoo(&env.name).await {
                        ok = false;
                        log.push_str(&format!("\nno se pudo reiniciar Odoo: {e}"));
                    }
                }
                Err(e) => {
                    ok = false;
                    log.push_str(&format!("\nno se pudo activar CONNECT: {e}"));
                }
            }
        }
        // The database stays even if a repo module fails to install.
        if ok && !dirs.is_empty() {
            ok = install_modules(&s, &env, &dirs, &mut log).await;
        }
        close_job(&s, job.id, env.id, ok, log).await;
    });
    Ok(())
}

async fn open_job(s: &AppState, env: &instance::Model, trigger: &str) -> Result<deployment::Model, AppError> {
    Ok(deployment::ActiveModel {
        id: Set(Uuid::new_v4()),
        instance_id: Set(env.id),
        repo_id: Set(None),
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
    .await?)
}

async fn close_job(s: &AppState, id: Uuid, instance_id: Uuid, ok: bool, log: String) {
    crate::reports::save(&s.db, id, instance_id, &log).await;
    let skip = log.chars().count().saturating_sub(20000);
    let update = deployment::ActiveModel {
        id: Set(id),
        status: Set(if ok { "success" } else { "failed" }.into()),
        log: Set(log.chars().skip(skip).collect()),
        finished_at: Set(Some(chrono::Utc::now())),
        ..Default::default()
    };
    if let Err(e) = update.update(&s.db).await {
        log::error!("no se pudo guardar el trabajo {id}: {e}");
    }
}

async fn repo_dirs(s: &AppState, env: &instance::Model) -> Result<Vec<String>, AppError> {
    let repos = repos_of(s, env.project_id).await?;
    Ok(repos
        .iter()
        .filter_map(|r| parse_repo(&r.repo_url).ok())
        .map(|(_, dir)| dir)
        .collect())
}

/// Installs the repo modules the databases do not have yet, with Odoo stopped meanwhile.
async fn install_modules(s: &AppState, env: &instance::Model, dirs: &[String], log: &mut String) -> bool {
    let o = &s.orchestrator;
    log.push_str("\n== instalando los modulos de los repos ==\n");
    if let Err(e) = o.stop_odoo(&env.name).await {
        log.push_str(&format!("error deteniendo Odoo: {e}"));
        return false;
    }
    let mut ok = match o
        .upgrade_modules(&env.name, &env.odoo_version, &env.db_password, dirs, "install")
        .await
    {
        Ok((code, out)) => {
            log.push_str(&out);
            code == 0
        }
        Err(e) => {
            log.push_str(&format!("error de docker: {e}"));
            false
        }
    };
    if let Err(e) = o.restart_odoo(&env.name).await {
        log.push_str(&format!("\nerror reiniciando Odoo: {e}"));
        ok = false;
    }
    ok
}

pub async fn add_modules(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let env = access::env(&s, user, id, Action::Develop).await?;
    if env.status != "running" {
        return Err(AppError::BadRequest("el entorno no esta en ejecucion".into()));
    }
    ensure_idle(&s, &env).await?;
    let dirs = repo_dirs(&s, &env).await?;
    if dirs.is_empty() {
        return Err(AppError::BadRequest("primero enlaza un repositorio".into()));
    }
    let job = open_job(&s, &env, "modules").await?;
    let s2 = s.clone();
    tokio::spawn(async move {
        let mut log = String::new();
        let ok = install_modules(&s2, &env, &dirs, &mut log).await;
        close_job(&s2, job.id, env.id, ok, log).await;
    });
    Ok(Json(json!({ "installing": true })))
}

pub async fn create_database(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<NewDatabase>,
) -> Result<Json<Value>, AppError> {
    req.validate()?;
    let env = access::env(&s, user, id, Action::Develop).await?;
    if env.status != "running" {
        return Err(AppError::BadRequest("el entorno no esta en ejecucion".into()));
    }
    start_database_job(&s, env, req).await?;
    Ok(Json(json!({ "creating": true })))
}

/// One-time link that opens Odoo already logged in as administrator.
pub async fn connect(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let env = access::env(&s, user, id, Action::Connect).await?;
    if env.status != "running" || s.orchestrator.status(&env.name).await != "running" {
        return Err(AppError::BadRequest("el entorno no esta en ejecucion".into()));
    }
    let secret = panel_secret(&s, env.id);
    let recreated = s
        .orchestrator
        .ensure_connect(
            &env.name,
            &env.odoo_version,
            &env.db_password,
            &env.admin_password,
            &secret,
        )
        .await?;
    if recreated {
        return Err(AppError::Conflict(
            "activando el acceso directo; vuelve a pulsar CONNECT en unos segundos".into(),
        ));
    }
    let exp = chrono::Utc::now().timestamp() + 60;
    let nonce = Uuid::new_v4().simple().to_string();
    let sig = hex::encode(mac(secret.as_bytes(), &format!("{exp}.{nonce}")));
    Ok(Json(
        json!({ "url": format!("{}/odoo_panel/connect?exp={exp}&nonce={nonce}&sig={sig}", env.url) }),
    ))
}

#[derive(Deserialize)]
pub struct Mode {
    pub quick_update: bool,
}

pub async fn set_mode(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<Mode>,
) -> Result<Json<Value>, AppError> {
    let env = access::env(&s, user, id, Action::Develop).await?;
    let update = instance::ActiveModel {
        id: Set(env.id),
        quick_update: Set(req.quick_update),
        ..Default::default()
    };
    update.update(&s.db).await?;
    Ok(Json(json!({ "quick_update": req.quick_update })))
}

pub(crate) fn valid_name(n: &str) -> bool {
    (3..=32).contains(&n.len())
        && n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !n.starts_with('-')
        && !n.ends_with('-')
}

pub async fn get(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let inst = access::env(&s, user, id, Action::View).await?;
    let status = if inst.status == "running" {
        s.orchestrator.status(&inst.name).await
    } else {
        inst.status.clone()
    };
    Ok(Json(json!({ "instance": inst, "status": status })))
}

fn require_ready(inst: &instance::Model) -> Result<(), AppError> {
    if inst.status == "running" {
        Ok(())
    } else {
        Err(AppError::Conflict(format!(
            "el entorno esta en estado '{}'",
            inst.status
        )))
    }
}

pub async fn start(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let inst = access::env(&s, user, id, Action::Start).await?;
    require_ready(&inst)?;
    s.orchestrator.start(&inst.name).await?;
    Ok(Json(json!({ "status": "running" })))
}

pub async fn stop(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let inst = access::env(&s, user, id, Action::Develop).await?;
    require_ready(&inst)?;
    s.orchestrator.stop(&inst.name).await?;
    Ok(Json(json!({ "status": "exited" })))
}

/// Refuses while a build/deployment/provisioning job touches the environment.
pub(crate) async fn ensure_idle(s: &AppState, inst: &instance::Model) -> Result<(), AppError> {
    let building = build::Entity::find()
        .filter(build::Column::InstanceId.eq(inst.id))
        .filter(build::Column::Status.is_in(["queued", "running"]))
        .one(&s.db)
        .await?
        .is_some();
    let deploying = deployment::Entity::find()
        .filter(deployment::Column::InstanceId.eq(inst.id))
        .filter(deployment::Column::Status.eq("running"))
        .one(&s.db)
        .await?
        .is_some();
    if building || deploying || inst.status == "provisioning" {
        return Err(AppError::Conflict(
            "hay un build, despliegue o creacion en curso; espera a que termine".into(),
        ));
    }
    Ok(())
}

/// Removes an environment's containers, volumes and history. Caller checks ownership and idleness.
pub(crate) async fn remove_environment(s: &AppState, inst: instance::Model) -> Result<(), AppError> {
    s.orchestrator.delete_instance(&inst.name).await?;
    deployment::Entity::delete_many()
        .filter(deployment::Column::InstanceId.eq(inst.id))
        .exec(&s.db)
        .await?;
    crate::backups::forget(s, inst.id).await?;
    crate::idle::forget(s, inst.id).await?;
    crate::ssh::api::forget(s, inst.id).await?;
    full_log::Entity::delete_many()
        .filter(full_log::Column::InstanceId.eq(inst.id))
        .exec(&s.db)
        .await?;
    watch::Entity::delete_many()
        .filter(watch::Column::InstanceId.eq(inst.id))
        .exec(&s.db)
        .await?;
    build::Entity::delete_many()
        .filter(build::Column::InstanceId.eq(inst.id))
        .exec(&s.db)
        .await?;
    inst.delete(&s.db).await?;
    Ok(())
}

pub async fn delete(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let inst = access::env(&s, user, id, Action::DeleteEnv).await?;
    if inst.stage == "production" {
        return Err(AppError::BadRequest(
            "el entorno de produccion se elimina junto con el proyecto".into(),
        ));
    }
    ensure_idle(&s, &inst).await?;
    let (project_id, branch) = (inst.project_id, inst.branch.clone());
    remove_environment(&s, inst).await?;
    let detail = format!("elimino el entorno de {branch}");
    crate::activity::record(&s, project_id, None, Some(user), "env_deleted", detail).await;
    Ok(Json(json!({ "deleted": true })))
}

#[derive(Deserialize)]
pub struct LogsQuery {
    pub tail: Option<usize>,
}

pub async fn logs(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
    Query(q): Query<LogsQuery>,
) -> Result<String, AppError> {
    let inst = access::env(&s, user, id, Action::Logs).await?;
    Ok(s.orchestrator.logs(&inst.name, q.tail.unwrap_or(200).min(2000)).await?)
}
