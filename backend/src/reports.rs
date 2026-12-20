//! Full job logs and the plain-text report ("ver mas") of a build or deployment.

use crate::access::{self, Action};
use crate::{
    auth::AuthUser,
    builds::{is_error_line, is_log_start},
    error::AppError,
    models::{build, deployment, full_log},
    AppState,
};
use axum::extract::{Path, State};
use sea_orm::{ActiveModelTrait, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter, Set};
use uuid::Uuid;

const MAX_FULL_CHARS: usize = 2_000_000;
const MAX_BLOCKS: usize = 25;

/// Keeps the whole log apart from the job row, so listing jobs stays light. Best effort.
pub async fn save(db: &DatabaseConnection, job_id: Uuid, instance_id: Uuid, text: &str) {
    let skip = text.chars().count().saturating_sub(MAX_FULL_CHARS);
    let row = full_log::ActiveModel {
        id: Set(job_id),
        instance_id: Set(instance_id),
        text: Set(text.chars().skip(skip).collect()),
    };
    if let Err(e) = row.insert(db).await {
        log::error!("no se pudo guardar el log completo de {job_id}: {e}");
    }
}

/// Each error with its traceback.
fn error_blocks(log: &str) -> Vec<String> {
    let lines: Vec<&str> = log.lines().collect();
    let is_start = |l: &str| {
        is_error_line(l)
            || ["fatal:", "DB_", "NO_", "MANIFEST_ERROR", "TIMEOUT:"]
                .iter()
                .any(|p| l.starts_with(p))
    };
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() && blocks.len() < MAX_BLOCKS {
        if !is_start(lines[i]) {
            i += 1;
            continue;
        }
        let mut end = i + 1;
        while end < lines.len() && !is_log_start(lines[end]) && end - i < 80 {
            end += 1;
        }
        blocks.push(lines[i..end].join("\n"));
        i = end;
    }
    blocks
}

fn render(title: &str, summary: &str, excerpt: &str, log: &str) -> String {
    let mut out = format!("{title}\n");
    if !summary.is_empty() {
        out.push_str(&format!("Resultado: {summary}\n"));
    }
    let mut blocks = error_blocks(log);
    if blocks.is_empty() && !excerpt.is_empty() {
        blocks.push(excerpt.to_string());
    }
    out.push_str(&format!(
        "\n================ ERRORES ({}) ================\n",
        blocks.len()
    ));
    for (n, b) in blocks.iter().enumerate() {
        out.push_str(&format!("\n--- error {} ---\n{b}\n", n + 1));
    }
    out.push_str("\n================ LOG COMPLETO ================\n");
    out.push_str(log);
    out
}

pub async fn report(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path((id, job_id)): Path<(Uuid, Uuid)>,
) -> Result<String, AppError> {
    let env = access::env(&s, user, id, Action::Logs).await?;
    let full = full_log::Entity::find_by_id(job_id)
        .filter(full_log::Column::InstanceId.eq(env.id))
        .one(&s.db)
        .await?
        .map(|f| f.text);
    let head = |kind: &str, status: &str, trigger: &str, sha: &Option<String>, at: chrono::DateTime<chrono::Utc>| {
        format!(
            "{kind} {status} - entorno {} (rama {}, Odoo {})\nOrigen: {trigger}  Commit: {}  Fecha: {at}",
            env.name,
            env.branch,
            env.odoo_version,
            sha.as_deref().unwrap_or("-"),
        )
    };
    if let Some(b) = build::Entity::find_by_id(job_id)
        .filter(build::Column::InstanceId.eq(env.id))
        .one(&s.db)
        .await?
    {
        let title = head("BUILD", &b.status, &b.trigger, &b.commit_sha, b.created_at);
        return Ok(render(
            &title,
            &b.summary,
            &b.excerpt,
            full.as_deref().unwrap_or(&b.log),
        ));
    }
    let d = deployment::Entity::find_by_id(job_id)
        .filter(deployment::Column::InstanceId.eq(env.id))
        .one(&s.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let title = head("DESPLIEGUE", &d.status, &d.trigger, &d.commit_sha, d.created_at);
    Ok(render(&title, "", "", full.as_deref().unwrap_or(&d.log)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_puts_every_error_first() {
        let log = "2026-01-01 10:00:00,000 1 INFO db odoo: ok\n\
                   2026-01-01 10:00:01,000 1 ERROR db odoo: uno\n\
                   Traceback (most recent call last):\n  File x\nValueError: a\n\
                   2026-01-01 10:00:02,000 1 INFO db odoo: sigue\n\
                   fatal: repositorio";
        let out = render("T", "", "", log);
        assert!(out.contains("ERRORES (2)"));
        assert!(out.contains("--- error 1 ---\n2026-01-01 10:00:01,000 1 ERROR db odoo: uno\nTraceback"));
        assert!(out.find("ERRORES").unwrap() < out.find("LOG COMPLETO").unwrap());
    }
}
