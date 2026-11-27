use std::sync::Arc;

use axum::extract::State;
use axum::{Extension, Json};
use serde_json::{json, Value};

use crate::api::dto::error::ApiError;
use crate::api::handlers::blocking;
use crate::api::middleware::auth::require;
use crate::executor::Database;
use crate::security::auth::rbac::Permission;
use crate::security::auth::verification::AuthContext;

pub async fn models(
    State(db): State<Arc<Database>>,
    auth: Option<Extension<AuthContext>>,
) -> Result<Json<Value>, ApiError> {
    require(&auth, Permission::Read)?;
    let models = blocking(move || db.models()).await?;
    Ok(Json(json!({ "models": models })))
}
