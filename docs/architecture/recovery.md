# Recovery

There is one recovery path, and it runs on every startup. A clean shutdown is
not special: it just leaves an almost-empty log. Source:
`Database::open_with` in `rustdb-server/src/executor/engine.rs`, with
`wal/reader.rs`, `wal/writer.rs` and `storage/heap/heap_file.rs`.

## Startup sequence

1. **Load the catalog.** `Catalog::open` reads `catalog.json`, or starts empty
   if it is missing. A file that does not parse fails startup with
   `corrupt catalog.json: ...`.
2. **Open every table's heap file** (`table_<id>.tbl`, created if missing) and
   set `recovering = true` on it.
3. **Delete orphan table files.** Any `table_<n>.tbl` whose id is not in the
   catalog is removed. This covers a `DROP TABLE` that crashed after updating
   the catalog but before deleting the file.
4. **Open the WAL** (`Wal::open`).
   - Empty or missing file: write a fresh header and fsync.
   - Otherwise parse the header. Wrong magic, a short header, or a header whose
     CRC fails is an error, and startup stops with the file untouched
     (`bad WAL header` / `corrupt WAL header`).
   - Read frames from the end of the header until the first frame that is
     truncated, fails its CRC or fails to decode. Everything from there on is a
     torn tail: the file is truncated to the valid prefix and fsynced.
5. **Replay the records in log order.** Records for table ids that are no
   longer in the catalog are skipped (they belong to a dropped table).
   - `PageImage`: replace the page wholesale with the image, creating any
     missing pages before it. No LSN check.
   - `Insert`: if the page's LSN is already at or above the record's LSN, do
     nothing. Otherwise the page's next free slot must equal the logged slot
     id, and the tuple is placed there. A mismatch is a `STORAGE_ERROR` and
     startup fails.
   - `Delete`: if the page LSN is below the record's LSN, set the tuple's
     `xmax` to the record's transaction id.
   - `Commit`: remember the transaction id as committed.
   - `Abort`: ignored. Aborts are found by absence of `Commit`.
   While replaying, the engine also records every transaction id that wrote
   something, and tracks the largest id seen.
6. **Work out the aborted set.** It is the aborted ids from the WAL header,
   plus every transaction that wrote records but has no `Commit`. Transactions
   that were open at the crash end up here.
7. **Resume the transaction manager.** `next` is the larger of the header's
   `next_txn` and one more than the largest id in the log. Nothing is active.
   Any id at or above `next` is treated as aborted if it ever shows up.
8. **Checkpoint.** Fsync the WAL, flush and fsync every table, and replace the
   log with an empty one that carries `next_txn` and the aborted set
   ([wal.md](wal.md)). Recovery does not run vacuum, so that a corrupt page
   fails the queries that touch it instead of keeping the server down.
9. **Create `__models` if missing**, then **rebuild indexes**: for each
   index in the catalog, scan every tuple physically in the heap (dead
   versions included; visibility is checked when rows are fetched) and insert
   it into the in-memory index.
10. `rustdb-server/src/main.rs` then opens the audit log (if auth is on) and
    starts listening.

If any step returns an error, the server prints `failed to open database: ...`
and exits with status 1. It does not try to continue with a partial state.

## Why redo-only works

Every change to a page is logged before the page can reach disk, and commit
fsyncs the log before writing pages. After a crash the log therefore contains
everything the data files might contain. Replay re-applies the missing
changes, including those of transactions that never committed. Those rows
come back with an `xmin` that is in the aborted set, so no snapshot sees them,
and the next vacuum removes them. Deletes by unfinished transactions come
back as an `xmax` of an aborted transaction, which `check_delete` and the
visibility rules ignore.

## Torn pages

A page torn by a crash fails its checksum on load. During recovery
(`recovering = true`) a page that fails the checksum, or is all zeroes, is
replaced by an empty page instead of raising an error. That would lose data
if it happened to a page the log does not fully describe, so it relies on the
page-image rule: the first change to any page after a checkpoint is preceded
by a `PageImage` record. A page can only be torn if it was written after the
last checkpoint, so its image is in the log, and replaying the image and the
records after it rebuilds the page. A page whose image replaces it is never
loaded from disk at all.

The same applies to pages beyond the end of the file (a file that was
extended but whose page never landed): the page is created empty and replay
fills it.

## What is guaranteed

- A transaction whose commit was acknowledged survives a crash, provided the
  storage honors fsync.
- A transaction that never reached its fsynced `Commit` record is not visible
  after recovery.
- A page torn by a crash is repaired from its logged image.
- A torn log tail (partial last frame) is discarded cleanly.
- Recovery is idempotent: running it twice, or crashing during recovery,
  gives the same result, because replay is guarded by page LSNs and the log is
  replaced only after the data files are fsynced.

## What is not guaranteed

- **Commit outcome on fsync failure.** If the log write or fsync fails, the
  client gets an error and the transaction is marked aborted in memory, but
  the `Commit` record may still be on disk. After a restart the transaction
  may then appear committed.
- **Mid-log corruption.** The reader cannot tell a corrupt frame in the
  middle of the log from a torn tail. It stops at the first bad frame, and
  the rest of the log, including later committed transactions, is truncated
  without any message.
- **DDL is not transactional.** `CREATE`/`DROP TABLE` and `CREATE`/`DROP
  INDEX` take effect at once in `catalog.json` (write temp file, fsync,
  rename, fsync directory where possible) and are not undone by a rollback or
  a crash. They are not in the WAL.
- **Cold corruption.** Pages are checksum-verified only when loaded. Startup
  does not scan the whole database, so a damaged page that recovery does not
  touch is found only when a query reads it.
- **A damaged `catalog.json` or WAL header** stops startup. There is no
  fallback copy.
- No point-in-time recovery, and no recovery from the WAL alone: the WAL
  holds only changes since the last checkpoint.

## Reporting corruption

- A page that fails its checksum at runtime raises
  `DbError::Storage("corrupt page N: page checksum mismatch: stored=..., computed=...")`.
  The API returns it as HTTP 500 with code `STORAGE_ERROR`. The server stays
  up; the statement's transaction is rolled back.
- A background checkpoint that fails (for example because vacuum hit a corrupt
  page) prints `checkpoint failed: ...` to stderr and is retried at the next
  transaction end.
- Startup failures are printed to stderr as `failed to open database: ...`.
- There is no dedicated corruption metric or repair tool. `rustdb-backup
  verify` checks a backup directory (`rustdb-backup/src/verify.rs`).

## Backups and recovery

`POST /admin/backup` syncs the WAL, flushes dirty pages, and copies
`catalog.json`, `wal.log` and the table files into
`<data_dir>/backups/<unix-seconds>/` while holding the database mutex.
Because the copy contains a log and possibly open transactions, restoring it
is a crash recovery: open transactions become aborted, and torn pages are
repaired the same way.
