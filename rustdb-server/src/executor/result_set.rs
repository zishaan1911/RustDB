use serde::Serialize;

use crate::executor::value::Value;

/// Result of one statement. SELECT fills `columns` and `rows`; writes fill `rows_affected`.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    pub rows_affected: u64,
}
