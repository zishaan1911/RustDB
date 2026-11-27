use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;

use crate::error::DbError;

/// A `DbError` on its way out as an HTTP response.
#[derive(Debug)]
pub struct ApiError(pub DbError);

#[derive(Debug, Serialize)]
pub(crate) struct ErrorBody {
    pub error: ErrorDetail,
}

#[derive(Debug, Serialize)]
pub(crate) struct ErrorDetail {
    pub code: &'static str,
    pub message: String,
}

pub(crate) fn status_for(e: &DbError) -> StatusCode {
    match e {
        DbError::Syntax(_)
        | DbError::Unsupported(_)
        | DbError::ColumnNotFound(_)
        | DbError::TypeMismatch(_)
        | DbError::RowTooLarge(_) => StatusCode::BAD_REQUEST,
        DbError::TableNotFound(_) => StatusCode::NOT_FOUND,
        DbError::TableExists(_) | DbError::WriteConflict(_) => StatusCode::CONFLICT,
        DbError::Storage(_) | DbError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        DbError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
        DbError::Forbidden(_) => StatusCode::FORBIDDEN,
        DbError::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        DbError::Training(_) => StatusCode::BAD_REQUEST,
        DbError::ModelNotFound(_) | DbError::IndexNotFound(_) | DbError::TransactionNotFound(_) => {
            StatusCode::NOT_FOUND
        }
        DbError::IndexExists(_) => StatusCode::CONFLICT,
        DbError::Busy(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

pub(crate) fn error_body(e: &DbError) -> ErrorBody {
    ErrorBody {
        error: ErrorDetail {
            code: e.code(),
            message: e.to_string(),
        },
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (status_for(&self.0), Json(error_body(&self.0))).into_response()
    }
}
