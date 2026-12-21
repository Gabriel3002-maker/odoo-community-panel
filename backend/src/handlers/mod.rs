pub mod auth;
pub mod flow;
pub mod history;
pub mod instances;
pub mod projects;
pub mod repo;
pub mod team;

use axum::Json;
use serde_json::json;

pub async fn health() -> Json<serde_json::Value> {
    Json(json!({ "status": "ok", "version": env!("CARGO_PKG_VERSION") }))
}
