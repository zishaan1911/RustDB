use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde_json::{json, Value};

use crate::api::dto::error::ApiError;
use crate::api::handlers::{blocking, parse_txn};
use crate::api::middleware::auth::{owner, require};
use crate::executor::Database;
use crate::security::auth::rbac::Permission;
use crate::security::auth::verification::AuthContext;

pub async fn begin(
    State(db): State<Arc<Database>>,
    auth: Option<Extension<AuthContext>>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require(&auth, Permission::Read)?;
    let owner = owner(&auth);
    let id = blocking(move || db.begin(owner.as_deref())).await?;
    Ok((StatusCode::CREATED, Json(json!({ "transaction_id": id }))))
}

pub async fn commit(
    State(db): State<Arc<Database>>,
    auth: Option<Extension<AuthContext>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&auth, Permission::Read)?;
    let (id, owner) = (parse_txn(&id).map_err(ApiError)?, owner(&auth));
    blocking(move || db.commit(id, owner.as_deref())).await?;
    Ok(Json(json!({ "status": "committed" })))
}

pub async fn rollback(
    State(db): State<Arc<Database>>,
    auth: Option<Extension<AuthContext>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    require(&auth, Permission::Read)?;
    let (id, owner) = (parse_txn(&id).map_err(ApiError)?, owner(&auth));
    blocking(move || db.rollback(id, owner.as_deref())).await?;
    Ok(Json(json!({ "status": "rolled_back" })))
}
