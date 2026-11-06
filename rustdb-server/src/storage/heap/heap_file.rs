//! A table's tuples in one file of 8 KiB slotted pages.
//!
//! shortcut: every page read is kept in memory (no eviction), so a table must fit in RAM;
//! swap in a real buffer pool when tables outgrow memory.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Display;
use std::path::Path;

use crate::error::{DbError, DbResult};
use crate::storage::disk::DiskManager;
use crate::storage::heap::rid::Rid;
use crate::storage::heap::tuple_header::{TupleHeader, TUPLE_HEADER_SIZE};
use crate::storage::page::{
    allocate_tuple, can_fit, checksum, is_tombstone, read_slot_count, tuple_data, tuple_data_mut,
    Page, PageHeader, HEADER_SIZE, PAGE_SIZE, SLOT_SIZE,
};

fn se(e: impl Display) -> DbError {
    DbError::Storage(e.to_string())
}

pub struct HeapFile {
    disk: DiskManager,
    /// Pages loaded so far, by page id.
    pages: HashMap<u32, Page>,
    /// Pages modified since the last `flush`.
    dirty: BTreeSet<u32>,
    /// Pages whose pre-change image was handed out by `first_touch` since the last checkpoint.
    touched: BTreeSet<u32>,
    /// During crash recovery a torn (checksum-failing) page is rebuilt from empty, which is
    /// safe only because the WAL holds every change since the table was created.
    pub(crate) recovering: bool,
}

impl HeapFile {
    /// Open or create the file.
    pub fn open(path: &Path) -> DbResult<HeapFile> {
        Ok(HeapFile {
            disk: DiskManager::open(path).map_err(se)?,
            pages: HashMap::new(),
            dirty: BTreeSet::new(),
            touched: BTreeSet::new(),
            recovering: false,
        })
    }

    /// Number of pages in the table (on disk or created in memory, whichever is larger).
    pub fn num_pages(&self) -> u32 {
        let mem = self.pages.keys().max().map_or(0, |m| m + 1);
        self.disk.num_pages().max(mem)
    }

    /// Store `tuple` (MVCC header + row bytes) in the last page if it fits, else in a new page,
    /// and set that page's header LSN to `lsn`. Returns where it went.
    /// `DbError::RowTooLarge(len)` if it cannot fit even in an empty page.
    pub fn insert(&mut self, tuple: &[u8], lsn: u64) -> DbResult<Rid> {
        if tuple.len() > PAGE_SIZE - HEADER_SIZE - SLOT_SIZE {
            return Err(DbError::RowTooLarge(tuple.len()));
        }
        check_tuple(tuple)?;
        let target = self.insert_target(tuple.len())?;
        self.place(target, tuple, lsn)
    }

    /// The page `insert` would put a tuple of `len` bytes into (last page if it fits, else a new
    /// page id = `num_pages()`). `DbError::RowTooLarge` as in `insert`.
    pub fn insert_target(&mut self, len: usize) -> DbResult<u32> {
        if len > PAGE_SIZE - HEADER_SIZE - SLOT_SIZE {
            return Err(DbError::RowTooLarge(len));
        }
        let n = self.num_pages();
        if n > 0 && can_fit(self.page(n - 1)?.data(), len).map_err(se)? {
            return Ok(n - 1);
        }
        Ok(n)
    }

    /// First call for a page since open/the last `checkpoint` returns the page's current bytes
    /// (to log as a full-page image) and remembers it; later calls return `None`.
    pub fn first_touch(&mut self, page_id: u32) -> DbResult<Option<Vec<u8>>> {
        if self.touched.contains(&page_id) {
            return Ok(None);
        }
        let image = self.page(page_id)?.data().to_vec();
        self.touched.insert(page_id);
        Ok(Some(image))
    }

    /// Recovery: replace the page wholesale with `image`, creating missing pages before it.
    /// No LSN check: images always apply.
    pub fn restore_page(&mut self, page_id: u32, image: &[u8]) -> DbResult<()> {
        let buf: [u8; PAGE_SIZE] = image.try_into().map_err(|_| {
            DbError::Storage(format!("page image of {} bytes, expected {}", image.len(), PAGE_SIZE))
        })?;
        for id in self.num_pages()..page_id {
            self.page(id)?;
        }
        self.pages.insert(page_id, Page::from_bytes(buf));
        self.dirty.insert(page_id);
        self.touched.insert(page_id);
        Ok(())
    }

    /// `flush`, then fsync the file, then forget which pages were touched.
    pub fn checkpoint(&mut self) -> DbResult<()> {
        self.flush()?;
        self.disk.sync().map_err(se)?;
        self.touched.clear();
        Ok(())
    }

