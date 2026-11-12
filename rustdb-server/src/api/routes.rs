use std::sync::Arc;

use axum::extract::DefaultBodyLimit;
use axum::middleware::from_fn_with_state;
use axum::routing::{get, post};
use axum::Router;

use crate::api::handlers::{health::health, query::query};
use crate::catalog::api_keys::FileKeyStore;
use crate::executor::Database;
use crate::security::auth::middleware::require_auth;

/// `POST /query` (raw SQL text body) and `GET /health`.
/// `Some(keys)`: `/query` requires a valid API key (`/health` never does). `None`: open.
pub fn router(db: Arc<Database>, keys: Option<Arc<FileKeyStore>>) -> Router {
    let mut query_routes = Router::new().route("/query", post(query));
    if let Some(keys) = keys {
        query_routes = query_routes.route_layer(from_fn_with_state(keys, require_auth));
    }
    query_routes
        .route("/health", get(health))
        .layer(DefaultBodyLimit::max(1 << 20))
        .with_state(db)
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;

    use crate::api::dto::error::{error_body, status_for};
    use crate::error::DbError;

    #[test]
    fn status_and_code_mapping() {
        let cases = [
            (DbError::Syntax("x".into()), StatusCode::BAD_REQUEST, "SYNTAX_ERROR"),
            (DbError::Unsupported("x".into()), StatusCode::BAD_REQUEST, "UNSUPPORTED"),
            (DbError::ColumnNotFound("x".into()), StatusCode::BAD_REQUEST, "COLUMN_NOT_FOUND"),
            (DbError::TypeMismatch("x".into()), StatusCode::BAD_REQUEST, "TYPE_MISMATCH"),
            (DbError::RowTooLarge(9), StatusCode::BAD_REQUEST, "ROW_TOO_LARGE"),
            (DbError::TableNotFound("x".into()), StatusCode::NOT_FOUND, "TABLE_NOT_FOUND"),
            (DbError::TableExists("x".into()), StatusCode::CONFLICT, "TABLE_EXISTS"),
            (DbError::WriteConflict("x".into()), StatusCode::CONFLICT, "WRITE_CONFLICT"),
            (DbError::Storage("x".into()), StatusCode::INTERNAL_SERVER_ERROR, "STORAGE_ERROR"),
            (DbError::Internal("x".into()), StatusCode::INTERNAL_SERVER_ERROR, "INTERNAL_ERROR"),
        ];
        for (err, status, code) in cases {
            assert_eq!(status_for(&err), status, "{code}");
            assert_eq!(error_body(&err).error.code, code);
        }
    }

    #[test]
    fn error_body_json_shape() {
        let e = DbError::TableNotFound("t".into());
        let v = serde_json::to_value(error_body(&e)).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"error": {"code": "TABLE_NOT_FOUND", "message": "table not found: t"}})
        );
    }
}
