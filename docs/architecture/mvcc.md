# MVCC and transactions

RustDB uses multi-version concurrency control with snapshot isolation. Readers
never block writers and writers never block readers. Source:
`rustdb-server/src/txn/` (`manager.rs`, `visibility.rs`) and
`rustdb-server/src/executor/engine.rs`.

## Versions

Every tuple carries a 16-byte header (`storage/heap/tuple_header.rs`):

- `xmin`: the transaction that inserted this version.
- `xmax`: the transaction that deleted it, or 0.

Nothing is overwritten in place except `xmax`. `UPDATE` is a delete of the old
version plus an insert of a new one, so a row updated N times leaves N+1
versions until vacuum. The new version usually lands in a different slot, and
possibly a different page.

## Transaction ids and status

Ids are `u64`, assigned from 1 upward by `TxnManager::begin`. Id 0 never
belongs to a transaction; it means "no deleter" in `xmax`.

`TxnManager` keeps the next id, the set of active ids, and the set of aborted
ids. The status of an id is:

| Condition | Status |
| --- | --- |
| in the active set | `Active` |
| in the aborted set, or `id >= next` | `Aborted` |
| anything else | `Committed` |

Only transactions that wrote anything are ever remembered as aborted.
A read-only transaction owns no tuples, so it is simply dropped from the active
set and counts as committed. There is no commit log: "committed" is the
absence of the other two states.

## Snapshots

`begin()` takes a snapshot while holding the database mutex:

```
Snapshot {
    txn:    this transaction's id
    xmax:   next id to be assigned (ids >= xmax had not started)
    active: ids of other transactions active right now
}
```

The snapshot is fixed for the life of the transaction. Every statement of the
transaction uses it, so this is snapshot isolation, not read committed.

A request to `POST /query` without a transaction header is one transaction
covering all its statements, with one snapshot taken at the start. An explicit
transaction (see below) keeps one snapshot across requests.

## Visibility

From `txn/visibility.rs`:

```
sees(t) = t == snapshot.txn
       || ( status(t) == Committed
            && t < snapshot.xmax
            && t not in snapshot.active )

visible(tuple) = sees(xmin) && ( xmax == 0 || !sees(xmax) )
```

In words: you see your own changes. You see another transaction's changes only
if it committed before your snapshot was taken. A tuple is visible if its
inserter is seen and its deleter, if any, is not seen. A deleter that aborted,
is still active, or committed after your snapshot does not hide the tuple.
`SeqScan` and `IndexScan` apply `is_visible` to every tuple they fetch.

## Write conflicts

Writers do not take row locks and never wait. `UPDATE` and `DELETE` first find
the rows visible to the snapshot (`scan_rows`), then call `check_delete` on
each. It passes when:

- `xmax == 0`, or
- `xmax` is this transaction, or
- `xmax` belongs to an aborted transaction.

Otherwise another transaction has deleted or updated that version
concurrently: it is still active, or it committed after this snapshot was
taken. The statement fails with `DbError::WriteConflict`, HTTP 409, code
`WRITE_CONFLICT`. This is first-updater-wins. The failed transaction is rolled
back as a whole; the client can retry it with a new snapshot.

Because the check runs on rows already visible to the snapshot, an aborted
deleter never blocks anyone and a tuple whose deleter committed before the
snapshot is simply invisible.

Snapshot isolation does not prevent write skew: two transactions that read
overlapping data and write disjoint rows can both commit. There are no
predicate locks.

## Commit and abort

Both go through `Inner::finish`:

- **Read-only transaction:** remove from the active set. No WAL record.
- **Commit with writes:** append `Commit`, fsync the WAL, remove from the
  active set, then flush dirty pages ([wal.md](wal.md)).
- **Abort with writes:** add the id to the aborted set and append an `Abort`
  record (best effort, not fsynced). Its tuples stay in the heap, invisible,
  until vacuum.

There is no undo. Aborting is only a status change.

