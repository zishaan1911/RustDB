//! WAL record types and their binary encoding.
//!
//! Payload encoding (little-endian): 1 tag byte, then fields in declaration order.
//! u64/u32/u16 fixed width; String and Vec<u8> = u32 length + bytes.
//! Tags: Insert=1, Delete=2, Commit=3, Abort=4.

use crate::error::DbResult;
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

impl WalRecord {
    pub fn encode(&self) -> Vec<u8> {
        todo!()
    }

    /// `DbError::Storage` on an unknown tag, truncated input, trailing bytes or invalid UTF-8.
    pub fn decode(bytes: &[u8]) -> DbResult<WalRecord> {
        todo!()
    }

    /// The transaction this record belongs to.
    pub fn txn(&self) -> u64 {
        todo!()
    }
}
