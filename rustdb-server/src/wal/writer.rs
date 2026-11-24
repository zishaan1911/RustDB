use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::error::DbResult;
use crate::wal::checksum;
use crate::wal::reader::{self, MAGIC};
use crate::wal::record::{CheckpointState, Lsn, WalRecord};

pub struct Wal {
    file: File,
    path: PathBuf,
    /// LSN offset: a record's LSN is `lsn_base` + the file offset just past its frame.
    lsn_base: u64,
    /// Length of the header; records start here.
    header_len: u64,
    /// Current end of the file; the next record starts here.
    end: u64,
}

fn frame_of(payload: &[u8]) -> Vec<u8> {
    let mut buf = (payload.len() as u32).to_le_bytes().to_vec();
    buf.extend(checksum::frame(payload));
    buf
}

fn encode_header(lsn_base: u64, state: &CheckpointState) -> Vec<u8> {
    let mut buf = MAGIC.to_vec();
    buf.extend_from_slice(&lsn_base.to_le_bytes());
    buf.extend(frame_of(&state.encode()));
    buf
}

impl Wal {
    /// Open or create the log. Returns the checkpoint state from the header and every valid
    /// record after it (see `reader::read_all`), truncating any torn tail. A bad or corrupt
    /// header is a `DbError::Storage` and the file is left untouched.
    pub fn open(path: &Path) -> DbResult<(Wal, CheckpointState, Vec<(Lsn, WalRecord)>)> {
        let mut file = OpenOptions::new().read(true).write(true).create(true).open(path)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let path = path.to_path_buf();

        if bytes.is_empty() {
            let state = CheckpointState::default();
            let header = encode_header(0, &state);
            file.write_all(&header)?;
            file.sync_all()?;
            let len = header.len() as u64;
            return Ok((Wal { file, path, lsn_base: 0, header_len: len, end: len }, state, vec![]));
        }

        let (lsn_base, state, records, valid_len) = reader::read_log(&bytes)?;
        if valid_len < bytes.len() as u64 {
            file.set_len(valid_len)?;
            file.sync_data()?;
        }
        // The header encoding is deterministic, so re-encoding gives its on-disk length.
        let header_len = encode_header(lsn_base, &state).len() as u64;
        Ok((Wal { file, path, lsn_base, header_len, end: valid_len }, state, records))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append one framed record (written to the OS, not fsynced). Returns its LSN.
    pub fn append(&mut self, record: &WalRecord) -> DbResult<Lsn> {
        let buf = frame_of(&record.encode());
        self.file.seek(SeekFrom::Start(self.end))?;
        self.file.write_all(&buf)?;
        self.end += buf.len() as u64;
        Ok(self.lsn_base + self.end)
    }

    /// fsync the log. Call before acknowledging a commit and before writing any data page.
    pub fn sync(&mut self) -> DbResult<()> {
        self.file.sync_data()?;
        Ok(())
    }

    /// Bytes of records after the header (the engine checkpoints when this grows large).
    pub fn records_len(&self) -> u64 {
        self.end - self.header_len
    }

    /// Start a new log containing only a header with `state`. The new `lsn_base` is the
    /// current end LSN so LSNs stay strictly increasing. The rename is the commit point:
    /// until it happens the old log is intact.
    pub fn checkpoint(&mut self, state: &CheckpointState) -> DbResult<()> {
        let lsn_base = self.lsn_base + self.end;
        let header = encode_header(lsn_base, state);

        let mut tmp_path = self.path.clone().into_os_string();
        tmp_path.push(".tmp");
        let tmp_path = PathBuf::from(tmp_path);
        let mut tmp = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_path)?;
        tmp.write_all(&header)?;
        tmp.sync_all()?;

        // Windows cannot replace a file that is still open, so release the old handle first.
        drop(std::mem::replace(&mut self.file, tmp));
        if let Err(e) = std::fs::rename(&tmp_path, &self.path) {
            // Keep the Wal usable on the old, intact log.
            self.file = OpenOptions::new().read(true).write(true).open(&self.path)?;
            return Err(e.into());
        }
        // Best effort: persist the rename. Opening a directory fails on Windows.
        if let Some(dir) = self.path.parent() {
            if let Ok(d) = File::open(dir) {
                let _ = d.sync_all();
            }
        }

        self.lsn_base = lsn_base;
        self.header_len = header.len() as u64;
        self.end = self.header_len;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::DbError;
    use crate::storage::heap::Rid;

    fn recs() -> Vec<WalRecord> {
        vec![
            WalRecord::Insert {
                txn: 1,
                table: 1,
                rid: Rid { page_id: 1, slot_id: 2 },
                tuple: vec![9, 8, 7],
            },
            WalRecord::Delete { txn: 1, table: 1, rid: Rid { page_id: 1, slot_id: 2 } },
            WalRecord::Commit { txn: 1 },
        ]
    }

    fn write_three(path: &Path) -> Vec<Lsn> {
        let (mut wal, _, got) = Wal::open(path).unwrap();
        assert!(got.is_empty());
        let lsns = recs().iter().map(|r| wal.append(r).unwrap()).collect();
        wal.sync().unwrap();
        lsns
    }

    #[test]
    fn fresh_file_gets_header_and_reopens_with_default_state() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wal.log");
        let (wal, state, got) = Wal::open(&path).unwrap();
        assert_eq!(state, CheckpointState::default());
        assert!(got.is_empty());
        assert_eq!(wal.records_len(), 0);
        let len = std::fs::metadata(&path).unwrap().len();
        assert!(len > 16);
        drop(wal);

        let (wal, state, got) = Wal::open(&path).unwrap();
        assert_eq!(state, CheckpointState::default());
        assert!(got.is_empty());
        assert_eq!(wal.records_len(), 0);
        assert_eq!(wal.path(), path.as_path());
        assert_eq!(std::fs::metadata(&path).unwrap().len(), len);
    }

