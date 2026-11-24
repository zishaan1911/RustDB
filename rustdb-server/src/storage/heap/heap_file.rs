//! A table's tuples in one file of 8 KiB slotted pages.
//!
//! Clean pages are cached with approximate-LRU eviction; dirty pages stay in memory until
//! `flush`, so a single commit's changes must fit in RAM.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Display;
use std::path::Path;

use crate::error::{DbError, DbResult};
use crate::storage::disk::DiskManager;
use crate::storage::heap::rid::Rid;
use crate::storage::heap::tuple_header::{TupleHeader, TUPLE_HEADER_SIZE};
use crate::storage::page::{
    allocate_tuple, can_fit, checksum, free_space, is_tombstone, read_slot, read_slot_count,
    tombstone_slot, tuple_data, tuple_data_mut, write_free_space_ptr, write_slot, Page,
    PageHeader, HEADER_SIZE, PAGE_SIZE, SLOT_SIZE,
};

/// Free space below which a vacuumed page is no longer worth trying for inserts.
const MIN_USEFUL_FREE: usize = 64;
const MIN_CACHE_CAPACITY: usize = 16;

fn se(e: impl Display) -> DbError {
    DbError::Storage(e.to_string())
}

/// What vacuum does with one live (non-tombstone) tuple.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TupleFate {
    Keep,
    Remove,
    ClearXmax,
}

