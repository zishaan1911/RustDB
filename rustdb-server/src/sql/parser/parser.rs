//! SQL text -> `ast::Statement`s, via sqlparser-rs (GenericDialect).

use crate::error::DbResult;
use crate::sql::parser::ast::Statement;

/// Parse one or more `;`-separated statements.
/// `DbError::Syntax` if sqlparser rejects the text or it is empty;
/// `DbError::Unsupported` for valid SQL outside the MVP subset.
pub fn parse(sql: &str) -> DbResult<Vec<Statement>> {
    todo!()
}
