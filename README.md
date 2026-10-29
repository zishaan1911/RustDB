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
| `RUSTDB_ADDR`     | `127.0.0.1:5433` | listen address. The API has no auth yet: keep it on loopback. |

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
| `TABLE_NOT_FOUND` | 404 |
| `TABLE_EXISTS`, `WRITE_CONFLICT` | 409 |
| `STORAGE_ERROR`, `INTERNAL_ERROR` | 500 |

`GET /health` returns `{"status":"ok"}`.

### Supported SQL

- `CREATE TABLE [IF NOT EXISTS] t (col INT|TEXT|BOOL [NOT NULL|PRIMARY KEY], ...)`
  (`INTEGER`, `BIGINT`, `VARCHAR(n)`, `BOOLEAN` and similar spellings are accepted)
- `INSERT INTO t [(cols)] VALUES (...), (...)`
- `SELECT * | expr [AS alias], ... [FROM t] [WHERE expr]`
- `DELETE FROM t [WHERE expr]`
- Expressions: `= <> != < <= > >= AND OR NOT + - * / %`, `IS [NOT] NULL`, parentheses,
  with SQL three-valued NULL logic.

Not yet: `UPDATE`, joins, `ORDER BY`, `LIMIT`, aggregates, indexes, and the ML engine
(`TRAIN MODEL` / `PREDICT()`), which the scope document puts after the MVP.

## How it works

- **Storage**: one file per table of 8 KiB slotted pages with CRC checksums.
  `rustdb-server/src/storage/`
- **MVCC**: every tuple starts with `xmin`/`xmax`. A request takes a snapshot when it begins.
  Concurrent deletes of the same row fail with `WRITE_CONFLICT` (the first writer wins).
  `rustdb-server/src/txn/`
- **WAL**: inserts, deletes and commits are appended to `wal.log` (each record is
  length-prefixed and CRC-checked). A commit fsyncs the log before any data page is written.
  On startup every record is redone (guarded by page LSNs), and torn pages are rebuilt.
  Changes from transactions that never committed stay invisible, so no undo is needed.
  `rustdb-server/src/wal/`, `rustdb-server/src/executor/engine.rs`
- **Execution**: sqlparser-rs is lowered into a small AST (`rustdb-server/src/sql/`), then run
  by Volcano-style SeqScan, Filter and Projection operators (`rustdb-server/src/executor/`).

Known MVP limits: each table is cached in memory once it is read (no eviction), and the WAL is
never checkpointed or truncated.

## Test

```sh
cargo test
```

Building needs a C++17 compiler for the (not yet wired-in) C++ buffer pool under
`rustdb-server/cpp/`. On Windows the GNU toolchain with MinGW works.
