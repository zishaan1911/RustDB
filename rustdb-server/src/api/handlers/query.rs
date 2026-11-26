use std::sync::Arc;
use std::time::Instant;

use axum::extract::State;
use axum::http::HeaderMap;
use axum::{Extension, Json};

use crate::api::dto::error::ApiError;
use crate::api::dto::response::QueryResponse;
use crate::api::handlers::{blocking, parse_txn};
use crate::api::middleware::auth::owner;
use crate::api::middleware::request_id::RequestId;
use crate::error::{DbError, DbResult};
use crate::executor::result_set::QueryResult;
use crate::executor::Database;
use crate::observability::metrics;
use crate::security::auth::api_key::ApiRole;
use crate::security::auth::verification::AuthContext;
use crate::sql::{parse, Statement};

/// Slow-query threshold in ms, read once when the router is built.
#[derive(Debug, Clone, Copy)]
pub struct SlowQueryMs(pub u64);

/// Body is raw SQL text; optional `X-Transaction-Id` runs it inside that explicit transaction.
/// A read-only key may only run SELECTs; a parse error falls through so execution reports it.
pub async fn query(
    State(db): State<Arc<Database>>,
    auth: Option<Extension<AuthContext>>,
    Extension(RequestId(rid)): Extension<RequestId>,
    Extension(SlowQueryMs(slow_ms)): Extension<SlowQueryMs>,
    headers: HeaderMap,
    sql: String,
) -> Result<Json<QueryResponse>, ApiError> {
    let start = Instant::now();
    let head: String = sql.chars().take(200).collect();
    let owner = owner(&auth);
    let role = auth.as_ref().map(|Extension(c)| c.role.clone());
    let outcome = run(db, owner, role, &headers, sql).await;

    let elapsed = start.elapsed();
    metrics::record_query(elapsed, outcome.as_ref().err().map(|e| e.0.code()));
    if elapsed.as_millis() as u64 > slow_ms {
        eprintln!("slow query {}ms request_id={rid}: {head}", elapsed.as_millis());
    }
    Ok(Json(QueryResponse { results: outcome? }))
}

async fn run(
    db: Arc<Database>,
    owner: Option<String>,
    role: Option<ApiRole>,
    headers: &HeaderMap,
    sql: String,
) -> Result<Vec<QueryResult>, ApiError> {
    let txn = match headers.get("x-transaction-id") {
        None => None,
        Some(v) => Some(parse_txn(v.to_str().unwrap_or("")).map_err(ApiError)?),
    };
    if let Some(role) = role {
        check_role(&role, &sql).map_err(ApiError)?;
    }
    blocking(move || match txn {
        Some(t) => db.execute_in(t, owner.as_deref(), &sql),
        None => db.execute(&sql),
    })
    .await
}

/// Read-only keys may only run SELECT; VACUUM needs admin, as `/admin/vacuum` does.
fn check_role(role: &ApiRole, sql: &str) -> DbResult<()> {
    if let Ok(stmts) = parse(sql) {
        if *role == ApiRole::ReadOnly && stmts.iter().any(|s| !matches!(s, Statement::Select(_))) {
            return Err(DbError::Forbidden("read-only key may only run SELECT".into()));
        }
        if *role != ApiRole::Admin && stmts.iter().any(|s| matches!(s, Statement::Vacuum)) {
            return Err(DbError::Forbidden("VACUUM needs an admin key".into()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_limit_statements() {
        let ro = ApiRole::ReadOnly;
        assert!(check_role(&ro, "SELECT 1").is_ok());
        assert!(check_role(&ro, "SELEKT").is_ok());
        assert_eq!(check_role(&ro, "SELECT 1; DELETE FROM t").unwrap_err().code(), "FORBIDDEN");
        assert!(check_role(&ApiRole::ReadWrite, "DELETE FROM t").is_ok());
        assert_eq!(check_role(&ApiRole::ReadWrite, "VACUUM").unwrap_err().code(), "FORBIDDEN");
        assert!(check_role(&ApiRole::Admin, "VACUUM").is_ok());
    }
}
