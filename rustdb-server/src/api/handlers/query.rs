use std::sync::Arc;

use axum::extract::State;
use axum::{Extension, Json};

use crate::api::dto::error::ApiError;
use crate::api::dto::response::QueryResponse;
use crate::error::DbError;
use crate::executor::Database;
use crate::security::auth::api_key::ApiRole;
use crate::security::auth::verification::AuthContext;
use crate::sql::{parse, Statement};

/// Body is raw SQL text. `Database::execute` blocks on disk I/O, so it runs off the async workers.
/// A read-only key may only run SELECTs; a parse error falls through so execution reports it.
pub async fn query(
    State(db): State<Arc<Database>>,
    auth: Option<Extension<AuthContext>>,
    sql: String,
) -> Result<Json<QueryResponse>, ApiError> {
    if let Some(Extension(ctx)) = auth {
        if ctx.role == ApiRole::ReadOnly {
            if let Ok(stmts) = parse(&sql) {
                if stmts.iter().any(|s| !matches!(s, Statement::Select(_))) {
                    return Err(ApiError(DbError::Forbidden(
                        "read-only key may only run SELECT".into(),
                    )));
                }
            }
        }
    }
    let results = tokio::task::spawn_blocking(move || db.execute(&sql))
        .await
        .map_err(|e| ApiError(DbError::Internal(format!("query task failed: {e}"))))?
        .map_err(ApiError)?;
    Ok(Json(QueryResponse { results }))
}
