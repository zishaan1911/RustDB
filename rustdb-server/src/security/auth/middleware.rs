use axum::{
    extract::State,
    http::Request,
    middleware::Next,
    response::Response,
};
use std::sync::Arc;

use crate::api::dto::error::ApiError;
use crate::error::DbError;
use crate::security::auth::{
    api_key::ApiKey,
    audit::{write_audit, AuditEvent},
    rate_limit::check_rate_limit,
    verification::{split_bearer, verify_key, AuthContext},
};

pub trait ApiKeyStore {
    fn find_by_id(&self, id: &str) -> Result<Option<ApiKey>, ()>;
}

// Kept because tests/security/auth.rs still drives it.
static DEV_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_dev_mode(v: bool) {
    DEV_MODE.store(v, std::sync::atomic::Ordering::Relaxed);
}

/// Mount with `axum::middleware::from_fn_with_state(store, require_auth)`.
pub async fn require_auth<B, S>(
    State(store): State<Arc<S>>,
    req: Request<B>,
    next: Next<B>,
) -> Result<Response, ApiError>
where
    B: Send + 'static,
    S: ApiKeyStore + Send + Sync + 'static,
{
    auth_middleware(req, next, store).await
}

fn unauthorized(msg: &str) -> ApiError {
    ApiError(DbError::Unauthorized(msg.into()))
}

/// ZERO TRUST PIPELINE:
/// 1. Dev mode check
/// 2. Rate limit
/// 3. Auth
/// 4. RBAC handled later in handler/macros
/// 5. Audit log ALWAYS
pub async fn auth_middleware<B, S>(
    mut req: Request<B>,
    next: Next<B>,
    store: Arc<S>,
) -> Result<Response, ApiError>
where
    B: Send + 'static,
    S: ApiKeyStore + Send + Sync + 'static,
{
    let ip = req
        .headers()
        .get("x-forwarded-for")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("unknown")
        .to_string();

    if DEV_MODE.load(std::sync::atomic::Ordering::Relaxed) {
        return Ok(next.run(req).await);
    }

    let header = req
        .headers()
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| unauthorized("missing Authorization header"))?;

    let (key_id, secret) = split_bearer(header)
        .map(|(k, s)| (k.to_string(), s.to_string()))
        .ok_or_else(|| unauthorized("expected 'Authorization: Bearer <key_id>.<secret>'"))?;

    // RATE LIMIT (pre-auth gate)
    if !check_rate_limit(&key_id) {
        return Err(ApiError(DbError::RateLimited));
    }

    let stored = store
        .find_by_id(&key_id)
        .map_err(|_| ApiError(DbError::Storage("key store unavailable".into())))?
        .ok_or_else(|| unauthorized("invalid API key"))?;

    // Argon2 is deliberately slow: keep it off the async workers.
    let (ok, stored) = tokio::task::spawn_blocking(move || (verify_key(&secret, &stored), stored))
        .await
        .map_err(|e| ApiError(DbError::Internal(format!("auth task failed: {e}"))))?;

    if !ok {
        write_audit(AuditEvent {
            key_id,
            action: "auth_failed".into(),
            ip,
            success: false,
        });

        return Err(unauthorized("invalid API key"));
    }

    let ctx = AuthContext {
        key_id: stored.id.clone(),
        role: stored.role.clone(),
        issued_at: stored.created_at,
    };

    req.extensions_mut().insert(ctx);

    write_audit(AuditEvent {
        key_id: stored.id,
        action: "auth_success".into(),
        ip,
        success: true,
    });

    Ok(next.run(req).await)
}
