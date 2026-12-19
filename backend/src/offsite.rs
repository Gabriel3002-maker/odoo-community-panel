//! Downloading backups and keeping a copy of them in the user's cloud storage.

use crate::{
    auth::AuthUser,
    error::AppError,
    handlers::instances::{owned, random_secret},
    models::{backup, instance, project, storage},
    AppState,
};
use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::header,
    response::{IntoResponse, Response},
    Json,
};
use chrono::Utc;
use sea_orm::{sea_query::Expr, ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use uuid::Uuid;

const TICKET_LIFE: Duration = Duration::from_secs(30);

/// Accepted services and the options each one may set. Anything else is refused: rclone has
/// options that run commands or read files, and this container can see the backups of every user.
const SERVICES: &[(&str, &[&str])] = &[
    (
        "drive",
        &[
            "token",
            "client_id",
            "client_secret",
            "scope",
            "root_folder_id",
            "team_drive",
        ],
    ),
    (
        "onedrive",
        &[
            "token",
            "client_id",
            "client_secret",
            "drive_id",
            "drive_type",
            "region",
        ],
    ),
    ("dropbox", &["token", "client_id", "client_secret"]),
    ("box", &["token", "client_id", "client_secret"]),
    ("pcloud", &["token", "client_id", "client_secret", "hostname"]),
    ("yandex", &["token", "client_id", "client_secret"]),
    (
        "s3",
        &["provider", "access_key_id", "secret_access_key", "region", "endpoint"],
    ),
    ("b2", &["account", "key"]),
    ("azureblob", &["account", "key", "sas_url"]),
    (
        "google cloud storage",
        &[
            "service_account_credentials",
            "project_number",
            "location",
            "bucket_policy_only",
        ],
    ),
    ("sftp", &["host", "user", "port", "pass", "key_pem"]),
    ("ftp", &["host", "user", "port", "pass", "explicit_tls"]),
    ("webdav", &["url", "vendor", "user", "pass"]),
    ("mega", &["user", "pass"]),
    ("koofr", &["provider", "user", "password"]),
];

#[derive(Debug)]
struct Remote {
    /// The configuration file, without the password.
    config: String,
    kind: String,
    /// rclone stores passwords obscured, so they are written apart.
    password: Option<(String, String)>,
}

/// Checks the `key = value` lines of one remote.
fn clean_config(text: &str) -> Result<Remote, String> {
    let mut pairs = Vec::new();
    let mut headers = 0;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            headers += 1;
            if headers > 1 {
                return Err("pega la configuracion de un solo remoto".into());
            }
            continue;
        }
        let (key, value) = line.split_once('=').ok_or_else(|| format!("linea no valida: {line}"))?;
        pairs.push((key.trim(), value.trim()));
    }
    let kind = pairs
        .iter()
        .find(|(k, _)| *k == "type")
        .ok_or("falta la linea type = ...")?
        .1;
    let Some((_, allowed)) = SERVICES.iter().find(|(name, _)| *name == kind) else {
        let names: Vec<&str> = SERVICES.iter().map(|(name, _)| *name).collect();
        return Err(format!("tipo '{kind}' no soportado (usa: {})", names.join(", ")));
    };
    let mut config = format!("[dest]\ntype = {kind}\n");
    let mut password = None;
    for (key, value) in pairs.into_iter().filter(|(k, _)| *k != "type") {
        if !allowed.contains(&key) {
            return Err(format!("la opcion '{key}' no esta permitida para {kind}"));
        }
        if key == "pass" || key == "password" {
            password = Some((key.to_string(), value.to_string()));
        } else {
            config.push_str(&format!("{key} = {value}\n"));
        }
    }
    Ok(Remote {
        config,
        kind: kind.to_string(),
        password,
    })
}

fn safe_folder(folder: &str) -> Result<String, AppError> {
    let folder = folder.trim().trim_matches('/');
    let fine = !folder.is_empty()
        && folder.len() <= 200
        && folder.split('/').all(|p| !p.is_empty() && p != "." && p != "..")
        && folder.chars().all(|c| c.is_alphanumeric() || " ._-/".contains(c));
    if fine {
        Ok(folder.to_string())
    } else {
        Err(AppError::BadRequest(
            "carpeta no valida (letras, numeros, espacios, . _ - y /)".into(),
        ))
    }
}

fn slug(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .collect()
}

async fn owned_project(s: &AppState, user: Uuid, id: Uuid) -> Result<project::Model, AppError> {
    project::Entity::find_by_id(id)
        .filter(project::Column::UserId.eq(user))
        .one(&s.db)
        .await?
        .ok_or(AppError::NotFound)
}

