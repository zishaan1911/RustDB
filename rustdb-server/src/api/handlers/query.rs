use std::sync::Arc;

use axum::extract::State;
use axum::Json;

use crate::api::dto::error::ApiError;
use crate::api::dto::response::QueryResponse;
use crate::error::DbError;
use crate::executor::Database;

/// Body is raw SQL text. `Database::execute` blocks on disk I/O, so it runs off the async workers.
pub async fn query(
    State(db): State<Arc<Database>>,
    sql: String,
) -> Result<Json<QueryResponse>, ApiError> {
    let results = tokio::task::spawn_blocking(move || db.execute(&sql))
        .await
        .map_err(|e| ApiError(DbError::Internal(format!("query task failed: {e}"))))?
        .map_err(ApiError)?;
    Ok(Json(QueryResponse { results }))
}
