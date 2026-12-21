//! Working with branches the way a git flow does: make a branch for a task, and merge it into
//! staging or production. The merge is done by GitHub, so a conflict is settled with git.

use super::repo::{repos_of, valid_branch};
use crate::{
    access::{self, Action},
    activity,
    auth::AuthUser,
    branches,
    error::AppError,
    github::{self, Merged},
    models::repo,
    AppState,
};
use axum::{
    extract::{Path, State},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

fn short(r: &repo::Model) -> String {
    r.repo_url
        .trim_end_matches(".git")
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_string()
}

#[derive(Deserialize)]
pub struct NewBranch {
    pub name: String,
    /// Branch to start from; each repository's own default branch when left out.
    pub from: Option<String>,
}

/// A new branch, in every repository that has the one it starts from.
pub async fn create_branch(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<NewBranch>,
) -> Result<Json<Value>, AppError> {
    access::project(&s, user, id, Action::CreateDev).await?;
    let name = req.name.trim().to_string();
    if !valid_branch(&name) {
        return Err(AppError::BadRequest("nombre de rama invalido".into()));
    }
    let from = req.from.map(|f| f.trim().to_string()).filter(|f| !f.is_empty());
    if from.as_deref().is_some_and(|f| !valid_branch(f)) {
        return Err(AppError::BadRequest("la rama de origen no es valida".into()));
    }
    let repos = repos_of(&s, id).await?;
    if repos.is_empty() {
        return Err(AppError::BadRequest("primero enlaza un repositorio".into()));
    }
    let heads = branches::heads_of(&repos).await.map_err(AppError::BadRequest)?;
    if heads.iter().any(|h| h.contains_key(&name)) {
        return Err(AppError::Conflict(format!("la rama '{name}' ya existe")));
    }
    let (mut created, mut failed) = (Vec::new(), Vec::new());
    for (r, heads) in repos.iter().zip(&heads) {
        let base = from.as_deref().unwrap_or(&r.branch);
        let Some(sha) = heads.get(base) else {
            failed.push(format!("{}: no tiene la rama '{base}'", short(r)));
            continue;
        };
        match github::create_branch(&r.repo_url, r.token.as_deref(), &name, sha).await {
            Ok(()) => created.push(short(r)),
            Err(e) => failed.push(format!("{}: {e}", short(r))),
        }
    }
    if created.is_empty() {
        return Err(AppError::BadRequest(failed.join("; ")));
    }
    let base = from.unwrap_or_else(|| "la rama principal".into());
    activity::record(
        &s,
        id,
        None,
        Some(user),
        "branch",
        format!("creo la rama {name} desde {base} en {}", created.join(", ")),
    )
    .await;
    Ok(Json(json!({ "name": name, "created": created, "failed": failed })))
}

#[derive(Deserialize)]
pub struct MergeRequest {
    /// The branch whose commits go into the environment's branch.
    pub from: String,
}

/// Merges a branch into the branch an environment follows. Production is the lead's alone, as
/// every other change to it; the environment then updates on its own when the watcher sees it.
pub async fn merge(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<MergeRequest>,
) -> Result<Json<Value>, AppError> {
    let env = access::env(&s, user, id, Action::Develop).await?;
    if env.stage == "development" {
        return Err(AppError::BadRequest(
            "se fusiona hacia staging o produccion; en desarrollo trabaja directo en su rama".into(),
        ));
    }
    let from = req.from.trim().to_string();
    if !valid_branch(&from) {
        return Err(AppError::BadRequest("la rama de origen no es valida".into()));
    }
    if from == env.branch {
        return Err(AppError::BadRequest("elige una rama distinta de la del entorno".into()));
    }
    let repos = repos_of(&s, env.project_id).await?;
    if repos.is_empty() {
        return Err(AppError::BadRequest("primero enlaza un repositorio".into()));
    }
    let heads = branches::heads_of(&repos).await.map_err(AppError::BadRequest)?;
    if !heads.iter().any(|h| h.contains_key(&from)) {
        return Err(AppError::BadRequest(format!(
            "la rama '{from}' no existe en tus repositorios"
        )));
    }
    let production = env.stage == "production";
    let in_any = heads.iter().any(|h| h.contains_key(&env.branch));
    let mut results = Vec::new();
    for (r, heads) in repos.iter().zip(&heads) {
        let repo_name = short(r);
        if !heads.contains_key(&from) {
            results.push(
                json!({ "repo": repo_name, "result": "skipped", "message": format!("no tiene la rama '{from}'") }),
            );
            continue;
        }
        let Some(base) = branches::followed(
            &env.branch,
            production,
            &r.branch,
            heads.contains_key(&env.branch),
            in_any,
        ) else {
            results.push(json!({ "repo": repo_name, "result": "skipped", "message": "este repositorio no sigue la rama del entorno" }));
            continue;
        };
        let (result, message) = match github::merge(&r.repo_url, r.token.as_deref(), base, &from).await {
            Ok(Merged::Done) => ("merged", format!("{from} entro en {base}")),
            Ok(Merged::Nothing) => ("nothing", format!("{base} ya tenia todo lo de {from}")),
            Ok(Merged::Conflict) => (
                "conflict",
                format!("hay conflictos entre {from} y {base}: resuelvelos con git y vuelve a intentarlo"),
            ),
            Err(e) => ("error", e),
        };
        results.push(json!({ "repo": repo_name, "result": result, "message": message }));
    }
    let count = |what: &str| results.iter().filter(|r| r["result"] == what).count();
    let summary = format!(
        "{from} en {}: {} fusionados, {} sin cambios, {} con conflicto, {} con error",
        env.branch,
        count("merged"),
        count("nothing"),
        count("conflict"),
        count("error")
    );
    activity::record(&s, env.project_id, Some(&env), Some(user), "merge", summary).await;
    Ok(Json(json!({ "results": results, "updates_in_seconds": 60 })))
}
