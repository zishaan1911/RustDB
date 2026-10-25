use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::error::DbResult;
use crate::wal::checksum;
use crate::wal::reader;
use crate::wal::record::{Lsn, WalRecord};

pub struct Wal {
    file: File,
    /// Current end of the log; the next record starts here.
    end: u64,
}

impl Wal {
    /// Open or create the log, read every valid record (see `reader::read_all`), truncate any
    /// torn tail, and position at the end. Returns the records for crash recovery.
    pub fn open(path: &Path) -> DbResult<(Wal, Vec<(Lsn, WalRecord)>)> {
        let mut file = OpenOptions::new().read(true).write(true).create(true).open(path)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let (records, valid_len) = reader::read_all(&bytes);
        if valid_len < bytes.len() as u64 {
            file.set_len(valid_len)?;
            file.sync_data()?;
        }
        Ok((Wal { file, end: valid_len }, records))
    }

    /// Append one framed record (written to the OS, not fsynced). Returns its LSN.
    pub fn append(&mut self, record: &WalRecord) -> DbResult<Lsn> {
        let payload = record.encode();
        let mut buf = (payload.len() as u32).to_le_bytes().to_vec();
        buf.extend(checksum::frame(&payload));
        self.file.seek(SeekFrom::Start(self.end))?;
        self.file.write_all(&buf)?;
        self.end += buf.len() as u64;
        Ok(self.end)
    }

    /// fsync the log. Call before acknowledging a commit and before writing any data page.
    pub fn sync(&mut self) -> DbResult<()> {
        self.file.sync_data()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::heap::Rid;

    fn recs() -> Vec<WalRecord> {
        vec![
            WalRecord::Insert {
                txn: 1,
                table: "t".into(),
                rid: Rid { page_id: 1, slot_id: 2 },
                tuple: vec![9, 8, 7],
            },
            WalRecord::Delete { txn: 1, table: "t".into(), rid: Rid { page_id: 1, slot_id: 2 } },
            WalRecord::Commit { txn: 1 },
        ]
    }

    fn write_three(path: &Path) -> Vec<Lsn> {
        let (mut wal, got) = Wal::open(path).unwrap();
        assert!(got.is_empty());
        let lsns = recs().iter().map(|r| wal.append(r).unwrap()).collect();
        wal.sync().unwrap();
        lsns
    }

    #[test]
    fn append_reopen_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wal.log");
        let lsns = write_three(&path);
        assert!(lsns.windows(2).all(|w| w[0] < w[1]) && lsns[0] > 0);

        let (_, got) = Wal::open(&path).unwrap();
        let expected: Vec<_> = lsns.into_iter().zip(recs()).collect();
        assert_eq!(got, expected);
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

        let (mut wal, got) = Wal::open(&path).unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), good);

        let lsn = wal.append(&WalRecord::Abort { txn: 2 }).unwrap();
        drop(wal);
        let (_, got) = Wal::open(&path).unwrap();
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

        let (_, got) = Wal::open(&path).unwrap();
        assert_eq!(got, vec![(lsns[0], recs().remove(0))]);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), lsns[0]);
    }
}
