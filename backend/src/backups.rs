//! Backups: on demand, daily for production, and restore into any environment of the project.
//! Each job is also a deployment row, so nothing else touches the environment meanwhile.

use crate::{
    auth::AuthUser,
    error::AppError,
    handlers::{
        instances::{ensure_idle, owned},
        repo::{parse_repo, repos_of},
    },
    models::{backup, deployment, instance},
    AppState,
};
use axum::{
    extract::{Path, State},
    Json,
};
use chrono::{DateTime, Datelike, Utc};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, ModelTrait, QueryFilter, QueryOrder, Set};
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
    };
    row.insert(&s.db).await.map_err(|e| format!("error de base de datos: {e}"))?;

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
    let size = out.lines().rev().find_map(|l| l.strip_prefix("SIZE_KB ")).and_then(|n| n.trim().parse::<i64>().ok());
    let ok = code == 0 && size.is_some();
    let update = backup::ActiveModel {
        id: Set(id),
        status: Set(if ok { "success" } else { "failed" }.into()),
        size_kb: Set(size.unwrap_or(0)),
        detail: Set(if ok { String::new() } else { out.lines().rev().take(3).collect::<Vec<_>>().join(" | ") }),
        ..Default::default()
    };
    update.update(&s.db).await.map_err(|e| format!("error de base de datos: {e}"))?;
    if ok {
        Ok(Some(id))
    } else {
        Err(format!("el respaldo termino con codigo {code}"))
    }
}

async fn start_backup(s: &AppState, env: instance::Model, kind: &'static str) -> Result<(), AppError> {
    ensure_idle(s, &env).await?;
    let job = open_job(s, &env, "backup").await?;
    let s = s.clone();
    tokio::spawn(async move {
        let mut log = String::new();
        let ok = match take(&s, &env, kind, &mut log).await {
            Ok(Some(_)) => true,
            Ok(None) => false,
            Err(e) => {
                log.push_str(&e);
                false
            }
        };
        close_job(&s, job, env.id, ok, log).await;
        if ok {
            if let Err(e) = prune(&s, env.id).await {
                log::warn!("entorno {}: no se pudieron limpiar respaldos viejos: {e:?}", env.name);
            }
        }
    });
    Ok(())
}

