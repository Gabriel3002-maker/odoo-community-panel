use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "repos")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub project_id: Uuid,
    pub repo_url: String,
    pub branch: String,
    pub token: Option<String>,
    pub webhook_secret: String,
    pub run_tests: bool,
    /// Folder of the repo that holds its modules (apps/odoo/addons); None looks everywhere.
    pub addons_dir: Option<String>,
    /// When GitHub last called the repository's webhook, and with which event.
    pub hook_at: Option<DateTimeUtc>,
    pub hook_event: Option<String>,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
