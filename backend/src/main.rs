use axum::{
    routing::{get, post},
    Router,
};
use log::info;
use sea_orm::DatabaseConnection;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tower_http::trace::TraceLayer;
use uuid::Uuid;

mod access;
mod activity;
mod auth;
mod backups;
mod branches;
mod builds;
mod config;
mod db;
mod docker;
mod error;
mod github;
mod handlers;
mod harden;
mod idle;
mod mail;
mod models;
mod offsite;
mod reports;
mod ssh;
mod tools;
mod watcher;

use config::Config;
use docker::Orchestrator;

/// Ticket -> (what it opens, who asked for it, when).
type Tickets = HashMap<String, (Uuid, Uuid, std::time::Instant)>;

#[derive(Clone)]
pub struct AppState {
    pub db: DatabaseConnection,
    pub config: Config,
    pub orchestrator: Orchestrator,
    locks: Arc<Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>>,
    /// Single-use tickets: what they open (shell: environment id; download: backup id), who asked
    /// for them and when. Access is checked again when one is used.
    pub tickets: Arc<Mutex<Tickets>>,
}

impl AppState {
    pub fn instance_lock(&self, id: Uuid) -> Arc<tokio::sync::Mutex<()>> {
        self.locks.lock().unwrap().entry(id).or_default().clone()
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    dotenv::dotenv().ok();
    env_logger::init();

    let config = Config::from_env();

    // `create-user <email> [--only-first]`, with the password on stdin.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("create-user") {
        let email = args.get(1).ok_or_else(|| anyhow::anyhow!("uso: create-user <email>"))?;
        let mut password = String::new();
        std::io::stdin().read_line(&mut password)?;
        let db = db::connect(&config).await?;
        let only_first = args.iter().any(|a| a == "--only-first");
        let done = handlers::auth::create_user(&db, email, password.trim_end_matches(['\r', '\n']), only_first)
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        println!("{done}");
        return Ok(());
    }

    config.check()?;
    let db = db::init(&config).await?;
    let orchestrator = Orchestrator::connect(config.clone())?;
    let addr = config.server_addr.clone();
    let state = AppState {
        db,
        config,
        orchestrator,
        locks: Default::default(),
        tickets: Default::default(),
    };

    tokio::spawn(watcher::run(state.clone()));
    tokio::spawn(backups::run(state.clone()));
    tokio::spawn(idle::run(state.clone()));
    tokio::spawn(harden::run(state.clone()));
    tokio::spawn(ssh::run(state.clone()));

