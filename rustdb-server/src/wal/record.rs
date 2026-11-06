//! WAL record types and their binary encoding.
//!
//! Payload encoding (little-endian): 1 tag byte, then fields in declaration order.
//! u64/u32/u16 fixed width; String and Vec<u8> = u32 length + bytes.
//! Tags: Insert=1, Delete=2, Commit=3, Abort=4, PageImage=5.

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
    /// Full copy of a page as it was just before its first change after a checkpoint, so a
    /// page torn by a crash can be restored and then redone. Belongs to no transaction (txn 0).
    PageImage { table: String, page_id: u32, image: Vec<u8> },
}

/// Transaction state carried in the WAL header from the last checkpoint.
/// Encoded as: next_txn u64, then u32 count + that many u64 aborted ids.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CheckpointState {
    /// First transaction id not yet assigned at the checkpoint (0 in a brand-new log).
    pub next_txn: u64,
    /// Ids below `next_txn` that aborted (or never committed) and may still own tuples.
    pub aborted: Vec<u64>,
}

impl CheckpointState {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + self.aborted.len() * 8);
        out.extend_from_slice(&self.next_txn.to_le_bytes());
        out.extend_from_slice(&(self.aborted.len() as u32).to_le_bytes());
        for id in &self.aborted {
            out.extend_from_slice(&id.to_le_bytes());
        }
        out
    }

    /// `DbError::Storage` on truncated input or trailing bytes.
    pub fn decode(bytes: &[u8]) -> DbResult<CheckpointState> {
        let mut c = Cursor { buf: bytes };
        let next_txn = c.u64()?;
        let count = c.u32()?;
        // No up-front allocation: a garbage count must fail on truncation, not exhaust memory.
        let mut aborted = Vec::new();
        for _ in 0..count {
            aborted.push(c.u64()?);
        }
        if !c.buf.is_empty() {
            return Err(DbError::Storage("trailing bytes in checkpoint state".into()));
        }
        Ok(CheckpointState { next_txn, aborted })
    }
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
            WalRecord::PageImage { table, page_id, image } => {
                out.push(5);
                put_bytes(&mut out, table.as_bytes());
                out.extend_from_slice(&page_id.to_le_bytes());
                put_bytes(&mut out, image);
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
            5 => WalRecord::PageImage { table: c.string()?, page_id: c.u32()?, image: c.bytes()? },
            t => return Err(DbError::Storage(format!("unknown WAL record tag {t}"))),
        };
        if !c.buf.is_empty() {
            return Err(DbError::Storage("trailing bytes in WAL record".into()));
        }
        Ok(rec)
    }

    /// The transaction this record belongs to (0 for PageImage).
    pub fn txn(&self) -> u64 {
        match self {
            WalRecord::Insert { txn, .. }
            | WalRecord::Delete { txn, .. }
            | WalRecord::Commit { txn }
            | WalRecord::Abort { txn } => *txn,
            WalRecord::PageImage { .. } => 0,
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
            WalRecord::PageImage { table: "t".into(), page_id: 9, image: vec![0xAB; 64] },
        ]
    }

    #[test]
    fn round_trip_each_variant() {
        for (i, r) in samples().into_iter().enumerate() {
            assert_eq!(WalRecord::decode(&r.encode()).unwrap(), r);
            // PageImage (the last sample) belongs to no transaction.
            assert_eq!(r.txn(), if i == 4 { 0 } else { i as u64 + 1 });
        }
    }

    #[test]
    fn page_image_round_trip_full_page() {
        let r = WalRecord::PageImage {
            table: "users".into(),
            page_id: 42,
            image: (0..8192).map(|i| i as u8).collect(),
        };
        assert_eq!(WalRecord::decode(&r.encode()).unwrap(), r);
    }

    #[test]
    fn checkpoint_state_round_trip() {
        let many = CheckpointState { next_txn: 100_000, aborted: (0..5000).collect() };
        for s in [CheckpointState::default(), CheckpointState { next_txn: 7, aborted: vec![3] }, many] {
            assert_eq!(CheckpointState::decode(&s.encode()).unwrap(), s);
        }
    }

    #[test]
    fn checkpoint_state_rejects_truncation_and_trailing() {
        let b = CheckpointState { next_txn: 7, aborted: vec![1, 2, 3] }.encode();
        for n in 0..b.len() {
            assert!(CheckpointState::decode(&b[..n]).is_err());
        }
        let mut t = b;
        t.push(0);
        assert!(CheckpointState::decode(&t).is_err());
    }

    #[test]
    fn checkpoint_state_rejects_huge_count() {
        let mut b = 1u64.to_le_bytes().to_vec();
        b.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(CheckpointState::decode(&b).is_err());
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
