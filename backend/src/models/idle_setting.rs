use sea_orm::entity::prelude::*;
use serde::Serialize;

/// Hours without use after which a development or staging environment is switched off; 0 means
/// never. An environment without a row uses the server's default (`IDLE_STOP_HOURS`).
#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize)]
#[sea_orm(table_name = "idle_settings")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub instance_id: Uuid,
    pub hours: i32,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
