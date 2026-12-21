//! Backups: on demand, daily for production, and restore into any environment of the project.
//! Each job is also a deployment row, so nothing else touches the environment meanwhile.

use crate::access::{self, Action};
use crate::{
    auth::AuthUser,
    error::AppError,
    handlers::{
        instances::ensure_idle,
        repo::{parse_repo, repos_of},
    },
    models::{backup, backup_schedule, deployment, instance},
    offsite, AppState,
};
use axum::{
    extract::{Path, State},
    Json,
};
use chrono::{DateTime, Datelike, Utc};
use sea_orm::{
    sea_query::OnConflict, ActiveModelTrait, ColumnTrait, EntityTrait, ModelTrait, QueryFilter, QueryOrder, Set,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::HashSet, time::Duration};
use uuid::Uuid;

async fn open_job(s: &AppState, env: &instance::Model, trigger: &str) -> Result<Uuid, AppError> {
    let row = deployment::ActiveModel {
        id: Set(Uuid::new_v4()),
        instance_id: Set(env.id),
        repo_id: Set(None),
        trigger: Set(trigger.into()),
        status: Set("running".into()),
        commit_sha: Set(None),
        commit_message: Set(None),
        commit_author: Set(None),
        log: Set(String::new()),
        created_at: Set(Utc::now()),
        finished_at: Set(None),
    }
    .insert(&s.db)
    .await?;
    Ok(row.id)
}

async fn close_job(s: &AppState, id: Uuid, env_id: Uuid, ok: bool, log: String) {
    crate::reports::save(&s.db, id, env_id, &log).await;
    let skip = log.chars().count().saturating_sub(8000);
    let update = deployment::ActiveModel {
        id: Set(id),
        status: Set(if ok { "success" } else { "failed" }.into()),
        log: Set(log.chars().skip(skip).collect()),
        finished_at: Set(Some(Utc::now())),
        ..Default::default()
    };
    if let Err(e) = update.update(&s.db).await {
        log::error!("no se pudo guardar el trabajo {id}: {e}");
    }
}

/// Makes one backup of `env` and records it. `Ok(None)` when there is nothing to back up.
async fn take(s: &AppState, env: &instance::Model, kind: &str, log: &mut String) -> Result<Option<Uuid>, String> {
    let id = Uuid::new_v4();
    let row = backup::ActiveModel {
        id: Set(id),
        instance_id: Set(env.id),
        kind: Set(kind.into()),
        status: Set("running".into()),
        size_kb: Set(0),
        detail: Set(String::new()),
        created_at: Set(Utc::now()),
        remote: Set(String::new()),
        remote_status: Set(String::new()),
        remote_detail: Set(String::new()),
    };
    row.insert(&s.db)
        .await
        .map_err(|e| format!("error de base de datos: {e}"))?;

    let result = s.orchestrator.backup(&env.name, &env.db_password, env.id, id).await;
    let (code, out) = match result {
        Ok(r) => r,
        Err(e) => (1, format!("error de docker: {e}")),
    };
    log.push_str(&out);
    log.push('\n');
    if code == 6 {
        backup::Entity::delete_by_id(id).exec(&s.db).await.ok();
        return Ok(None);
    }
    let size = out
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("SIZE_KB "))
        .and_then(|n| n.trim().parse::<i64>().ok());
    let ok = code == 0 && size.is_some();
    let update = backup::ActiveModel {
        id: Set(id),
        status: Set(if ok { "success" } else { "failed" }.into()),
        size_kb: Set(size.unwrap_or(0)),
        detail: Set(if ok {
            String::new()
        } else {
            out.lines().rev().take(3).collect::<Vec<_>>().join(" | ")
        }),
        ..Default::default()
    };
    update
        .update(&s.db)
        .await
        .map_err(|e| format!("error de base de datos: {e}"))?;
    if ok {
        Ok(Some(id))
    } else {
        let why = out.lines().rev().take(3).collect::<Vec<_>>().join(" | ");
        crate::mail::failure(s, env, "un respaldo", why);
        Err(format!("el respaldo termino con codigo {code}"))
    }
}

