use std::time::Instant;

use axum::http::{HeaderValue, Request};
use axum::middleware::Next;
use axum::response::Response;

/// Request extension carrying the id, for handlers that log.
#[derive(Debug, Clone)]
pub struct RequestId(pub String);

/// Echo `X-Request-Id` (or make one up), put it on the response and log one line per request.
pub async fn request_id<B>(mut req: Request<B>, next: Next<B>) -> Response {
    let id = req
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok()) // visible ASCII only: safe to log and echo
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(String::from)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    let start = Instant::now();
    req.extensions_mut().insert(RequestId(id.clone()));
    let mut res = next.run(req).await;
    if let Ok(v) = HeaderValue::from_str(&id) {
        res.headers_mut().insert("x-request-id", v);
    }
    eprintln!(
        "{method} {path} {} {}ms request_id={id}",
        res.status().as_u16(),
        start.elapsed().as_millis()
    );
    res
}
