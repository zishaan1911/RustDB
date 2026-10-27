use std::collections::VecDeque;

use crate::catalog::Schema;
use crate::error::DbResult;
use crate::executor::operator::Operator;
use crate::executor::row::Row;
use crate::storage::heap::tuple::decode_row;
use crate::storage::heap::{HeapFile, Rid, TupleHeader, TUPLE_HEADER_SIZE};
use crate::txn::visibility::is_visible;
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
    /// Next page to load once `buf` is drained.
    next_page: u32,
    /// Remaining tuples of the current page.
    buf: VecDeque<(Rid, Vec<u8>)>,
}

impl<'a> SeqScan<'a> {
    pub fn new(
        heap: &'a mut HeapFile,
        schema: &'a Schema,
        snapshot: &'a Snapshot,
        txns: &'a TxnManager,
    ) -> SeqScan<'a> {
        SeqScan { heap, schema, snapshot, txns, next_page: 0, buf: VecDeque::new() }
    }
}

impl Operator for SeqScan<'_> {
    fn next(&mut self) -> DbResult<Option<Row>> {
        loop {
            let Some((rid, bytes)) = self.buf.pop_front() else {
                // num_pages is re-read each time so pages added mid-scan are not missed.
                if self.next_page >= self.heap.num_pages() {
                    return Ok(None);
                }
                self.buf = self.heap.page_tuples(self.next_page)?.into();
                self.next_page += 1;
                continue;
            };
            let header = TupleHeader::read(&bytes);
            if !is_visible(&header, self.snapshot, self.txns) {
                continue;
            }
            let values = decode_row(self.schema, &bytes[TUPLE_HEADER_SIZE..])?;
            return Ok(Some(Row { rid: Some(rid), header: Some(header), values }));
        }
    }
}