    /// Crash-recovery replay of an insert at a known `rid`. No-op if the page's LSN is already
    /// `>= lsn`. Otherwise (creating/initialising the page if needed) the next free slot of the
    /// page must be `rid.slot_id`; `DbError::Storage` if not. Sets the page LSN to `lsn`.
    pub fn redo_insert(&mut self, rid: Rid, tuple: &[u8], lsn: u64) -> DbResult<()> {
        check_tuple(tuple)?;
        // Pages lost past the end of the file, including any between it and `rid`.
        for id in self.num_pages()..rid.page_id {
            self.page(id)?;
        }
        let page = self.page(rid.page_id)?;
        if PageHeader::get_lsn(page).map_err(se)? >= lsn {
            return Ok(());
        }
        let next = read_slot_count(page.data()).map_err(se)?;
        if next != rid.slot_id {
            return Err(DbError::Storage(format!(
                "redo insert: next free slot of page {} is {}, log says {}",
                rid.page_id, next, rid.slot_id
            )));
        }
        self.place(rid.page_id, tuple, lsn)?;
        Ok(())
    }

    /// Overwrite the `xmax` field of the tuple at `rid` and set the page LSN to `lsn`.
    pub fn set_xmax(&mut self, rid: Rid, xmax: u64, lsn: u64) -> DbResult<()> {
        self.apply_xmax(rid, xmax, lsn, false)
    }

    /// Stamp a page's LSN after the fact (an insert's rid, and so its log record, is only known
    /// once the tuple is placed).
    pub fn set_page_lsn(&mut self, page_id: u32, lsn: u64) -> DbResult<()> {
        PageHeader::set_lsn(self.page(page_id)?, lsn).map_err(se)?;
        self.dirty.insert(page_id);
        Ok(())
    }

    /// Crash-recovery replay of `set_xmax`: no-op if the page's LSN is already `>= lsn`.
    pub fn redo_set_xmax(&mut self, rid: Rid, xmax: u64, lsn: u64) -> DbResult<()> {
        self.apply_xmax(rid, xmax, lsn, true)
    }

    /// All tuples on one page, in slot order, as owned bytes (header included).
    /// Tombstoned slots are skipped. `page_id >= num_pages()` returns an empty Vec.
    pub fn page_tuples(&mut self, page_id: u32) -> DbResult<Vec<(Rid, Vec<u8>)>> {
        if page_id >= self.num_pages() {
            return Ok(Vec::new());
        }
        let data = self.page(page_id)?.data();
        let mut out = Vec::new();
        for slot_id in 0..read_slot_count(data).map_err(se)? {
            if !is_tombstone(data, slot_id).map_err(se)? {
                out.push((Rid { page_id, slot_id }, tuple_data(data, slot_id).map_err(se)?.to_vec()));
            }
        }
        Ok(out)
    }

    /// Write every dirty page to disk (stamping its checksum first) and clear the dirty set.
    /// Does not fsync: the WAL is the durability barrier.
    pub fn flush(&mut self) -> DbResult<()> {
        for &pid in &self.dirty {
            let page = self
                .pages
                .get_mut(&pid)
                .ok_or_else(|| DbError::Internal(format!("dirty page {} not in memory", pid)))?;
            checksum::write(page.data_mut()).map_err(se)?;
            self.disk.write_page(pid, page.data()).map_err(se)?;
        }
        self.dirty.clear();
        Ok(())
    }

    /// The in-memory page, loading it (checksum-verified) from disk, or initialising a fresh
    /// one if it lies beyond the file.
    fn page(&mut self, pid: u32) -> DbResult<&mut Page> {
        if !self.pages.contains_key(&pid) {
            let page = if pid < self.disk.num_pages() {
                let mut buf = [0u8; PAGE_SIZE];
                self.disk.read_page(pid, &mut buf).map_err(se)?;
                // All zeroes: the file was extended but the page write never landed.
                let unwritten = buf.iter().all(|&b| b == 0);
                match checksum::verify(&buf) {
                    Ok(()) if !unwritten => Page::from_bytes(buf),
                    Err(e) if !self.recovering => {
                        return Err(DbError::Storage(format!("corrupt page {}: {}", pid, e)))
                    }
                    _ => {
                        let mut page = Page::new();
                        PageHeader::initialize(&mut page, pid).map_err(se)?;
                        self.dirty.insert(pid);
                        page
                    }
                }
            } else {
                let mut page = Page::new();
                PageHeader::initialize(&mut page, pid).map_err(se)?;
                self.dirty.insert(pid);
                page
            };
            self.pages.insert(pid, page);
        }
        Ok(self.pages.get_mut(&pid).expect("page just inserted"))
    }

