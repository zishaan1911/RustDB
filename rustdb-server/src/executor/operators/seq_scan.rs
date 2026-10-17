use crate::catalog::Schema;
use crate::error::DbResult;
use crate::executor::operator::Operator;
use crate::executor::row::Row;
use crate::storage::heap::HeapFile;
use crate::txn::{Snapshot, TxnManager};

/// Reads a table page by page (`HeapFile::page_tuples`) and yields the tuples visible to
/// `snapshot` (`txn::visibility::is_visible`), decoded with `storage::heap::tuple::decode_row`
/// from the bytes after the MVCC header. Rows carry `rid` and `header`.
/// Loads one page at a time into a buffer, never the whole table.
pub struct SeqScan<'a> {
    heap: &'a mut HeapFile,
    schema: &'a Schema,
    snapshot: &'a Snapshot,
    txns: &'a TxnManager,
    // add private cursor fields as needed
}

impl<'a> SeqScan<'a> {
    pub fn new(
        heap: &'a mut HeapFile,
        schema: &'a Schema,
        snapshot: &'a Snapshot,
        txns: &'a TxnManager,
    ) -> SeqScan<'a> {
        todo!()
    }
}

impl Operator for SeqScan<'_> {
    fn next(&mut self) -> DbResult<Option<Row>> {
        todo!()
    }
}
