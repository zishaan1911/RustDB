use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use rustdb_server::api::router;
use rustdb_server::catalog::api_keys::FileKeyStore;
use rustdb_server::executor::Database;
use rustdb_server::security::auth::api_key::{generate_api_key, ApiRole};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn send(app: &axum::Router, method: &str, uri: &str, headers: &[(&str, &str)], body: &str) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut req = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let res = app.clone().oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    (status, headers, hyper::body::to_bytes(res.into_body()).await.unwrap().to_vec())
}

async fn call(app: &axum::Router, method: &str, uri: &str, headers: &[(&str, &str)], body: &str) -> (StatusCode, Value) {
    let (s, _, bytes) = send(app, method, uri, headers, body).await;
    (s, serde_json::from_slice(&bytes).unwrap())
}

fn open() -> (tempfile::TempDir, axum::Router) {
    let dir = tempfile::tempdir().unwrap();
    let app = router(Arc::new(Database::open(dir.path()).unwrap()), None, None);
    (dir, app)
}

async fn rows(app: &axum::Router, sql: &str) -> Value {
    let (s, body) = call(app, "POST", "/query", &[], sql).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    body["results"][0]["rows"].clone()
}

async fn begin(app: &axum::Router) -> String {
    let (s, body) = call(app, "POST", "/transactions", &[], "").await;
    assert_eq!(s, StatusCode::CREATED);
    body["transaction_id"].as_u64().unwrap().to_string()
}

#[tokio::test]
async fn transaction_lifecycle() {
    let (_dir, app) = open();
    rows(&app, "CREATE TABLE t (id INT)").await;

    let txn = begin(&app).await;
    let h = [("X-Transaction-Id", txn.as_str())];
    let (s, _) = call(&app, "POST", "/query", &h, "INSERT INTO t VALUES (1)").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(rows(&app, "SELECT id FROM t").await, json!([]));
    let (s, body) = call(&app, "POST", &format!("/transactions/{txn}/commit"), &[], "").await;
    assert_eq!((s, body), (StatusCode::OK, json!({"status": "committed"})));
    assert_eq!(rows(&app, "SELECT id FROM t").await, json!([[1]]));

    let txn = begin(&app).await;
    let h = [("X-Transaction-Id", txn.as_str())];
    call(&app, "POST", "/query", &h, "INSERT INTO t VALUES (2)").await;
    let (s, body) = call(&app, "POST", &format!("/transactions/{txn}/rollback"), &[], "").await;
    assert_eq!((s, body), (StatusCode::OK, json!({"status": "rolled_back"})));
    assert_eq!(rows(&app, "SELECT id FROM t").await, json!([[1]]));

    // A failed statement ends the transaction.
    let txn = begin(&app).await;
    let h = [("X-Transaction-Id", txn.as_str())];
    let (s, body) = call(&app, "POST", "/query", &h, "SELECT * FROM missing").await;
    assert_eq!((s, &body["error"]["code"]), (StatusCode::NOT_FOUND, &json!("TABLE_NOT_FOUND")));
    let (s, body) = call(&app, "POST", "/query", &h, "SELECT id FROM t").await;
    assert_eq!((s, &body["error"]["code"]), (StatusCode::NOT_FOUND, &json!("TRANSACTION_NOT_FOUND")));
    let (s, _) = call(&app, "POST", &format!("/transactions/{txn}/commit"), &[], "").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn garbage_transaction_header_is_a_syntax_error() {
    let (_dir, app) = open();
    let (s, body) = call(&app, "POST", "/query", &[("X-Transaction-Id", "abc")], "SELECT 1").await;
    assert_eq!((s, &body["error"]["code"]), (StatusCode::BAD_REQUEST, &json!("SYNTAX_ERROR")));
}

#[tokio::test]
async fn tables_and_models_shapes() {
    let (_dir, app) = open();
    rows(&app, "CREATE TABLE t (id INT NOT NULL, name TEXT)").await;
    rows(&app, "CREATE INDEX t_id ON t (id)").await;
    let (s, body) = call(&app, "GET", "/tables", &[], "").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        body,
        json!({"tables": [{
            "name": "t",
            "columns": [
                {"name": "id", "data_type": "Int", "nullable": false},
                {"name": "name", "data_type": "Text", "nullable": true}
            ],
            "indexes": [{"name": "t_id", "column": "id"}]
        }]})
    );

    let (s, body) = call(&app, "GET", "/models", &[], "").await;
    assert_eq!((s, body), (StatusCode::OK, json!({"models": []})));

    rows(&app, "CREATE TABLE pts (x FLOAT, y FLOAT)").await;
    rows(&app, "INSERT INTO pts VALUES (1.0, 2.0), (2.0, 4.0), (3.0, 6.0)").await;
    rows(&app, "TRAIN MODEL m USING linear_regression FROM pts FEATURES (x) TARGET y").await;
    let (s, body) = call(&app, "GET", "/models", &[], "").await;
    assert_eq!(s, StatusCode::OK);
    let m = &body["models"][0];
    assert_eq!((&m["name"], &m["table"], &m["features"], &m["target"]), (&json!("m"), &json!("pts"), &json!(["x"]), &json!("y")));
    assert!(m["algorithm"].is_string() && m["metrics"].is_object());
    assert_eq!(m["rows"], json!(3));
}