async fn start_backup(s: &AppState, env: instance::Model, kind: &'static str) -> Result<(), AppError> {
    ensure_idle(s, &env).await?;
    let job = open_job(s, &env, "backup").await?;
    let s = s.clone();
    tokio::spawn(async move {
        let mut log = String::new();
        let made = match take(&s, &env, kind, &mut log).await {
            Ok(id) => id,
            Err(e) => {
                log.push_str(&e);
                None
            }
        };
        close_job(&s, job, env.id, made.is_some(), log).await;
        if let Some(id) = made {
            if let Err(e) = offsite::upload(&s, &env, id).await {
                log::warn!("entorno {}: no se pudo iniciar la subida: {e:?}", env.name);
            }
            if let Err(e) = prune(&s, env.id).await {
                log::warn!("entorno {}: no se pudieron limpiar respaldos viejos: {e:?}", env.name);
            }
        }
    });
    Ok(())
}

/// Hours between automatic backups that can be chosen; 0 is "never".
const CHOICES: [i32; 9] = [0, 1, 2, 3, 4, 6, 8, 12, 24];
/// Kinds taken by the schedule: `daily` when every 24 hours, `scheduled` when more often.
const AUTOMATIC: [&str; 2] = ["daily", "scheduled"];

/// Which automatic backups to drop, newest first in `taken`: keeps everything of the last 24 hours
/// (so a frequent schedule can be undone within the day), then the newest of each of the last
/// 7 days, 4 weeks and 3 months that have one.
fn expired(taken: &[(Uuid, DateTime<Utc>)], now: DateTime<Utc>) -> Vec<Uuid> {
    let mut keep: HashSet<Uuid> = taken
        .iter()
        .filter(|(_, at)| now - *at < chrono::Duration::hours(24))
        .map(|(id, _)| *id)
        .collect();
    // How to name the day, week or month a backup belongs to.
    type Period = fn(&DateTime<Utc>) -> (i32, u32);
    let keys: [(usize, Period); 3] = [
        (7, |d| (d.year(), d.ordinal())),
        (4, |d| (d.iso_week().year(), d.iso_week().week())),
        (3, |d| (d.year(), d.month())),
    ];
    for (limit, key) in keys {
        let mut seen = HashSet::new();
        for (id, at) in taken {
            if seen.len() < limit && seen.insert(key(at)) {
                keep.insert(*id);
            }
        }
    }
    taken
        .iter()
        .map(|(id, _)| *id)
        .filter(|id| !keep.contains(id))
        .collect()
}

/// Applies retention. Manual backups stay until the user deletes them.
async fn prune(s: &AppState, env_id: Uuid) -> Result<(), AppError> {
    let all = backup::Entity::find()
        .filter(backup::Column::InstanceId.eq(env_id))
        .order_by_desc(backup::Column::CreatedAt)
        .all(&s.db)
        .await?;
    let daily: Vec<_> = all
        .iter()
        .filter(|b| AUTOMATIC.contains(&b.kind.as_str()) && b.status == "success")
        .map(|b| (b.id, b.created_at))
        .collect();
    let mut drop = expired(&daily, Utc::now());
    drop.extend(all.iter().filter(|b| b.kind == "pre_restore").skip(3).map(|b| b.id));
    let env = instance::Entity::find_by_id(env_id).one(&s.db).await?;
    for id in drop {
        let Some(b) = all.iter().find(|b| b.id == id) else {
            continue;
        };
        // Being uploaded: it goes the next time.
        if b.remote_status == "uploading" {
            continue;
        }
        // The cloud follows the same retention, so it does not fill up.
        if let Some(env) = &env {
            if let Err(e) = offsite::delete_copy(s, env, b).await {
                log::warn!("entorno {}: no se pudo borrar la copia en la nube: {e}", env.name);
                continue;
            }
        }
        s.orchestrator.delete_backup_files(env_id, Some(id)).await?;
        backup::Entity::delete_by_id(id).exec(&s.db).await?;
    }
    Ok(())
}

/// Removes everything kept for an environment that is being deleted.
pub async fn forget(s: &AppState, env_id: Uuid) -> Result<(), AppError> {
    backup_schedule::Entity::delete_by_id(env_id).exec(&s.db).await?;
    let found = backup::Entity::delete_many()
        .filter(backup::Column::InstanceId.eq(env_id))
        .exec(&s.db)
        .await?;
    if found.rows_affected > 0 {
        s.orchestrator.delete_backup_files(env_id, None).await?;
    }
    Ok(())
}

