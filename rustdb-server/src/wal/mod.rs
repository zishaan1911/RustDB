//! Append-only write-ahead log (redo-only: MVCC visibility makes undo unnecessary).

pub mod checksum;
pub mod reader;
pub mod record;
pub mod writer;

pub use record::{CheckpointState, Lsn, WalRecord};
pub use writer::Wal;
