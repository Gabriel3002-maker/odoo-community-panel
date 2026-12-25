use crate::{error::AppError, models::user, AppState};
use axum::{async_trait, extract::FromRequestParts, http::request::Parts};
use jsonwebtoken::{decode, encode, DecodingKey, EncodingKey, Header, Validation};
use sea_orm::EntityTrait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Serialize, Deserialize)]
pub struct Claims {
    pub sub: Uuid,
    pub exp: usize,
    /// When it was issued; tokens from before the user's 'sessions_valid_from' are refused. Tokens made
    /// before this field existed carry none (0).
    #[serde(default)]
    pub iat: usize,
}

pub fn create_token(user_id: Uuid, secret: &str) -> Result<String, AppError> {
    let now = chrono::Utc::now();
    let exp = (now + chrono::Duration::hours(24)).timestamp() as usize;
    let iat = now.timestamp() as usize;
    encode(
        &Header::default(),
        &Claims { sub: user_id, exp, iat },
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .map_err(|e| AppError::Internal(e.to_string()))
}

pub struct AuthUser(pub Uuid);

#[async_trait]
impl FromRequestParts<AppState> for AuthUser {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, AppError> {
        let token = parts
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .ok_or(AppError::Unauthorized)?;
        let data = decode::<Claims>(
            token,
            &DecodingKey::from_secret(state.config.jwt_secret.as_bytes()),
            &Validation::default(),
        )
        .map_err(|_| AppError::Unauthorized)?;
        let issued = data.claims.iat as i64;
        let active = user::Entity::find_by_id(data.claims.sub)
            .one(&state.db)
            .await?
            .is_some_and(|u| !u.disabled && session_is_current(issued, u.sessions_valid_from));
        if !active {
            return Err(AppError::Unauthorized);
        }
        Ok(AuthUser(data.claims.sub))
    }
}

/// Whether a token issued at `issued` (seconds) still counts: not if the account's password changed since.
fn session_is_current(issued: i64, valid_from: Option<chrono::DateTime<chrono::Utc>>) -> bool {
    valid_from.is_none_or(|from| issued >= from.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn a_password_change_ends_the_sessions_made_before_it() {
        let changed = chrono::Utc.with_ymd_and_hms(2026, 12, 24, 12, 0, 0).unwrap();
        // Never changed: any token counts, including old ones without an issue time.
        assert!(session_is_current(0, None));
        // Made before the change, or before this field existed: refused.
        assert!(!session_is_current(changed.timestamp() - 1, Some(changed)));
        assert!(!session_is_current(0, Some(changed)));
        // Made at the change or later (the one handed back by it, a new login): fine.
        assert!(session_is_current(changed.timestamp(), Some(changed)));
        assert!(session_is_current(changed.timestamp() + 3600, Some(changed)));
    }
}
