use sea_orm::entity::prelude::*;
use serde::Serialize;

/// Databases and filestore of an environment at one moment; the files live in the backups volume.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize)]
#[sea_orm(table_name = "backups")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub instance_id: Uuid,
    /// manual | daily | pre_restore
    pub kind: String,
    /// running | success | failed
    pub status: String,
    pub size_kb: i64,
    pub detail: String,
    pub created_at: DateTimeUtc,
    /// Folder of the cloud copy; empty when there is none.
    pub remote: String,
    /// "" | uploading | done | failed
    pub remote_status: String,
    pub remote_detail: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
