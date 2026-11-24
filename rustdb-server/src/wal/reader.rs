//! Parse a WAL file's bytes into its header and records.
//!
//! File layout: `MAGIC` (8 bytes) + `lsn_base` u64 LE + one frame whose payload is a
//! `CheckpointState`, then record frames.
//! On-disk frame: `u32 LE payload length` + payload + `u32 LE CRC32 of payload`
//! (use `crate::wal::checksum::frame` / `verify`).

use crate::error::{DbError, DbResult};
use crate::wal::checksum::{self, WAL_CHECKSUM_LEN};
use crate::wal::record::{CheckpointState, Lsn, WalRecord};

pub const MAGIC: &[u8; 8] = b"RDBWAL01";
/// Magic + lsn_base: the fixed part of the header before its state frame.
const HEADER_PREFIX_LEN: usize = 16;

/// Verified payload of the frame starting at `pos`, and the offset just past it.
/// `None` if the frame is truncated or fails its checksum.
fn read_frame(bytes: &[u8], pos: usize) -> Option<(&[u8], usize)> {
    let len = u32::from_le_bytes(bytes.get(pos..pos.checked_add(4)?)?.try_into().unwrap()) as usize;
    // checked_add: a garbage length must not overflow on 32-bit targets.
    let end = (pos + 4).checked_add(len)?.checked_add(WAL_CHECKSUM_LEN)?;
    let framed = bytes.get(pos + 4..end)?;
    checksum::verify(framed).ok()?;
    Some((checksum::payload(framed)?, end))
}

/// Parse the header: `(lsn_base, checkpoint state, header length in bytes)`.
/// `DbError::Storage` if the magic is wrong or the header is short or corrupt.
pub fn read_header(bytes: &[u8]) -> DbResult<(u64, CheckpointState, usize)> {
    if bytes.len() < HEADER_PREFIX_LEN || &bytes[..8] != MAGIC {
        return Err(DbError::Storage("bad WAL header".into()));
    }
    let lsn_base = u64::from_le_bytes(bytes[8..HEADER_PREFIX_LEN].try_into().unwrap());
    let (payload, end) = read_frame(bytes, HEADER_PREFIX_LEN)
        .ok_or_else(|| DbError::Storage("corrupt WAL header".into()))?;
    Ok((lsn_base, CheckpointState::decode(payload)?, end))
}

/// Decode record frames from `bytes[start..]` until the end or the first frame that is
/// truncated, fails its checksum, or fails to decode (a torn tail from a crash).
/// Returns each record with its LSN (`lsn_base` + offset just past its frame) and the
/// file offset of the valid prefix, which the writer truncates the file to.
pub fn read_all(bytes: &[u8], start: usize, lsn_base: u64) -> (Vec<(Lsn, WalRecord)>, u64) {
    let mut records = Vec::new();
    let mut pos = start;
    while let Some((payload, end)) = read_frame(bytes, pos) {
        let Ok(record) = WalRecord::decode(payload) else { break };
        pos = end;
        records.push((lsn_base + pos as u64, record));
    }
    (records, pos as u64)
}

