use crate::{
    config::Config,
    models::{
        activity, backup, backup_schedule, build, deployment, env_ssh, full_log, idle_setting, instance, invite,
        password_reset, project, project_member, repo, smtp_setting, ssh_host_key, storage, user, watch,
    },
};
use sea_orm::{
    sea_query::{Condition, Expr},
    ColumnTrait, ConnectionTrait, Database, DatabaseConnection, EntityTrait, QueryFilter, Schema,
};

// Older versions keyed repos by instance; they now belong to the project (instance id == project id
// for migrated rows, so existing webhook URLs and ids keep working).
const RENAME_REPO_OWNER: &str = r#"
DO $$
BEGIN
  IF EXISTS (SELECT 1 FROM information_schema.columns WHERE table_name = 'repos' AND column_name = 'instance_id') THEN
    ALTER TABLE repos RENAME COLUMN instance_id TO project_id;
  END IF;
END $$;
"#;

// Phase 2 stored one repo per instance in `repo_links`.
const MIGRATE_REPO_LINKS: &str = r#"
DO $$
BEGIN
  IF to_regclass('public.repo_links') IS NOT NULL THEN
    ALTER TABLE repo_links ADD COLUMN IF NOT EXISTS run_tests boolean NOT NULL DEFAULT false;
    INSERT INTO repos (id, project_id, repo_url, branch, token, webhook_secret, run_tests, created_at)
      SELECT instance_id, instance_id, repo_url, branch, token, webhook_secret, run_tests, created_at
      FROM repo_links
      ON CONFLICT (id) DO NOTHING;
    DROP TABLE repo_links;
  END IF;
END $$;
"#;

/// Only connects: safe to use while the server is running.
pub async fn connect(config: &Config) -> anyhow::Result<DatabaseConnection> {
    Ok(Database::connect(&config.database_url).await?)
}

