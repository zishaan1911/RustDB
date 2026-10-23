//! WAL record types and their binary encoding.
//!
//! Payload encoding (little-endian): 1 tag byte, then fields in declaration order.
//! u64/u32/u16 fixed width; String and Vec<u8> = u32 length + bytes.
//! Tags: Insert=1, Delete=2, Commit=3, Abort=4.

use crate::error::{DbError, DbResult};
use crate::storage::heap::Rid;

/// Log sequence number: the WAL file offset just past the end of the record. Always > 0.
pub type Lsn = u64;

#[derive(Debug, Clone, PartialEq)]
pub enum WalRecord {
    /// `tuple` is the full stored tuple (MVCC header + row bytes).
    Insert { txn: u64, table: String, rid: Rid, tuple: Vec<u8> },
    /// Sets the tuple's xmax to `txn`.
    Delete { txn: u64, table: String, rid: Rid },
    Commit { txn: u64 },
    Abort { txn: u64 },
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    out.extend_from_slice(&(b.len() as u32).to_le_bytes());
    out.extend_from_slice(b);
}

fn put_rid(out: &mut Vec<u8>, rid: Rid) {
    out.extend_from_slice(&rid.page_id.to_le_bytes());
    out.extend_from_slice(&rid.slot_id.to_le_bytes());
}

/// Bounds-checked cursor over the payload.
struct Cursor<'a> {
    buf: &'a [u8],
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> DbResult<&'a [u8]> {
        if self.buf.len() < n {
            return Err(DbError::Storage("truncated WAL record".into()));
        }
        let (head, tail) = self.buf.split_at(n);
        self.buf = tail;
        Ok(head)
    }

    fn u16(&mut self) -> DbResult<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn u32(&mut self) -> DbResult<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> DbResult<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn bytes(&mut self) -> DbResult<Vec<u8>> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }

    fn string(&mut self) -> DbResult<String> {
        String::from_utf8(self.bytes()?)
            .map_err(|_| DbError::Storage("invalid UTF-8 in WAL record".into()))
    }

    fn rid(&mut self) -> DbResult<Rid> {
        Ok(Rid { page_id: self.u32()?, slot_id: self.u16()? })
    }
}

impl WalRecord {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            WalRecord::Insert { txn, table, rid, tuple } => {
                out.push(1);
                out.extend_from_slice(&txn.to_le_bytes());
                put_bytes(&mut out, table.as_bytes());
                put_rid(&mut out, *rid);
                put_bytes(&mut out, tuple);
            }
            WalRecord::Delete { txn, table, rid } => {
                out.push(2);
                out.extend_from_slice(&txn.to_le_bytes());
                put_bytes(&mut out, table.as_bytes());
                put_rid(&mut out, *rid);
            }
            WalRecord::Commit { txn } => {
                out.push(3);
                out.extend_from_slice(&txn.to_le_bytes());
            }
            WalRecord::Abort { txn } => {
                out.push(4);
                out.extend_from_slice(&txn.to_le_bytes());
            }
        }
        out
    }

    /// `DbError::Storage` on an unknown tag, truncated input, trailing bytes or invalid UTF-8.
    pub fn decode(bytes: &[u8]) -> DbResult<WalRecord> {
        let mut c = Cursor { buf: bytes };
        let rec = match c.take(1)?[0] {
            1 => WalRecord::Insert {
                txn: c.u64()?,
                table: c.string()?,
                rid: c.rid()?,
                tuple: c.bytes()?,
            },
            2 => WalRecord::Delete { txn: c.u64()?, table: c.string()?, rid: c.rid()? },
            3 => WalRecord::Commit { txn: c.u64()? },
            4 => WalRecord::Abort { txn: c.u64()? },
            t => return Err(DbError::Storage(format!("unknown WAL record tag {t}"))),
        };
        if !c.buf.is_empty() {
            return Err(DbError::Storage("trailing bytes in WAL record".into()));
        }
        Ok(rec)
    }

    /// The transaction this record belongs to.
    pub fn txn(&self) -> u64 {
        match self {
            WalRecord::Insert { txn, .. }
            | WalRecord::Delete { txn, .. }
            | WalRecord::Commit { txn }
            | WalRecord::Abort { txn } => *txn,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples() -> Vec<WalRecord> {
        let rid = Rid { page_id: 7, slot_id: 3 };
        vec![
            WalRecord::Insert { txn: 1, table: "users".into(), rid, tuple: vec![1, 2, 3] },
            WalRecord::Delete { txn: 2, table: "ünï".into(), rid },
            WalRecord::Commit { txn: 3 },
            WalRecord::Abort { txn: 4 },
        ]
    }

    #[test]
    fn round_trip_each_variant() {
        for (i, r) in samples().into_iter().enumerate() {
            assert_eq!(WalRecord::decode(&r.encode()).unwrap(), r);
            assert_eq!(r.txn(), i as u64 + 1);
        }
    }

    #[test]
    fn rejects_unknown_tag_and_empty() {
        assert!(WalRecord::decode(&[9, 0, 0, 0, 0, 0, 0, 0, 0]).is_err());
        assert!(WalRecord::decode(&[]).is_err());
    }

    #[test]
    fn rejects_every_truncation() {
        for r in samples() {
            let b = r.encode();
            for n in 0..b.len() {
                assert!(WalRecord::decode(&b[..n]).is_err());
            }
        }
    }

    #[test]
    fn rejects_trailing_bytes() {
        for r in samples() {
            let mut b = r.encode();
            b.push(0);
            assert!(WalRecord::decode(&b).is_err());
        }
    }

    #[test]
    fn rejects_huge_length_and_bad_utf8() {
        let mut b = vec![2];
        b.extend_from_slice(&1u64.to_le_bytes());
        b.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(WalRecord::decode(&b).is_err());

        let mut b = vec![2];
        b.extend_from_slice(&1u64.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes());
        b.push(0xFF);
        b.extend_from_slice(&[0; 6]);
        assert!(WalRecord::decode(&b).is_err());
    }
}
