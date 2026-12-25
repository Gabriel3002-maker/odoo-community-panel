use super::team::hash_token;
use crate::{
    auth::{create_token, AuthUser},
    error::AppError,
    models::{password_reset, user},
    AppState,
};
use axum::{extract::State, http::HeaderMap, Json};
use chrono::Utc;
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Deserialize)]
pub struct Credentials {
    pub email: String,
    pub password: String,
}

const MAX_FAILURES: u32 = 10;
const WINDOW: Duration = Duration::from_secs(15 * 60);

/// Wrong passwords per caller and account.
#[derive(Default)]
struct Failures(HashMap<String, (u32, Instant)>);

impl Failures {
    fn blocked(&self, key: &str, now: Instant) -> bool {
        self.0
            .get(key)
            .is_some_and(|(n, since)| *n >= MAX_FAILURES && now - *since < WINDOW)
    }

    fn record(&mut self, key: &str, now: Instant) {
        self.0.retain(|_, (_, since)| now - *since < WINDOW);
        self.0.entry(key.to_string()).or_insert((0, now)).0 += 1;
    }
}

static FAILURES: LazyLock<Mutex<Failures>> = LazyLock::new(Default::default);

pub(crate) fn normalize(email: &str, password: &str) -> Result<String, AppError> {
    let email = email.trim().to_lowercase();
    if !email.contains('@') || password.len() < 8 {
        return Err(AppError::BadRequest("email invalido o password < 8 caracteres".into()));
    }
    Ok(email)
}

fn hash(password: &str) -> Result<String, AppError> {
    bcrypt::hash(password, bcrypt::DEFAULT_COST).map_err(|e| AppError::Internal(e.to_string()))
}

/// Makes an account. The panel's first one runs it; `can_create` says whether it may start projects.
pub(crate) async fn insert_user(
    db: &DatabaseConnection,
    email: String,
    password: &str,
    can_create: bool,
) -> Result<user::Model, AppError> {
    let first = user::Entity::find().one(db).await?.is_none();
    let row = user::ActiveModel {
        id: Set(Uuid::new_v4()),
        email: Set(email),
        password_hash: Set(hash(password)?),
        created_at: Set(chrono::Utc::now()),
        is_admin: Set(first),
        can_create: Set(can_create),
        disabled: Set(false),
        sessions_valid_from: Set(None),
    };
    Ok(row.insert(db).await?)
}

/// For the `create-user` command: creates the account or gives it a new password. With
/// `only_first`, does nothing once any account exists.
pub async fn create_user(
    db: &DatabaseConnection,
    email: &str,
    password: &str,
    only_first: bool,
) -> Result<&'static str, AppError> {
    let email = normalize(email, password)?;
    if only_first && user::Entity::find().one(db).await?.is_some() {
        return Ok("ya hay usuarios, no se cambio nada");
    }
    match user::Entity::find()
        .filter(user::Column::Email.eq(&email))
        .one(db)
        .await?
    {
        Some(u) => {
            let update = user::ActiveModel {
                id: Set(u.id),
                password_hash: Set(hash(password)?),
                ..Default::default()
            };
            update.update(db).await?;
            Ok("contrasena cambiada")
        }
        None => {
            insert_user(db, email, password, true).await?;
            Ok("usuario creado")
        }
    }
}

pub async fn register(State(s): State<AppState>, Json(c): Json<Credentials>) -> Result<Json<Value>, AppError> {
    if !s.config.allow_registration {
        return Err(AppError::BadRequest(
            "el registro esta cerrado; pide una cuenta al administrador".into(),
        ));
    }
    let email = normalize(&c.email, &c.password)?;
    if user::Entity::find()
        .filter(user::Column::Email.eq(&email))
        .one(&s.db)
        .await?
        .is_some()
    {
        return Err(AppError::Conflict("el email ya esta registrado".into()));
    }
    let u = insert_user(&s.db, email, &c.password, true).await?;
    let token = create_token(u.id, &s.config.jwt_secret)?;
    Ok(Json(json!({ "token": token, "user": u })))
}