    #[test]
    fn append_reopen_round_trip_with_matching_lsns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wal.log");
        let lsns = write_three(&path);
        assert!(lsns.windows(2).all(|w| w[0] < w[1]) && lsns[0] > 0);

        let (wal, _, got) = Wal::open(&path).unwrap();
        assert!(wal.records_len() > 0);
        let expected: Vec<_> = lsns.into_iter().zip(recs()).collect();
        assert_eq!(got, expected);
    }

    #[test]
    fn page_image_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wal.log");
        let rec = WalRecord::PageImage { table: 1, page_id: 3, image: vec![7; 8192] };
        let (mut wal, _, _) = Wal::open(&path).unwrap();
        let lsn = wal.append(&rec).unwrap();
        wal.sync().unwrap();
        drop(wal);
        let (_, _, got) = Wal::open(&path).unwrap();
        assert_eq!(got, vec![(lsn, rec)]);
    }

    #[test]
    fn torn_tail_is_truncated_and_log_stays_usable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wal.log");
        let lsns = write_three(&path);
        let good = *lsns.last().unwrap();

        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(&[50, 0, 0, 0, 1, 2, 3]).unwrap();
        drop(f);

        let (mut wal, _, got) = Wal::open(&path).unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), good);

        let lsn = wal.append(&WalRecord::Abort { txn: 2 }).unwrap();
        drop(wal);
        let (_, _, got) = Wal::open(&path).unwrap();
        assert_eq!(got.len(), 4);
        assert_eq!(got[3], (lsn, WalRecord::Abort { txn: 2 }));
    }

    #[test]
    fn flipped_byte_in_second_record_keeps_only_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wal.log");
        let lsns = write_three(&path);

        let mut bytes = std::fs::read(&path).unwrap();
        bytes[lsns[0] as usize + 6] ^= 0xFF;
        std::fs::write(&path, &bytes).unwrap();

        let (_, _, got) = Wal::open(&path).unwrap();
        assert_eq!(got, vec![(lsns[0], recs().remove(0))]);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), lsns[0]);
    }

    #[test]
    fn bad_magic_is_storage_error_and_file_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wal.log");
        let junk = b"NOTAWAL!0123456789abcdef-and-more".to_vec();
        std::fs::write(&path, &junk).unwrap();
        assert!(matches!(Wal::open(&path), Err(DbError::Storage(_))));
        assert_eq!(std::fs::read(&path).unwrap(), junk);
    }

    #[test]
    fn short_header_is_storage_error_and_file_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wal.log");
        std::fs::write(&path, b"RDBWAL01\0\0").unwrap();
        assert!(matches!(Wal::open(&path), Err(DbError::Storage(_))));
        assert_eq!(std::fs::read(&path).unwrap(), b"RDBWAL01\0\0");
    }

    #[test]
    fn torn_tail_after_header_is_truncated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wal.log");
        let (wal, _, _) = Wal::open(&path).unwrap();
        drop(wal);
        let header_len = std::fs::metadata(&path).unwrap().len();
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(&[50, 0, 0, 0, 1]).unwrap();
        drop(f);

        let (wal, _, got) = Wal::open(&path).unwrap();
        assert!(got.is_empty());
        assert_eq!(wal.records_len(), 0);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), header_len);
    }

    #[test]
    fn checkpoint_resets_log_keeps_lsns_increasing_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wal.log");
        let before = write_three(&path);
        let (mut wal, _, _) = Wal::open(&path).unwrap();
        assert!(wal.records_len() > 0);

        let state = CheckpointState { next_txn: 9, aborted: vec![4, 5] };
        wal.checkpoint(&state).unwrap();
        assert_eq!(wal.records_len(), 0);

        let after = wal.append(&WalRecord::Commit { txn: 9 }).unwrap();
        assert!(after > *before.last().unwrap());
        wal.sync().unwrap();
        drop(wal);
        assert!(!dir.path().join("wal.log.tmp").exists());

        let (wal, got_state, got) = Wal::open(&path).unwrap();
        assert_eq!(got_state, state);
        assert_eq!(got, vec![(after, WalRecord::Commit { txn: 9 })]);
        drop(wal);

        // Checkpoint with no records, reopen: state returned, nothing replayed.
        let (mut wal, _, _) = Wal::open(&path).unwrap();
        wal.checkpoint(&state).unwrap();
        drop(wal);
        let (wal, got_state, got) = Wal::open(&path).unwrap();
        assert_eq!(got_state, state);
        assert!(got.is_empty());
        assert_eq!(wal.records_len(), 0);
    }
}
