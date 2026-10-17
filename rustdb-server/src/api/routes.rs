use std::sync::Arc;

use axum::Router;

use crate::executor::Database;

/// `POST /query` (raw SQL text body) and `GET /health`.
pub fn router(db: Arc<Database>) -> Router {
    todo!()
}