    let app = Router::new()
        .route("/health", get(handlers::health))
        .route("/instances/:id/backups", get(backups::list).post(backups::create))
        .route(
            "/instances/:id/idle-stop",
            get(idle::get_setting).put(idle::set_setting),
        )
        .route(
            "/instances/:id/backup-schedule",
            get(backups::get_schedule).put(backups::set_schedule),
        )
        .route(
            "/instances/:id/backups/:backup_id",
            axum::routing::delete(backups::delete),
        )
        .route("/instances/:id/backups/:backup_id/restore", post(backups::restore))
        .route("/instances/:id/backups/:backup_id/upload", post(offsite::upload_now))
        .route(
            "/instances/:id/backups/:backup_id/download",
            get(offsite::download).post(offsite::download_ticket),
        )
        .route(
            "/projects/:id/storage",
            get(offsite::get_storage)
                .put(offsite::put_storage)
                .delete(offsite::delete_storage),
        )
        .route("/instances/:id/ssh", get(ssh::api::get).delete(ssh::api::disable))
        .route("/instances/:id/ssh/key", post(ssh::api::make_key))
        .route("/instances/:id/ssh/ips", axum::routing::put(ssh::api::set_ips))
        .route("/instances/:id/stats", get(tools::stats))
        .route("/instances/:id/shell", post(tools::shell_ticket))
        .route("/instances/:id/shell/ws", get(tools::shell))
        .route("/instances/:id/files", get(tools::files))
        .route("/instances/:id/file", get(tools::read_file).put(tools::write_file))
        .route("/instances/:id/apply", post(tools::apply))
        .route("/instances/:id/git", get(tools::git_changes))
        .route("/instances/:id/git/commit", post(tools::git_commit))
        .route("/instances/:id/upgrade-test", post(tools::upgrade_test))
        .route("/instances/:id/report/:job_id", get(reports::report))
        .route(
            "/projects/:id/branches",
            get(handlers::projects::list_branches).post(handlers::flow::create_branch),
        )
        .route("/projects/:id/activity", get(activity::list))
        .route("/instances/:id/merge", post(handlers::flow::merge))
        .route("/auth/register", post(handlers::auth::register))
        .route("/auth/me", get(handlers::auth::me))
        .route(
            "/projects/:id/members",
            get(handlers::team::list_members).post(handlers::team::add_member),
        )
        .route(
            "/projects/:id/members/:user_id",
            axum::routing::put(handlers::team::change_role).delete(handlers::team::remove_member),
        )
        .route("/projects/:id/invites", post(handlers::team::create_invite))
        .route("/projects/:id/invites/email", post(handlers::team::invite_by_email))
        .route("/instances/:id/history", get(handlers::history::history))
        .route("/smtp", get(mail::get_settings).put(mail::put_settings))
        .route("/smtp/test", post(mail::send_test))
        .route(
            "/projects/:id/invites/:invite_id",
            axum::routing::delete(handlers::team::revoke_invite),
        )
        .route("/invites/:token", get(handlers::team::show_invite))
        .route("/invites/:token/join", post(handlers::team::accept_new))
        .route("/invites/:token/accept", post(handlers::team::accept_existing))
        .route("/users", get(handlers::team::list_users))
        .route("/users/:id/disabled", axum::routing::put(handlers::team::set_disabled))
        .route("/auth/login", post(handlers::auth::login))
        .route("/auth/forgot", post(handlers::auth::forgot))
        .route("/auth/reset", post(handlers::auth::reset))
        .route("/auth/password", axum::routing::put(handlers::auth::change_password))
        .route(
            "/projects",
            get(handlers::projects::list_projects).post(handlers::projects::create_project),
        )
        .route(
            "/projects/:id",
            get(handlers::projects::get_project).delete(handlers::projects::delete_project),
        )
        .route(
            "/projects/:id/environments",
            post(handlers::projects::create_environment),
        )
        .route("/projects/:id/builds", get(handlers::projects::list_project_builds))
        .route(
            "/projects/:id/repos",
            get(handlers::repo::list_repos).post(handlers::repo::add_repo),
        )
        .route(
            "/projects/:id/repos/:repo_id",
            axum::routing::put(handlers::repo::update_repo).delete(handlers::repo::delete_repo),
        )
        .route("/projects/:id/repos/:repo_id/test", post(handlers::repo::test_repo))
        .route(
            "/instances/:id",
            get(handlers::instances::get).delete(handlers::instances::delete),
        )
        .route("/instances/:id/database", post(handlers::instances::create_database))
        .route("/instances/:id/modules", post(handlers::instances::add_modules))
        .route("/instances/:id/mode", axum::routing::put(handlers::instances::set_mode))
        .route("/instances/:id/connect", post(handlers::instances::connect))
        .route("/instances/:id/start", post(handlers::instances::start))
        .route("/instances/:id/stop", post(handlers::instances::stop))
        .route("/instances/:id/logs", get(handlers::instances::logs))
        .route("/instances/:id/refresh", post(handlers::projects::refresh_environment))
        .route(
            "/instances/:id/builds",
            get(builds::list_builds).post(builds::create_build),
        )
        .route("/instances/:id/deploy", post(handlers::repo::deploy))
        .route("/instances/:id/deployments", get(handlers::repo::deployments))
        .route("/webhooks/github/:id", post(handlers::repo::github_webhook))
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    info!("listening on {addr}");
    axum::serve(listener, app).await?;
    Ok(())
}
