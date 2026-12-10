# Storage engine

Each table is one heap file of fixed-size slotted pages. Source:
`rustdb-server/src/storage/` (`page/`, `heap/`, `disk/`).

## Pages

A page is 8192 bytes (`PAGE_SIZE` in `storage/page/layout.rs`). All integers
are little-endian. The first 22 bytes are the header:

```
offset  size  field
0       4     page_id           u32
4       4     checksum          u32, see below
8       2     slot_count        u16
10      2     free_space_ptr    u16, start of the tuple area
12      2     flags             u16, always 0; nothing reads it
14      8     lsn               u64, LSN of the last change to this page
22      ...   slot array, then free space, then tuple data
```

Layout of a page:

```
0                22          22+4*slot_count        free_space_ptr        8192
+----------------+-------------+--------------------+--------------------+
| header (22 B)  | slot array  |    free space      |  tuples (grow down)|
+----------------+-------------+--------------------+--------------------+
```

- Each slot is 4 bytes: `offset u16`, `length u16`. The slot array grows
  toward higher addresses, tuple data grows toward lower ones, starting at the
  end of the page.
- A slot with `length == 0` is a tombstone. Slot ids never change and are
  never reused: a new tuple always gets a new slot at the end of the array.
  A tombstone therefore keeps costing 4 bytes until the table is dropped.
- A tuple's address is a `Rid { page_id: u32, slot_id: u16 }`
  (`storage/heap/rid.rs`).
- Free space is the gap between the slot array and `free_space_ptr`. Inserting
  needs `tuple_len + 4` bytes of it. There is no overflow storage: the
  largest tuple is `8192 - 22 - 4 = 8166` bytes including the 16-byte tuple
  header. A bigger row fails with `ROW_TOO_LARGE`.

## Checksum

`storage/page/checksum.rs` stamps the checksum on every page when it is
written and verifies it when a page is read from disk.

It is not a CRC. The code computes `h = h * 31 + byte` (wrapping, 32-bit)
over all 8192 bytes except the four checksum bytes. It catches torn writes
and most random corruption, but it is a much weaker check than the CRC32 the
WAL uses (`crc32fast`). Replacing it would change the page format.

A page that is entirely zero is treated as "extended but never written", not
as corrupt.

## Tuples

Every tuple starts with a 16-byte MVCC header (`storage/heap/tuple_header.rs`):

```
0   8   xmin   u64, id of the inserting transaction
8   8   xmax   u64, id of the deleting transaction, 0 if none
16  ... row bytes
```

The row bytes (`storage/heap/tuple.rs`) are a null bitmap of `ceil(n/8)`
bytes, then each non-null column in order: `Int` 8 bytes (i64), `Float` 8
bytes (f64), `Bool` 1 byte, `Text` a `u32` length plus UTF-8 bytes. The
schema is not stored in the page; it comes from `catalog.json`.

Visibility rules for `xmin` and `xmax` are in [mvcc.md](mvcc.md).

## Disk manager

`storage/disk/disk_manager.rs` owns one open file and offers `read_page`,
`write_page` and `sync`. Page `n` is at byte `n * 8192`. There is no file
header, no free-page map and no page directory. `num_pages` is the file size
divided by 8192. `write_page` does not fsync; `sync` is `File::sync_all`.

## Heap file

`HeapFile` (`storage/heap/heap_file.rs`) is one table, stored as
`<data_dir>/table_<id>.tbl`.

Insert placement (`insert_target`):

1. Try pages in the `candidates` set: pages where vacuum freed space. A page
   with less than 64 bytes free is dropped from the set.
2. Otherwise use the last page if the tuple fits.
3. Otherwise start a new page at `num_pages()`.

No other page is considered. Space freed in the middle of the file is reused
only after a vacuum has put that page in `candidates`; `candidates` is in
memory and is empty after a restart, so after a restart only the last page and
new pages are tried until the next vacuum.

Scans read pages `0..num_pages()` in order and slots in order, skipping
tombstones.

## Page cache

Each heap file keeps its own cache: a map of page id to page.

- Capacity is `cache_pages` clean pages per table (`RUSTDB_CACHE_PAGES`,
  default 4096, so 32 MiB per table). Values below 16 are raised to 16.
- Eviction runs when a page is loaded. It drops the clean page with the
  oldest last-use counter. This is an approximate LRU: it scans all cached
  pages to find the victim.
- Dirty pages are never evicted. They stay in memory until `flush`, so one
  commit's worth of changes (plus anything dirty from other open
  transactions) must fit in RAM.
- There is no background writer and no pinning. Everything happens under the
  database mutex.

Writing back:

- `flush` stamps the checksum on each dirty page and writes it, in page-id
  order. It does not fsync. Commit calls it after the WAL fsync.
- `checkpoint` is `flush`, then `sync_all`, then clear the set of pages
  already logged as images (see [wal.md](wal.md)).

Reading: a page loaded from disk is checksum-verified. A failure is
`DbError::Storage("corrupt page N: ...")`, which the API reports as
`STORAGE_ERROR`. During crash recovery only, a failing or all-zero page is
replaced by an empty page instead; see [recovery.md](recovery.md).

## Page LSN

Every logged change sets the page header LSN to the LSN of its WAL record.
Inserts place the tuple first and stamp the LSN afterwards, because the slot
id is only known after placement. Recovery skips a record when the page LSN
is already at or above the record's LSN.

## Vacuum

`HeapFile::vacuum` visits every page. The caller supplies a classifier that
maps each live tuple header to one of three fates:

- `Keep`: leave it.
- `Remove`: tombstone the slot.
- `ClearXmax`: write 0 into `xmax`.

If a page has any change, vacuum first hands the page's current bytes to a
callback, unless the page was already logged since the last checkpoint. The
engine uses that callback to append a `PageImage` record. Then it applies the
fates. If anything was removed, the page is compacted: live tuples slide to
the end of the page, slot ids stay the same, tombstoned slots point at the new
free-space pointer with length 0. The page goes into `candidates`.

The engine's classifier and the conditions under which vacuum may run are in
[mvcc.md](mvcc.md). Vacuum never returns file space to the OS; the file only
grows.

## Not implemented

- No B+tree or hash indexes on disk. Indexes are in-memory ordered maps
  (`rustdb-server/src/index/mod.rs`) rebuilt from the heap at startup.
- No free-space map, no overflow pages, no page compression.
- No encryption of pages.
