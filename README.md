# RustDB

A small relational database written in Rust:

- slotted-page storage with in-memory ordered indexes;
- MVCC snapshot isolation;
- a write-ahead log with crash recovery;
- SQL with joins, aggregates and built-in machine learning (`TRAIN MODEL` / `PREDICT`);
- a JSON-over-HTTP API, a CLI, a Rust client, a backup tool and a web console.

| Crate / folder | What it is |
|----------------|------------|
| `rustdb-server/` | The database server (`rustdb-server`) |
| `rustdb-cli/` | Interactive SQL shell (`rustdb`) |
| `rustdb-client/` | Rust client library (blocking HTTP) |
| `rustdb-backup/` | Backup create / verify / restore (`rustdb-backup`) |
| `frontend/` | Web console (React + Vite), served by the server |
| `docs/` | Architecture notes, ADRs, OpenAPI spec, threat model |

## Run

```sh
cargo run -p rustdb-server
# rustdb listening on 127.0.0.1:5433 (data: ./data, auth: off)
cargo run -p rustdb-cli          # in another terminal: rustdb> prompt
```

Settings come from an optional TOML file (`RUSTDB_CONFIG=configs/dev.toml`). Environment
variables override the file.

| Env var | Default | |
|---------|---------|--|
| `RUSTDB_DATA_DIR` | `./data` | catalog, table files, WAL, API keys, audit log |
| `RUSTDB_ADDR` | `127.0.0.1:5433` | listen address |
| `RUSTDB_REQUIRE_AUTH` | off | `1`/`true`: refuse to start without API keys |
| `RUSTDB_BOOTSTRAP_KEY` | none | `<key_id>.<secret>` (secret ≥ 32 chars): stored as an admin key at startup |
| `RUSTDB_SLOW_QUERY_MS` | `1000` | log queries slower than this |
| `RUSTDB_CACHE_PAGES` | `4096` | clean 8 KiB pages cached per table |
| `RUSTDB_UI_DIR` | none | serve the web console from this folder (`frontend/dist`) |

Ctrl-C shuts down gracefully: in-flight requests finish and the WAL is checkpointed.

### Docker / Kubernetes

```sh
cp .env.example .env            # set RUSTDB_BOOTSTRAP_KEY
docker compose up -d            # API and web console on http://127.0.0.1:5433
helm install rustdb ./helm --set bootstrapKey=<key_id>.<secret>
```

The image runs as a non-root user with data in `/var/lib/rustdb`. The `Makefile` wraps the
common commands (`build`, `test`, `ui`, `docker`, `up`, ...).

## Authentication

```sh
rustdb-server create-key read-write     # or admin | read-only; prints <key_id>.<secret> once
rustdb --token <key_id>.<secret>        # or RUSTDB_TOKEN; curl: -H "Authorization: Bearer ..."
```

- Auth is on as soon as `<data_dir>/api_keys.json` holds a key. Keys are argon2-hashed, and a
  running server must restart to load new keys.
- `read-only` keys may only run SELECT. `admin` is needed for `VACUUM` and `/admin/*`.
- Explicit transactions belong to the key that began them.
- Logins are recorded in `<data_dir>/audit.log`.
- Without keys the server only binds loopback addresses.
- There is no TLS: put a reverse proxy in front for anything beyond localhost.

## HTTP API

| Route | |
|-------|--|
| `POST /query` | raw SQL body; every statement in it runs as **one transaction** |
| `POST /transactions` | begin → `{"transaction_id": n}`; send `X-Transaction-Id: n` with `/query` |
| `POST /transactions/{id}/commit`, `/rollback` | end it (idle ones roll back after 5 min) |
| `GET /tables`, `GET /models` | schema and trained models |
| `GET /metrics` | Prometheus text format |
| `POST /admin/checkpoint`, `/admin/vacuum`, `/admin/backup` | maintenance (admin) |
| `GET /health` | `{"status":"ok"}`, no auth |

The full spec is in [docs/api/openapi.yaml](docs/api/openapi.yaml). Every response has an
`X-Request-Id` header.

```sh
curl -X POST localhost:5433/query --data-binary \
  "CREATE TABLE books (id INT NOT NULL, title TEXT, price FLOAT);
   INSERT INTO books VALUES (1, 'Dune', 9.5), (2, 'Emma', 7.0);
   SELECT title FROM books WHERE price > 8"
```

```json
{"results":[
  {"columns":[],"rows":[],"rows_affected":0},
  {"columns":[],"rows":[],"rows_affected":2},
  {"columns":["title"],"rows":[["Dune"]],"rows_affected":0}]}
```

Errors are JSON with a stable code, for example
`{"error":{"code":"TABLE_NOT_FOUND","message":"table not found: nope"}}`.

