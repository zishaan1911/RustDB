use std::fs::File;
use std::path::Path;

use crate::error::DbResult;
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
        todo!()
    }

    /// Append one framed record (written to the OS, not fsynced). Returns its LSN.
    pub fn append(&mut self, record: &WalRecord) -> DbResult<Lsn> {
        todo!()
    }

    /// fsync the log. Call before acknowledging a commit and before writing any data page.
    pub fn sync(&mut self) -> DbResult<()> {
        todo!()
    }
}
