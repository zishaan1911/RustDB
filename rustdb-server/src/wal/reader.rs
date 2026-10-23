//! Parse a WAL file's bytes into records.
//!
//! On-disk frame per record: `u32 LE payload length` + payload + `u32 LE CRC32 of payload`
//! (use `crate::wal::checksum::frame` / `verify`).

use crate::wal::checksum::{self, WAL_CHECKSUM_LEN};
use crate::wal::record::{Lsn, WalRecord};

/// Decode frames from the start of `bytes` until the end or the first frame that is
/// truncated, fails its checksum, or fails to decode (a torn tail from a crash).
/// Returns each record with its LSN (offset just past its frame) and the length of the
/// valid prefix, which the writer truncates the file to.
pub fn read_all(bytes: &[u8]) -> (Vec<(Lsn, WalRecord)>, u64) {
    let mut records = Vec::new();
    let mut pos = 0usize;
    while let Some(len_bytes) = bytes.get(pos..pos + 4) {
        let len = u32::from_le_bytes(len_bytes.try_into().unwrap()) as usize;
        // checked_add: a garbage length must not overflow on 32-bit targets.
        let Some(end) = (pos + 4).checked_add(len).and_then(|n| n.checked_add(WAL_CHECKSUM_LEN))
        else {
            break;
        };
        let Some(framed) = bytes.get(pos + 4..end) else { break };
        if checksum::verify(framed).is_err() {
            break;
        }
        let Some(payload) = checksum::payload(framed) else { break };
        let Ok(record) = WalRecord::decode(payload) else { break };
        pos = end;
        records.push((pos as Lsn, record));
    }
    (records, pos as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame_of(r: &WalRecord) -> Vec<u8> {
        let payload = r.encode();
        let mut out = (payload.len() as u32).to_le_bytes().to_vec();
        out.extend(checksum::frame(&payload));
        out
    }

    #[test]
    fn empty_input() {
        assert_eq!(read_all(&[]), (vec![], 0));
    }

    #[test]
    fn reads_frames_with_lsns() {
        let a = WalRecord::Commit { txn: 1 };
        let b = WalRecord::Abort { txn: 2 };
        let mut bytes = frame_of(&a);
        let first = bytes.len() as u64;
        bytes.extend(frame_of(&b));
        let (recs, valid) = read_all(&bytes);
        assert_eq!(recs, vec![(first, a), (bytes.len() as u64, b)]);
        assert_eq!(valid, bytes.len() as u64);
    }

    #[test]
    fn stops_at_partial_frame() {
        let mut bytes = frame_of(&WalRecord::Commit { txn: 1 });
        let good = bytes.len() as u64;
        bytes.extend_from_slice(&[200, 0, 0, 0, 1, 2]);
        let (recs, valid) = read_all(&bytes);
        assert_eq!(recs.len(), 1);
        assert_eq!(valid, good);
    }

    #[test]
    fn stops_at_huge_length() {
        let (recs, valid) = read_all(&[0xFF; 12]);
        assert!(recs.is_empty());
        assert_eq!(valid, 0);
    }
}
