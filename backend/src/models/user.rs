use sea_orm::entity::prelude::*;
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize)]
#[sea_orm(table_name = "users")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    #[sea_orm(unique)]
    pub email: String,
    #[serde(skip)]
    pub password_hash: String,
    pub created_at: DateTimeUtc,
    /// Runs the panel: sees every project and can switch accounts off.
    pub is_admin: bool,
    /// May start projects of their own. People invited to a project may not.
    pub can_create: bool,
    pub disabled: bool,
    /// Sessions signed in before this moment no longer work (set when the password changes).
    #[serde(skip)]
    pub sessions_valid_from: Option<DateTimeUtc>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
