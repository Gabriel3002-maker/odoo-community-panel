use sea_orm::entity::prelude::*;
use serde::Serialize;

/// Cloud storage of a project. The credentials are not here: they live in the rclone volume.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize)]
#[sea_orm(table_name = "storages")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub project_id: Uuid,
    /// rclone type of the service (see `offsite::SERVICES`).
    pub kind: String,
    pub folder: String,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
