use crate::error::DbResult;
use crate::executor::row::Row;

/// Volcano-style iterator: each call yields the next row, or `None` when exhausted.
pub trait Operator {
    fn next(&mut self) -> DbResult<Option<Row>>;
}
