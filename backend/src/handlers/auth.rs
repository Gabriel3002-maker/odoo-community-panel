use crate::{
    auth::{create_token, AuthUser},
    error::AppError,
    models::user,
    AppState,
};
use axum::{extract::State, http::HeaderMap, Json};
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
        ..Default::default()
    };
    update.update(&s.db).await?;
    FAILURES.lock().unwrap().0.remove(&key);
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
