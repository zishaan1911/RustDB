use crate::executor::value::Value;
use crate::storage::heap::{Rid, TupleHeader};

/// A row flowing between operators. Scans fill `rid` and `header` so DELETE can find and check
/// the tuple; projections keep them.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub rid: Option<Rid>,
    pub header: Option<TupleHeader>,
    pub values: Vec<Value>,
}