/// Parse a whole log file (header + records) without modifying anything. Header problems
/// (bad magic, short/corrupt header) -> `DbError::Storage`. Returns (lsn_base, checkpoint
/// state, records with their LSNs, valid length in bytes; a torn tail stops parsing).
pub fn read_log(bytes: &[u8]) -> DbResult<(u64, CheckpointState, Vec<(Lsn, WalRecord)>, u64)> {
    let (lsn_base, state, header_len) = read_header(bytes)?;
    let (records, valid_len) = read_all(bytes, header_len, lsn_base);
    Ok((lsn_base, state, records, valid_len))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame_of(payload: &[u8]) -> Vec<u8> {
        let mut out = (payload.len() as u32).to_le_bytes().to_vec();
        out.extend(checksum::frame(payload));
        out
    }

    fn rec_frame(r: &WalRecord) -> Vec<u8> {
        frame_of(&r.encode())
    }

    fn header(base: u64, state: &CheckpointState) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&base.to_le_bytes());
        out.extend(frame_of(&state.encode()));
        out
    }

    #[test]
    fn empty_input() {
        assert_eq!(read_all(&[], 0, 0), (vec![], 0));
    }

    #[test]
    fn reads_frames_with_lsns() {
        let a = WalRecord::Commit { txn: 1 };
        let b = WalRecord::Abort { txn: 2 };
        let mut bytes = rec_frame(&a);
        let first = bytes.len() as u64;
        bytes.extend(rec_frame(&b));
        let (recs, valid) = read_all(&bytes, 0, 0);
        assert_eq!(recs, vec![(first, a), (bytes.len() as u64, b)]);
        assert_eq!(valid, bytes.len() as u64);
    }

    #[test]
    fn lsns_include_base_and_start() {
        let st = CheckpointState { next_txn: 5, aborted: vec![2] };
        let mut bytes = header(1000, &st);
        let hlen = bytes.len();
        bytes.extend(rec_frame(&WalRecord::Commit { txn: 1 }));
        let (base, got, len) = read_header(&bytes).unwrap();
        assert_eq!((base, got, len), (1000, st, hlen));
        let (recs, valid) = read_all(&bytes, hlen, base);
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].0, 1000 + bytes.len() as u64);
        assert_eq!(valid, bytes.len() as u64);
    }

    #[test]
    fn bad_headers_are_rejected() {
        let good = header(0, &CheckpointState::default());
        assert!(read_header(&[]).is_err());
        assert!(read_header(&good[..good.len() - 1]).is_err());
        let mut bad_magic = good.clone();
        bad_magic[0] ^= 1;
        assert!(read_header(&bad_magic).is_err());
        let mut bad_crc = good;
        let last = bad_crc.len() - 1;
        bad_crc[last] ^= 0xFF;
        assert!(read_header(&bad_crc).is_err());
    }

    #[test]
    fn stops_at_partial_frame() {
        let mut bytes = rec_frame(&WalRecord::Commit { txn: 1 });
        let good = bytes.len() as u64;
        bytes.extend_from_slice(&[200, 0, 0, 0, 1, 2]);
        let (recs, valid) = read_all(&bytes, 0, 0);
        assert_eq!(recs.len(), 1);
        assert_eq!(valid, good);
    }

    #[test]
    fn read_log_fresh_log_has_no_records() {
        let bytes = header(0, &CheckpointState::default());
        let (base, state, recs, valid) = read_log(&bytes).unwrap();
        assert_eq!((base, state), (0, CheckpointState::default()));
        assert!(recs.is_empty());
        assert_eq!(valid, bytes.len() as u64);
    }

    #[test]
    fn read_log_with_records_and_u32_table_ids() {
        let st = CheckpointState { next_txn: 3, aborted: vec![1] };
        let mut bytes = header(500, &st);
        let rid = crate::storage::heap::Rid { page_id: 1, slot_id: 2 };
        let a = WalRecord::Insert { txn: 2, table: 7, rid, tuple: vec![1, 2] };
        let b = WalRecord::Commit { txn: 2 };
        bytes.extend(rec_frame(&a));
        let first = 500 + bytes.len() as u64;
        bytes.extend(rec_frame(&b));
        let (base, got, recs, valid) = read_log(&bytes).unwrap();
        assert_eq!((base, got), (500, st));
        assert_eq!(recs, vec![(first, a), (500 + bytes.len() as u64, b)]);
        assert_eq!(valid, bytes.len() as u64);
    }

    #[test]
    fn read_log_stops_at_torn_tail() {
        let mut bytes = header(0, &CheckpointState::default());
        bytes.extend(rec_frame(&WalRecord::Commit { txn: 1 }));
        let good = bytes.len() as u64;
        bytes.extend_from_slice(&[200, 0, 0, 0, 1, 2]);
        let (_, _, recs, valid) = read_log(&bytes).unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(valid, good);
    }

    #[test]
    fn read_log_rejects_bad_magic_and_short_header() {
        let mut bytes = header(0, &CheckpointState::default());
        assert!(matches!(read_log(&bytes[..10]), Err(DbError::Storage(_))));
        bytes[0] ^= 1;
        assert!(matches!(read_log(&bytes), Err(DbError::Storage(_))));
    }

    #[test]
    fn stops_at_huge_length() {
        let (recs, valid) = read_all(&[0xFF; 12], 0, 0);
        assert!(recs.is_empty());
        assert_eq!(valid, 0);
    }
}
