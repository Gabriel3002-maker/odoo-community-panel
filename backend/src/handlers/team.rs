//! The people of a project: members, invitation links and, for the administrator, accounts.

use super::auth::{insert_user, normalize};
use crate::{
    access::{self, Action, Role},
    auth::{create_token, AuthUser},
    error::AppError,
    models::{invite, project, project_member, user},
    AppState,
};
use axum::{
    extract::{Path, State},
    Json,
};
use chrono::{Duration, Utc};
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const INVITE_DAYS: i64 = 7;

pub(crate) fn hash_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// Who may give a role: a lead hands out the working roles, only the administrator makes leads.
async fn may_grant(s: &AppState, user_id: Uuid, role: Role) -> Result<(), AppError> {
    if role != Role::Lead {
        return Ok(());
    }
    let admin = user::Entity::find_by_id(user_id)
        .one(&s.db)
        .await?
        .is_some_and(|u| u.is_admin);
    if admin {
        Ok(())
    } else {
        Err(AppError::Forbidden(
            "solo el administrador del panel nombra lideres".into(),
        ))
    }
}

fn parse_role(text: &str) -> Result<Role, AppError> {
    Role::parse(text).ok_or_else(|| AppError::BadRequest("rol: lead, developer o consultant".into()))
}

pub async fn list_members(
    State(s): State<AppState>,
    AuthUser(user_id): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let (proj, _) = access::project(&s, user_id, id, Action::Team).await?;
    let members = project_member::Entity::find()
        .filter(project_member::Column::ProjectId.eq(id))
        .order_by_asc(project_member::Column::CreatedAt)
        .all(&s.db)
        .await?;
    let mut out = Vec::new();
    for m in members {
        let email = user::Entity::find_by_id(m.user_id).one(&s.db).await?.map(|u| u.email);
        out.push(json!({
            "user_id": m.user_id, "email": email, "role": m.role,
            "owner": m.user_id == proj.user_id, "since": m.created_at,
        }));
    }
    let invites = invite::Entity::find()
        .filter(invite::Column::ProjectId.eq(id))
        .filter(invite::Column::UsedAt.is_null())
        .filter(invite::Column::ExpiresAt.gt(Utc::now()))
        .order_by_desc(invite::Column::CreatedAt)
        .all(&s.db)
        .await?;
    let mail = crate::mail::configured(&s).await;
    Ok(Json(json!({ "members": out, "invites": invites, "mail": mail })))
}

#[derive(Deserialize)]
pub struct NewMember {
    pub email: String,
    pub role: String,
}

/// Adds someone who already has an account.
pub async fn add_member(
    State(s): State<AppState>,
    AuthUser(user_id): AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<NewMember>,
) -> Result<Json<Value>, AppError> {
    access::project(&s, user_id, id, Action::Team).await?;
    let role = parse_role(&req.role)?;
    may_grant(&s, user_id, role).await?;
    let email = req.email.trim().to_lowercase();
    let account = user::Entity::find()
        .filter(user::Column::Email.eq(&email))
        .one(&s.db)
        .await?
        .ok_or_else(|| AppError::BadRequest("no hay una cuenta con ese correo; crea una invitacion".into()))?;
    join(&s, id, account.id, role).await?;
    Ok(Json(json!({ "added": true })))
}

async fn join(s: &AppState, project_id: Uuid, user_id: Uuid, role: Role) -> Result<(), AppError> {
    if project_member::Entity::find_by_id((project_id, user_id))
        .one(&s.db)
        .await?
        .is_some()
    {
        return Err(AppError::Conflict("ya trabaja en este proyecto".into()));
    }
    project_member::ActiveModel {
        project_id: Set(project_id),
        user_id: Set(user_id),
        role: Set(role.name().into()),
        created_at: Set(Utc::now()),
    }
    .insert(&s.db)
    .await?;
    Ok(())
}

#[derive(Deserialize)]
pub struct ChangeRole {
    pub role: String,
}

async fn not_the_owner(proj: &project::Model, member: Uuid) -> Result<(), AppError> {
    if proj.user_id == member {
        return Err(AppError::BadRequest("quien creo el proyecto siempre lo lidera".into()));
    }
    Ok(())
}

pub async fn change_role(
    State(s): State<AppState>,
    AuthUser(user_id): AuthUser,
    Path((id, member)): Path<(Uuid, Uuid)>,
    Json(req): Json<ChangeRole>,
) -> Result<Json<Value>, AppError> {
    let (proj, _) = access::project(&s, user_id, id, Action::Team).await?;
    not_the_owner(&proj, member).await?;
    let role = parse_role(&req.role)?;
    may_grant(&s, user_id, role).await?;
    let current = project_member::Entity::find_by_id((id, member))
        .one(&s.db)
        .await?
        .ok_or(AppError::NotFound)?;
    // Taking a lead down to a working role is also the administrator's call.
    may_grant(&s, user_id, Role::parse(&current.role).unwrap_or(Role::Developer)).await?;
    let mut row: project_member::ActiveModel = current.into();
    row.role = Set(role.name().into());
    row.update(&s.db).await?;
    Ok(Json(json!({ "role": role.name() })))
}

