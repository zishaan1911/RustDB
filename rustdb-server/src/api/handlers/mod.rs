pub mod admin;
pub mod health;
pub mod metrics;
pub mod models;
pub mod query;
pub mod schema;
pub mod transaction;

use crate::api::dto::error::ApiError;
use crate::error::{DbError, DbResult};

/// Database calls block on disk I/O and a mutex, so they run off the async workers.
pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> DbResult<T> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ApiError(DbError::Internal(format!("task failed: {e}"))))?
        .map_err(ApiError)
}

/// A transaction id from a URL segment or header.
pub(crate) fn parse_txn(s: &str) -> DbResult<u64> {
    s.trim().parse().map_err(|_| DbError::Syntax(format!("invalid transaction id: {s:?}")))
}
