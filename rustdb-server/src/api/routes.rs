use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::DefaultBodyLimit;
use axum::http::{Method, Request, StatusCode};
use axum::middleware::{from_fn, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde_json::json;
use tower::ServiceExt;
use tower_http::services::{ServeDir, ServeFile};

use crate::api::handlers::query::SlowQueryMs;
use crate::api::handlers::{admin, health::health, metrics::metrics, models::models, query::query, schema::tables, transaction};
use crate::api::middleware::request_id::request_id;
use crate::catalog::api_keys::FileKeyStore;
use crate::executor::Database;
use crate::security::auth::middleware::require_auth;

/// Every route of the HTTP contract (.agents/http-api.md).
/// `Some(keys)`: every route but `/health` and the UI files requires a valid API key.
/// `Some(ui_dir)`: static files are served from it for anything no API route matches.
pub fn router(db: Arc<Database>, keys: Option<Arc<FileKeyStore>>, ui_dir: Option<PathBuf>) -> Router {
    let slow_ms = std::env::var("RUSTDB_SLOW_QUERY_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(1000);

    let mut protected = Router::new()
        .route("/query", post(query))
        .route("/transactions", post(transaction::begin))
        .route("/transactions/:id/commit", post(transaction::commit))
        .route("/transactions/:id/rollback", post(transaction::rollback))
        .route("/tables", get(tables))
        .route("/models", get(models))
        .route("/metrics", get(metrics))
        .route("/admin/checkpoint", post(admin::checkpoint))
        .route("/admin/vacuum", post(admin::vacuum))
        .route("/admin/backup", post(admin::backup));
    if let Some(keys) = keys {
        protected = protected.route_layer(from_fn_with_state(keys, require_auth));
    }

    let app = Router::new().route("/health", get(health)).merge(protected);
    let app = match ui_dir {
        None => app.fallback(not_found),
        Some(dir) => {
            let ui = ServeDir::new(&dir).fallback(ServeFile::new(dir.join("index.html")));
            app.fallback(move |req: Request<Body>| {
                let ui = ui.clone();
                async move {
                    if matches!(*req.method(), Method::GET | Method::HEAD) {
                        ui.oneshot(req).await.into_response()
                    } else {
                        not_found().await.into_response()
                    }
                }
            })
        }
    };
    app.layer(DefaultBodyLimit::max(1 << 20))
        .layer(Extension(SlowQueryMs(slow_ms)))
        .layer(from_fn(request_id))
        .with_state(db)
}

async fn not_found() -> Response {
    let body = json!({"error": {"code": "NOT_FOUND", "message": "no such route"}});
    (StatusCode::NOT_FOUND, Json(body)).into_response()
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