pub struct HeapFile {
    disk: DiskManager,
    /// Pages loaded so far, by page id.
    pages: HashMap<u32, Page>,
    /// Pages modified since the last `flush`.
    dirty: BTreeSet<u32>,
    /// Pages whose pre-change image was handed out by `first_touch` since the last checkpoint.
    touched: BTreeSet<u32>,
    /// Access counter value at each page's last use (approximate LRU).
    last_use: HashMap<u32, u64>,
    clock: u64,
    /// Max clean pages kept in memory.
    capacity: usize,
    /// Pages where vacuum freed space, tried first by `insert_target`.
    candidates: BTreeSet<u32>,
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
            last_use: HashMap::new(),
            clock: 0,
            capacity: 4096,
            candidates: BTreeSet::new(),
            recovering: false,
        })
    }

    /// Keep at most `n` (values below 16 are raised to 16) clean pages cached; dirty pages are
    /// never evicted (they are flushed at commit).
    pub fn set_cache_capacity(&mut self, n: usize) {
        self.capacity = n.max(MIN_CACHE_CAPACITY);
        self.evict(None);
    }

    /// Pages currently held in memory.
    pub fn cached_pages(&self) -> usize {
        self.pages.len()
    }

    /// The tuple at `rid`, or None if the page or slot does not exist or the slot is a tombstone.
    pub fn get(&mut self, rid: Rid) -> DbResult<Option<Vec<u8>>> {
        if rid.page_id >= self.num_pages() {
            return Ok(None);
        }
        let data = self.page(rid.page_id)?.data();
        if rid.slot_id >= read_slot_count(data).map_err(se)?
            || is_tombstone(data, rid.slot_id).map_err(se)?
        {
            return Ok(None);
        }
        Ok(Some(tuple_data(data, rid.slot_id).map_err(se)?.to_vec()))
    }

    /// Visit every page. Where some tuple's fate is not `Keep`, hand `before_change` the page's
    /// bytes if it is untouched since the last checkpoint, then tombstone the `Remove` tuples,
    /// zero the xmax of `ClearXmax` tuples and compact the data area (slot ids never change).
    /// Returns the number of tuples removed.
    pub fn vacuum(
        &mut self,
        classify: &dyn Fn(&TupleHeader) -> TupleFate,
        before_change: &mut dyn FnMut(u32, Vec<u8>) -> DbResult<()>,
    ) -> DbResult<u64> {
        let mut removed = 0u64;
        for pid in 0..self.num_pages() {
            let data = self.page(pid)?.data();
            let mut changes = Vec::new();
            for slot in 0..read_slot_count(data).map_err(se)? {
                if is_tombstone(data, slot).map_err(se)? {
                    continue;
                }
                let tuple = tuple_data(data, slot).map_err(se)?;
                check_tuple(tuple)?;
                match classify(&TupleHeader::read(tuple)) {
                    TupleFate::Keep => {}
                    fate => changes.push((slot, fate)),
                }
            }
            if changes.is_empty() {
                continue;
            }
            if !self.touched.contains(&pid) {
                let image = self.page(pid)?.data().to_vec();
                before_change(pid, image)?;
                self.touched.insert(pid);
            }
            let buf = self.page(pid)?.data_mut();
            let mut any_removed = false;
            for (slot, fate) in changes {
                if fate == TupleFate::Remove {
                    tombstone_slot(buf, slot).map_err(se)?;
                    removed += 1;
                    any_removed = true;
                } else {
                    let tuple = tuple_data_mut(buf, slot).map_err(se)?;
                    let mut header = TupleHeader::read(tuple);
                    header.xmax = 0;
                    header.write(tuple);
                }
            }
            if any_removed {
                compact(buf)?;
            }
            self.dirty.insert(pid);
            if any_removed {
                self.candidates.insert(pid);
            }
        }
        Ok(removed)
    }

    /// Drop clean pages, least recently used first, until at most `capacity` clean pages remain.
    /// Dirty pages and `keep` are never evicted.
    fn evict(&mut self, keep: Option<u32>) {
        let mut clean = self.pages.len() - self.dirty.len().min(self.pages.len());
        while clean > self.capacity {
            let victim = self
                .pages
                .keys()
                .filter(|p| !self.dirty.contains(*p) && Some(**p) != keep)
                .min_by_key(|p| self.last_use.get(*p).copied().unwrap_or(0))
                .copied();
            let Some(v) = victim else { break };
            self.pages.remove(&v);
            self.last_use.remove(&v);
            clean -= 1;
        }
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
        for pid in self.candidates.iter().copied().collect::<Vec<_>>() {
            let free = free_space(self.page(pid)?.data()).map_err(se)?;
            if free < MIN_USEFUL_FREE {
                self.candidates.remove(&pid);
            } else if free >= len + SLOT_SIZE {
                return Ok(pid);
            }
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
        self.clock += 1;
        self.last_use.insert(pid, self.clock);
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
            self.evict(Some(pid));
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

/// Slide live tuples up against the end of the page so tombstoned bytes become free space.
/// Slot ids stay; dead slots point at the new free-space pointer to keep every offset in range.
fn compact(page: &mut [u8]) -> DbResult<()> {
    let mut live = Vec::new();
    for slot in 0..read_slot_count(page).map_err(se)? {
        let (offset, len) = read_slot(page, slot).map_err(se)?;
        if len != 0 {
            live.push((offset, len, slot));
        }
    }
    // Highest offset first: each tuple only moves up, into space already vacated.
    live.sort_by_key(|&(offset, _, _)| std::cmp::Reverse(offset));
    let mut ptr = PAGE_SIZE;
    for (offset, len, slot) in live {
        let new = ptr - len as usize;
        page.copy_within(offset as usize..offset as usize + len as usize, new);
        write_slot(page, slot, new as u16, len).map_err(se)?;
        ptr = new;
    }
    for slot in 0..read_slot_count(page).map_err(se)? {
        if is_tombstone(page, slot).map_err(se)? {
            write_slot(page, slot, ptr as u16, 0).map_err(se)?;
        }
    }
    write_free_space_ptr(page, ptr as u16).map_err(se)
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
    fn get_existing_missing_tombstone_and_out_of_range() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = HeapFile::open(&dir.path().join("t.heap")).unwrap();
        let t = tup(1, 6, 30);
        let rid = h.insert(&t, 1).unwrap();
        assert_eq!(h.get(rid).unwrap(), Some(t));
        assert_eq!(h.get(Rid { page_id: 0, slot_id: 9 }).unwrap(), None);
        assert_eq!(h.get(Rid { page_id: 7, slot_id: 0 }).unwrap(), None);
        h.set_xmax(rid, 2, 2).unwrap();
        h.vacuum(&|_| TupleFate::Remove, &mut |_, _| Ok(())).unwrap();
        assert_eq!(h.get(rid).unwrap(), None);
    }

    #[test]
    fn vacuum_removes_clears_compacts_and_logs_once_per_cycle() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.heap");
        let mut h = HeapFile::open(&path).unwrap();
        let a = h.insert(&tup(1, 1, 1000), 1).unwrap();
        let b = h.insert(&tup(2, 2, 1000), 2).unwrap();
        let c = h.insert(&tup(3, 3, 1000), 3).unwrap();
        h.set_xmax(b, 5, 4).unwrap();
        h.set_xmax(c, 9, 5).unwrap();
        h.checkpoint().unwrap();
        let pre = h.pages[&0].data().to_vec();
        let free_before = free_space(h.pages[&0].data()).unwrap();

        let classify = |hd: &TupleHeader| match hd.xmax {
            5 => TupleFate::Remove,
            9 => TupleFate::ClearXmax,
            _ => TupleFate::Keep,
        };
        let mut calls: Vec<(u32, Vec<u8>)> = Vec::new();
        let n = h
            .vacuum(&classify, &mut |p, img| {
                calls.push((p, img));
                Ok(())
            })
            .unwrap();
        assert_eq!(n, 1);
        assert_eq!(calls, vec![(0, pre)]);
        assert_eq!(free_space(h.pages[&0].data()).unwrap(), free_before + 1000);
        assert_eq!(h.get(a).unwrap(), Some(tup(1, 1, 1000)));
        assert_eq!(h.get(b).unwrap(), None);
        assert_eq!(h.get(c).unwrap(), Some(tup(3, 3, 1000)));

        // Same checkpoint cycle: no second image.
        h.set_xmax(a, 5, 6).unwrap();
        let n = h.vacuum(&classify, &mut |_, _| panic!("already touched")).unwrap();
        assert_eq!(n, 1);

        h.checkpoint().unwrap();
        let mut h2 = HeapFile::open(&path).unwrap();
        assert_eq!(h2.get(a).unwrap(), None);
        assert_eq!(h2.get(c).unwrap(), Some(tup(3, 3, 1000)));
        assert_eq!(h2.page_tuples(0).unwrap().len(), 1);
    }

    #[test]
    fn insert_reuses_vacuumed_space_in_earlier_page() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = HeapFile::open(&dir.path().join("t.heap")).unwrap();
        let first = h.insert(&tup(1, 1, 3000), 1).unwrap();
        h.insert(&tup(2, 2, 3000), 2).unwrap();
        h.insert(&tup(3, 3, 3000), 3).unwrap();
        assert_eq!(h.num_pages(), 2);
        h.set_xmax(first, 7, 4).unwrap();
        h.vacuum(&|hd| if hd.xmax == 7 { TupleFate::Remove } else { TupleFate::Keep }, &mut |_, _| Ok(()))
            .unwrap();
        assert_eq!(h.insert_target(3000).unwrap(), 0);
        assert_eq!(h.insert(&tup(4, 4, 3000), 5).unwrap().page_id, 0);
    }

    #[test]
    fn cache_stays_bounded_while_scanning() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.heap");
        let mut h = HeapFile::open(&path).unwrap();
        for i in 0..200u64 {
            h.insert(&tup(i, i as u8, 3000), i + 1).unwrap();
        }
        h.flush().unwrap();
        let mut h2 = HeapFile::open(&path).unwrap();
        h2.set_cache_capacity(1);
        assert_eq!(h2.num_pages(), 100);
        for p in 0..100u32 {
            let tuples = h2.page_tuples(p).unwrap();
            assert_eq!(tuples.len(), 2);
            for (k, (_, t)) in tuples.iter().enumerate() {
                let i = p as u64 * 2 + k as u64;
                assert_eq!(*t, tup(i, i as u8, 3000));
            }
            assert!(h2.cached_pages() <= 16);
        }
    }

    #[test]
    fn dirty_pages_are_not_evicted() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = HeapFile::open(&dir.path().join("t.heap")).unwrap();
        for i in 0..40u64 {
            h.insert(&tup(i, 1, 3000), i + 1).unwrap();
        }
        h.set_cache_capacity(16);
        assert_eq!(h.cached_pages(), 20);
        h.flush().unwrap();
        h.set_cache_capacity(16);
        assert_eq!(h.cached_pages(), 16);
        assert_eq!(h.page_tuples(0).unwrap().len(), 2);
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
