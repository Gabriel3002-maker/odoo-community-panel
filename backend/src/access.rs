//! Who may do what. Every route that touches a project or an environment asks here, so the rules
//! live in one table (`allows`) instead of in each handler.

use crate::{
    error::AppError,
    models::{instance, project, project_member, user},
    AppState,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Lead,
    Developer,
    Consultant,
}

impl Role {
    pub fn parse(text: &str) -> Option<Role> {
        match text {
            "lead" => Some(Role::Lead),
            "developer" => Some(Role::Developer),
            "consultant" => Some(Role::Consultant),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Role::Lead => "lead",
            Role::Developer => "developer",
            Role::Consultant => "consultant",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// See the project, its environments and where they live.
    View,
    /// Logs, history and builds.
    Logs,
    /// Switch an environment on.
    Start,
    /// Open Odoo as its administrator with one click.
    Connect,
    /// Shell, editor, commits, deploys, modules and the settings of an environment.
    Develop,
    /// Make and download backups.
    Backup,
    /// Replace an environment's data with a backup.
    Restore,
    /// Delete an environment other than production.
    DeleteEnv,
    /// Make a development environment, and see the branches and repositories to pick from.
    CreateDev,
    /// Repositories, tokens, cloud storage, staging environments and deleting the project.
    Manage,
    /// Who works on the project.
    Team,
}

/// The permission table. `stage` is the environment's, or "" for something about the project.
pub fn allows(role: Role, action: Action, stage: &str) -> bool {
    let sandbox = matches!(stage, "development" | "staging");
    let shared = matches!(stage, "staging" | "production");
    match (role, action) {
        (Role::Lead, _) => true,
        (_, Action::View) => role != Role::Consultant || stage != "development",
        (Role::Developer, Action::Logs | Action::CreateDev) => true,
        (Role::Developer, Action::DeleteEnv) => stage == "development",
        (Role::Developer, Action::Start | Action::Connect | Action::Develop | Action::Backup | Action::Restore) => {
            sandbox
        }
        (Role::Consultant, Action::Start | Action::Backup) => shared,
        _ => false,
    }
}

/// The role of someone in a project; an administrator of the panel counts as its lead.
pub async fn role_in(s: &AppState, user_id: Uuid, project_id: Uuid) -> Result<Option<Role>, AppError> {
    let account = user::Entity::find_by_id(user_id)
        .one(&s.db)
        .await?
        .filter(|u| !u.disabled)
        .ok_or(AppError::Unauthorized)?;
    if account.is_admin {
        return Ok(Some(Role::Lead));
    }
    let member = project_member::Entity::find_by_id((project_id, user_id))
        .one(&s.db)
        .await?;
    Ok(member.and_then(|m| Role::parse(&m.role)))
}

fn check(role: Option<Role>, action: Action, stage: &str) -> Result<Role, AppError> {
    let role = role.ok_or(AppError::NotFound)?;
    if allows(role, action, stage) {
        Ok(role)
    } else {
        Err(AppError::Forbidden("no tienes permiso para hacer esto".into()))
    }
}

/// An environment the user may act on, or the reason they may not.
pub async fn env(s: &AppState, user_id: Uuid, id: Uuid, action: Action) -> Result<instance::Model, AppError> {
    let env = instance::Entity::find_by_id(id)
        .one(&s.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let role = check(role_in(s, user_id, env.project_id).await?, action, &env.stage)?;
    // A developer takes down only what they made themselves.
    if action == Action::DeleteEnv && role == Role::Developer && env.created_by != Some(user_id) {
        return Err(AppError::Forbidden(
            "solo puedes eliminar los entornos que creaste".into(),
        ));
    }
    Ok(env)
}

/// A project the user may act on, with their role in it.
pub async fn project(
    s: &AppState,
    user_id: Uuid,
    id: Uuid,
    action: Action,
) -> Result<(project::Model, Role), AppError> {
    let proj = project::Entity::find_by_id(id)
        .one(&s.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let role = check(role_in(s, user_id, id).await?, action, "")?;
    Ok((proj, role))
}

/// Ids of the projects someone belongs to.
pub async fn projects_of(s: &AppState, user_id: Uuid) -> Result<Vec<project::Model>, AppError> {
    let account = user::Entity::find_by_id(user_id)
        .one(&s.db)
        .await?
        .filter(|u| !u.disabled)
        .ok_or(AppError::Unauthorized)?;
    if account.is_admin {
        return Ok(project::Entity::find().all(&s.db).await?);
    }
    let ids: Vec<Uuid> = project_member::Entity::find()
        .filter(project_member::Column::UserId.eq(user_id))
        .all(&s.db)
        .await?
        .into_iter()
        .map(|m| m.project_id)
        .collect();
    Ok(project::Entity::find()
        .filter(project::Column::Id.is_in(ids))
        .all(&s.db)
        .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACTIONS: [Action; 11] = [
        Action::View,
        Action::Logs,
        Action::Start,
        Action::Connect,
        Action::Develop,
        Action::Backup,
        Action::Restore,
        Action::DeleteEnv,
        Action::CreateDev,
        Action::Manage,
        Action::Team,
    ];

    fn can(role: Role, stage: &str) -> Vec<Action> {
        ACTIONS.into_iter().filter(|a| allows(role, *a, stage)).collect()
    }

    #[test]
    fn a_lead_may_do_everything() {
        for stage in ["production", "staging", "development", ""] {
            assert_eq!(can(Role::Lead, stage).len(), ACTIONS.len(), "{stage}");
        }
    }

    #[test]
    fn a_developer_works_on_development_and_staging_but_not_production() {
        for stage in ["development", "staging"] {
            let got = can(Role::Developer, stage);
            for a in [
                Action::Develop,
                Action::Connect,
                Action::Backup,
                Action::Restore,
                Action::Start,
            ] {
                assert!(got.contains(&a), "{stage} {a:?}");
            }
            assert!(!got.contains(&Action::Manage) && !got.contains(&Action::Team));
        }
        let prod = can(Role::Developer, "production");
        assert_eq!(prod, [Action::View, Action::Logs, Action::CreateDev]);
        assert!(allows(Role::Developer, Action::DeleteEnv, "development"));
        assert!(!allows(Role::Developer, Action::DeleteEnv, "staging"));
    }

    #[test]
    fn a_consultant_only_uses_staging_and_production() {
        assert_eq!(
            can(Role::Consultant, "production"),
            [Action::View, Action::Start, Action::Backup]
        );
        assert_eq!(
            can(Role::Consultant, "staging"),
            [Action::View, Action::Start, Action::Backup]
        );
        assert!(can(Role::Consultant, "development").is_empty());
        // Never the administrator's door into Odoo, nor the code, nor a restore.
        for stage in ["production", "staging", "development", ""] {
            for a in [
                Action::Connect,
                Action::Develop,
                Action::Restore,
                Action::Manage,
                Action::Team,
                Action::Logs,
            ] {
                assert!(!allows(Role::Consultant, a, stage), "{stage} {a:?}");
            }
        }
    }

    #[test]
    fn roles_have_stable_names() {
        for r in [Role::Lead, Role::Developer, Role::Consultant] {
            assert_eq!(Role::parse(r.name()), Some(r));
        }
        assert_eq!(Role::parse("admin"), None);
    }
}
