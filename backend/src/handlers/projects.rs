use super::{
    instances::{
        ensure_idle, panel_secret, random_secret, remove_environment, start_database_job, valid_name, NewDatabase,
    },
    repo::{repos_of, start_deploy, valid_branch},
};
use crate::{
    access::{self, Action},
    auth::AuthUser,
    branches,
    error::AppError,
    github,
    models::{activity, build, deployment, instance, invite, project, project_member, repo, user},
    AppState,
};
use axum::{
    extract::{Path, State},
    Json,
};
use futures_util::future::join_all;
use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, ModelTrait, QueryFilter, QueryOrder, QuerySelect, Set};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::BTreeMap, time::Duration};
use uuid::Uuid;

async fn envs_of(s: &AppState, project_id: Uuid) -> Result<Vec<instance::Model>, AppError> {
    Ok(instance::Entity::find()
        .filter(instance::Column::ProjectId.eq(project_id))
        .order_by_asc(instance::Column::CreatedAt)
        .all(&s.db)
        .await?)
}

fn env_with_status(env: &instance::Model, live: &str) -> Value {
    let mut v = serde_json::to_value(env).unwrap_or(Value::Null);
    v["live_status"] = json!(live);
    v
}

#[derive(Deserialize)]
pub struct NewProject {
    pub name: String,
    pub odoo_version: Option<String>,
    pub branch: Option<String>,
    /// With both set, production gets its database right away.
    pub admin_email: Option<String>,
    pub admin_login_password: Option<String>,
}

pub async fn create_project(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Json(req): Json<NewProject>,
) -> Result<Json<Value>, AppError> {
    let may_create = user::Entity::find_by_id(user)
        .one(&s.db)
        .await?
        .is_some_and(|u| u.can_create);
    if !may_create {
        return Err(AppError::Forbidden("tu cuenta no puede crear proyectos".into()));
    }
    let name = req.name.trim().to_lowercase();
    if !valid_name(&name) {
        return Err(AppError::BadRequest(
            "name: 3-32 caracteres, solo a-z, 0-9 y '-'".into(),
        ));
    }
    let version = req.odoo_version.unwrap_or_else(|| "17.0".into());
    if !["16.0", "17.0", "18.0", "19.0", "20.0"].contains(&version.as_str()) {
        return Err(AppError::BadRequest(
            "odoo_version soportada: 16.0, 17.0, 18.0, 19.0, 20.0".into(),
        ));
    }
    let branch = req
        .branch
        .map(|b| b.trim().to_string())
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| "main".into());
    if !valid_branch(&branch) {
        return Err(AppError::BadRequest("branch invalida".into()));
    }
    let taken = project::Entity::find()
        .filter(project::Column::Name.eq(&name))
        .one(&s.db)
        .await?
        .is_some()
        || instance::Entity::find()
            .filter(instance::Column::Name.eq(&name))
            .one(&s.db)
            .await?
            .is_some();
    if taken {
        return Err(AppError::Conflict("ya existe un proyecto con ese nombre".into()));
    }

    let database = match (req.admin_email, req.admin_login_password) {
        (Some(email), Some(password)) => Some(NewDatabase {
            email: email.trim().to_string(),
            password,
            lang: None,
        }),
        _ => None,
    };
    if let Some(d) = &database {
        d.validate()?;
    }

    let (db_password, admin_password) = (random_secret(), random_secret());
    let env_id = Uuid::new_v4();
    let project_id = Uuid::new_v4();
    let url = s
        .orchestrator
        .create_instance(
            &name,
            &version,
            &db_password,
            &admin_password,
            &panel_secret(&s, env_id),
            project_id,
        )
        .await
        .map_err(|e| {
            let (o, n) = (s.orchestrator.clone(), name.clone());
            tokio::spawn(async move {
                o.delete_instance(&n).await.ok();
                o.remove_project_network(project_id).await;
            });
            AppError::from(e)
        })?;

    let now = chrono::Utc::now();
    let proj = project::ActiveModel {
        id: Set(project_id),
        user_id: Set(user),
        name: Set(name.clone()),
        odoo_version: Set(version.clone()),
        created_at: Set(now),
    }
    .insert(&s.db)
    .await?;
    let env = instance::ActiveModel {
        quick_update: Set(false),
        id: Set(env_id),
        user_id: Set(user),
        project_id: Set(proj.id),
        stage: Set("production".into()),
        branch: Set(branch),
        name: Set(name),
        odoo_version: Set(version),
        status: Set("running".into()),
        url: Set(url),
        db_password: Set(db_password),
        admin_password: Set(admin_password.clone()),
        created_at: Set(now),
        created_by: Set(Some(user)),
    }
    .insert(&s.db)
    .await?;
    project_member::ActiveModel {
        project_id: Set(proj.id),
        user_id: Set(user),
        role: Set("lead".into()),
        created_at: Set(now),
    }
    .insert(&s.db)
    .await?;
    if let Some(d) = database {
        start_database_job(&s, env.clone(), d).await?;
    }

    Ok(Json(
        json!({ "project": proj, "environment": env, "admin_password": admin_password }),
    ))
}