pub async fn login(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(c): Json<Credentials>,
) -> Result<Json<Value>, AppError> {
    let email = c.email.trim().to_lowercase();
    // Set by the panel's own web server; the backend is not reachable without it.
    let caller = headers.get("x-real-ip").and_then(|v| v.to_str().ok()).unwrap_or("");
    let key = format!("{caller} {email}");
    if FAILURES.lock().unwrap().blocked(&key, Instant::now()) {
        return Err(AppError::TooManyRequests(
            "demasiados intentos; espera 15 minutos".into(),
        ));
    }
    let found = user::Entity::find()
        .filter(user::Column::Email.eq(&email))
        .one(&s.db)
        .await?;
    let Some(u) = found.filter(|u| !u.disabled && bcrypt::verify(&c.password, &u.password_hash).unwrap_or(false))
    else {
        FAILURES.lock().unwrap().record(&key, Instant::now());
        return Err(AppError::Unauthorized);
    };
    FAILURES.lock().unwrap().0.remove(&key);
    let token = create_token(u.id, &s.config.jwt_secret)?;
    Ok(Json(json!({ "token": token, "user": u })))
}

/// Who is signed in and what they may do at the panel level.
pub async fn me(State(s): State<AppState>, AuthUser(user_id): AuthUser) -> Result<Json<Value>, AppError> {
    let u = user::Entity::find_by_id(user_id)
        .one(&s.db)
        .await?
        .ok_or(AppError::Unauthorized)?;
    Ok(Json(json!({ "user": u })))
}

#[derive(Deserialize)]
pub struct PasswordChange {
    pub current: String,
    pub new: String,
}

/// The signed-in user changes their own password. A wrong current one is a 400, not a 401: the
/// session is fine and the panel must not sign the user out.
pub async fn change_password(
    State(s): State<AppState>,
    AuthUser(user_id): AuthUser,
    Json(c): Json<PasswordChange>,
) -> Result<Json<Value>, AppError> {
    let key = format!("password {user_id}");
    if FAILURES.lock().unwrap().blocked(&key, Instant::now()) {
        return Err(AppError::TooManyRequests(
            "demasiados intentos; espera 15 minutos".into(),
        ));
    }
    let u = user::Entity::find_by_id(user_id)
        .one(&s.db)
        .await?
        .ok_or(AppError::Unauthorized)?;
    if !bcrypt::verify(&c.current, &u.password_hash).unwrap_or(false) {
        FAILURES.lock().unwrap().record(&key, Instant::now());
        return Err(AppError::BadRequest("la contrasena actual no es correcta".into()));
    }
    // bcrypt only looks at the first 72 bytes.
    if c.new.len() < 10 || c.new.len() > 72 {
        return Err(AppError::BadRequest(
            "la contrasena nueva debe tener entre 10 y 72 caracteres".into(),
        ));
    }
    if c.new == c.current {
        return Err(AppError::BadRequest("la contrasena nueva es igual a la actual".into()));
    }
    let update = user::ActiveModel {
        id: Set(u.id),
        password_hash: Set(hash(&c.new)?),
        // Every other session of this account ends; this one goes on with the new token.
        sessions_valid_from: Set(Some(chrono::Utc::now())),
        ..Default::default()
    };
    update.update(&s.db).await?;
    FAILURES.lock().unwrap().0.remove(&key);
    let token = create_token(u.id, &s.config.jwt_secret)?;
    Ok(Json(json!({ "changed": true, "token": token })))
}

#[derive(Deserialize)]
pub struct Forgot {
    pub email: String,
}

const RESET_MINUTES: i64 = 60;
/// Someone asking again within this time gets no second mail.
const RESET_COOLDOWN_MINUTES: i64 = 2;

/// Mails a link to choose a new password. It answers the same whether the account exists or not, so
/// it cannot be used to find out who has one.
pub async fn forgot(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(f): Json<Forgot>,
) -> Result<Json<Value>, AppError> {
    if !crate::mail::configured(&s).await {
        return Err(AppError::BadRequest(
            "este panel no envia correos: pide al administrador que cambie tu contrasena".into(),
        ));
    }
    let caller = headers.get("x-real-ip").and_then(|v| v.to_str().ok()).unwrap_or("");
    let key = format!("forgot {caller}");
    {
        let mut asked = FAILURES.lock().unwrap();
        if asked.blocked(&key, Instant::now()) {
            return Err(AppError::TooManyRequests(
                "demasiados intentos; espera 15 minutos".into(),
            ));
        }
        asked.record(&key, Instant::now());
    }
    let email = f.email.trim().to_lowercase();
    // Done in the background so the time taken does not tell either.
    tokio::spawn(async move {
        if let Err(e) = send_reset(&s, &email).await {
            log::warn!("cambio de contrasena por correo: {e}");
        }
    });
    Ok(Json(json!({ "sent": true })))
}

