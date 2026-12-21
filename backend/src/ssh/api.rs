//! What the panel offers to set up the SSH door of an environment. Whoever may develop in the
//! environment (in production, only a lead) may see it and change it.

use super::allow;
use crate::access::{self, Action};
use crate::{auth::AuthUser, error::AppError, models::env_ssh, AppState};
use axum::{
    extract::{Path, State},
    Json,
};
use chrono::Utc;
use russh::keys::{ssh_key::LineEnding, Algorithm, HashAlg, PrivateKey};
use sea_orm::{ActiveModelTrait, EntityTrait, Set};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

fn describe(s: &AppState, env_name: &str, row: Option<&env_ssh::Model>) -> Value {
    let (fingerprint, ips) = row.map_or(("", ""), |r| (r.fingerprint.as_str(), r.allowed_ips.as_str()));
    json!({
        "enabled": s.config.ssh_port > 0,
        "configured": !fingerprint.is_empty(),
        "fingerprint": fingerprint,
        "allowed_ips": ips,
        "host": s.config.ssh_host_name(),
        "port": s.config.ssh_port,
        "user": env_name,
    })
}

pub async fn get(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let env = access::env(&s, user, id, Action::Develop).await?;
    let row = env_ssh::Entity::find_by_id(env.id).one(&s.db).await?;
    Ok(Json(describe(&s, &env.name, row.as_ref())))
}

/// Makes the key (or replaces it: everyone who had the old one is out). The private half is in the
/// answer and nowhere else.
pub async fn make_key(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let env = access::env(&s, user, id, Action::Develop).await?;
    if s.config.ssh_port == 0 {
        return Err(AppError::BadRequest(
            "el acceso SSH no esta activado en este panel".into(),
        ));
    }
    let internal = |e: String| AppError::Internal(format!("no se pudo crear la clave: {e}"));
    let mut key = PrivateKey::random(&mut rand10::rng(), Algorithm::Ed25519).map_err(|e| internal(e.to_string()))?;
    key.set_comment(format!("{}@panel", env.name));
    let private = key.to_openssh(LineEnding::LF).map_err(|e| internal(e.to_string()))?;
    let public = key.public_key().to_openssh().map_err(|e| internal(e.to_string()))?;
    let fingerprint = key.public_key().fingerprint(HashAlg::Sha256).to_string();

    let previous = env_ssh::Entity::find_by_id(env.id).one(&s.db).await?;
    let allowed = previous.as_ref().map(|r| r.allowed_ips.clone()).unwrap_or_default();
    let replaced = previous.as_ref().is_some_and(|r| !r.fingerprint.is_empty());
    let row = env_ssh::ActiveModel {
        instance_id: Set(env.id),
        public_key: Set(public),
        fingerprint: Set(fingerprint.clone()),
        allowed_ips: Set(allowed),
        created_by: Set(Some(user)),
        updated_at: Set(Utc::now()),
    };
    let saved = if previous.is_some() {
        row.update(&s.db).await?
    } else {
        row.insert(&s.db).await?
    };
    crate::activity::record(
        &s,
        env.project_id,
        Some(&env),
        Some(user),
        "ssh_key",
        if replaced {
            format!("cambio la clave SSH ({fingerprint})")
        } else {
            format!("creo la clave SSH ({fingerprint})")
        },
    )
    .await;
    let mut out = describe(&s, &env.name, Some(&saved));
    out["private_key"] = json!(with_final_newline(&private));
    Ok(Json(out))
}

/// OpenSSH refuses a private key file whose last line has no line break ("error in libcrypto"), and
/// a file saved from the browser is exactly what was shown.
fn with_final_newline(key: &str) -> String {
    let mut text = key.to_string();
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

#[derive(Deserialize)]
pub struct Ips {
    ips: String,
}

pub async fn set_ips(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<Ips>,
) -> Result<Json<Value>, AppError> {
    let env = access::env(&s, user, id, Action::Develop).await?;
    if body.ips.len() > 4000 {
        return Err(AppError::BadRequest("la lista es demasiado larga".into()));
    }
    let list = allow::parse_list(&body.ips).map_err(AppError::BadRequest)?;
    let text = allow::to_text(&list);
    let previous = env_ssh::Entity::find_by_id(env.id).one(&s.db).await?;
    let saved = match previous {
        Some(row) => {
            let mut row: env_ssh::ActiveModel = row.into();
            row.allowed_ips = Set(text.clone());
            row.updated_at = Set(Utc::now());
            row.update(&s.db).await?
        }
        None => {
            env_ssh::ActiveModel {
                instance_id: Set(env.id),
                public_key: Set(String::new()),
                fingerprint: Set(String::new()),
                allowed_ips: Set(text.clone()),
                created_by: Set(Some(user)),
                updated_at: Set(Utc::now()),
            }
            .insert(&s.db)
            .await?
        }
    };
    crate::activity::record(
        &s,
        env.project_id,
        Some(&env),
        Some(user),
        "ssh_ips",
        format!("fijo las direcciones SSH permitidas ({} en total)", list.len()),
    )
    .await;
    Ok(Json(describe(&s, &env.name, Some(&saved))))
}

/// Switches the door off: the key is forgotten and nobody gets in until a new one is made.
pub async fn disable(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let env = access::env(&s, user, id, Action::Develop).await?;
    forget(&s, env.id).await?;
    crate::activity::record(
        &s,
        env.project_id,
        Some(&env),
        Some(user),
        "ssh_off",
        "desactivo el acceso SSH",
    )
    .await;
    Ok(Json(describe(&s, &env.name, None)))
}

/// Drops what an environment kept for SSH; used when the environment goes away.
pub async fn forget(s: &AppState, env_id: Uuid) -> Result<(), AppError> {
    env_ssh::Entity::delete_by_id(env_id).exec(&s.db).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_private_key_always_ends_with_a_line_break() {
        let end = "-----END OPENSSH PRIVATE KEY-----";
        assert_eq!(with_final_newline(end), format!("{end}\n"));
        assert_eq!(with_final_newline(&format!("{end}\n")), format!("{end}\n"));
    }
}