#[tokio::test]
async fn admin_routes() {
    let (_dir, app) = open();
    let (s, body) = call(&app, "POST", "/admin/checkpoint", &[], "").await;
    assert_eq!((s, body), (StatusCode::OK, json!({"checkpointed": true})));
    let (s, body) = call(&app, "POST", "/admin/vacuum", &[], "").await;
    assert_eq!(s, StatusCode::OK);
    assert!(body["removed"].is_u64());
    let (s, body) = call(&app, "POST", "/admin/backup", &[], "").await;
    assert_eq!(s, StatusCode::OK);
    assert!(std::path::Path::new(body["path"].as_str().unwrap()).exists());
    assert!(body["files"].is_u64() && body["bytes"].is_u64());
}

#[tokio::test]
async fn metrics_and_request_ids() {
    let (_dir, app) = open();
    rows(&app, "SELECT 1").await;
    let (s, h, bytes) = send(&app, "GET", "/metrics", &[], "").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(h["content-type"], "text/plain; version=0.0.4");
    assert!(String::from_utf8(bytes).unwrap().contains("rustdb_queries_total"));

    let (_, h, _) = send(&app, "GET", "/health", &[("X-Request-Id", "abc-123")], "").await;
    assert_eq!(h["x-request-id"], "abc-123");
    let (_, h, _) = send(&app, "GET", "/health", &[], "").await;
    assert_eq!(h["x-request-id"].to_str().unwrap().len(), 36);
}

#[tokio::test]
async fn unknown_route_and_ui_dir() {
    let (_dir, app) = open();
    let (s, body) = call(&app, "GET", "/nope", &[], "").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(body, json!({"error": {"code": "NOT_FOUND", "message": "no such route"}}));

    let data = tempfile::tempdir().unwrap();
    let ui = tempfile::tempdir().unwrap();
    std::fs::write(ui.path().join("index.html"), "<h1>console</h1>").unwrap();
    let app = router(Arc::new(Database::open(data.path()).unwrap()), None, Some(ui.path().to_path_buf()));
    for path in ["/", "/some/page"] {
        let (s, _, bytes) = send(&app, "GET", path, &[], "").await;
        assert_eq!((s, bytes), (StatusCode::OK, b"<h1>console</h1>".to_vec()), "{path}");
    }
    let (s, body) = call(&app, "GET", "/health", &[], "").await;
    assert_eq!((s, body), (StatusCode::OK, json!({"status": "ok"})));
    let (s, body) = call(&app, "POST", "/nope", &[], "").await;
    assert_eq!((s, &body["error"]["code"]), (StatusCode::NOT_FOUND, &json!("NOT_FOUND")));
}

#[tokio::test]
async fn role_checks() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = FileKeyStore::open(dir.path()).unwrap();
    let mut token = |role| {
        let (key, pair) = generate_api_key(role).unwrap();
        store.add(key).unwrap();
        format!("Bearer {}.{}", pair.key_id, pair.secret)
    };
    let (ro, rw) = (token(ApiRole::ReadOnly), token(ApiRole::ReadWrite));
    let app = router(Arc::new(Database::open(dir.path()).unwrap()), Some(Arc::new(store)), None);

    let (s, body) = call(&app, "POST", "/admin/vacuum", &[("Authorization", &ro)], "").await;
    assert_eq!((s, &body["error"]["code"]), (StatusCode::FORBIDDEN, &json!("FORBIDDEN")));
    let (s, _) = call(&app, "POST", "/transactions", &[("Authorization", &ro)], "").await;
    assert_eq!(s, StatusCode::CREATED);
    let (s, _) = call(&app, "POST", "/admin/backup", &[("Authorization", &rw)], "").await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}