    /// Append `tuple` to page `pid` (which must have room) and stamp the page LSN.
    fn place(&mut self, pid: u32, tuple: &[u8], lsn: u64) -> DbResult<Rid> {
        let page = self.page(pid)?;
        let (slot_id, _) = allocate_tuple(page.data_mut(), tuple.len()).map_err(se)?;
        tuple_data_mut(page.data_mut(), slot_id)
            .map_err(se)?
            .copy_from_slice(tuple);
        PageHeader::set_lsn(page, lsn).map_err(se)?;
        self.dirty.insert(pid);
        Ok(Rid { page_id: pid, slot_id })
    }

    fn apply_xmax(&mut self, rid: Rid, xmax: u64, lsn: u64, redo: bool) -> DbResult<()> {
        if rid.page_id >= self.num_pages() {
            return Err(DbError::Storage(format!("page {} does not exist", rid.page_id)));
        }
        let page = self.page(rid.page_id)?;
        if redo && PageHeader::get_lsn(page).map_err(se)? >= lsn {
            return Ok(());
        }
        let tuple = tuple_data_mut(page.data_mut(), rid.slot_id).map_err(se)?;
        check_tuple(tuple)?;
        let mut header = TupleHeader::read(tuple);
        header.xmax = xmax;
        header.write(tuple);
        PageHeader::set_lsn(page, lsn).map_err(se)?;
        self.dirty.insert(rid.page_id);
        Ok(())
    }
}