/// Automatic backups of every running production, at the interval each one has chosen (daily by
/// default). BACKUP_CHECK_SECONDS=0 turns them all off.
pub async fn run(s: AppState) {
    let secs: u64 = std::env::var("BACKUP_CHECK_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(600);
    if secs == 0 {
        return;
    }
    // A first look soon after starting, so frequent restarts cannot postpone it forever.
    let mut wait = secs.min(60);
    loop {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        wait = secs;
        if let Err(e) = daily(&s).await {
            log::warn!("respaldos diarios: {e:?}");
        }
    }
}

/// Whether an automatic backup is due: `last` is (it worked, when it started). The check runs every
/// few minutes, so a little less than the interval keeps the schedule from drifting. A failed one is
/// retried after an hour.
fn is_due(last: Option<(bool, DateTime<Utc>)>, hours: i32, now: DateTime<Utc>) -> bool {
    last.is_none_or(|(ok, at)| {
        let age = (now - at).num_minutes();
        age >= if ok { i64::from(hours) * 60 - 5 } else { 55 }
    })
}

async fn daily(s: &AppState) -> Result<(), AppError> {
    let envs = instance::Entity::find()
        .filter(instance::Column::Stage.eq("production"))
        .filter(instance::Column::Status.eq("running"))
        .all(&s.db)
        .await?;
    for env in envs {
        let hours = hours_of(s, env.id).await?;
        if hours == 0 {
            continue;
        }
        let last = backup::Entity::find()
            .filter(backup::Column::InstanceId.eq(env.id))
            .filter(backup::Column::Kind.is_in(AUTOMATIC))
            .order_by_desc(backup::Column::CreatedAt)
            .one(&s.db)
            .await?;
        let due = is_due(last.map(|b| (b.status == "success", b.created_at)), hours, Utc::now());
        if due && s.orchestrator.status(&env.name).await == "running" {
            match start_backup(s, env, if hours < 24 { "scheduled" } else { "daily" }).await {
                Ok(()) | Err(AppError::Conflict(_)) => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

async fn hours_of(s: &AppState, env_id: Uuid) -> Result<i32, AppError> {
    Ok(backup_schedule::Entity::find_by_id(env_id)
        .one(&s.db)
        .await?
        .map_or(24, |r| r.hours))
}

pub async fn get_schedule(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let env = access::env(&s, user, id, Action::Logs).await?;
    Ok(Json(
        json!({ "hours": hours_of(&s, env.id).await?, "choices": CHOICES, "applies": env.stage == "production" }),
    ))
}

#[derive(Deserialize)]
pub struct Schedule {
    hours: i32,
}

pub async fn set_schedule(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
    Json(body): Json<Schedule>,
) -> Result<Json<Value>, AppError> {
    let env = access::env(&s, user, id, Action::Develop).await?;
    if env.stage != "production" {
        return Err(AppError::BadRequest(
            "los respaldos automaticos son solo del entorno de produccion".into(),
        ));
    }
    if !CHOICES.contains(&body.hours) {
        return Err(AppError::BadRequest(
            "elige cada cuantas horas: 1, 2, 3, 4, 6, 8, 12 o 24 (0 los apaga)".into(),
        ));
    }
    let row = backup_schedule::ActiveModel {
        instance_id: Set(env.id),
        hours: Set(body.hours),
    };
    backup_schedule::Entity::insert(row)
        .on_conflict(
            OnConflict::column(backup_schedule::Column::InstanceId)
                .update_column(backup_schedule::Column::Hours)
                .to_owned(),
        )
        .exec(&s.db)
        .await?;
    Ok(Json(json!({ "hours": body.hours })))
}

pub async fn list(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<backup::Model>>, AppError> {
    let env = access::env(&s, user, id, Action::Backup).await?;
    let items = backup::Entity::find()
        .filter(backup::Column::InstanceId.eq(env.id))
        .order_by_desc(backup::Column::CreatedAt)
        .all(&s.db)
        .await?;
    Ok(Json(items))
}

pub async fn create(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let env = access::env(&s, user, id, Action::Backup).await?;
    if env.status != "running" || s.orchestrator.status(&env.name).await != "running" {
        return Err(AppError::BadRequest("el entorno no esta en ejecucion".into()));
    }
    start_backup(&s, env.clone(), "manual").await?;
    crate::activity::record(&s, env.project_id, Some(&env), Some(user), "backup", "creo un respaldo").await;
    Ok(Json(json!({ "started": true })))
}

async fn owned_backup(s: &AppState, env: &instance::Model, id: Uuid) -> Result<backup::Model, AppError> {
    backup::Entity::find_by_id(id)
        .filter(backup::Column::InstanceId.eq(env.id))
        .one(&s.db)
        .await?
        .ok_or(AppError::NotFound)
}

pub async fn delete(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path((id, backup_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, AppError> {
    let env = access::env(&s, user, id, Action::Develop).await?;
    let b = owned_backup(&s, &env, backup_id).await?;
    if b.status == "running" {
        return Err(AppError::Conflict("el respaldo todavia se esta haciendo".into()));
    }
    if b.remote_status == "uploading" {
        return Err(AppError::Conflict("el respaldo se esta subiendo a la nube".into()));
    }
    ensure_idle(&s, &env).await?;
    offsite::delete_copy(&s, &env, &b)
        .await
        .map_err(|e| AppError::BadRequest(format!("no se pudo borrar la copia en la nube: {e}")))?;
    s.orchestrator.delete_backup_files(env.id, Some(b.id)).await?;
    b.delete(&s.db).await?;
    Ok(Json(json!({ "deleted": true })))
}

#[derive(Deserialize)]
pub struct Restore {
    /// Environment of the same project whose data gets replaced.
    pub target_id: Uuid,
}

pub async fn restore(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path((id, backup_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<Restore>,
) -> Result<Json<Value>, AppError> {
    let source = access::env(&s, user, id, Action::Backup).await?;
    let b = owned_backup(&s, &source, backup_id).await?;
    if b.status != "success" {
        return Err(AppError::BadRequest("ese respaldo no esta completo".into()));
    }
    let target = access::env(&s, user, req.target_id, Action::Restore).await?;
    if target.project_id != source.project_id {
        return Err(AppError::BadRequest("solo a un entorno del mismo proyecto".into()));
    }
    if target.status != "running" {
        return Err(AppError::BadRequest("el entorno destino no esta en ejecucion".into()));
    }
    ensure_idle(&s, &target).await?;
    let job = open_job(&s, &target, "restore").await?;
    let detail = format!("restauro en {} el respaldo de {}", target.branch, source.branch);
    crate::activity::record(&s, target.project_id, Some(&target), Some(user), "restore", detail).await;
    tokio::spawn(restore_task(s.clone(), source, b, target, job));
    Ok(Json(json!({ "restoring": true })))
}

async fn restore_task(s: AppState, source: instance::Model, b: backup::Model, target: instance::Model, job: Uuid) {
    let mut log = String::new();
    let result = restore_into(&s, &source, &b, &target, &mut log).await;
    if let Err(e) = s.orchestrator.restart_odoo(&target.name).await {
        log.push_str(&format!("\nno se pudo iniciar Odoo: {e}"));
    }
    let ok = result.is_ok();
    match result {
        Ok(()) => log.push_str("\nrestauracion terminada"),
        Err(e) => log.push_str(&format!("\nERROR: {e}")),
    }
    close_job(&s, job, target.id, ok, log).await;
}

async fn restore_into(
    s: &AppState,
    source: &instance::Model,
    b: &backup::Model,
    target: &instance::Model,
    log: &mut String,
) -> Result<(), String> {
    let o = &s.orchestrator;
    o.stop_odoo(&target.name)
        .await
        .map_err(|e| format!("error deteniendo Odoo: {e}"))?;

    log.push_str("== respaldo de seguridad del destino ==\n");
    take(s, target, "pre_restore", log).await?;

    log.push_str(&format!(
        "== restaurando el respaldo del {} ==\n",
        b.created_at.format("%Y-%m-%d %H:%M UTC")
    ));
    let blocked = o
        .blocked_modules(&target.name, &source.name, &target.odoo_version)
        .await
        .map_err(|e| format!("error de docker: {e}"))?;
    let (code, out) = o
        .restore(&target.name, &target.db_password, source.id, b.id, &blocked)
        .await
        .map_err(|e| format!("error de docker: {e}"))?;
    log.push_str(&out);
    if let Some(modules) = out.lines().find_map(|l| l.strip_prefix("INCOMPATIBLE ")) {
        return Err(format!(
            "no se restauro nada: el respaldo usa los modulos {modules} y el codigo de la rama {} no puede cargarlos en \
             Odoo {}. Restaura en una rama con esos modulos portados, o ajusta su __manifest__.py",
            target.branch, target.odoo_version
        ));
    }
    if code != 0 {
        return Err(format!(
            "la restauracion termino con codigo {code}; los datos anteriores siguen como estaban"
        ));
    }
    let dbs: Vec<String> = out
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("RESTORE_OK "))
        .map(|rest| rest.split_whitespace().map(String::from).collect())
        .unwrap_or_default();

    // Production data outside production must not send mail or run scheduled actions.
    if source.stage == "production" && target.stage != "production" {
        log.push_str("\n== neutralizando (sin correos ni acciones programadas) ==\n");
        let (code, out) = o
            .neutralize(&target.name, &target.odoo_version, &target.db_password, &dbs)
            .await
            .map_err(|e| format!("error de docker: {e}"))?;
        log.push_str(&out);
        if code != 0 {
            return Err("no se pudo neutralizar; no uses este entorno sin revisarlo".into());
        }
    }

    // The restored data may be older than the code.
    let repos = repos_of(s, target.project_id).await.map_err(|e| format!("{e:?}"))?;
    let dirs: Vec<String> = repos
        .iter()
        .filter_map(|r| parse_repo(&r.repo_url).ok())
        .map(|(_, d)| d)
        .collect();
    if !dirs.is_empty() {
        log.push_str("\n== actualizando los modulos al codigo actual ==\n");
        let (code, out) = o
            .upgrade_modules(
                &target.name,
                &target.odoo_version,
                &target.db_password,
                &dirs,
                "upgrade",
            )
            .await
            .map_err(|e| format!("error de docker: {e}"))?;
        log.push_str(&out);
        if code != 0 {
            return Err("los datos se restauraron pero los modulos no se pudieron actualizar".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn retention_keeps_days_weeks_and_months() {
        // One backup a day for 200 days, newest first.
        let start = Utc.with_ymd_and_hms(2026, 7, 19, 3, 0, 0).unwrap();
        let taken: Vec<(Uuid, DateTime<Utc>)> = (0..200)
            .map(|n| (Uuid::new_v4(), start - chrono::Duration::days(n)))
            .collect();
        let gone: HashSet<Uuid> = expired(&taken, start).into_iter().collect();
        let kept: Vec<String> = taken
            .iter()
            .filter(|(id, _)| !gone.contains(id))
            .map(|(_, d)| d.format("%m-%d").to_string())
            .collect();
        // 7 days, then the Sundays of the 3 previous weeks, then the end of the 2 previous months.
        assert_eq!(
            kept,
            [
                "07-19", "07-18", "07-17", "07-16", "07-15", "07-14", "07-13", "07-12", "07-05", "06-30", "06-28",
                "05-31"
            ]
        );
    }

    #[test]
    fn a_frequent_schedule_keeps_the_last_day_whole_and_then_thins_out() {
        // Every 2 hours for 10 days, newest first, the last one right now.
        let now = Utc.with_ymd_and_hms(2026, 7, 19, 12, 0, 0).unwrap();
        let taken: Vec<(Uuid, DateTime<Utc>)> = (0..120)
            .map(|n| (Uuid::new_v4(), now - chrono::Duration::hours(2 * n)))
            .collect();
        let gone: HashSet<Uuid> = expired(&taken, now).into_iter().collect();
        let kept: Vec<DateTime<Utc>> = taken
            .iter()
            .filter(|(id, _)| !gone.contains(id))
            .map(|(_, d)| *d)
            .collect();
        // Everything from the last 24 hours (12 backups) ...
        let recent = kept.iter().filter(|d| now - **d < chrono::Duration::hours(24)).count();
        assert_eq!(recent, 12);
        // ... and, older than that, one per day / week / month, never the whole pile.
        assert!(kept.len() < 12 + 8 + 4 + 3, "se guardaron {}", kept.len());
        assert!(kept.len() > 12);
    }

    #[test]
    fn the_schedule_says_when_a_backup_is_due() {
        let now = Utc.with_ymd_and_hms(2026, 7, 19, 12, 0, 0).unwrap();
        let ago = |minutes: i64| now - chrono::Duration::minutes(minutes);
        // Never backed up: due.
        assert!(is_due(None, 2, now));
        // Every hour: not after 50 minutes, yes after 56 (the check is not exact).
        assert!(!is_due(Some((true, ago(50))), 1, now));
        assert!(is_due(Some((true, ago(56))), 1, now));
        // Every 2 hours.
        assert!(!is_due(Some((true, ago(100))), 2, now));
        assert!(is_due(Some((true, ago(116))), 2, now));
        // Daily.
        assert!(!is_due(Some((true, ago(23 * 60))), 24, now));
        assert!(is_due(Some((true, ago(24 * 60 - 4))), 24, now));
        // A failure is retried in an hour, however long the interval is.
        assert!(!is_due(Some((false, ago(30))), 12, now));
        assert!(is_due(Some((false, ago(56))), 12, now));
    }

    #[test]
    fn only_known_intervals_are_accepted() {
        assert!(CHOICES.contains(&1) && CHOICES.contains(&24) && CHOICES.contains(&0));
        assert!(!CHOICES.contains(&5) && !CHOICES.contains(&-1) && !CHOICES.contains(&48));
    }
}
