use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use rustdb_server::api::router;
use rustdb_server::executor::Database;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn call(app: axum::Router, method: &str, uri: &str, body: &str) -> (StatusCode, Value) {
    let req = Request::builder().method(method).uri(uri).body(Body::from(body.to_string())).unwrap();
    let res = app.oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = hyper::body::to_bytes(res.into_body()).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn query_endpoint_round_trip_and_errors() {
    let dir = tempfile::tempdir().unwrap();
    let app = router(Arc::new(Database::open(dir.path()).unwrap()), None, None);

    let (s, body) = call(app.clone(), "GET", "/health", "").await;
    assert_eq!((s, body), (StatusCode::OK, json!({"status": "ok"})));

    let (s, body) = call(
        app.clone(),
        "POST",
        "/query",
        "CREATE TABLE t (id INT, name TEXT); INSERT INTO t VALUES (1, 'a'), (2, NULL); SELECT * FROM t",
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(body["results"][1]["rows_affected"], json!(2));
    assert_eq!(body["results"][2]["columns"], json!(["id", "name"]));
    assert_eq!(body["results"][2]["rows"], json!([[1, "a"], [2, null]]));

    let (s, body) = call(app.clone(), "POST", "/query", "SELEKT").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], json!("SYNTAX_ERROR"));
    assert!(body["error"]["message"].is_string());

    let (s, body) = call(app.clone(), "POST", "/query", "SELECT * FROM missing").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(body["error"]["code"], json!("TABLE_NOT_FOUND"));

    let (s, body) = call(app, "POST", "/query", "CREATE TABLE t (x INT)").await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], json!("TABLE_EXISTS"));
}
