use crate::{auth::create_token, error::AppError, models::user, AppState};
use axum::{extract::State, Json};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, Set};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Deserialize)]
pub struct Credentials {
    pub email: String,
    pub password: String,
}

pub async fn register(
    State(s): State<AppState>,
    Json(c): Json<Credentials>,
) -> Result<Json<Value>, AppError> {
    let email = c.email.trim().to_lowercase();
    if !email.contains('@') || c.password.len() < 8 {
        return Err(AppError::BadRequest("email invalido o password < 8 caracteres".into()));
    }
    if user::Entity::find().filter(user::Column::Email.eq(&email)).one(&s.db).await?.is_some() {
        return Err(AppError::Conflict("el email ya esta registrado".into()));
    }
    let hash = bcrypt::hash(&c.password, bcrypt::DEFAULT_COST)
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let u = user::ActiveModel {
        id: Set(Uuid::new_v4()),
        email: Set(email),
        password_hash: Set(hash),
        created_at: Set(chrono::Utc::now()),
    }
    .insert(&s.db)
    .await?;
    let token = create_token(u.id, &s.config.jwt_secret)?;
    Ok(Json(json!({ "token": token, "user": u })))
}

pub async fn login(
    State(s): State<AppState>,
    Json(c): Json<Credentials>,
) -> Result<Json<Value>, AppError> {
    let email = c.email.trim().to_lowercase();
    let u = user::Entity::find()
        .filter(user::Column::Email.eq(&email))
        .one(&s.db)
        .await?
        .ok_or(AppError::Unauthorized)?;
    if !bcrypt::verify(&c.password, &u.password_hash).unwrap_or(false) {
        return Err(AppError::Unauthorized);
    }
    let token = create_token(u.id, &s.config.jwt_secret)?;
    Ok(Json(json!({ "token": token, "user": u })))
}
