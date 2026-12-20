//! Watches the branches of every environment and, on a new commit, builds it and deploys if the
//! build passes. It does what the GitHub webhook does, for panels GitHub cannot reach.

use crate::{
    branches, builds,
    github::Branches,
    handlers::{instances::ensure_idle, repo::start_deploy},
    models::{build, deployment, instance, repo, watch},
    AppState,
};
use sea_orm::{ActiveModelTrait, ColumnTrait, DbErr, EntityTrait, QueryFilter, QueryOrder, Set};
use std::{collections::HashMap, time::Duration};
use uuid::Uuid;

/// POLL_SECONDS sets the interval; 0 turns watching off.
pub async fn run(s: AppState) {
    let secs: u64 = std::env::var("POLL_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    if secs == 0 {
        return;
    }
    loop {
        tokio::time::sleep(Duration::from_secs(secs)).await;
        if let Err(e) = tick(&s).await {
            log::warn!("vigilancia de ramas: {e}");
        }
    }
}

async fn tick(s: &AppState) -> Result<(), DbErr> {
    let mut projects: HashMap<Uuid, Vec<repo::Model>> = HashMap::new();
    for r in repo::Entity::find().all(&s.db).await? {
        projects.entry(r.project_id).or_default().push(r);
    }
    for (project, repos) in projects {
        let envs = instance::Entity::find()
            .filter(instance::Column::ProjectId.eq(project))
            .filter(instance::Column::Status.eq("running"))
            .all(&s.db)
            .await?;
        if envs.is_empty() {
            continue;
        }
        // All or nothing: with one repository unread, a branch could look deleted when it is not.
        let heads = match branches::heads_of(&repos).await {
            Ok(h) => h,
            Err(e) => {
                log::warn!("{e}");
                continue;
            }
        };
        for env in envs {
            let in_any = heads.iter().any(|h| h.contains_key(&env.branch));
            for (r, heads) in repos.iter().zip(&heads) {
                check(s, &env, r, heads, in_any).await?;
            }
        }
    }
    Ok(())
}

async fn check(
    s: &AppState,
    env: &instance::Model,
    r: &repo::Model,
    heads: &Branches,
    in_any: bool,
) -> Result<(), DbErr> {
    let followed = branches::followed(
        &env.branch,
        env.stage == "production",
        &r.branch,
        heads.contains_key(&env.branch),
        in_any,
    );
    let Some((branch, head)) = followed.and_then(|b| heads.get_key_value(b)) else {
        return Ok(());
    };
    let seen = watch::Entity::find()
        .filter(watch::Column::InstanceId.eq(env.id))
        .filter(watch::Column::RepoId.eq(r.id))
        .one(&s.db)
        .await?;
    let seen = match seen {
        Some(w) => w,
        None => {
            // Start from what was last deployed, so nothing pushed since then is missed.
            let deployed = deployment::Entity::find()
                .filter(deployment::Column::InstanceId.eq(env.id))
                .filter(deployment::Column::RepoId.eq(r.id))
                .filter(deployment::Column::Status.eq("success"))
                .order_by_desc(deployment::Column::CreatedAt)
                .one(&s.db)
                .await?
                .and_then(|d| d.commit_sha);
            watch::ActiveModel {
                id: Set(Uuid::new_v4()),
                instance_id: Set(env.id),
                repo_id: Set(r.id),
                sha: Set(deployed.unwrap_or_else(|| head.clone())),
            }
            .insert(&s.db)
            .await?
        }
    };
    if &seen.sha == head {
        return Ok(());
    }

    let already_built = build::Entity::find()
        .filter(build::Column::InstanceId.eq(env.id))
        .filter(build::Column::RepoId.eq(r.id))
        .filter(build::Column::CommitSha.eq(head.as_str()))
        .one(&s.db)
        .await?
        .is_some()
        || deployment::Entity::find()
            .filter(deployment::Column::InstanceId.eq(env.id))
            .filter(deployment::Column::RepoId.eq(r.id))
            .filter(deployment::Column::CommitSha.eq(head.as_str()))
            .one(&s.db)
            .await?
            .is_some();
    if !already_built {
        // Busy: leave the commit unseen and try again on the next round.
        if ensure_idle(s, env).await.is_err() {
            return Ok(());
        }
        let started = if env.quick_update {
            // Still one job at a time: wait while any build is queued or running.
            let building = build::Entity::find()
                .filter(build::Column::Status.is_in(["queued", "running"]))
                .one(&s.db)
                .await?;
            if building.is_some() {
                return Ok(());
            }
            start_deploy(s, env, vec![r.clone()], "push").await.map(|_| ())
        } else {
            let repos = repo::Entity::find()
                .filter(repo::Column::ProjectId.eq(env.project_id))
                .all(&s.db)
                .await?;
            builds::start_build(s, env, repos, Some(r), branch, "push", true)
                .await
                .map(|_| ())
        };
        if let Err(e) = started {
            log::warn!("entorno {}: no se pudo procesar el commit: {e:?}", env.name);
            return Ok(());
        }
    }
    let update = watch::ActiveModel {
        id: Set(seen.id),
        sha: Set(head.clone()),
        ..Default::default()
    };
    update.update(&s.db).await?;
    Ok(())
}
