//! A table's tuples in one file of 8 KiB slotted pages.
//!
//! shortcut: every page read is kept in memory (no eviction), so a table must fit in RAM;
//! swap in a real buffer pool when tables outgrow memory.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use crate::error::DbResult;
use crate::storage::disk::DiskManager;
use crate::storage::heap::rid::Rid;
use crate::storage::page::Page;

pub struct HeapFile {
    disk: DiskManager,
    /// Pages loaded so far, by page id.
    pages: HashMap<u32, Page>,
    /// Pages modified since the last `flush`.
    dirty: BTreeSet<u32>,
}

impl HeapFile {
    /// Open or create the file.
    pub fn open(path: &Path) -> DbResult<HeapFile> {
        todo!()
    }

    /// Number of pages in the table (on disk or created in memory, whichever is larger).
    pub fn num_pages(&self) -> u32 {
        todo!()
    }

    /// Store `tuple` (MVCC header + row bytes) in the last page if it fits, else in a new page,
    /// and set that page's header LSN to `lsn`. Returns where it went.
    /// `DbError::RowTooLarge(len)` if it cannot fit even in an empty page.
    pub fn insert(&mut self, tuple: &[u8], lsn: u64) -> DbResult<Rid> {
        todo!()
    }

    /// Crash-recovery replay of an insert at a known `rid`. No-op if the page's LSN is already
    /// `>= lsn`. Otherwise (creating/initialising the page if needed) the next free slot of the
    /// page must be `rid.slot_id`; `DbError::Storage` if not. Sets the page LSN to `lsn`.
    pub fn redo_insert(&mut self, rid: Rid, tuple: &[u8], lsn: u64) -> DbResult<()> {
        todo!()
    }

    /// Overwrite the `xmax` field of the tuple at `rid` and set the page LSN to `lsn`.
    pub fn set_xmax(&mut self, rid: Rid, xmax: u64, lsn: u64) -> DbResult<()> {
        todo!()
    }

    /// Crash-recovery replay of `set_xmax`: no-op if the page's LSN is already `>= lsn`.
    pub fn redo_set_xmax(&mut self, rid: Rid, xmax: u64, lsn: u64) -> DbResult<()> {
        todo!()
    }

    /// All tuples on one page, in slot order, as owned bytes (header included).
    /// Tombstoned slots are skipped. `page_id >= num_pages()` returns an empty Vec.
    pub fn page_tuples(&mut self, page_id: u32) -> DbResult<Vec<(Rid, Vec<u8>)>> {
        todo!()
    }

    /// Write every dirty page to disk (stamping its checksum first) and clear the dirty set.
    /// Does not fsync: the WAL is the durability barrier.
    pub fn flush(&mut self) -> DbResult<()> {
        todo!()
    }
}
