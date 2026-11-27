use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use rustdb_server::api::router;
use rustdb_server::catalog::api_keys::FileKeyStore;
use rustdb_server::executor::Database;
use rustdb_server::security::auth::api_key::{generate_api_key, ApiRole};
use rustdb_server::security::auth::middleware::ApiKeyStore;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn call(app: axum::Router, uri: &str, token: Option<&str>, body: &str) -> (StatusCode, Value) {
    let method = if uri == "/health" { "GET" } else { "POST" };
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        req = req.header("Authorization", format!("Bearer {t}"));
    }
    let res = app.oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = hyper::body::to_bytes(res.into_body()).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn new_key(store: &mut FileKeyStore, role: ApiRole) -> String {
    let (key, pair) = generate_api_key(role).unwrap();
    store.add(key).unwrap();
    format!("{}.{}", pair.key_id, pair.secret)
}

#[tokio::test]
async fn api_key_auth_and_roles() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = FileKeyStore::open(dir.path()).unwrap();
    assert!(store.is_empty());
    let admin = new_key(&mut store, ApiRole::Admin);
    let rw = new_key(&mut store, ApiRole::ReadWrite);
    let ro = new_key(&mut store, ApiRole::ReadOnly);
    let app = router(Arc::new(Database::open(dir.path()).unwrap()), Some(Arc::new(store)), None);

    let (s, body) = call(app.clone(), "/health", None, "").await;
    assert_eq!((s, body), (StatusCode::OK, json!({"status": "ok"})));

    let (s, body) = call(app.clone(), "/query", None, "SELECT 1").await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], json!("UNAUTHORIZED"));

    let (key_id, _) = rw.split_once('.').unwrap();
    let (s, body) = call(app.clone(), "/query", Some(&format!("{key_id}.wrong")), "SELECT 1").await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], json!("UNAUTHORIZED"));

    let (s, _) = call(
        app.clone(),
        "/query",
        Some(&rw),
        "CREATE TABLE t (id INT); INSERT INTO t VALUES (1)",
    )
    .await;
    assert_eq!(s, StatusCode::OK);

    let (s, body) = call(app.clone(), "/query", Some(&ro), "SELECT * FROM t").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(body["results"][0]["rows"], json!([[1]]));

    let (s, body) = call(app.clone(), "/query", Some(&ro), "INSERT INTO t VALUES (2)").await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], json!("FORBIDDEN"));

    let (s, _) = call(app, "/query", Some(&admin), "SELECT * FROM t").await;
    assert_eq!(s, StatusCode::OK);
}

#[test]
fn key_store_persists_across_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = FileKeyStore::open(dir.path()).unwrap();
    let token = new_key(&mut store, ApiRole::ReadOnly);
    let (key_id, _) = token.split_once('.').unwrap();

    let reopened = FileKeyStore::open(dir.path()).unwrap();
    assert!(!reopened.is_empty());
    let found = reopened.find_by_id(key_id).unwrap().unwrap();
    assert_eq!(found.role, ApiRole::ReadOnly);
}
