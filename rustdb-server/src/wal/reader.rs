//! Parse a WAL file's bytes into records.
//!
//! On-disk frame per record: `u32 LE payload length` + payload + `u32 LE CRC32 of payload`
//! (use `crate::wal::checksum::frame` / `verify`).

use crate::wal::record::{Lsn, WalRecord};

/// Decode frames from the start of `bytes` until the end or the first frame that is
/// truncated, fails its checksum, or fails to decode (a torn tail from a crash).
/// Returns each record with its LSN (offset just past its frame) and the length of the
/// valid prefix, which the writer truncates the file to.
pub fn read_all(bytes: &[u8]) -> (Vec<(Lsn, WalRecord)>, u64) {
    todo!()
}
