use std::vec::IntoIter;

use crate::catalog::Schema;
use crate::error::DbResult;
use crate::executor::operator::Operator;
use crate::executor::row::Row;
use crate::storage::heap::tuple::decode_row;
use crate::storage::heap::{HeapFile, Rid, TupleHeader, TUPLE_HEADER_SIZE};
use crate::txn::visibility::is_visible;
use crate::txn::{Snapshot, TxnManager};

/// Like SeqScan but visits only `rids` (in the given order): fetch each with `HeapFile::get`,
/// skip missing ones, skip invisible ones (`visibility::is_visible`), decode the row after the
/// MVCC header. Rows carry rid and header.
pub struct IndexScan<'a> {
    heap: &'a mut HeapFile,
    schema: &'a Schema,
    snapshot: &'a Snapshot,
    txns: &'a TxnManager,
    rids: IntoIter<Rid>,
}

impl<'a> IndexScan<'a> {
    pub fn new(
        heap: &'a mut HeapFile,
        schema: &'a Schema,
        snapshot: &'a Snapshot,
        txns: &'a TxnManager,
        rids: Vec<Rid>,
    ) -> Self {
        IndexScan { heap, schema, snapshot, txns, rids: rids.into_iter() }
    }
}

impl Operator for IndexScan<'_> {
    fn next(&mut self) -> DbResult<Option<Row>> {
        for rid in self.rids.by_ref() {
            let Some(bytes) = self.heap.get(rid)? else { continue };
            let header = TupleHeader::read(&bytes);
            if !is_visible(&header, self.snapshot, self.txns) {
                continue;
            }
            let values = decode_row(self.schema, &bytes[TUPLE_HEADER_SIZE..])?;
            return Ok(Some(Row { rid: Some(rid), header: Some(header), values }));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Column, DataType};
    use crate::executor::value::Value;
    use crate::storage::heap::tuple::encode_row;

    fn schema() -> Schema {
        Schema::new(vec![
            Column { name: "id".into(), data_type: DataType::Int, nullable: false },
            Column { name: "name".into(), data_type: DataType::Text, nullable: true },
        ])
    }

    fn tuple(s: &Schema, xmin: u64, xmax: u64, id: i64) -> Vec<u8> {
        let mut t = vec![0u8; TUPLE_HEADER_SIZE];
        TupleHeader { xmin, xmax }.write(&mut t);
        t.extend(encode_row(s, &[Value::Int(id), Value::Text(format!("n{id}"))]).unwrap());
        t
    }

    fn ids(scan: &mut IndexScan) -> Vec<Value> {
        let mut out = Vec::new();
        while let Some(r) = scan.next().unwrap() {
            assert_eq!(r.header.unwrap().xmax, 0);
            out.push(r.values[0].clone());
        }
        out
    }

    #[test]
    fn visits_only_given_rids_in_order_skipping_missing_and_invisible() {
        let s = schema();
        let dir = tempfile::tempdir().unwrap();
        let mut heap = HeapFile::open(&dir.path().join("t.heap")).unwrap();
        let mut txns = TxnManager::new();
        let w = txns.begin();
        let dead = txns.begin();
        txns.abort(dead.txn);
        let rids: Vec<Rid> = (1..=3).map(|i| heap.insert(&tuple(&s, w.txn, 0, i), i as u64).unwrap()).collect();
        let hidden = heap.insert(&tuple(&s, dead.txn, 0, 4), 4).unwrap();
        txns.commit(w.txn);
        let snap = txns.begin();
        let missing = Rid { page_id: 9, slot_id: 0 };

        let order = vec![rids[2], missing, hidden, rids[0]];
        let mut scan = IndexScan::new(&mut heap, &s, &snap, &txns, order);
        assert_eq!(ids(&mut scan), vec![Value::Int(3), Value::Int(1)]);
        assert!(scan.next().unwrap().is_none());

        let mut scan = IndexScan::new(&mut heap, &s, &snap, &txns, vec![]);
        assert!(scan.next().unwrap().is_none());
    }

    #[test]
    fn rows_carry_rid_and_header() {
        let s = schema();
        let dir = tempfile::tempdir().unwrap();
        let mut heap = HeapFile::open(&dir.path().join("t.heap")).unwrap();
        let mut txns = TxnManager::new();
        let w = txns.begin();
        let rid = heap.insert(&tuple(&s, w.txn, 0, 7), 1).unwrap();
        txns.commit(w.txn);
        let snap = txns.begin();
        let mut scan = IndexScan::new(&mut heap, &s, &snap, &txns, vec![rid]);
        let row = scan.next().unwrap().unwrap();
        assert_eq!(row.rid, Some(rid));
        assert_eq!(row.header, Some(TupleHeader { xmin: w.txn, xmax: 0 }));
        assert_eq!(row.values, vec![Value::Int(7), Value::Text("n7".into())]);
    }
}
