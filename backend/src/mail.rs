//! Mail from the panel: invitations, password resets and notices of failures. One SMTP server for
//! the whole panel, set by its administrator.

use crate::{
    auth::AuthUser,
    error::AppError,
    handlers::team::admin_only,
    models::{instance, project_member, smtp_setting, user},
    AppState,
};
use axum::{extract::State, Json};
use lettre::{
    message::{header::ContentType, Mailbox},
    transport::smtp::authentication::Credentials,
    Address, AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

/// A failure of the same kind in the same environment is told once an hour, not on every retry.
const QUIET_AFTER_NOTICE: Duration = Duration::from_secs(3600);

static NOTICES: LazyLock<Mutex<HashMap<(Uuid, String), Instant>>> = LazyLock::new(Default::default);

pub async fn settings(s: &AppState) -> Result<Option<smtp_setting::Model>, AppError> {
    Ok(smtp_setting::Entity::find_by_id(1).one(&s.db).await?)
}

fn mailbox(address: &str) -> Result<Mailbox, String> {
    let parsed: Address = address.trim().parse().map_err(|_| {
        format!(
            "'{}' no es un correo valido",
            address.trim().chars().take(80).collect::<String>()
        )
    })?;
    Ok(Mailbox::new(None, parsed))
}

/// Ok if the text is one plain address.
pub fn check_address(address: &str) -> Result<(), String> {
    mailbox(address).map(|_| ())
}

fn transport(cfg: &smtp_setting::Model) -> Result<AsyncSmtpTransport<Tokio1Executor>, String> {
    let port = u16::try_from(cfg.port).map_err(|_| "puerto invalido".to_string())?;
    let builder = match cfg.security.as_str() {
        "tls" => AsyncSmtpTransport::<Tokio1Executor>::relay(&cfg.host),
        "starttls" => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&cfg.host),
        _ => Ok(AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&cfg.host)),
    }
    .map_err(|e| format!("servidor SMTP invalido: {e}"))?;
    let builder = builder.port(port).timeout(Some(Duration::from_secs(20)));
    let builder = if cfg.username.is_empty() {
        builder
    } else {
        builder.credentials(Credentials::new(cfg.username.clone(), cfg.password.clone()))
    };
    Ok(builder.build())
}

/// Sends one plain-text message through the configured server.
pub async fn send(s: &AppState, to: &str, subject: &str, body: String) -> Result<(), String> {
    let cfg = settings(s)
        .await
        .map_err(|_| "no se pudo leer la configuracion de correo".to_string())?
        .ok_or("el administrador todavia no configuro el correo (SMTP)")?;
    let message = Message::builder()
        .from(mailbox(&cfg.from_email)?)
        .to(mailbox(to)?)
        .subject(subject)
        .header(ContentType::TEXT_PLAIN)
        .body(body)
        .map_err(|e| format!("no se pudo armar el correo: {e}"))?;
    transport(&cfg)?
        .send(message)
        .await
        .map(|_| ())
        .map_err(|e| format!("el servidor de correo respondio: {e}"))
}

pub async fn configured(s: &AppState) -> bool {
    matches!(settings(s).await, Ok(Some(_)))
}

// ---- texts ----

pub fn role_label(role: &str) -> &'static str {
    match role {
        "lead" => "lider",
        "developer" => "desarrollador",
        _ => "consultor",
    }
}

pub fn invite_text(project: &str, role: &str, link: &str, days: i64) -> (String, String) {
    (
        format!("Te invitaron al proyecto {project}"),
        format!(
            "Te invitaron a trabajar en el proyecto {project} como {}.\n\n\
             Abre este enlace para entrar (sirve una vez y caduca en {days} dias):\n{link}\n\n\
             Si no esperabas este correo, ignóralo.",
            role_label(role)
        ),
    )
}

pub fn reset_text(link: &str) -> (String, String) {
    (
        "Cambia tu contraseña".into(),
        format!(
            "Pediste cambiar tu contraseña del panel.\n\n\
             Abre este enlace para elegir una nueva (sirve una vez y caduca en 1 hora):\n{link}\n\n\
             Si no fuiste tú, ignora este correo: tu contraseña sigue igual."
        ),
    )
}

pub fn failure_text(project: &str, branch: &str, what: &str, detail: &str, link: &str) -> (String, String) {
    (
        format!("Falló {what} en {project} ({branch})"),
        format!(
            "{what} falló en el entorno {branch} del proyecto {project}.\n\n{detail}\n\n\
             Revisa el historial del entorno en el panel:\n{link}\n\n\
             No volverás a recibir un aviso igual de este entorno durante una hora."
        ),
    )
}

/// Whether to tell about this failure now; remembers that it did.
fn should_notify(key: (Uuid, String), now: Instant) -> bool {
    let mut seen = NOTICES.lock().unwrap();
    seen.retain(|_, at| now.duration_since(*at) < QUIET_AFTER_NOTICE);
    if seen.contains_key(&key) {
        return false;
    }
    seen.insert(key, now);
    true
}

