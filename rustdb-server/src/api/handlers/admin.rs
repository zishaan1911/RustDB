use std::sync::Arc;

use axum::extract::State;
use axum::{Extension, Json};
use serde_json::{json, Value};

use crate::api::dto::error::ApiError;
use crate::api::handlers::blocking;
use crate::api::middleware::auth::require;
use crate::executor::engine::BackupReport;
use crate::executor::Database;
use crate::security::auth::rbac::Permission;
use crate::security::auth::verification::AuthContext;

pub async fn checkpoint(
    State(db): State<Arc<Database>>,
    auth: Option<Extension<AuthContext>>,
) -> Result<Json<Value>, ApiError> {
    require(&auth, Permission::Admin)?;
    let done = blocking(move || db.checkpoint()).await?;
    Ok(Json(json!({ "checkpointed": done })))
}

pub async fn vacuum(
    State(db): State<Arc<Database>>,
    auth: Option<Extension<AuthContext>>,
) -> Result<Json<Value>, ApiError> {
    require(&auth, Permission::Admin)?;
    let removed = blocking(move || db.vacuum()).await?;
    Ok(Json(json!({ "removed": removed })))
}

pub async fn backup(
    State(db): State<Arc<Database>>,
    auth: Option<Extension<AuthContext>>,
) -> Result<Json<BackupReport>, ApiError> {
    require(&auth, Permission::Admin)?;
    Ok(Json(blocking(move || db.backup()).await?))
}