When a statement fails in `Database::execute` or `execute_in`, the transaction
is aborted. In `execute_in` it is also removed, so later calls with that id get
`TRANSACTION_NOT_FOUND`.

## Explicit transactions

`POST /transactions` calls `Database::begin(owner)` and returns an id. Later
`POST /query` calls with the `X-Transaction-Id` header run through
`execute_in`; `POST /transactions/:id/commit` and `/rollback` end it.

- `owner` is the API key id (none when auth is off). A session can only be used
  with the key that created it; any other caller gets `TRANSACTION_NOT_FOUND`.
- A session records whether it has written and when it was last used.
- Idle timeout: a session unused for `txn_idle_timeout` is rolled back. The
  default is 300 seconds in `Options` and is not a config-file setting.
- The reaping is lazy. There is no timer; idle sessions are rolled back when the
  next call arrives at `begin`, `execute_in`, `commit`, `rollback`, `checkpoint`
  or `vacuum`. Until then an idle session counts as active.
- `VACUUM` cannot run inside an explicit transaction (`UNSUPPORTED`).

While any transaction is active, checkpoints are skipped and `VACUUM` fails
with `BUSY`. A forgotten transaction therefore keeps the WAL growing for up to
the idle timeout.

## Concurrency model

One mutex protects the whole database. A statement holds it for its duration.
Different transactions interleave statement by statement; no statement runs
in parallel with another. The commit fsync also happens under the mutex, so
commits are serial. The HTTP handler moves work to a blocking thread
(`tokio::task::spawn_blocking`) so the async runtime is not stalled.

## The aborted-id set and its bound

The aborted set is the cost of having no undo: the ids of aborted
transactions must be remembered for as long as their tuples exist.

- It lives in memory in `TxnManager`. A checkpoint writes it, sorted, into the
  WAL header (8 bytes per id plus a 4-byte count). Recovery rebuilds it from
  that header plus the transactions in the log that never committed.
- It grows by one entry for each transaction that wrote and then aborted, and
  for each writer that was in flight at a crash.
- It is cleared only by a vacuum (`TxnManager::clear_aborted`), after every
  tuple those transactions wrote has been removed. Plain checkpoints, startup
  and shutdown keep it.
- The code has no hard cap on its size. In practice it is bounded by automatic
  vacuum: once the log holds 16 MiB of records and no transaction is active,
  the engine runs vacuum and a checkpoint. A workload that always has some
  transaction open never reaches that moment, and the set, and the log, keep
  growing until it does. `POST /admin/vacuum` or `VACUUM` forces it when
  nothing is active.

## Vacuum and tuple fates

`Inner::vacuum_all` requires that no transaction is active. With nothing
active, every committed deletion is invisible to every future snapshot, and
every aborted transaction is final. The classifier is:

| Tuple | Fate |
| --- | --- |
| `xmin` aborted | `Remove` |
| `xmax == 0` | `Keep` |
| `xmax` committed | `Remove` |
| `xmax` aborted | `ClearXmax` (the delete never happened) |
| `xmax` active | `Keep` (cannot occur: nothing is active) |

Steps: vacuum each heap file, clear the aborted set, rebuild every index,
checkpoint. Page images are logged for changed pages first, since vacuum has
no per-tuple log records ([wal.md](wal.md)). Removed tuples become
tombstones and their pages are compacted ([storage-engine.md](storage-engine.md)).
The number of removed tuples is returned (`rows_affected` of a `VACUUM`
statement, the `POST /admin/vacuum` response).

Indexes keep entries for dead versions until a vacuum rebuilds them. Lookups
through an index still check visibility on the fetched tuple.

## Things that sit outside MVCC

- **DDL** (`CREATE`/`DROP TABLE`, `CREATE`/`DROP INDEX`) takes effect at once
  and is not rolled back with the transaction.
- **Models** are rows in the `__models` system table and follow the normal
  rules. `TRAIN MODEL` and `DROP MODEL` write them.
