use serde::Serialize;

use crate::executor::result_set::QueryResult;

/// Success body of `POST /query`: one result per statement.
#[derive(Debug, Serialize)]
pub struct QueryResponse {
    pub results: Vec<QueryResult>,
}