pub async fn list_projects(State(s): State<AppState>, AuthUser(user): AuthUser) -> Result<Json<Vec<Value>>, AppError> {
    let mut projects = access::projects_of(&s, user).await?;
    projects.sort_by_key(|p| p.created_at);
    let ids: Vec<Uuid> = projects.iter().map(|p| p.id).collect();
    let envs = instance::Entity::find()
        .filter(instance::Column::ProjectId.is_in(ids))
        .all(&s.db)
        .await?;
    let mut out = Vec::new();
    for p in &projects {
        let Some(role) = access::role_in(&s, user, p.id).await? else {
            continue;
        };
        let mine: Vec<&instance::Model> = envs
            .iter()
            .filter(|e| e.project_id == p.id && access::allows(role, Action::View, &e.stage))
            .collect();
        out.push(json!({
            "id": p.id, "name": p.name, "odoo_version": p.odoo_version,
            "created_at": p.created_at, "role": role.name(), "environments": mine,
        }));
    }
    Ok(Json(out))
}

pub async fn get_project(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let (proj, role) = access::project(&s, user, id, Action::View).await?;
    let envs: Vec<instance::Model> = envs_of(&s, id)
        .await?
        .into_iter()
        .filter(|e| access::allows(role, Action::View, &e.stage))
        .collect();
    let statuses = join_all(envs.iter().map(|e| async {
        if e.status == "running" {
            s.orchestrator.status(&e.name).await
        } else {
            e.status.clone()
        }
    }))
    .await;
    let mut environments = Vec::new();
    for (e, st) in envs.iter().zip(&statuses) {
        let mut v = env_with_status(e, st);
        let last = build::Entity::find()
            .filter(build::Column::InstanceId.eq(e.id))
            .order_by_desc(build::Column::CreatedAt)
            .one(&s.db)
            .await?;
        let deploying = deployment::Entity::find()
            .filter(deployment::Column::InstanceId.eq(e.id))
            .filter(deployment::Column::Status.eq("running"))
            .one(&s.db)
            .await?
            .is_some();
        let last_status = last.as_ref().map(|b| b.status.clone());
        v["activity"] = json!(match last_status.as_deref() {
            _ if deploying => Some("deploying"),
            Some("running") => Some("building"),
            Some("queued") => Some("queued"),
            _ => None,
        });
        v["last_build"] = json!(last_status);
        environments.push(v);
    }
    Ok(Json(
        json!({ "project": proj, "role": role.name(), "environments": environments }),
    ))
}

pub async fn delete_project(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let (proj, _) = access::project(&s, user, id, Action::Manage).await?;
    let envs = envs_of(&s, id).await?;
    for e in &envs {
        ensure_idle(&s, e).await?;
    }
    for e in envs {
        remove_environment(&s, e).await?;
    }
    repo::Entity::delete_many()
        .filter(repo::Column::ProjectId.eq(id))
        .exec(&s.db)
        .await?;
    crate::offsite::forget_project(&s, id).await?;
    s.orchestrator.remove_project_network(id).await;
    // The team, its pending invitations and the history go with the project.
    project_member::Entity::delete_many()
        .filter(project_member::Column::ProjectId.eq(id))
        .exec(&s.db)
        .await?;
    invite::Entity::delete_many()
        .filter(invite::Column::ProjectId.eq(id))
        .exec(&s.db)
        .await?;
    activity::Entity::delete_many()
        .filter(activity::Column::ProjectId.eq(id))
        .exec(&s.db)
        .await?;
    proj.delete(&s.db).await?;
    Ok(Json(json!({ "deleted": true })))
}

