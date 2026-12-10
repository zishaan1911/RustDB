# Write-ahead log

The WAL is one file, `<data_dir>/wal.log`. It is redo-only: it records what
to re-apply, never how to undo. Uncommitted changes need no undo because MVCC
hides them (see [mvcc.md](mvcc.md)). Source: `rustdb-server/src/wal/`
(`writer.rs`, `reader.rs`, `record.rs`, `checksum.rs`), driven by
`executor/engine.rs`.

## File layout

```
+--------+----------+----------------------------+---------+---------+-----
| MAGIC  | lsn_base | header frame               | frame 1 | frame 2 | ...
| 8 B    | u64 LE   | (CheckpointState)          |         |         |
+--------+----------+----------------------------+---------+---------+-----
```

`MAGIC` is the ASCII bytes `RDBWAL01`.

Every frame, in the header and after it, has the same shape:

```
u32 LE payload length | payload | u32 LE CRC32 of payload
```

The CRC is real CRC32 (`crc32fast`). The length field is not covered by the
CRC; a damaged length makes the frame read past its bounds or fail its CRC,
and both are treated as the end of the log.

### Header payload: checkpoint state

```
next_txn   u64    first transaction id not yet assigned at the checkpoint
count      u32
aborted    u64 * count   ids below next_txn that never committed
```

A brand-new log has `next_txn = 0` and no aborted ids. Decoding rejects
truncated input and trailing bytes, and does not allocate from the count
before reading the ids, so a garbage count cannot exhaust memory.

## Records

A record payload is one tag byte, then fields in order, little-endian. A byte
string is `u32 length` plus the bytes.

| Tag | Record | Fields |
| --- | --- | --- |
| 1 | `Insert` | `txn u64`, `table u32`, `page_id u32`, `slot_id u16`, `tuple` (full stored tuple: 16-byte MVCC header plus row bytes) |
| 2 | `Delete` | `txn u64`, `table u32`, `page_id u32`, `slot_id u16`. Means "set the tuple's xmax to `txn`". |
| 3 | `Commit` | `txn u64` |
| 4 | `Abort` | `txn u64` |
| 5 | `PageImage` | `table u32`, `page_id u32`, `image` (8192 bytes). Belongs to no transaction (`txn()` is 0). |

There is no record for `UPDATE`: it is logged as a `Delete` of the old
version followed by an `Insert` of the new one. There are no records for DDL;
the catalog is its own file ([recovery.md](recovery.md)). There is no record
for vacuum's per-tuple changes; vacuum logs `PageImage` records instead.

Decoding fails on an unknown tag, truncation or trailing bytes. The reader
treats a record that fails to decode like a bad frame: it stops there.

## LSNs

An LSN is `lsn_base` plus the file offset just past the record's frame. It is
always greater than zero, and strictly increasing across the life of the
database. The page header stores the LSN of its last change, and recovery
compares it against the record's LSN.

`lsn_base` is 0 in a new log. A checkpoint creates a fresh file whose
`lsn_base` is the previous `lsn_base` plus the previous end offset, so LSNs
keep growing across checkpoints.

## Appending and fsync

`Wal::append` seeks to the end, writes the framed record to the OS, and
returns the LSN. It does not fsync. `Wal::sync` is `sync_data`.

The log is fsynced at these points:

1. **Commit.** The engine appends `Commit`, then syncs. Only after that does
   it mark the transaction committed and flush dirty pages. The commit is not
   acknowledged to the client before the fsync returns. A write transaction
   whose `Commit` append or fsync fails is marked aborted in memory and the
   error is returned. If the record had actually reached the disk, recovery
   will still treat it as committed.
2. **Start of a checkpoint**, before data pages are fsynced.
3. **Creating a new log**, and **truncating a torn tail** at open
   (`sync_all` and `sync_data` respectively).
4. **Backup**, before the files are copied.

Not fsynced: `Insert`, `Delete` and `PageImage` records on their own; they
become durable with the next commit or checkpoint. `Abort` is appended on a
best-effort basis and never fsynced. Each commit does its own fsync; there is
no group commit.

Ordering rule: no data page is written to disk before the log records that
describe it are fsynced. Pages are written only by commit (after its sync),
by checkpoint (after its sync) and by backup (after its sync). All of that
happens while holding the database mutex, so no new record can slip in
between the sync and the page writes.

Read-only transactions write nothing to the WAL.

## Page images

The first time a page is changed after a checkpoint, the engine appends a
`PageImage` record with the page's bytes as they were before the change, then
appends the change record. `HeapFile::first_touch` tracks which pages have
been imaged; a checkpoint clears that set. Vacuum does the same before it
modifies a page.

The purpose is torn-page repair. If a crash interrupts the write of an 8 KiB
page, the page on disk is part old, part new. Recovery replaces it with the
image and redoes every logged change after it. A page only reaches disk after
the log is fsynced, so an image is always durable before the page can be torn.

Cost: the first write to each page per checkpoint cycle adds about 8 KiB to
the log.

## Checkpoints

`Inner::checkpoint` in `executor/engine.rs`:

1. Fsync the WAL.
2. For every table: flush dirty pages, fsync the file, clear the imaged-pages
   set.
3. `Wal::checkpoint`: write `wal.log.tmp` with a new header carrying
   `next_txn` and the sorted aborted ids, fsync it, rename it over `wal.log`,
   then fsync the directory (best effort; opening a directory fails on
   Windows).

The rename is the commit point. A crash before it leaves the old log intact,
and recovery just replays it. On Windows the old file handle is closed before
the rename; if the rename fails, the old file is reopened and the WAL stays
usable.

A checkpoint requires that no transaction is active, because it discards the
log records of any transaction still running. `Database::checkpoint` returns
`false` and does nothing in that case.

When checkpoints happen:

- At startup, after recovery.
- At graceful shutdown (Ctrl-C handler in `main.rs`), if no transaction is
  active.
- When a transaction finishes, no transaction is active, and the log holds at
  least `checkpoint_bytes` (16 MiB, from `Options::default()`; it is not a
  config setting). This path runs a vacuum and then a checkpoint
  (`vacuum_all`). If it fails, the error goes to stderr and is retried at the
  next transaction end.
- On `POST /admin/checkpoint` (checkpoint only) and on `POST /admin/vacuum`
  or the SQL statement `VACUUM` (vacuum, then checkpoint).

A long-lived open transaction therefore blocks checkpoints and lets the log
grow. Idle explicit transactions are rolled back after 300 seconds; see
[mvcc.md](mvcc.md).

## Not implemented

- WAL shipping, archiving, point-in-time recovery, replication.
- Segmented logs, log compression or encryption.
- Group commit.
- Undo records.