/// A tuple must carry its MVCC header (also keeps a slot from looking like a tombstone).
fn check_tuple(tuple: &[u8]) -> DbResult<()> {
    if tuple.len() < TUPLE_HEADER_SIZE {
        return Err(DbError::Storage(format!("tuple of {} bytes has no header", tuple.len())));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tup(xmin: u64, fill: u8, len: usize) -> Vec<u8> {
        let mut t = vec![fill; len];
        TupleHeader { xmin, xmax: 0 }.write(&mut t);
        t
    }

    #[test]
    fn insert_spills_to_second_page() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = HeapFile::open(&dir.path().join("t.heap")).unwrap();
        let rids: Vec<Rid> = (0..3).map(|i| h.insert(&tup(i, 1, 3000), i + 1).unwrap()).collect();
        assert_eq!(rids[0], Rid { page_id: 0, slot_id: 0 });
        assert_eq!(rids[1], Rid { page_id: 0, slot_id: 1 });
        assert_eq!(rids[2], Rid { page_id: 1, slot_id: 0 });
        assert_eq!(h.num_pages(), 2);
    }

    #[test]
    fn too_large_row_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = HeapFile::open(&dir.path().join("t.heap")).unwrap();
        let n = PAGE_SIZE - HEADER_SIZE - SLOT_SIZE;
        assert_eq!(h.insert(&tup(1, 0, n + 1), 1), Err(DbError::RowTooLarge(n + 1)));
        assert!(h.insert(&tup(1, 0, n), 1).is_ok());
    }

    #[test]
    fn page_tuples_returns_inserted_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = HeapFile::open(&dir.path().join("t.heap")).unwrap();
        let (a, b) = (tup(1, 7, 40), tup(2, 9, 20));
        let ra = h.insert(&a, 1).unwrap();
        let rb = h.insert(&b, 2).unwrap();
        assert_eq!(h.page_tuples(0).unwrap(), vec![(ra, a), (rb, b)]);
        assert!(h.page_tuples(5).unwrap().is_empty());
    }

    #[test]
    fn set_xmax_persists_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.heap");
        let mut h = HeapFile::open(&path).unwrap();
        let rid = h.insert(&tup(3, 5, 30), 1).unwrap();
        h.set_xmax(rid, 42, 2).unwrap();
        assert_eq!(TupleHeader::read(&h.page_tuples(0).unwrap()[0].1).xmax, 42);
        h.flush().unwrap();
        let mut h2 = HeapFile::open(&path).unwrap();
        let t = &h2.page_tuples(0).unwrap()[0].1;
        assert_eq!(TupleHeader::read(t), TupleHeader { xmin: 3, xmax: 42 });
    }

    #[test]
    fn flush_and_reopen_sees_same_tuples() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.heap");
        let mut h = HeapFile::open(&path).unwrap();
        for i in 0..4 {
            h.insert(&tup(i, i as u8, 3000), i + 1).unwrap();
        }
        h.flush().unwrap();
        let mut h2 = HeapFile::open(&path).unwrap();
        assert_eq!(h2.num_pages(), 2);
        for p in 0..2 {
            assert_eq!(h.page_tuples(p).unwrap(), h2.page_tuples(p).unwrap());
        }
    }

    #[test]
    fn corrupt_byte_fails_page_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.heap");
        let mut h = HeapFile::open(&path).unwrap();
        h.insert(&tup(1, 2, 50), 1).unwrap();
        h.flush().unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[100] ^= 0xFF;
        std::fs::write(&path, bytes).unwrap();
        let mut h2 = HeapFile::open(&path).unwrap();
        let err = h2.page_tuples(0).unwrap_err();
        assert!(matches!(err, DbError::Storage(m) if m.contains("corrupt page 0")));
    }

    #[test]
    fn redo_insert_is_lsn_guarded_and_recreates_lost_pages() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = HeapFile::open(&dir.path().join("t.heap")).unwrap();
        let t = tup(1, 3, 25);
        let rid = h.insert(&t, 5).unwrap();
        // Already applied: no-op, not a slot-mismatch error.
        h.redo_insert(rid, &t, 5).unwrap();
        assert_eq!(h.page_tuples(0).unwrap().len(), 1);

        // A page that never reached disk, two past the end.
        let lost = Rid { page_id: 2, slot_id: 0 };
        h.redo_insert(lost, &t, 9).unwrap();
        assert_eq!(h.num_pages(), 3);
        assert_eq!(h.page_tuples(2).unwrap(), vec![(lost, t.clone())]);
        assert!(h.page_tuples(1).unwrap().is_empty());
        // Wrong slot is rejected.
        let bad = Rid { page_id: 2, slot_id: 5 };
        assert!(matches!(h.redo_insert(bad, &t, 10), Err(DbError::Storage(_))));
    }

    #[test]
    fn insert_target_matches_insert() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = HeapFile::open(&dir.path().join("t.heap")).unwrap();
        assert_eq!(h.insert_target(3000).unwrap(), 0);
        for i in 0..3 {
            let want = h.insert_target(3000).unwrap();
            assert_eq!(h.insert(&tup(i, 1, 3000), i + 1).unwrap().page_id, want);
        }
        assert_eq!(h.num_pages(), 2);
        assert!(matches!(h.insert_target(PAGE_SIZE), Err(DbError::RowTooLarge(_))));
    }

    #[test]
    fn first_touch_once_until_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = HeapFile::open(&dir.path().join("t.heap")).unwrap();
        let before = h.first_touch(0).unwrap().unwrap();
        assert_eq!(before.len(), PAGE_SIZE);
        h.insert(&tup(1, 1, 30), 1).unwrap();
        assert!(h.first_touch(0).unwrap().is_none());
        // The image is the page as it was before the insert.
        let mut p = Page::from_bytes(before.try_into().unwrap());
        assert_eq!(read_slot_count(p.data_mut()).unwrap(), 0);
        h.checkpoint().unwrap();
        let after = h.first_touch(0).unwrap().unwrap();
        assert_eq!(read_slot_count(&after).unwrap(), 1);
    }

    #[test]
    fn restore_page_overwrites_and_creates_gaps() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = HeapFile::open(&dir.path().join("t.heap")).unwrap();
        assert!(matches!(h.restore_page(0, &[0u8; 10]), Err(DbError::Storage(_))));
        let rid = h.insert(&tup(1, 1, 30), 1).unwrap();
        // A plain insert does not count as a touch: the engine calls first_touch itself.
        assert!(h.first_touch(0).unwrap().is_some());
        let mut empty = Page::new();
        PageHeader::initialize(&mut empty, 0).unwrap();
        h.restore_page(0, empty.data()).unwrap();
        assert!(h.page_tuples(rid.page_id).unwrap().is_empty());
        h.restore_page(3, empty.data()).unwrap();
        assert_eq!(h.num_pages(), 4);
        assert!(h.first_touch(3).unwrap().is_none());
    }

    #[test]
    fn checkpoint_persists_and_resets_touch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.heap");
        let mut h = HeapFile::open(&path).unwrap();
        h.insert(&tup(1, 4, 30), 1).unwrap();
        assert!(h.first_touch(0).unwrap().is_some());
        h.checkpoint().unwrap();
        assert!(h.first_touch(0).unwrap().is_some());
        let mut h2 = HeapFile::open(&path).unwrap();
        assert_eq!(h2.page_tuples(0).unwrap().len(), 1);
    }

    #[test]
    fn redo_set_xmax_is_lsn_guarded() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = HeapFile::open(&dir.path().join("t.heap")).unwrap();
        let rid = h.insert(&tup(1, 0, 20), 5).unwrap();
        h.redo_set_xmax(rid, 8, 5).unwrap();
        assert_eq!(TupleHeader::read(&h.page_tuples(0).unwrap()[0].1).xmax, 0);
        h.redo_set_xmax(rid, 8, 6).unwrap();
        assert_eq!(TupleHeader::read(&h.page_tuples(0).unwrap()[0].1).xmax, 8);
    }
}