/// Creates the tables and closes what a restart interrupted. For the server's start only.
pub async fn init(config: &Config) -> anyhow::Result<DatabaseConnection> {
    let db = connect(config).await?;

    let backend = db.get_database_backend();
    let schema = Schema::new(backend);
    let mut tables = [
        schema.create_table_from_entity(user::Entity),
        schema.create_table_from_entity(project::Entity),
        schema.create_table_from_entity(instance::Entity),
        schema.create_table_from_entity(repo::Entity),
        schema.create_table_from_entity(deployment::Entity),
        schema.create_table_from_entity(build::Entity),
        schema.create_table_from_entity(watch::Entity),
        schema.create_table_from_entity(full_log::Entity),
        schema.create_table_from_entity(backup::Entity),
        schema.create_table_from_entity(storage::Entity),
        schema.create_table_from_entity(backup_schedule::Entity),
        schema.create_table_from_entity(idle_setting::Entity),
        schema.create_table_from_entity(project_member::Entity),
        schema.create_table_from_entity(invite::Entity),
        schema.create_table_from_entity(activity::Entity),
        schema.create_table_from_entity(smtp_setting::Entity),
        schema.create_table_from_entity(password_reset::Entity),
        schema.create_table_from_entity(env_ssh::Entity),
        schema.create_table_from_entity(ssh_host_key::Entity),
    ];
    for t in tables.iter_mut() {
        db.execute(backend.build(t.if_not_exists())).await?;
    }

    db.execute_unprepared(RENAME_REPO_OWNER).await?;
    db.execute_unprepared(MIGRATE_REPO_LINKS).await?;

    // Columns added after a table first shipped (create-if-not-exists never alters).
    for sql in [
        "ALTER TABLE deployments ADD COLUMN IF NOT EXISTS repo_id uuid",
        "ALTER TABLE backups ADD COLUMN IF NOT EXISTS remote text NOT NULL DEFAULT ''",
        "ALTER TABLE backups ADD COLUMN IF NOT EXISTS remote_status text NOT NULL DEFAULT ''",
        "ALTER TABLE backups ADD COLUMN IF NOT EXISTS remote_detail text NOT NULL DEFAULT ''",
        "ALTER TABLE builds ADD COLUMN IF NOT EXISTS repo_id uuid",
        "ALTER TABLE instances ADD COLUMN IF NOT EXISTS quick_update boolean NOT NULL DEFAULT false",
        "ALTER TABLE builds ADD COLUMN IF NOT EXISTS commit_message text",
        "ALTER TABLE builds ADD COLUMN IF NOT EXISTS commit_author text",
        "ALTER TABLE deployments ADD COLUMN IF NOT EXISTS commit_message text",
        "ALTER TABLE deployments ADD COLUMN IF NOT EXISTS commit_author text",
        "ALTER TABLE repos ADD COLUMN IF NOT EXISTS addons_dir text",
        "ALTER TABLE repos ADD COLUMN IF NOT EXISTS hook_at timestamptz",
        "ALTER TABLE repos ADD COLUMN IF NOT EXISTS hook_event text",
        "ALTER TABLE instances ADD COLUMN IF NOT EXISTS project_id uuid",
        "ALTER TABLE instances ADD COLUMN IF NOT EXISTS stage text NOT NULL DEFAULT 'production'",
        "ALTER TABLE instances ADD COLUMN IF NOT EXISTS branch text NOT NULL DEFAULT 'main'",
        // Every pre-project instance becomes the production environment of its own project.
        "INSERT INTO projects (id, user_id, name, odoo_version, created_at) \
           SELECT id, user_id, name, odoo_version, created_at FROM instances WHERE project_id IS NULL \
           ON CONFLICT (id) DO NOTHING",
        "UPDATE instances i SET branch = COALESCE(\
           (SELECT r.branch FROM repos r WHERE r.project_id = i.id ORDER BY r.created_at LIMIT 1), 'main') \
           WHERE i.project_id IS NULL",
        "UPDATE instances SET project_id = id WHERE project_id IS NULL",
        "ALTER TABLE users ADD COLUMN IF NOT EXISTS is_admin boolean NOT NULL DEFAULT false",
        "ALTER TABLE users ADD COLUMN IF NOT EXISTS can_create boolean NOT NULL DEFAULT true",
        "ALTER TABLE users ADD COLUMN IF NOT EXISTS disabled boolean NOT NULL DEFAULT false",
        "ALTER TABLE users ADD COLUMN IF NOT EXISTS sessions_valid_from timestamptz",
        "ALTER TABLE instances ADD COLUMN IF NOT EXISTS created_by uuid",
        // The panel's first account runs it; whoever made a project leads it.
        "UPDATE users SET is_admin = true WHERE id = (SELECT id FROM users ORDER BY created_at LIMIT 1) \
           AND NOT EXISTS (SELECT 1 FROM users WHERE is_admin)",
        "INSERT INTO project_members (project_id, user_id, role, created_at) \
           SELECT id, user_id, 'lead', now() FROM projects ON CONFLICT DO NOTHING",
    ] {
        db.execute_unprepared(sql).await?;
    }

    // A restart kills in-flight tasks; don't leave them running/queued/provisioning forever.
    deployment::Entity::update_many()
        .col_expr(deployment::Column::Status, Expr::value("failed"))
        .col_expr(
            deployment::Column::Log,
            Expr::value("interrumpido por reinicio del servidor"),
        )
        .filter(deployment::Column::Status.eq("running"))
        .exec(&db)
        .await?;
    build::Entity::update_many()
        .col_expr(build::Column::Status, Expr::value("failed"))
        .col_expr(
            build::Column::Summary,
            Expr::value("interrumpido por reinicio del servidor"),
        )
        .filter(
            Condition::any()
                .add(build::Column::Status.eq("running"))
                .add(build::Column::Status.eq("queued")),
        )
        .exec(&db)
        .await?;
    instance::Entity::update_many()
        .col_expr(instance::Column::Status, Expr::value("failed"))
        .filter(instance::Column::Status.eq("provisioning"))
        .exec(&db)
        .await?;

    db.execute_unprepared("UPDATE backups SET status = 'failed', detail = 'interrumpido por un reinicio del panel' WHERE status = 'running'")
        .await?;
    db.execute_unprepared("UPDATE backups SET remote_status = 'failed', remote_detail = 'interrumpido por un reinicio del panel' WHERE remote_status = 'uploading'")
        .await?;
    Ok(db)
}