pub async fn list_project_builds(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<build::Model>>, AppError> {
    access::project(&s, user, id, Action::Logs).await?;
    let ids: Vec<Uuid> = envs_of(&s, id).await?.into_iter().map(|e| e.id).collect();
    let items = build::Entity::find()
        .filter(build::Column::InstanceId.is_in(ids))
        .order_by_desc(build::Column::CreatedAt)
        .limit(30)
        .all(&s.db)
        .await?;
    Ok(Json(items))
}

/// Branches of the project's repos, to pick which ones get an environment.
pub async fn list_branches(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Vec<Value>>, AppError> {
    access::project(&s, user, id, Action::CreateDev).await?;
    let repos = repos_of(&s, id).await?;
    if repos.is_empty() {
        return Err(AppError::BadRequest("primero enlaza un repositorio".into()));
    }
    let mut found: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in &repos {
        let heads = github::branches(&r.repo_url, r.token.as_deref())
            .await
            .map_err(AppError::BadRequest)?;
        let short = r
            .repo_url
            .trim_end_matches(".git")
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_string();
        for name in heads.into_keys().filter(|n| valid_branch(n)) {
            found.entry(name).or_default().push(short.clone());
        }
    }
    Ok(Json(
        found
            .into_iter()
            .map(|(name, repos)| json!({ "name": name, "repos": repos }))
            .collect(),
    ))
}

/// A new development branch gets its own database with the repo modules installed, once the code
/// is there. Its password is random: the way in is CONNECT.
async fn development_database(st: AppState, mut env: instance::Model, deploy_id: Option<Uuid>) {
    if let Some(id) = deploy_id {
        loop {
            tokio::time::sleep(Duration::from_secs(3)).await;
            match deployment::Entity::find_by_id(id).one(&st.db).await {
                Ok(Some(d)) if d.status == "running" => continue,
                Ok(Some(d)) if d.status == "success" => break,
                _ => return,
            }
        }
    }
    let Ok(Some(owner)) = user::Entity::find_by_id(env.user_id).one(&st.db).await else {
        return;
    };
    env.status = "running".into();
    let name = env.name.clone();
    let request = NewDatabase {
        email: owner.email,
        password: random_secret(),
        lang: None,
    };
    if let Err(e) = start_database_job(&st, env, request).await {
        log::warn!("entorno {name}: no se pudo crear la base de datos: {e:?}");
    }
}

fn branch_slug(branch: &str) -> String {
    let mut out = String::new();
    for c in branch.to_lowercase().chars() {
        let c = if c.is_ascii_alphanumeric() { c } else { '-' };
        if c == '-' && out.ends_with('-') {
            continue;
        }
        out.push(c);
    }
    out.trim_matches('-').to_string()
}

async fn free_env_name(s: &AppState, project: &str, branch: &str) -> Result<String, AppError> {
    let slug = branch_slug(branch);
    let mut name: String = format!("{project}-{slug}").chars().take(32).collect();
    name = name.trim_end_matches('-').to_string();
    for _ in 0..5 {
        let taken = instance::Entity::find()
            .filter(instance::Column::Name.eq(&name))
            .one(&s.db)
            .await?
            .is_some()
            || project::Entity::find()
                .filter(project::Column::Name.eq(&name))
                .one(&s.db)
                .await?
                .is_some();
        if !taken && valid_name(&name) {
            return Ok(name);
        }
        let suffix: String = random_secret().to_lowercase().chars().take(4).collect();
        let base: String = format!("{project}-{slug}").chars().take(27).collect();
        name = format!("{}-{suffix}", base.trim_end_matches('-'));
    }
    Err(AppError::Conflict(
        "no se pudo generar un nombre libre para el entorno".into(),
    ))
}

#[derive(Deserialize)]
pub struct NewEnvironment {
    pub branch: String,
    /// staging | development
    pub stage: String,
}

pub async fn create_environment(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
    Json(req): Json<NewEnvironment>,
) -> Result<Json<instance::Model>, AppError> {
    let needed = if req.stage == "staging" {
        Action::Manage
    } else {
        Action::CreateDev
    };
    let (proj, _) = access::project(&s, user, id, needed).await?;
    if !["staging", "development"].contains(&req.stage.as_str()) {
        return Err(AppError::BadRequest("stage debe ser staging o development".into()));
    }
    let branch = req.branch.trim().to_string();
    if !valid_branch(&branch) || branch_slug(&branch).is_empty() {
        return Err(AppError::BadRequest("branch invalida".into()));
    }
    let envs = envs_of(&s, id).await?;
    if envs.iter().any(|e| e.branch == branch) {
        return Err(AppError::Conflict("ya hay un entorno para esa rama".into()));
    }
    let repos = repos_of(&s, id).await?;
    if !repos.is_empty() {
        let heads = branches::heads_of(&repos).await.map_err(AppError::BadRequest)?;
        if !heads.iter().any(|h| h.contains_key(&branch)) {
            return Err(AppError::BadRequest(format!(
                "la rama '{branch}' no existe en tus repositorios; creala en GitHub y vuelve a intentarlo"
            )));
        }
    }
    let source = if req.stage == "staging" {
        let prod = envs
            .iter()
            .find(|e| e.stage == "production" && e.status == "running")
            .ok_or_else(|| AppError::BadRequest("staging necesita un entorno de produccion activo".into()))?;
        Some(prod.clone())
    } else {
        None
    };

    let name = free_env_name(&s, &proj.name, &branch).await?;
    let env = instance::ActiveModel {
        quick_update: Set(false),
        id: Set(Uuid::new_v4()),
        user_id: Set(proj.user_id),
        project_id: Set(proj.id),
        stage: Set(req.stage),
        branch: Set(branch),
        url: Set(s.config.environment_url(&name)),
        name: Set(name),
        odoo_version: Set(proj.odoo_version.clone()),
        status: Set("provisioning".into()),
        db_password: Set(random_secret()),
        admin_password: Set(random_secret()),
        created_at: Set(chrono::Utc::now()),
        created_by: Set(Some(user)),
    }
    .insert(&s.db)
    .await?;

    tokio::spawn(provision_task(s.clone(), env.clone(), source));
    let detail = format!("creo el entorno de {} ({})", env.branch, env.stage);
    crate::activity::record(&s, id, Some(&env), Some(user), "env_created", detail).await;
    Ok(Json(env))
}

fn copied_dbs(log: &str) -> Vec<String> {
    log.lines()
        .rev()
        .find_map(|l| l.strip_prefix("COPY_OK "))
        .map(|rest| {
            rest.split_whitespace()
                .filter(|d| {
                    d.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
                })
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

async fn open_job(st: &AppState, env: &instance::Model, trigger: &str) -> Option<Uuid> {
    let id = Uuid::new_v4();
    let row = deployment::ActiveModel {
        id: Set(id),
        instance_id: Set(env.id),
        repo_id: Set(None),
        trigger: Set(trigger.into()),
        status: Set("running".into()),
        commit_sha: Set(None),
        commit_message: Set(None),
        commit_author: Set(None),
        log: Set(String::new()),
        created_at: Set(chrono::Utc::now()),
        finished_at: Set(None),
    };
    row.insert(&st.db).await.ok().map(|_| id)
}

async fn close_job(st: &AppState, job: Option<Uuid>, instance_id: Uuid, ok: bool, log: String) {
    let Some(id) = job else { return };
    crate::reports::save(&st.db, id, instance_id, &log).await;
    let n = log.chars().count();
    let log = if n > 8000 {
        log.chars().skip(n - 8000).collect()
    } else {
        log
    };
    let done = deployment::ActiveModel {
        id: Set(id),
        status: Set(if ok { "success" } else { "failed" }.into()),
        log: Set(log),
        finished_at: Set(Some(chrono::Utc::now())),
        ..Default::default()
    };
    if let Err(e) = done.update(&st.db).await {
        log::error!("no se pudo guardar el trabajo {id}: {e}");
    }
}

async fn set_env_status(st: &AppState, id: Uuid, status: &str) {
    let m = instance::ActiveModel {
        id: Set(id),
        status: Set(status.into()),
        ..Default::default()
    };
    if let Err(e) = m.update(&st.db).await {
        log::error!("entorno {id}: {e}");
    }
}

/// Copies production's databases into a staging environment and neutralizes them.
async fn copy_and_neutralize(
    st: &AppState,
    src: &instance::Model,
    env: &instance::Model,
    log: &mut String,
) -> Result<(), String> {
    log.push_str("copiando las bases de datos de produccion...\n");
    let (code, out) = st
        .orchestrator
        .copy_environment(&src.name, &env.name, &src.db_password, &env.db_password)
        .await
        .map_err(|e| format!("error de docker en la copia: {e}"))?;
    log.push_str(&out);
    if code != 0 {
        return Err(format!("la copia termino con codigo {code}"));
    }
    let dbs = copied_dbs(&out);
    log.push_str("\nneutralizando las bases copiadas (sin correos salientes ni acciones programadas)...\n");
    let (code, out) = st
        .orchestrator
        .neutralize(&env.name, &env.odoo_version, &env.db_password, &dbs)
        .await
        .map_err(|e| format!("error de docker al neutralizar: {e}"))?;
    log.push_str(&out);
    if code != 0 {
        return Err(format!("odoo neutralize termino con codigo {code}"));
    }
    Ok(())
}

async fn provision_task(st: AppState, env: instance::Model, source: Option<instance::Model>) {
    let job = open_job(&st, &env, "provision").await;
    let mut log = String::from("creando contenedores...\n");

    let result: Result<(), String> = async {
        st.orchestrator
            .create_instance(
                &env.name,
                &env.odoo_version,
                &env.db_password,
                &env.admin_password,
                &panel_secret(&st, env.id),
                env.project_id,
            )
            .await
            .map_err(|e| format!("error creando contenedores: {e}"))?;
        if let Some(src) = &source {
            copy_and_neutralize(&st, src, &env, &mut log).await?;
        }
        Ok(())
    }
    .await;

    match result {
        Ok(()) => {
            set_env_status(&st, env.id, "running").await;
            log.push_str("\nentorno listo\n");
            close_job(&st, job, env.id, true, log).await;
            // Bring the project's code in; this restarts Odoo so it also picks up copied databases.
            let repos = repos_of(&st, env.project_id).await.unwrap_or_default();
            let mut deploy_id = None;
            if !repos.is_empty() {
                match start_deploy(&st, &env, repos, "provision").await {
                    Ok(d) => deploy_id = Some(d.id),
                    Err(e) => {
                        log::warn!("entorno {}: no se pudo desplegar el codigo: {e:?}", env.name);
                        return;
                    }
                }
            }
            if env.stage == "development" {
                development_database(st, env, deploy_id).await;
            }
        }
        Err(e) => {
            log.push_str(&format!("\nERROR: {e}\n"));
            st.orchestrator.delete_instance(&env.name).await.ok();
            set_env_status(&st, env.id, "failed").await;
            close_job(&st, job, env.id, false, log).await;
        }
    }
}

pub async fn refresh_environment(
    State(s): State<AppState>,
    AuthUser(user): AuthUser,
    Path(id): Path<Uuid>,
) -> Result<Json<Value>, AppError> {
    let env = access::env(&s, user, id, Action::Develop).await?;
    if env.stage != "staging" {
        return Err(AppError::BadRequest(
            "solo un entorno de staging se puede refrescar desde produccion".into(),
        ));
    }
    if env.status != "running" {
        return Err(AppError::Conflict(format!(
            "el entorno esta en estado '{}'",
            env.status
        )));
    }
    ensure_idle(&s, &env).await?;
    let src = instance::Entity::find()
        .filter(instance::Column::ProjectId.eq(env.project_id))
        .filter(instance::Column::Stage.eq("production"))
        .one(&s.db)
        .await?
        .ok_or_else(|| AppError::BadRequest("el proyecto no tiene produccion".into()))?;

    set_env_status(&s, env.id, "provisioning").await;
    let st = s.clone();
    tokio::spawn(async move {
        let job = open_job(&st, &env, "refresh").await;
        let mut log = String::from("deteniendo Odoo...\n");
        st.orchestrator.stop_odoo(&env.name).await.ok();
        let result = copy_and_neutralize(&st, &src, &env, &mut log).await;
        if let Err(e) = st.orchestrator.start_odoo(&env.name).await {
            log.push_str(&format!("\nno se pudo iniciar Odoo: {e}\n"));
        }
        let ok = result.is_ok();
        match result {
            Ok(()) => log.push_str("\nstaging actualizado con los datos de produccion\n"),
            Err(e) => log.push_str(&format!("\nERROR: {e}\n")),
        }
        set_env_status(&st, env.id, "running").await;
        close_job(&st, job, env.id, ok, log).await;
    });
    Ok(Json(json!({ "refreshing": true })))
}