| Code | HTTP |
|------|------|
| `SYNTAX_ERROR`, `UNSUPPORTED`, `COLUMN_NOT_FOUND`, `TYPE_MISMATCH`, `ROW_TOO_LARGE`, `TRAINING_ERROR` | 400 |
| `UNAUTHORIZED` | 401 |
| `FORBIDDEN` | 403 |
| `TABLE_NOT_FOUND`, `MODEL_NOT_FOUND`, `INDEX_NOT_FOUND`, `TRANSACTION_NOT_FOUND` | 404 |
| `TABLE_EXISTS`, `INDEX_EXISTS`, `WRITE_CONFLICT` | 409 |
| `RATE_LIMITED` | 429 |
| `STORAGE_ERROR`, `INTERNAL_ERROR` | 500 |
| `BUSY` | 503 |

## SQL

Statements:
- `CREATE TABLE [IF NOT EXISTS] t (col INT|FLOAT|TEXT|BOOL [NOT NULL], ...)`, `DROP TABLE [IF EXISTS] t`
- `CREATE INDEX [IF NOT EXISTS] i ON t (col)`, `DROP INDEX [IF EXISTS] i`
- `INSERT INTO t [(cols)] VALUES (...), ...`
- `UPDATE t SET col = expr, ... [WHERE ...]`
- `DELETE FROM t [WHERE ...]`
- `SELECT [DISTINCT] ... FROM t [alias] [[INNER|LEFT|CROSS] JOIN u ON ...] [WHERE ...]
  [GROUP BY ...] [HAVING ...] [ORDER BY ... [ASC|DESC] [NULLS FIRST|LAST]] [LIMIT n] [OFFSET n]`
- `VACUUM` (on its own) reclaims deleted and rolled-back rows.

Expressions:
- Aggregates: `COUNT(*)`, `COUNT`, `SUM`, `MIN`, `MAX`, `AVG`
- Functions: `ABS`, `ROUND`, `LOWER`, `UPPER`, `LENGTH`, `COALESCE`
- Operators: `IN (...)`, `BETWEEN`, `LIKE`, `CAST(x AS type)`, `||`, and the usual
  arithmetic and comparison operators
- SQL three-valued NULL logic

DDL takes effect immediately and is not undone if the surrounding transaction rolls back. A
`WHERE` comparison or `BETWEEN` against a literal on an indexed column uses the index.

### Machine learning

```sql
TRAIN MODEL price_model USING linear_regression FROM books FEATURES (pages, year) TARGET price;
SELECT title, PREDICT(price_model, pages, year) FROM books;
DROP MODEL price_model;
```

| Algorithm | TARGET | `WITH (...)` options |
|-----------|--------|----------------------|
| `linear_regression` | numeric | `l2` |
| `logistic_regression` | 0/1 | `learning_rate`, `epochs`, `l2` |
| `decision_tree` | numeric | `max_depth`, `min_samples_split` |
| `kmeans` | none | `k`, `max_iter`, `seed` |

`TRAIN MODEL ... [WHERE ...] [WITH (k = 4)]` returns the training metrics. Rows with a NULL
feature or target are skipped. Models are stored in the read-only `__models` table, so
training is transactional and survives restarts. Retraining a name replaces the model.

## CLI

```sh
rustdb -c "SELECT * FROM books" --format csv
rustdb -f script.sql
rustdb                       # REPL with history; \? lists \dt, \d t, \dm, \timing, \format, \o, ...
```

## Backups

```sh
rustdb-backup create --token <admin key>    # server writes <data_dir>/backups/<time>/
rustdb-backup verify <backup dir>           # page checksums + WAL integrity
rustdb-backup restore <backup dir> <empty data dir>
```

A backup is consistent: the server takes it under its lock with the WAL synced. Restoring
recovers like a crash, so transactions open at backup time are rolled back. API keys are not
included.

## How it works

Details are in [docs/architecture/](docs/architecture/overview.md).

- **Storage**: one file per table (`table_<id>.tbl`) of 8 KiB slotted pages with CRC
  checksums, an approximate-LRU page cache and free-space reuse.
- **MVCC**: every tuple starts with `xmin`/`xmax`. A transaction sees the snapshot taken when
  it began. Concurrent updates or deletes of a row fail with `WRITE_CONFLICT`: the first writer
  wins.
- **WAL**:
  - Changes are logged before pages are written, and a commit fsyncs the log.
  - The first change to a page after a checkpoint also logs a full image of the page, so a
    torn page can be restored.
  - Recovery redoes the log. Uncommitted changes stay invisible under MVCC, so there is no undo.
- **Checkpoints**: when the log passes 16 MiB and no transaction is active, dead rows are
  vacuumed, tables are fsynced and a fresh log starts.
- **Execution**: sqlparser-rs is lowered into a small AST, which a rule-based planner turns
  into a Volcano pipeline of operators: scans, joins, filter, aggregate, sort, limit,
  projection and ML prediction.

Known limits:
- one lock serialises statements;
- indexes live in memory and are rebuilt at startup;
- a checkpoint can be postponed indefinitely under continuous overlapping transactions;
- a model must fit in one ~8 KB row;
- no TLS or encryption at rest.

## Build and test

```sh
cargo test --workspace
cd frontend && npm ci && npm run build
```

Building needs a C++17 compiler for the C++ buffer pool under `rustdb-server/cpp/`. That
pool is compiled but not yet used by the storage engine. On Windows, the GNU toolchain with
MinGW works.