pub async fn get_storage(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Option<storage::Model>>, AppError> {
    owned_project(&s, user, id).await?;
    Ok(Json(storage::Entity::find_by_id(id).one(&s.db).await?))
}

#[derive(Deserialize)]
pub struct NewStorage {
    config: String,
    folder: String,
}

pub async fn put_storage(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<NewStorage>,
) -> Result<Json<storage::Model>, AppError> {
    owned_project(&s, user, id).await?;
    if req.config.len() > 16_000 {
        return Err(AppError::BadRequest("configuracion demasiado larga".into()));
    }
    let remote = clean_config(&req.config).map_err(AppError::BadRequest)?;
    // For S3 and similar the first part of the folder is the bucket.
    let folder = safe_folder(&req.folder)?;
    let password = remote.password.as_ref().map(|(k, v)| (k.as_str(), v.as_str()));
    let (code, out) = s
        .orchestrator
        .save_storage(id, &remote.config, password, &folder)
        .await?;
    let kind = remote.kind;
    if code != 0 {
        // rclone's notices would push the actual error out of the last lines.
        let lines: Vec<&str> = out
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.contains("NOTICE:"))
            .collect();
        let tail = lines[lines.len().saturating_sub(3)..].join(" | ");
        return Err(AppError::BadRequest(format!(
            "no se pudo conectar. Revisa las claves o el token y la carpeta. Detalle: {tail}"
        )));
    }
    storage::Entity::delete_by_id(id).exec(&s.db).await?;
    let row = storage::ActiveModel {
        project_id: Set(id),
        kind: Set(kind),
        folder: Set(folder),
        created_at: Set(Utc::now()),
    }
    .insert(&s.db)
    .await?;
    Ok(Json(row))
}

/// Disconnects the cloud storage. What was already uploaded stays there.
pub async fn forget_project(s: &AppState, project_id: Uuid) -> Result<(), AppError> {
    if storage::Entity::delete_by_id(project_id)
        .exec(&s.db)
        .await?
        .rows_affected
        == 0
    {
        return Ok(());
    }
    s.orchestrator.remove_storage(project_id).await?;
    let envs: Vec<Uuid> = instance::Entity::find()
        .filter(instance::Column::ProjectId.eq(project_id))
        .all(&s.db)
        .await?
        .into_iter()
        .map(|e| e.id)
        .collect();
    backup::Entity::update_many()
        .col_expr(backup::Column::Remote, Expr::value(""))
        .col_expr(backup::Column::RemoteStatus, Expr::value(""))
        .col_expr(backup::Column::RemoteDetail, Expr::value(""))
        .filter(backup::Column::InstanceId.is_in(envs))
        .exec(&s.db)
        .await?;
    Ok(())
}

pub async fn delete_storage(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    owned_project(&s, user, id).await?;
    forget_project(&s, id).await?;
    Ok(Json(json!({ "deleted": true })))
}

/// Starts uploading a finished backup in the background, if the project has cloud storage.
/// Returns whether an upload was started.
pub async fn upload(s: &AppState, env: &instance::Model, backup_id: Uuid) -> Result<bool, AppError> {
    let Some(target) = storage::Entity::find_by_id(env.project_id).one(&s.db).await? else {
        return Ok(false);
    };
    let Some(b) = backup::Entity::find_by_id(backup_id).one(&s.db).await? else {
        return Ok(false);
    };
    let Some(owner) = project::Entity::find_by_id(env.project_id).one(&s.db).await? else {
        return Ok(false);
    };
    let dir = if b.remote.is_empty() {
        format!(
            "{}/{}/{}/{}_{}",
            target.folder,
            slug(&owner.name),
            slug(&env.branch),
            b.created_at.format("%Y-%m-%d_%H%M"),
            &b.id.simple().to_string()[..6]
        )
    } else {
        b.remote.clone()
    };
    // Only one upload of a backup at a time.
    let claimed = backup::Entity::update_many()
        .col_expr(backup::Column::Remote, Expr::value(dir.clone()))
        .col_expr(backup::Column::RemoteStatus, Expr::value("uploading"))
        .col_expr(backup::Column::RemoteDetail, Expr::value(""))
        .filter(backup::Column::Id.eq(b.id))
        .filter(backup::Column::RemoteStatus.ne("uploading"))
        .exec(&s.db)
        .await?;
    if claimed.rows_affected == 0 {
        return Ok(false);
    }
    let (s, env) = (s.clone(), env.clone());
    tokio::spawn(async move {
        let result = s
            .orchestrator
            .upload_backup(env.project_id, env.id, backup_id, &env.odoo_version, &dir)
            .await;
        let (status, detail) = match result {
            Ok((0, _)) => ("done", String::new()),
            Ok((_, out)) => ("failed", out.lines().rev().take(3).collect::<Vec<_>>().join(" | ")),
            Err(e) => ("failed", format!("error de docker: {e}")),
        };
        if status == "failed" {
            log::warn!("entorno {}: no se pudo subir el respaldo: {detail}", env.name);
        }
        let saved = backup::Entity::update_many()
            .col_expr(backup::Column::RemoteStatus, Expr::value(status))
            .col_expr(backup::Column::RemoteDetail, Expr::value(detail))
            .filter(backup::Column::Id.eq(backup_id))
            .exec(&s.db)
            .await;
        if let Err(e) = saved {
            log::error!("no se pudo guardar el estado de la subida {backup_id}: {e}");
        }
    });
    Ok(true)
}

