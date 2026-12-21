//! An environment's history, a page at a time: builds and deployments together, newest first, with
//! a tab to narrow it down and a search over commit message, author and sha.

use crate::{
    access::{self, Action},
    auth::AuthUser,
    error::AppError,
    models::{build, deployment},
    AppState,
};
use axum::{
    extract::{Path, Query, State},
    Json,
};
use chrono::{DateTime, Utc};
use sea_orm::{
    sea_query::{extension::postgres::PgExpr, Expr},
    ColumnTrait, Condition, EntityTrait, QueryFilter, QueryOrder, QuerySelect,
};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

const DEFAULT_PAGE: u64 = 25;
const MAX_PAGE: u64 = 100;

#[derive(Deserialize)]
pub struct HistoryQuery {
    /// all | build | deploy | backup
    pub tab: Option<String>,
    pub q: Option<String>,
    /// Only entries older than this: where the previous page ended.
    pub before: Option<DateTime<Utc>>,
    pub limit: Option<u64>,
}

/// A LIKE pattern that matches the text anywhere, with its own `%` and `_` taken literally.
fn contains_pattern(text: &str) -> String {
    let mut out = String::from("%");
    for c in text.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

enum Row {
    Build(build::Model),
    Deploy(deployment::Model),
}

impl Row {
    fn at(&self) -> DateTime<Utc> {
        match self {
            Row::Build(b) => b.created_at,
            Row::Deploy(d) => d.created_at,
        }
    }
}

pub async fn history(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
    Query(q): Query<HistoryQuery>,
) -> Result<Json<Value>, AppError> {
    access::env(&s, user, id, Action::Logs).await?;
    let tab = q.tab.as_deref().unwrap_or("all");
    if !["all", "build", "deploy", "backup"].contains(&tab) {
        return Err(AppError::BadRequest("pestana: all, build, deploy o backup".into()));
    }
    let limit = q.limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
    let text = q.q.as_deref().map(str::trim).filter(|t| !t.is_empty());
    // One more than asked, to know whether there is another page.
    let fetch = limit + 1;
    let mut rows = Vec::new();

    if matches!(tab, "all" | "build") {
        let mut cond = Condition::all().add(build::Column::InstanceId.eq(id));
        if let Some(b) = q.before {
            cond = cond.add(build::Column::CreatedAt.lt(b));
        }
        if let Some(t) = text {
            let p = contains_pattern(t);
            cond = cond.add(
                Condition::any()
                    .add(Expr::col(build::Column::CommitMessage).ilike(p.clone()))
                    .add(Expr::col(build::Column::CommitAuthor).ilike(p.clone()))
                    .add(Expr::col(build::Column::CommitSha).ilike(p)),
            );
        }
        let found = build::Entity::find()
            .filter(cond)
            .order_by_desc(build::Column::CreatedAt)
            .limit(fetch)
            .all(&s.db)
            .await?;
        rows.extend(found.into_iter().map(Row::Build));
    }

    if tab != "build" {
        let mut cond = Condition::all().add(deployment::Column::InstanceId.eq(id));
        cond = match tab {
            "backup" => cond.add(deployment::Column::Trigger.is_in(["backup", "restore"])),
            "deploy" => cond.add(deployment::Column::Trigger.is_not_in(["build", "backup", "restore"])),
            // Backups have their tab and a build's own entry tells its deploy: only failures show here.
            _ => cond.add(
                Condition::any()
                    .add(deployment::Column::Trigger.is_not_in(["build", "backup"]))
                    .add(deployment::Column::Status.eq("failed")),
            ),
        };
        if let Some(b) = q.before {
            cond = cond.add(deployment::Column::CreatedAt.lt(b));
        }
        if let Some(t) = text {
            let p = contains_pattern(t);
            cond = cond.add(
                Condition::any()
                    .add(Expr::col(deployment::Column::CommitMessage).ilike(p.clone()))
                    .add(Expr::col(deployment::Column::CommitAuthor).ilike(p.clone()))
                    .add(Expr::col(deployment::Column::CommitSha).ilike(p)),
            );
        }
        let found = deployment::Entity::find()
            .filter(cond)
            .order_by_desc(deployment::Column::CreatedAt)
            .limit(fetch)
            .all(&s.db)
            .await?;
        rows.extend(found.into_iter().map(Row::Deploy));
    }

    rows.sort_by_key(|r| std::cmp::Reverse(r.at()));
    let more = rows.len() as u64 > limit;
    rows.truncate(limit as usize);
    let (mut builds, mut deployments) = (Vec::new(), Vec::new());
    for r in rows {
        match r {
            Row::Build(b) => builds.push(b),
            Row::Deploy(d) => deployments.push(d),
        }
    }
    Ok(Json(
        json!({ "builds": builds, "deployments": deployments, "more": more }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_text_is_matched_literally() {
        assert_eq!(contains_pattern("fix"), "%fix%");
        assert_eq!(contains_pattern("100%_ok"), "%100\\%\\_ok%");
        assert_eq!(contains_pattern("a\\b"), "%a\\\\b%");
    }
}
