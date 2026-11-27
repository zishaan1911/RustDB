use std::sync::Arc;

use axum::extract::State;
use axum::http::header::CONTENT_TYPE;
use axum::response::IntoResponse;
use axum::Extension;

use crate::api::dto::error::ApiError;
use crate::api::handlers::blocking;
use crate::api::middleware::auth::require;
use crate::executor::Database;
use crate::observability::metrics;
use crate::security::auth::rbac::Permission;
use crate::security::auth::verification::AuthContext;

pub async fn metrics(
    State(db): State<Arc<Database>>,
    auth: Option<Extension<AuthContext>>,
) -> Result<impl IntoResponse, ApiError> {
    require(&auth, Permission::Read)?;
    let body = blocking(move || Ok(metrics::render(&db.stats()?))).await?;
    Ok(([(CONTENT_TYPE, "text/plain; version=0.0.4")], body))
}