/// Tells the leads of the project that something failed. Never blocks or fails the caller.
pub fn failure(s: &AppState, env: &instance::Model, what: &'static str, detail: String) {
    let (s, env) = (s.clone(), env.clone());
    tokio::spawn(async move {
        if !configured(&s).await {
            return;
        }
        // Only the first of a run of failures is told, and nothing is sent if nobody is to receive it.
        let leads = project_member::Entity::find()
            .filter(project_member::Column::ProjectId.eq(env.project_id))
            .filter(project_member::Column::Role.eq("lead"))
            .all(&s.db)
            .await
            .unwrap_or_default();
        let mut emails = Vec::new();
        for m in leads {
            if let Ok(Some(u)) = user::Entity::find_by_id(m.user_id).one(&s.db).await {
                if !u.disabled {
                    emails.push(u.email);
                }
            }
        }
        if emails.is_empty() || !should_notify((env.id, what.to_string()), Instant::now()) {
            return;
        }
        let project = crate::models::project::Entity::find_by_id(env.project_id)
            .one(&s.db)
            .await
            .ok()
            .flatten()
            .map_or_else(|| "tu proyecto".to_string(), |p| p.name);
        let detail: String = detail.chars().take(600).collect();
        let (subject, body) = failure_text(&project, &env.branch, what, &detail, &s.config.panel_url());
        for to in emails {
            if let Err(e) = send(&s, &to, &subject, body.clone()).await {
                log::warn!("aviso de fallo no enviado: {e}");
            }
        }
    });
}

// ---- administrator's settings ----

pub async fn get_settings(State(s): State<AppState>, AuthUser(user_id): AuthUser) -> Result<Json<Value>, AppError> {
    admin_only(&s, user_id).await?;
    Ok(Json(match settings(&s).await? {
        Some(c) => json!({
            "configured": true, "host": c.host, "port": c.port, "username": c.username,
            "has_password": !c.password.is_empty(), "from_email": c.from_email, "security": c.security,
        }),
        None => json!({ "configured": false }),
    }))
}

#[derive(Deserialize)]
pub struct SmtpInput {
    pub host: String,
    pub port: i32,
    pub username: String,
    /// Left out or empty keeps the saved one.
    pub password: Option<String>,
    pub from_email: String,
    pub security: String,
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
}

pub async fn put_settings(
    State(s): State<AppState>,
    AuthUser(user_id): AuthUser,
    Json(req): Json<SmtpInput>,
) -> Result<Json<Value>, AppError> {
    admin_only(&s, user_id).await?;
    let host = req.host.trim().to_string();
    if !valid_host(&host) {
        return Err(AppError::BadRequest("servidor SMTP invalido".into()));
    }
    if !(1..=65535).contains(&req.port) {
        return Err(AppError::BadRequest("puerto invalido".into()));
    }
    if !["starttls", "tls", "none"].contains(&req.security.as_str()) {
        return Err(AppError::BadRequest("seguridad: starttls, tls o none".into()));
    }
    mailbox(&req.from_email).map_err(AppError::BadRequest)?;
    let username = req.username.trim().to_string();
    let saved = settings(&s).await?;
    let password = match req.password.filter(|p| !p.is_empty()) {
        Some(p) => p,
        // Changing the server must not send the old password to a new place.
        None if saved.as_ref().is_some_and(|c| c.host == host && c.username == username) => {
            saved.map(|c| c.password).unwrap_or_default()
        }
        None => String::new(),
    };
    if req.security == "none" && !password.is_empty() {
        return Err(AppError::BadRequest(
            "sin cifrado no se envia la contrasena: usa starttls o tls".into(),
        ));
    }
    let row = smtp_setting::ActiveModel {
        id: Set(1),
        host: Set(host),
        port: Set(req.port),
        username: Set(username),
        password: Set(password),
        from_email: Set(req.from_email.trim().to_string()),
        security: Set(req.security),
        updated_at: Set(chrono::Utc::now()),
    };
    if smtp_setting::Entity::find_by_id(1).one(&s.db).await?.is_some() {
        row.update(&s.db).await?;
    } else {
        smtp_setting::Entity::insert(row).exec(&s.db).await?;
    }
    Ok(Json(json!({ "saved": true })))
}

#[derive(Deserialize)]
pub struct TestMail {
    pub to: String,
}

pub async fn send_test(
    State(s): State<AppState>,
    AuthUser(user_id): AuthUser,
    Json(req): Json<TestMail>,
) -> Result<Json<Value>, AppError> {
    admin_only(&s, user_id).await?;
    send(
        &s,
        &req.to,
        "Prueba del correo del panel",
        "Si lees esto, el panel ya puede enviar correos.".into(),
    )
    .await
    .map_err(AppError::BadRequest)?;
    Ok(Json(json!({ "sent": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_with_line_breaks_or_spaces_are_refused() {
        assert!(mailbox("ana@ejemplo.com").is_ok());
        assert!(mailbox("ana@ejemplo.com\r\nBcc: x@y.zz").is_err());
        assert!(mailbox("ana perez@ejemplo.com").is_err());
        assert!(mailbox("sin-arroba").is_err());
    }

    #[test]
    fn hosts_are_plain_names() {
        assert!(valid_host("smtp.gmail.com"));
        assert!(!valid_host(""));
        assert!(!valid_host("smtp.x.com/otro"));
        assert!(!valid_host("a b"));
    }

    #[test]
    fn a_failure_is_told_once_until_the_quiet_time_passes() {
        let key = (Uuid::new_v4(), "un build".to_string());
        let now = Instant::now();
        assert!(should_notify(key.clone(), now));
        assert!(!should_notify(key.clone(), now + Duration::from_secs(60)));
        assert!(should_notify(key, now + QUIET_AFTER_NOTICE + Duration::from_secs(1)));
    }

    #[test]
    fn texts_carry_the_link_and_the_role() {
        let (subject, body) = invite_text("Demo", "consultant", "https://p/?join=abc", 7);
        assert!(subject.contains("Demo") && body.contains("https://p/?join=abc") && body.contains("consultor"));
        assert!(reset_text("https://p/?reset=x").1.contains("https://p/?reset=x"));
        let (subject, body) = failure_text("Demo", "main", "un build", "motivo", "https://p");
        assert!(subject.contains("un build") && body.contains("motivo"));
    }
}