async fn send_reset(s: &AppState, email: &str) -> Result<(), String> {
    let found = user::Entity::find()
        .filter(user::Column::Email.eq(email))
        .one(&s.db)
        .await
        .map_err(|e| e.to_string())?;
    let Some(u) = found.filter(|u| !u.disabled) else {
        return Ok(());
    };
    let recent = password_reset::Entity::find()
        .filter(password_reset::Column::UserId.eq(u.id))
        .filter(password_reset::Column::CreatedAt.gt(Utc::now() - chrono::Duration::minutes(RESET_COOLDOWN_MINUTES)))
        .one(&s.db)
        .await
        .map_err(|e| e.to_string())?;
    if recent.is_some() {
        return Ok(());
    }
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let now = Utc::now();
    password_reset::ActiveModel {
        id: Set(Uuid::new_v4()),
        user_id: Set(u.id),
        token_hash: Set(hash_token(&token)),
        created_at: Set(now),
        expires_at: Set(now + chrono::Duration::minutes(RESET_MINUTES)),
        used_at: Set(None),
    }
    .insert(&s.db)
    .await
    .map_err(|e| e.to_string())?;
    let link = format!("{}/?reset={token}", s.config.panel_url());
    let (subject, body) = crate::mail::reset_text(&link);
    crate::mail::send(s, &u.email, &subject, body).await
}

#[derive(Deserialize)]
pub struct Reset {
    pub token: String,
    pub password: String,
}

/// Chooses the new password with the link from the mail. The link works once.
pub async fn reset(
    State(s): State<AppState>,
    headers: HeaderMap,
    Json(r): Json<Reset>,
) -> Result<Json<Value>, AppError> {
    let caller = headers.get("x-real-ip").and_then(|v| v.to_str().ok()).unwrap_or("");
    let key = format!("reset {caller}");
    if FAILURES.lock().unwrap().blocked(&key, Instant::now()) {
        return Err(AppError::TooManyRequests(
            "demasiados intentos; espera 15 minutos".into(),
        ));
    }
    if r.password.len() < 10 || r.password.len() > 72 {
        return Err(AppError::BadRequest(
            "la contrasena nueva debe tener entre 10 y 72 caracteres".into(),
        ));
    }
    let invalid = || AppError::BadRequest("el enlace no existe, caduco o ya se uso".into());
    let found = password_reset::Entity::find()
        .filter(password_reset::Column::TokenHash.eq(hash_token(&r.token)))
        .filter(password_reset::Column::UsedAt.is_null())
        .filter(password_reset::Column::ExpiresAt.gt(Utc::now()))
        .one(&s.db)
        .await?;
    let Some(link) = found else {
        FAILURES.lock().unwrap().record(&key, Instant::now());
        return Err(invalid());
    };
    // Once: if two requests race, only one gets to change the password.
    let claimed = password_reset::Entity::update_many()
        .col_expr(
            password_reset::Column::UsedAt,
            sea_orm::sea_query::Expr::value(Utc::now()),
        )
        .filter(password_reset::Column::Id.eq(link.id))
        .filter(password_reset::Column::UsedAt.is_null())
        .exec(&s.db)
        .await?;
    if claimed.rows_affected != 1 {
        return Err(invalid());
    }
    let u = user::Entity::find_by_id(link.user_id)
        .one(&s.db)
        .await?
        .filter(|u| !u.disabled)
        .ok_or_else(invalid)?;
    user::ActiveModel {
        id: Set(u.id),
        password_hash: Set(hash(&r.password)?),
        // Whoever had the old password must not keep a session.
        sessions_valid_from: Set(Some(Utc::now())),
        ..Default::default()
    }
    .update(&s.db)
    .await?;
    // Any other link asked for earlier stops working.
    password_reset::Entity::update_many()
        .col_expr(
            password_reset::Column::UsedAt,
            sea_orm::sea_query::Expr::value(Utc::now()),
        )
        .filter(password_reset::Column::UserId.eq(u.id))
        .filter(password_reset::Column::UsedAt.is_null())
        .exec(&s.db)
        .await?;
    FAILURES.lock().unwrap().0.remove(&format!("{caller} {}", u.email));
    Ok(Json(json!({ "changed": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_blocks_after_repeated_failures_and_recovers() {
        let mut f = Failures::default();
        let start = Instant::now();
        for _ in 0..MAX_FAILURES {
            assert!(!f.blocked("a", start));
            f.record("a", start);
        }
        assert!(f.blocked("a", start));
        assert!(!f.blocked("b", start));
        assert!(!f.blocked("a", start + WINDOW));
    }
}
