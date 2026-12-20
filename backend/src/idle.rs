//! Switches off development and staging environments that nobody uses, so they stop holding memory.
//! Production is never touched. "Use" is a request through the proxy (its access log), a job on the
//! environment (deploy, build, backup...) or the environment having just been started; the panel
//! does not stop anything it cannot be sure about, so without the proxy's log nothing is switched off.

use crate::access::{self, Action};
use crate::{
    auth::AuthUser,
    error::AppError,
    handlers::instances::ensure_idle,
    models::{backup, build, deployment, idle_setting, instance},
    AppState,
};
use axum::{
    extract::{Path, State},
    Json,
};
use chrono::{DateTime, Duration as Span, Utc};
use sea_orm::{sea_query::OnConflict, ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter, QueryOrder, Set};
use serde::Deserialize;
use serde_json::{json, Value};
use std::time::Duration;
use uuid::Uuid;

/// Hours without use that can be chosen; 0 is "never".
const CHOICES: [i32; 7] = [0, 1, 2, 4, 6, 12, 24];

/// Length of an "hour". Only tests shorten it, to see an environment switch off in seconds.
fn hour() -> Span {
    Span::seconds(
        std::env::var("IDLE_HOUR_SECONDS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3600),
    )
}

/// The most recent sign of life, if there is any.
fn last_use(signs: &[Option<DateTime<Utc>>]) -> Option<DateTime<Utc>> {
    signs.iter().flatten().max().copied()
}

/// Whether an environment last used at `last` has been idle for `hours` (0 = never switched off).
fn is_idle(last: DateTime<Utc>, hours: i32, now: DateTime<Utc>, hour: Span) -> bool {
    hours > 0 && now - last >= hour * hours
}

pub async fn run(s: AppState) {
    let secs: u64 = std::env::var("IDLE_CHECK_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(600);
    if secs == 0 || s.config.proxy_container.is_none() {
        return;
    }
    let mut wait = secs.min(120);
    loop {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        wait = secs;
        if let Err(e) = sweep(&s).await {
            log::warn!("apagado por inactividad: {e:?}");
        }
    }
}

async fn hours_of(s: &AppState, env_id: Uuid) -> Result<i32, AppError> {
    Ok(idle_setting::Entity::find_by_id(env_id)
        .one(&s.db)
        .await?
        .map_or(s.config.idle_stop_hours, |r| r.hours))
}

/// The latest time something was done to an environment by a job.
async fn last_job(s: &AppState, env_id: Uuid) -> Result<Option<DateTime<Utc>>, AppError> {
    let deployment = deployment::Entity::find()
        .filter(deployment::Column::InstanceId.eq(env_id))
        .order_by_desc(deployment::Column::CreatedAt)
        .one(&s.db)
        .await?
        .map(|d| d.finished_at.unwrap_or(d.created_at).max(d.created_at));
    let build = build::Entity::find()
        .filter(build::Column::InstanceId.eq(env_id))
        .order_by_desc(build::Column::CreatedAt)
        .one(&s.db)
        .await?
        .map(|b| b.finished_at.unwrap_or(b.created_at).max(b.created_at));
    let backup = backup::Entity::find()
        .filter(backup::Column::InstanceId.eq(env_id))
        .order_by_desc(backup::Column::CreatedAt)
        .one(&s.db)
        .await?
        .map(|b| b.created_at);
    Ok(last_use(&[deployment, build, backup]))
}

async fn sweep(s: &AppState) -> Result<(), AppError> {
    let Some(proxy) = &s.config.proxy_container else {
        return Ok(());
    };
    // Without the proxy running there is no way to know who is using what.
    let Some(proxy_up) = s.orchestrator.running_since(proxy).await else {
        return Ok(());
    };
    let now = Utc::now();
    let since = (now - hour() * 24).max(proxy_up);
    let requests = match s.orchestrator.last_requests(proxy, since).await {
        Ok(r) => r,
        Err(e) => {
            log::warn!("no se pudo leer el registro del proxy: {e}");
            return Ok(());
        }
    };
    let envs = instance::Entity::find()
        .filter(instance::Column::Stage.ne("production"))
        .filter(instance::Column::Status.eq("running"))
        .all(&s.db)
        .await?;
    for env in envs {
        let hours = hours_of(s, env.id).await?;
        if hours == 0 || s.orchestrator.status(&env.name).await != "running" {
            continue;
        }
        let host = format!("{}.{}", env.name, s.config.base_domain).to_lowercase();
        // The proxy's own start counts too: before it, its log says nothing about this environment.
        let last = last_use(&[
            Some(proxy_up),
            s.orchestrator.env_started_at(&env.name).await,
            requests.get(&host).copied(),
            last_job(s, env.id).await?,
        ]);
        let Some(last) = last else { continue };
        if is_idle(last, hours, now, hour()) && ensure_idle(s, &env).await.is_ok() {
            switch_off(s, &env, last, hours).await?;
        }
    }
    Ok(())
}

async fn switch_off(s: &AppState, env: &instance::Model, last: DateTime<Utc>, hours: i32) -> Result<(), AppError> {
    s.orchestrator.stop(&env.name).await?;
    let now = Utc::now();
    let note = format!(
        "Apagado porque nadie lo uso en {hours} h (ultima actividad: {}). Se enciende con Iniciar.",
        last.format("%Y-%m-%d %H:%M UTC")
    );
    log::info!("entorno {}: {note}", env.name);
    deployment::ActiveModel {
        id: Set(Uuid::new_v4()),
        instance_id: Set(env.id),
        repo_id: Set(None),
        trigger: Set("idle_stop".into()),
        status: Set("success".into()),
        commit_sha: Set(None),
        commit_message: Set(None),
        commit_author: Set(None),
        log: Set(note),
        created_at: Set(now),
        finished_at: Set(Some(now)),
    }
    .insert(&s.db)
    .await?;
    Ok(())
}

pub async fn get_setting(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let env = access::env(&s, user, id, Action::Logs).await?;
    Ok(Json(json!({
        "hours": hours_of(&s, env.id).await?,
        "choices": CHOICES,
        // Production is never switched off, and nothing is without the proxy's log.
        "applies": env.stage != "production" && s.config.proxy_container.is_some(),
    })))
}

#[derive(Deserialize)]
pub struct Setting {
    hours: i32,
}

pub async fn set_setting(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<Setting>,
) -> Result<Json<Value>, AppError> {
    let env = access::env(&s, user, id, Action::Develop).await?;
    if env.stage == "production" {
        return Err(AppError::BadRequest("produccion nunca se apaga sola".into()));
    }
    if !CHOICES.contains(&body.hours) {
        return Err(AppError::BadRequest(
            "elige 1, 2, 4, 6, 12 o 24 horas (0 para que nunca se apague)".into(),
        ));
    }
    let row = idle_setting::ActiveModel {
        instance_id: Set(env.id),
        hours: Set(body.hours),
    };
    idle_setting::Entity::insert(row)
        .on_conflict(
            OnConflict::column(idle_setting::Column::InstanceId)
                .update_column(idle_setting::Column::Hours)
                .to_owned(),
        )
        .exec(&s.db)
        .await?;
    Ok(Json(json!({ "hours": body.hours })))
}

/// Forgets the setting of an environment that is being deleted.
pub async fn forget(s: &AppState, env_id: Uuid) -> Result<(), AppError> {
    idle_setting::Entity::delete_by_id(env_id).exec(&s.db).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn the_latest_sign_of_life_decides() {
        let t = |h| Utc.with_ymd_and_hms(2026, 7, 19, h, 0, 0).unwrap();
        assert_eq!(last_use(&[Some(t(3)), None, Some(t(9)), Some(t(5))]), Some(t(9)));
        assert_eq!(last_use(&[None, None]), None);
    }

    #[test]
    fn an_environment_is_idle_after_its_hours_and_never_with_zero() {
        let now = Utc.with_ymd_and_hms(2026, 7, 19, 12, 0, 0).unwrap();
        let hour = Span::hours(1);
        assert!(!is_idle(now - Span::hours(5), 6, now, hour));
        assert!(is_idle(now - Span::hours(6), 6, now, hour));
        assert!(is_idle(now - Span::days(3), 6, now, hour));
        assert!(!is_idle(now - Span::days(30), 0, now, hour));
        // A shorter "hour" (tests) shortens everything in proportion.
        assert!(is_idle(now - Span::seconds(25), 1, now, Span::seconds(20)));
    }

    #[test]
    fn only_known_hours_are_accepted() {
        assert!(CHOICES.contains(&0) && CHOICES.contains(&6) && CHOICES.contains(&24));
        assert!(!CHOICES.contains(&3) && !CHOICES.contains(&-1) && !CHOICES.contains(&48));
    }
}
