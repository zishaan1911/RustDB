//! Unified error type. Every failure that reaches the API carries a stable string code.

use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Error)]
pub enum DbError {
    #[error("syntax error: {0}")]
    Syntax(String),
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("table not found: {0}")]
    TableNotFound(String),
    #[error("table already exists: {0}")]
    TableExists(String),
    #[error("column not found: {0}")]
    ColumnNotFound(String),
    #[error("type mismatch: {0}")]
    TypeMismatch(String),
    #[error("write conflict: {0}")]
    WriteConflict(String),
    #[error("row too large: {0} bytes")]
    RowTooLarge(usize),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("internal error: {0}")]
    Internal(String),
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("rate limited")]
    RateLimited,
    #[error("model not found: {0}")]
    ModelNotFound(String),
    #[error("training failed: {0}")]
    Training(String),
    #[error("index already exists: {0}")]
    IndexExists(String),
    #[error("index not found: {0}")]
    IndexNotFound(String),
    #[error("transaction not found: {0}")]
    TransactionNotFound(u64),
    #[error("busy: {0}")]
    Busy(String),
}

impl DbError {
    /// Stable machine-readable code returned in JSON error bodies.
    pub fn code(&self) -> &'static str {
        match self {
            DbError::Syntax(_) => "SYNTAX_ERROR",
            DbError::Unsupported(_) => "UNSUPPORTED",
            DbError::TableNotFound(_) => "TABLE_NOT_FOUND",
            DbError::TableExists(_) => "TABLE_EXISTS",
            DbError::ColumnNotFound(_) => "COLUMN_NOT_FOUND",
            DbError::TypeMismatch(_) => "TYPE_MISMATCH",
            DbError::WriteConflict(_) => "WRITE_CONFLICT",
            DbError::RowTooLarge(_) => "ROW_TOO_LARGE",
            DbError::Storage(_) => "STORAGE_ERROR",
            DbError::Internal(_) => "INTERNAL_ERROR",
            DbError::Unauthorized(_) => "UNAUTHORIZED",
            DbError::Forbidden(_) => "FORBIDDEN",
            DbError::RateLimited => "RATE_LIMITED",
            DbError::ModelNotFound(_) => "MODEL_NOT_FOUND",
            DbError::Training(_) => "TRAINING_ERROR",
            DbError::IndexExists(_) => "INDEX_EXISTS",
            DbError::IndexNotFound(_) => "INDEX_NOT_FOUND",
            DbError::TransactionNotFound(_) => "TRANSACTION_NOT_FOUND",
            DbError::Busy(_) => "BUSY",
        }
    }
}

impl From<std::io::Error> for DbError {
    fn from(e: std::io::Error) -> Self {
        DbError::Storage(e.to_string())
    }
}

pub type DbResult<T> = Result<T, DbError>;
