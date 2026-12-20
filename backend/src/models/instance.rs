use sea_orm::entity::prelude::*;
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize)]
#[sea_orm(table_name = "instances")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub user_id: Uuid,
    pub project_id: Uuid,
    /// production | staging | development
    pub stage: String,
    pub branch: String,
    /// A push updates the existing database right away, without a test build first.
    pub quick_update: bool,
    #[sea_orm(unique)]
    pub name: String,
    pub odoo_version: String,
    /// provisioning | running | failed (the live container state comes from Docker)
    pub status: String,
    pub url: String,
    #[serde(skip)]
    pub db_password: String,
    #[serde(skip)]
    pub admin_password: String,
    pub created_at: DateTimeUtc,
    /// Who made it; `user_id` stays the project's owner.
    pub created_by: Option<Uuid>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
