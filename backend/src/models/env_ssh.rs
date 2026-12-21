use sea_orm::entity::prelude::*;

/// Who may open an SSH session into an environment's container: one key, and the addresses it may
/// come from. Only the public half of the key is kept.
#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "env_ssh")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub instance_id: Uuid,
    /// OpenSSH text of the public key; empty until one is made.
    #[sea_orm(column_type = "Text")]
    pub public_key: String,
    /// SHA256 fingerprint of that key.
    pub fingerprint: String,
    /// Addresses and ranges, one per line. Empty means nobody may connect.
    #[sea_orm(column_type = "Text")]
    pub allowed_ips: String,
    pub created_by: Option<Uuid>,
    pub updated_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