/// Removes the cloud copy of a backup, if it has one.
pub async fn delete_copy(s: &AppState, env: &instance::Model, b: &backup::Model) -> Result<(), String> {
    if b.remote.is_empty() || b.remote_status != "done" {
        return Ok(());
    }
    let (code, out) = s
        .orchestrator
        .delete_remote(env.project_id, &b.remote)
        .await
        .map_err(|e| e.to_string())?;
    // 3 and 4: the folder or the file is already gone.
    if code == 0 || code == 3 || code == 4 {
        Ok(())
    } else {
        Err(out.lines().rev().take(2).collect::<Vec<_>>().join(" | "))
    }
}

async fn finished(s: &AppState, env_id: Uuid, id: Uuid) -> Result<backup::Model, AppError> {
    let b = backup::Entity::find_by_id(id)
        .filter(backup::Column::InstanceId.eq(env_id))
        .one(&s.db)
        .await?
        .ok_or(AppError::NotFound)?;
    if b.status != "success" {
        return Err(AppError::BadRequest("ese respaldo no esta completo".into()));
    }
    Ok(b)
}

pub async fn upload_now(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path((id, backup_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, AppError> {
    let env = owned(&s, user, id).await?;
    finished(&s, env.id, backup_id).await?;
    if !upload(&s, &env, backup_id).await? {
        return Err(AppError::BadRequest(
            "no hay nube conectada o ya se esta subiendo".into(),
        ));
    }
    Ok(Json(json!({ "started": true })))
}

/// A browser download cannot send headers, so a single-use ticket authorizes it.
pub async fn download_ticket(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path((id, backup_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, AppError> {
    let env = owned(&s, user, id).await?;
    finished(&s, env.id, backup_id).await?;
    let ticket = random_secret();
    let mut tickets = s.tickets.lock().unwrap();
    tickets.retain(|_, (_, at)| at.elapsed() < TICKET_LIFE);
    tickets.insert(ticket.clone(), (backup_id, Instant::now()));
    Ok(Json(json!({ "ticket": ticket })))
}

#[derive(Deserialize)]
pub struct Ticket {
    ticket: String,
    /// "maxima": smallest zip (SQL in LZMA); anything else, the usual zip that opens everywhere.
    #[serde(default)]
    compresion: String,
}

pub async fn download(
    State(s): State<AppState>,
    Path((id, backup_id)): Path<(Uuid, Uuid)>,
    Query(q): Query<Ticket>,
) -> Result<Response, AppError> {
    let valid = s
        .tickets
        .lock()
        .unwrap()
        .remove(&q.ticket)
        .is_some_and(|(backup, at)| backup == backup_id && at.elapsed() < TICKET_LIFE);
    if !valid {
        return Err(AppError::Unauthorized);
    }
    let env = instance::Entity::find_by_id(id)
        .one(&s.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let b = finished(&s, env.id, backup_id).await?;
    let stream = s
        .orchestrator
        .export_stream(env.id, b.id, &env.odoo_version, q.compresion == "maxima")
        .await?;
    let file = format!("{}_{}.zip", slug(&env.name), b.created_at.format("%Y-%m-%d_%H%M"));
    Ok((
        [
            (header::CONTENT_TYPE, "application/zip".to_string()),
            (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{file}\"")),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_accepts_one_known_remote_only() {
        let remote = clean_config("[gdrive]\ntype = drive\ntoken = {\"access_token\":\"a=b\"}\n").unwrap();
        assert_eq!(remote.kind, "drive");
        assert_eq!(
            remote.config,
            "[dest]\ntype = drive\ntoken = {\"access_token\":\"a=b\"}\n"
        );
        let sftp = clean_config("pass = secreta\ntype = sftp\nhost = h").unwrap();
        assert_eq!(sftp.config, "[dest]\ntype = sftp\nhost = h\n");
        assert_eq!(sftp.password, Some(("pass".into(), "secreta".into())));
        // Options that run commands or read files, or that belong to another service.
        assert!(clean_config("type = sftp\nssh = sh -c id").is_err());
        assert!(clean_config("type = sftp\nkey_file = /etc/passwd").is_err());
        assert!(clean_config("type = webdav\nbearer_token_command = id").is_err());
        assert!(clean_config("type = google cloud storage\nservice_account_file = /x").is_err());
        assert!(clean_config("type = drive\nhost = h").is_err());
        assert!(clean_config("type = local").is_err());
        assert!(clean_config("type = s3\nshared_credentials_file = /etc/passwd").is_err());
        assert!(clean_config("[a]\ntype = drive\n[b]\ntype = s3").is_err());
        assert!(clean_config("token = x").is_err());
    }

    #[test]
    fn folders_stay_inside() {
        assert!(safe_folder("/respaldos/odoo/").is_ok());
        for bad in ["", "..", "a/../b", "a//b", "a:b", "a\"b"] {
            assert!(safe_folder(bad).is_err(), "{bad}");
        }
    }
}
