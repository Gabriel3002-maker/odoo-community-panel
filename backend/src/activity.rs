//! The project's history of who did what. Entries are written after the action is allowed and
//! never block it: a failure to write one is logged and nothing more.

use crate::{
    access::{self, Action},
    auth::AuthUser,
    error::AppError,
    models::{activity, instance, user},
    AppState,
};
use axum::{
    extract::{Path, State},
    Json,
};
use sea_orm::{ActiveModelTrait, EntityTrait, QueryFilter, QueryOrder, QuerySelect, Set};
use uuid::Uuid;

/// How many entries the history shows.
const SHOWN: u64 = 100;

/// Notes that `who` (None = the system, e.g. a push) did `action` in the project.
pub async fn record(
    s: &AppState,
    project_id: Uuid,
    env: Option<&instance::Model>,
    who: Option<Uuid>,
    action: &str,
    detail: impl Into<String>,
) {
    let actor = match who {
        Some(id) => user::Entity::find_by_id(id)
            .one(&s.db)
            .await
            .ok()
            .flatten()
            .map(|u| u.email)
            .unwrap_or_else(|| "cuenta eliminada".into()),
        None => "automatico".into(),
    };
    record_as(s, project_id, env, who, &actor, action, detail).await;
}

/// Like `record`, with the name shown as the author chosen by the caller (for what no account did,
/// such as a connection that came in with an environment's SSH key).
pub async fn record_as(
    s: &AppState,
    project_id: Uuid,
    env: Option<&instance::Model>,
    who: Option<Uuid>,
    actor: &str,
    action: &str,
    detail: impl Into<String>,
) {
    let row = activity::ActiveModel {
        id: Set(Uuid::new_v4()),
        project_id: Set(project_id),
        instance_id: Set(env.map(|e| e.id)),
        user_id: Set(who),
        actor: Set(actor.to_string()),
        env_name: Set(env.map(|e| e.branch.clone())),
        action: Set(action.into()),
        detail: Set(detail.into().chars().take(300).collect()),
        created_at: Set(chrono::Utc::now()),
    };
    if let Err(e) = row.insert(&s.db).await {
        log::error!("no se pudo guardar la actividad de {project_id}: {e}");
    }
}

pub async fn list(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<activity::Model>>, AppError> {
    access::project(&s, user, id, Action::Logs).await?;
    let items = activity::Entity::find()
        .filter(sea_orm::ColumnTrait::eq(&activity::Column::ProjectId, id))
        .order_by_desc(activity::Column::CreatedAt)
        .limit(SHOWN)
        .all(&s.db)
        .await?;
    Ok(Json(items))
}