/// Which automatic backups to drop, newest first in `taken`: keeps the newest of each of the last
/// 7 days, 4 weeks and 3 months that have one.
fn expired(taken: &[(Uuid, DateTime<Utc>)]) -> Vec<Uuid> {
    let mut keep = HashSet::new();
    let keys: [(usize, fn(&DateTime<Utc>) -> (i32, u32)); 3] = [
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
    taken.iter().map(|(id, _)| *id).filter(|id| !keep.contains(id)).collect()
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
        .filter(|b| b.kind == "daily" && b.status == "success")
        .map(|b| (b.id, b.created_at))
        .collect();
    let mut drop = expired(&daily);
    drop.extend(all.iter().filter(|b| b.kind == "pre_restore").skip(3).map(|b| b.id));
    for id in drop {
        s.orchestrator.delete_backup_files(env_id, Some(id)).await?;
        backup::Entity::delete_by_id(id).exec(&s.db).await?;
    }
    Ok(())
}

/// Removes everything kept for an environment that is being deleted.
pub async fn forget(s: &AppState, env_id: Uuid) -> Result<(), AppError> {
    let found = backup::Entity::delete_many().filter(backup::Column::InstanceId.eq(env_id)).exec(&s.db).await?;
    if found.rows_affected > 0 {
        s.orchestrator.delete_backup_files(env_id, None).await?;
    }
    Ok(())
}

/// Daily backup of every running production. BACKUP_CHECK_SECONDS=0 turns it off.
pub async fn run(s: AppState) {
    let secs: u64 = std::env::var("BACKUP_CHECK_SECONDS").ok().and_then(|v| v.parse().ok()).unwrap_or(600);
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

async fn daily(s: &AppState) -> Result<(), AppError> {
    let envs = instance::Entity::find()
        .filter(instance::Column::Stage.eq("production"))
        .filter(instance::Column::Status.eq("running"))
        .all(&s.db)
        .await?;
    for env in envs {
        let last = backup::Entity::find()
            .filter(backup::Column::InstanceId.eq(env.id))
            .filter(backup::Column::Kind.eq("daily"))
            .order_by_desc(backup::Column::CreatedAt)
            .one(&s.db)
            .await?;
        // A failed one is retried after an hour.
        let due = last.map_or(true, |b| {
            let age = Utc::now() - b.created_at;
            age.num_hours() >= if b.status == "success" { 24 } else { 1 }
        });
        if due && s.orchestrator.status(&env.name).await == "running" {
            match start_backup(s, env, "daily").await {
                Ok(()) | Err(AppError::Conflict(_)) => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

pub async fn list(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<backup::Model>>, AppError> {
    let env = owned(&s, user, id).await?;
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
    let env = owned(&s, user, id).await?;
    if env.status != "running" || s.orchestrator.status(&env.name).await != "running" {
        return Err(AppError::BadRequest("el entorno no esta en ejecucion".into()));
    }
    start_backup(&s, env, "manual").await?;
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
    let env = owned(&s, user, id).await?;
    let b = owned_backup(&s, &env, backup_id).await?;
    if b.status == "running" {
        return Err(AppError::Conflict("el respaldo todavia se esta haciendo".into()));
    }
    ensure_idle(&s, &env).await?;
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
    let source = owned(&s, user, id).await?;
    let b = owned_backup(&s, &source, backup_id).await?;
    if b.status != "success" {
        return Err(AppError::BadRequest("ese respaldo no esta completo".into()));
    }
    let target = owned(&s, user, req.target_id).await?;
    if target.project_id != source.project_id {
        return Err(AppError::BadRequest("solo a un entorno del mismo proyecto".into()));
    }
    if target.status != "running" {
        return Err(AppError::BadRequest("el entorno destino no esta en ejecucion".into()));
    }
    ensure_idle(&s, &target).await?;
    let job = open_job(&s, &target, "restore").await?;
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
    o.stop_odoo(&target.name).await.map_err(|e| format!("error deteniendo Odoo: {e}"))?;

    log.push_str("== respaldo de seguridad del destino ==\n");
    take(s, target, "pre_restore", log).await?;

    log.push_str(&format!("== restaurando el respaldo del {} ==\n", b.created_at.format("%Y-%m-%d %H:%M UTC")));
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
        return Err(format!("la restauracion termino con codigo {code}; los datos anteriores siguen como estaban"));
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
    let dirs: Vec<String> = repos.iter().filter_map(|r| parse_repo(&r.repo_url).ok()).map(|(_, d)| d).collect();
    if !dirs.is_empty() {
        log.push_str("\n== actualizando los modulos al codigo actual ==\n");
        let (code, out) = o
            .upgrade_modules(&target.name, &target.odoo_version, &target.db_password, &dirs, "upgrade")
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
        let taken: Vec<(Uuid, DateTime<Utc>)> =
            (0..200).map(|n| (Uuid::new_v4(), start - chrono::Duration::days(n))).collect();
        let gone: HashSet<Uuid> = expired(&taken).into_iter().collect();
        let kept: Vec<String> = taken
            .iter()
            .filter(|(id, _)| !gone.contains(id))
            .map(|(_, d)| d.format("%m-%d").to_string())
            .collect();
        // 7 days, then the Sundays of the 3 previous weeks, then the end of the 2 previous months.
        assert_eq!(
            kept,
            ["07-19", "07-18", "07-17", "07-16", "07-15", "07-14", "07-13", "07-12", "07-05", "06-30", "06-28", "05-31"]
        );
    }
}
