use sea_orm::entity::prelude::*;
use serde::Serialize;

/// Who did what in a project: deploys, merges, backups, shells and the like.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize)]
#[sea_orm(table_name = "activity")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    pub project_id: Uuid,
    pub instance_id: Option<Uuid>,
    /// The account that did it, if it was someone (a push is not).
    pub user_id: Option<Uuid>,
    /// Kept as text so the entry still reads right after the account or environment is gone.
    pub actor: String,
    pub env_name: Option<String>,
    /// deploy | merge | branch | backup | restore | shell | env_created | env_deleted
    pub action: String,
    pub detail: String,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
