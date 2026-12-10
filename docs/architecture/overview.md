# Architecture overview

RustDB is a single-node SQL database. One server process owns one data
directory. Clients talk to it over an HTTP API. This page is the map; the
other pages in this directory go deep on one subsystem each.

## Crates

| Path | Role |
| --- | --- |
| `rustdb-server` | The database and its HTTP API. Binary `rustdb-server`, plus the library the tests use. Everything below the API lives here. |
| `rustdb-client` | Blocking Rust client for the HTTP API (`rustdb-client/src/client.rs`). |
| `rustdb-cli` | Interactive SQL shell, binary name `rustdb`. Talks to the server over HTTP. |
| `rustdb-backup` | `create`, `verify` and `restore` for backups. `create` asks a running server to write a backup; `restore` verifies one and copies it into a fresh data directory. Local filesystem only. |
| `frontend` | Web UI (Vite, TypeScript, Tailwind). Served by the server as static files when `ui_dir` is configured. |

The CLI, client and backup tool never open the data directory of a running
server themselves, except `restore`, which writes a new one.

Inside `rustdb-server/src`:

| Module | Contents |
| --- | --- |
| `api/` | axum 0.6 router, handlers, request-id middleware, JSON error mapping. |
| `security/`, `catalog/api_keys.rs` | API keys (argon2 hashes), roles, rate limiting, audit log. |
| `sql/` | Parser. `sqlparser-rs` output is lowered into RustDB's own AST (`sql/parser/ast.rs`). |
| `executor/` | `engine.rs` (the database), expression evaluation, volcano-style operators in `executor/operators/`. |
| `storage/` | Pages, slots, tuple header, heap files, disk manager. |
| `wal/` | Record encoding, log writer and reader. |
| `txn/` | Transaction ids, snapshots, visibility rules. |
| `catalog/` | Table and index definitions (`catalog.json`), key store. |
| `index/` | In-memory ordered index. |
| `ml/` | Model training and prediction. Models are stored as rows in the `__models` system table. |
| `observability/` | Counters and the `/metrics` text output. |

## Request path

```
client
  |  HTTP, body = raw SQL text
  v
axum router (api/routes.rs)
  |  request-id layer, 1 MiB body limit,
  |  API-key check (only when auth is on)
  v
handler (api/handlers/query.rs)
  |  role check, then tokio::task::spawn_blocking
  v
Database::execute / execute_in      (executor/engine.rs)
  |  parse SQL -> own AST            (sql/)
  |  take the database-wide mutex per statement
  v
Inner::run
  |  DDL: catalog.json
  |  DML/SELECT: operator tree (SeqScan / IndexScan / Filter / joins / ...)
  v
HeapFile  <->  page cache  <->  table_<id>.tbl
  |
  v
Wal::append ... Wal::sync on commit  -> wal.log
```

Points worth knowing:

- There is one mutex around the whole database state. Statements from
  different transactions take it one at a time, so they interleave; snapshot
  isolation decides what each transaction sees. See [mvcc.md](mvcc.md).
- A `POST /query` body can hold several `;`-separated statements. They run as
  one transaction. With an `X-Transaction-Id` header they run inside an
  explicit transaction started with `POST /transactions`.
- The engine builds the operator tree directly from the AST. There is no
  cost-based optimizer and no separate logical and physical plan layers. An
  index is used when a filter has a `column <op> literal` or `BETWEEN`
  conjunct on an indexed column. `docs/architecture/optimizer.md` and
  `query-engine.md` cover that side.
- Errors are `DbError` values with a stable string code. The API turns them
  into JSON bodies of the form `{"error": {"code": "...", "message": "..."}}`.
- The HTTP contract is in `docs/api/openapi.yaml`.
- TLS is not implemented. The server speaks plain HTTP. Auth is mandatory
  when the listen address is not loopback; the server refuses to start
  otherwise (`rustdb-server/src/main.rs`).
- Encryption at rest is not implemented. `security/crypto/` holds AES-GCM
  helpers that the storage engine does not call; table files and the WAL are
  written in clear.

## Data directory

The server uses `RUSTDB_DATA_DIR` (default `./data`). Everything it persists
is in that one directory:

```
data/
  catalog.json        table and index definitions, next table id
  table_<id>.tbl      one heap file per table, 8 KiB pages
  wal.log             write-ahead log (header + records since last checkpoint)
  api_keys.json       API keys: id, argon2 hash, role, created_at, revoked
  audit.log           only opened when auth is on
  backups/
    <unix-seconds>/   one directory per backup: catalog.json, wal.log, table_*.tbl
```

Notes:

- `<id>` is the table id from the catalog. Ids are never reused, even after
  `DROP TABLE`.
- `catalog.json` is replaced atomically (write `catalog.json.tmp`, fsync,
  rename). `wal.log` is replaced the same way at a checkpoint, via
  `wal.log.tmp`.
- `__models` is an ordinary table, so it has a `table_<id>.tbl` too. It is
  hidden from `GET /tables` and cannot be written with plain INSERT, UPDATE
  or DELETE.
- Backups copy the catalog, the table files and the WAL. They do not copy
  `api_keys.json` or `audit.log`. A restored backup recovers like a crash:
  see [recovery.md](recovery.md).
- Index contents are not on disk. They are rebuilt at startup.

## Durability in one paragraph

A statement changes pages in memory and appends redo records to the WAL.
Commit appends a commit record, fsyncs the WAL, and only then writes the
dirty pages. The first change to a page after a checkpoint also logs a full
image of the page, so a torn page can be repaired. A checkpoint fsyncs every
table and starts a new, empty log. Details: [storage-engine.md](storage-engine.md),
[wal.md](wal.md), [recovery.md](recovery.md).

## Other documents

- [storage-engine.md](storage-engine.md): pages, tuples, heap files, cache, vacuum.
- [wal.md](wal.md): log format, LSNs, fsync points, checkpoints.
- [recovery.md](recovery.md): startup sequence and what is guaranteed.
- [mvcc.md](mvcc.md): snapshots, visibility, write conflicts.
- [query-engine.md](query-engine.md), [optimizer.md](optimizer.md): execution.
- [ml-engine.md](ml-engine.md): models and PREDICT.
- [networking.md](networking.md), [security.md](security.md): API and auth.
- ADRs: [0001 volcano model](../adr/0001-volcano-model.md),
  [0002 MVCC](../adr/0002-mvcc.md), [0003 WAL design](../adr/0003-wal-design.md).
