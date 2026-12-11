# ADR 0003: Redo-only WAL with page images and checkpoint-by-truncation

## Status

Accepted

## Context

The storage engine keeps 8 KiB pages in memory and writes them back lazily.
A crash can lose recent changes, and can leave a page half-written. We
needed durability for committed transactions, atomic visibility of
uncommitted ones, and recovery that one engineer can reason about end to end.

Constraints that shaped the design:

- MVCC already hides uncommitted rows ([ADR 0002](0002-mvcc.md)), so undo is
  not needed for correctness.
- The page checksum (`storage/page/checksum.rs`) detects a torn page but
  cannot repair it.
- Windows is a supported platform, where an open file cannot be replaced.
- The system is single-node with a single mutex, so log writes are already
  serialized.

## Decision

A single append-only file, `wal.log`, holding redo records only.

- **Records.** `Insert` (full tuple), `Delete` (sets `xmax`), `Commit`, `Abort`
  and `PageImage`. Each is framed as length, payload, CRC32. A torn or corrupt
  frame ends the log; the tail is truncated at open (`wal/reader.rs`,
  `wal/writer.rs`).
- **LSN** is the file offset just past the record plus a base that grows at
  each checkpoint. Each page header stores the LSN of its last change, and
  redo of an insert or delete is skipped if the page is already at or past
  that LSN.
- **Commit** appends `Commit`, fsyncs the log, and only then writes dirty
  pages. A page therefore never reaches disk before the records describing
  it. Data page writes themselves are not fsynced at commit.
- **Torn pages.** The first change to a page after each checkpoint logs a full
  copy of the page as it was. Recovery restores the image unconditionally and
  redoes the later records. During recovery only, a page that fails its
  checksum is treated as empty because the image rebuilds it.
- **Checkpoint** runs only when no transaction is active: fsync the log,
  flush and fsync every table, then write a new log containing only a header
  and rename it over the old one. The header carries the next transaction id
  and the aborted ids, which MVCC needs but which no longer appear in
  records. The rename is the commit point. Checkpoints run at startup, at
  shutdown, after 16 MiB of log with no active transaction (together with
  vacuum), and on request.
- **Recovery** replays the log in order. A writer without a `Commit` record
  is added to the aborted set. Recovery finishes with a checkpoint.
- **DDL** is not logged. The catalog is a separate JSON file, replaced
  atomically.

## Consequences

Good:

- No undo pass, no compensation records, no rollback-time I/O.
- Recovery is one forward pass plus a checkpoint, and is safe to interrupt.
- Torn pages are repaired rather than only detected.
- The log is bounded by the checkpoint interval, not by database age.

Costs:

- Each page's first write per checkpoint cycle adds an 8 KiB record to the log,
  so write amplification is high for workloads touching many pages.
- Checkpoints need a quiet moment. Open transactions delay them and let the
  log grow without bound until they end.
- Each commit pays one fsync; there is no group commit.
- A corrupt record in the middle of the log is indistinguishable from a torn
  tail, so every later record is dropped silently, including later commits.
- Dirty pages stay in memory until commit, so one transaction's changes must
  fit in RAM, and an aborted transaction's dirty pages are written out by
  the next commit.
- DDL is not atomic with the surrounding transaction and is not replayable
  from the log.

Alternatives rejected:

- **ARIES-style WAL with undo and fuzzy checkpoints.** Allows checkpoints
  during activity and finer-grained recovery, but needs undo records, a
  transaction table, a dirty page table and compensation logging. MVCC makes
  most of that unnecessary here.
- **Double-write buffer** for torn pages. Needs a second file and an extra
  write per page flush on every commit, rather than one image per page per
  checkpoint.
- **Shadow paging or copy-on-write pages.** Would remove the log, but would
  change the heap file layout, make `Rid` unstable, and complicate scans.
- **Per-record checksums on pages only, no images.** Detects torn pages but
  turns every one into a failure that needs a backup.
- **Segmented WAL with archiving and shipping.** Useful for point-in-time
  recovery and replication; not implemented. The single-file log with
  rename-based truncation is much simpler.
- **Logical logging of SQL statements.** Replay would depend on
  non-deterministic functions and on the catalog state at the time.