pub async fn remove_member(
    State(s): State<AppState>,
    AuthUser(user_id): AuthUser,
    Path((id, member)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, AppError> {
    let (proj, _) = access::project(&s, user_id, id, Action::Team).await?;
    not_the_owner(&proj, member).await?;
    let current = project_member::Entity::find_by_id((id, member))
        .one(&s.db)
        .await?
        .ok_or(AppError::NotFound)?;
    may_grant(&s, user_id, Role::parse(&current.role).unwrap_or(Role::Developer)).await?;
    project_member::Entity::delete_by_id((id, member)).exec(&s.db).await?;
    Ok(Json(json!({ "removed": true })))
}

#[derive(Deserialize)]
pub struct NewInvite {
    pub role: String,
}

/// A link for someone without an account (or with one) to join. The token is shown only now.
pub async fn create_invite(
    State(s): State<AppState>,
    AuthUser(user_id): AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<NewInvite>,
) -> Result<Json<Value>, AppError> {
    access::project(&s, user_id, id, Action::Team).await?;
    let role = parse_role(&req.role)?;
    may_grant(&s, user_id, role).await?;
    let (token, row) = new_invite(&s, id, user_id, role).await?;
    Ok(Json(
        json!({ "token": token, "role": row.role, "expires_at": row.expires_at }),
    ))
}

async fn new_invite(s: &AppState, project_id: Uuid, by: Uuid, role: Role) -> Result<(String, invite::Model), AppError> {
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let now = Utc::now();
    let row = invite::ActiveModel {
        id: Set(Uuid::new_v4()),
        token_hash: Set(hash_token(&token)),
        project_id: Set(project_id),
        role: Set(role.name().into()),
        created_by: Set(by),
        created_at: Set(now),
        expires_at: Set(now + Duration::days(INVITE_DAYS)),
        used_at: Set(None),
    }
    .insert(&s.db)
    .await?;
    Ok((token, row))
}

/// The most addresses one request may invite.
const MAX_EMAILS: usize = 30;

#[derive(Deserialize)]
pub struct EmailInvites {
    pub emails: Vec<String>,
    pub role: String,
}

/// Sends an invitation link by mail to each address, one single-use link per person.
pub async fn invite_by_email(
    State(s): State<AppState>,
    AuthUser(user_id): AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<EmailInvites>,
) -> Result<Json<Value>, AppError> {
    let (proj, _) = access::project(&s, user_id, id, Action::Team).await?;
    let role = parse_role(&req.role)?;
    may_grant(&s, user_id, role).await?;
    if !crate::mail::configured(&s).await {
        return Err(AppError::BadRequest(
            "el administrador del panel debe configurar el correo (SMTP) primero".into(),
        ));
    }
    let mut emails: Vec<String> = req
        .emails
        .iter()
        .map(|e| e.trim().to_lowercase())
        .filter(|e| !e.is_empty())
        .collect();
    emails.sort();
    emails.dedup();
    if emails.is_empty() || emails.len() > MAX_EMAILS {
        return Err(AppError::BadRequest(format!("indica entre 1 y {MAX_EMAILS} correos")));
    }
    let base = s.config.panel_url();
    let mut results = Vec::new();
    for email in emails {
        if let Err(e) = crate::mail::check_address(&email) {
            results.push(json!({ "email": email, "status": "error", "message": e }));
            continue;
        }
        let (token, row) = new_invite(&s, id, user_id, role).await?;
        let (subject, body) =
            crate::mail::invite_text(&proj.name, role.name(), &format!("{base}/?join={token}"), INVITE_DAYS);
        match crate::mail::send(&s, &email, &subject, body).await {
            Ok(()) => results.push(json!({ "email": email, "status": "sent" })),
            Err(e) => {
                // A link nobody received is better not left waiting.
                invite::Entity::delete_by_id(row.id).exec(&s.db).await?;
                results.push(json!({ "email": email, "status": "error", "message": e }));
            }
        }
    }
    Ok(Json(json!({ "results": results })))
}

pub async fn revoke_invite(
    State(s): State<AppState>,
    AuthUser(user_id): AuthUser,
    Path((id, invite_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, AppError> {
    access::project(&s, user_id, id, Action::Team).await?;
    let res = invite::Entity::delete_many()
        .filter(invite::Column::Id.eq(invite_id))
        .filter(invite::Column::ProjectId.eq(id))
        .exec(&s.db)
        .await?;
    if res.rows_affected == 0 {
        return Err(AppError::NotFound);
    }
    Ok(Json(json!({ "revoked": true })))
}

async fn open_invite(s: &AppState, token: &str) -> Result<(invite::Model, project::Model), AppError> {
    let found = invite::Entity::find()
        .filter(invite::Column::TokenHash.eq(hash_token(token)))
        .filter(invite::Column::UsedAt.is_null())
        .filter(invite::Column::ExpiresAt.gt(Utc::now()))
        .one(&s.db)
        .await?
        .ok_or_else(|| AppError::BadRequest("la invitacion no existe, caduco o ya se uso".into()))?;
    let proj = project::Entity::find_by_id(found.project_id)
        .one(&s.db)
        .await?
        .ok_or(AppError::NotFound)?;
    Ok((found, proj))
}

/// Uses an invitation once; false if someone else used it first.
async fn claim(s: &AppState, invite_id: Uuid) -> Result<bool, AppError> {
    let res = invite::Entity::update_many()
        .col_expr(invite::Column::UsedAt, sea_orm::sea_query::Expr::value(Utc::now()))
        .filter(invite::Column::Id.eq(invite_id))
        .filter(invite::Column::UsedAt.is_null())
        .exec(&s.db)
        .await?;
    Ok(res.rows_affected == 1)
}

/// What an invitation offers, for the page that opens it.
pub async fn show_invite(State(s): State<AppState>, Path(token): Path<String>) -> Result<Json<Value>, AppError> {
    let (inv, proj) = open_invite(&s, &token).await?;
    Ok(Json(json!({ "project": proj.name, "role": inv.role })))
}

#[derive(Deserialize)]
pub struct Signup {
    pub email: String,
    pub password: String,
}

/// Creates the account and puts it in the project. Works with registration closed.
pub async fn accept_new(
    State(s): State<AppState>,
    Path(token): Path<String>,
    Json(req): Json<Signup>,
) -> Result<Json<Value>, AppError> {
    let (inv, _) = open_invite(&s, &token).await?;
    let email = normalize(&req.email, &req.password)?;
    if user::Entity::find()
        .filter(user::Column::Email.eq(&email))
        .one(&s.db)
        .await?
        .is_some()
    {
        return Err(AppError::Conflict(
            "ese correo ya tiene cuenta: entra con ella y abre de nuevo el enlace".into(),
        ));
    }
    if !claim(&s, inv.id).await? {
        return Err(AppError::BadRequest("la invitacion ya se uso".into()));
    }
    let account = insert_user(&s.db, email, &req.password, false).await?;
    join(&s, inv.project_id, account.id, parse_role(&inv.role)?).await?;
    let jwt = create_token(account.id, &s.config.jwt_secret)?;
    Ok(Json(json!({ "token": jwt, "user": account })))
}

/// Someone who already has an account and is signed in uses the link.
pub async fn accept_existing(
    State(s): State<AppState>,
    AuthUser(user_id): AuthUser,
    Path(token): Path<String>,
) -> Result<Json<Value>, AppError> {
    let (inv, proj) = open_invite(&s, &token).await?;
    if project_member::Entity::find_by_id((inv.project_id, user_id))
        .one(&s.db)
        .await?
        .is_some()
    {
        return Err(AppError::Conflict("ya trabajas en este proyecto".into()));
    }
    if !claim(&s, inv.id).await? {
        return Err(AppError::BadRequest("la invitacion ya se uso".into()));
    }
    join(&s, inv.project_id, user_id, parse_role(&inv.role)?).await?;
    Ok(Json(json!({ "project": proj.id, "role": inv.role })))
}

pub(crate) async fn admin_only(s: &AppState, user_id: Uuid) -> Result<(), AppError> {
    let ok = user::Entity::find_by_id(user_id)
        .one(&s.db)
        .await?
        .is_some_and(|u| u.is_admin);
    if ok {
        Ok(())
    } else {
        Err(AppError::Forbidden(
            "solo el administrador del panel puede hacer esto".into(),
        ))
    }
}

pub async fn list_users(State(s): State<AppState>, AuthUser(user_id): AuthUser) -> Result<Json<Value>, AppError> {
    admin_only(&s, user_id).await?;
    let users = user::Entity::find()
        .order_by_asc(user::Column::CreatedAt)
        .all(&s.db)
        .await?;
    let mut out = Vec::new();
    for u in users {
        let projects = project_member::Entity::find()
            .filter(project_member::Column::UserId.eq(u.id))
            .count(&s.db)
            .await?;
        out.push(json!({
            "id": u.id, "email": u.email, "is_admin": u.is_admin, "disabled": u.disabled,
            "projects": projects, "created_at": u.created_at,
        }));
    }
    Ok(Json(json!(out)))
}

#[derive(Deserialize)]
pub struct Disable {
    pub disabled: bool,
}

pub async fn set_disabled(
    State(s): State<AppState>,
    AuthUser(user_id): AuthUser,
    Path(target): Path<Uuid>,
    Json(req): Json<Disable>,
) -> Result<Json<Value>, AppError> {
    admin_only(&s, user_id).await?;
    if target == user_id {
        return Err(AppError::BadRequest("no puedes desactivar tu propia cuenta".into()));
    }
    let account = user::Entity::find_by_id(target)
        .one(&s.db)
        .await?
        .ok_or(AppError::NotFound)?;
    let mut row: user::ActiveModel = account.into();
    row.disabled = Set(req.disabled);
    row.update(&s.db).await?;
    Ok(Json(json!({ "disabled": req.disabled })))
}
