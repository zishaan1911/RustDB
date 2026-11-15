# RustDB

A small relational database written in Rust: slotted-page storage, MVCC snapshot isolation,
an append-only write-ahead log with crash recovery, and a JSON-over-HTTP SQL endpoint.
See [documentation/scope-of-work-mvp.md](documentation/scope-of-work-mvp.md) for the MVP scope.

## Run

```sh
cargo run -p rustdb-server
# rustdb listening on 127.0.0.1:5433 (data: ./data)
```

| Env var           | Default          |                                             |
|-------------------|------------------|---------------------------------------------|
| `RUSTDB_DATA_DIR` | `./data`         | catalog, table files (`table_<name>.tbl`), `wal.log` |
| `RUSTDB_ADDR`     | `127.0.0.1:5433` | listen address |
| `RUSTDB_REQUIRE_AUTH` | off          | `1`/`true`: refuse to start without API keys |

## Authentication

```sh
rustdb-server create-key read-write     # or admin | read-only; prints <key_id>.<secret> once
curl -H "Authorization: Bearer <key_id>.<secret>" -X POST localhost:5433/query --data-binary "SELECT 1"
```

Auth is on as soon as `<data_dir>/api_keys.json` holds a key (keys are argon2-hashed). Restart a
running server to load new keys. Read-only keys may only run SELECT. Failed and successful
logins go to `<data_dir>/audit.log`. Without keys the server only listens on loopback addresses
and refuses to start on any other address.

## Query

`POST /query` takes raw SQL text. All statements in one request run as **one transaction**:
if any statement fails, none of them take effect.

```sh
curl -X POST localhost:5433/query --data-binary \
  "CREATE TABLE books (id INT NOT NULL, title TEXT, in_stock BOOL);
   INSERT INTO books VALUES (1, 'Dune', true), (2, 'Emma', false);
   SELECT title FROM books WHERE in_stock"
```

```json
{"results":[
  {"columns":[],"rows":[],"rows_affected":0},
  {"columns":[],"rows":[],"rows_affected":2},
  {"columns":["title"],"rows":[["Dune"]],"rows_affected":0}]}
```

Errors return a JSON body with a stable code:

```json
{"error":{"code":"TABLE_NOT_FOUND","message":"table not found: nope"}}
```

| Code | HTTP |
|------|------|
| `SYNTAX_ERROR`, `UNSUPPORTED`, `COLUMN_NOT_FOUND`, `TYPE_MISMATCH`, `ROW_TOO_LARGE` | 400 |
| `UNAUTHORIZED` | 401 |
| `FORBIDDEN` | 403 |
| `TABLE_NOT_FOUND` | 404 |
| `TABLE_EXISTS`, `WRITE_CONFLICT` | 409 |
| `RATE_LIMITED` | 429 |
| `STORAGE_ERROR`, `INTERNAL_ERROR` | 500 |

`GET /health` returns `{"status":"ok"}`.

### Supported SQL

- `CREATE TABLE [IF NOT EXISTS] t (col INT|TEXT|BOOL [NOT NULL|PRIMARY KEY], ...)`
  (`INTEGER`, `BIGINT`, `VARCHAR(n)`, `BOOLEAN` and similar spellings are accepted)
- `INSERT INTO t [(cols)] VALUES (...), (...)`
- `SELECT * | expr [AS alias], ... [FROM t] [WHERE expr] [GROUP BY expr, ...]
   [ORDER BY expr|alias|position [ASC|DESC] [NULLS FIRST|LAST], ...] [LIMIT n] [OFFSET n]`
- Aggregates: `COUNT(*)`, `COUNT(x)`, `SUM(x)`, `MIN(x)`, `MAX(x)`
- `UPDATE t SET col = expr, ... [WHERE expr]`
- `DELETE FROM t [WHERE expr]`
- Expressions: `= <> != < <= > >= AND OR NOT + - * / %`, `IS [NOT] NULL`, parentheses,
  with SQL three-valued NULL logic.

Not yet: joins, `HAVING`, `DISTINCT`, `AVG` (there is no fractional type yet), `DROP TABLE`,
indexes, and the ML engine (`TRAIN MODEL` / `PREDICT()`), which the scope document puts after
the MVP.

## How it works

- **Storage**: one file per table of 8 KiB slotted pages with CRC checksums.
  `rustdb-server/src/storage/`
- **MVCC**: every tuple starts with `xmin`/`xmax`. A request takes a snapshot when it begins.
  Concurrent deletes of the same row fail with `WRITE_CONFLICT` (the first writer wins).
  `rustdb-server/src/txn/`
- **WAL**: inserts, deletes and commits are appended to `wal.log` (each record is
  length-prefixed and CRC-checked). A commit fsyncs the log before any data page is written.
  After each checkpoint, the first change to a page also logs a full image of the page as it
  was. On startup every record is redone (guarded by page LSNs). A torn page is restored from
  its image. Changes from transactions that never committed stay invisible, so no undo is
  needed. `rustdb-server/src/wal/`, `rustdb-server/src/executor/engine.rs`
- **Checkpoints**: once the log passes 16 MiB and no transaction is active, every table is
  fsynced and a fresh log replaces the old one. The new log starts with a header carrying the
  next transaction id and the ids of aborted transactions. Every startup also checkpoints after
  recovery.
- **Execution**: sqlparser-rs is lowered into a small AST (`rustdb-server/src/sql/`), then run
  by a Volcano pipeline: SeqScan → Filter → HashAggregate → Sort → Limit → Projection
  (`rustdb-server/src/executor/`).

Known limits:
- Each table is cached in memory once it is read (no eviction).
- Under continuous overlapping transactions a checkpoint can be postponed indefinitely.
- Aborted transaction ids are remembered until a vacuum exists to remove their rows.

## Test

```sh
cargo test
```

Building needs a C++17 compiler for the (not yet wired-in) C++ buffer pool under
`rustdb-server/cpp/`. On Windows the GNU toolchain with MinGW works.
