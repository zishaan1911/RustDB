# Networking, configuration, client and CLI

RustDB talks HTTP only. There is no custom wire protocol and no TLS (see Limits below). The
route contract is in `docs/api/openapi.yaml`; this document explains how
the server is put together.

```
 rustdb (CLI)  --\
 rustdb-client --- HTTP/1.1, JSON ---> axum 0.6 router ---> spawn_blocking ---> Database (one mutex)
 web UI / curl --/                     rustdb-server/src/api/
```

## HTTP server

Source: `rustdb-server/src/api/` (`routes.rs`, `handlers/`, `middleware/`, `dto/`). The server
uses axum 0.6 on tokio. `router()` in `routes.rs` builds the whole app.

Routes:

| Route | Handler | Role needed |
|---|---|---|
| `GET /health` | `handlers/health.rs` | none, never authenticated |
| `POST /query` | `handlers/query.rs` | read-only: SELECT only; read-write: all SQL; `VACUUM` needs admin |
| `POST /transactions`, `POST /transactions/:id/commit`, `.../rollback` | `handlers/transaction.rs` | any valid key |
| `GET /tables` | `handlers/schema.rs` | any valid key |
| `GET /models` | `handlers/models.rs` | any valid key |
| `GET /metrics` | `handlers/metrics.rs` | any valid key; Prometheus text |
| `POST /admin/checkpoint`, `/admin/vacuum`, `/admin/backup` | `handlers/admin.rs` | admin |

Unknown routes return 404 with `{"error":{"code":"NOT_FOUND","message":"no such route"}}`.

### Queries

`POST /query` takes the SQL as the raw request body (not JSON) and returns
`{"results":[{"columns":[...],"rows":[[...]],"rows_affected":n}, ...]}`, one entry per statement.
Without an `X-Transaction-Id` header the whole request is one transaction (`Database::execute`):
all statements commit together or, on the first error, none do.

Every database call runs through `blocking()` (`handlers/mod.rs`), which uses
`tokio::task::spawn_blocking`, because the engine takes a mutex and does disk I/O.
Queries slower than `slow_query_ms` are logged to stderr with their request id and the first 200
characters of the SQL.

### Errors

Every failure is a JSON body `{"error":{"code":"...","message":"..."}}` with a status chosen by
`status_for` in `api/dto/error.rs` (for example `SYNTAX_ERROR` 400, `TABLE_NOT_FOUND` 404,
`WRITE_CONFLICT` 409, `BUSY` 503). The full code table is in `docs/api/openapi.yaml` and the README.

### Request ids and logging

`middleware/request_id.rs` echoes a request's `X-Request-Id` header (kept only if non-empty,
at most 128 characters and visible ASCII) or generates a UUID, stores it as a request extension,
sets it on the response, and writes one line per request to stderr:
`METHOD /path STATUS Nms request_id=...`.

### Body limit

`DefaultBodyLimit::max(1 << 20)`: request bodies larger than 1 MiB are rejected by axum. This
bounds the size of a single SQL request.

### Authentication

`security/auth/middleware.rs` (`require_auth`) is attached with `route_layer` to every route
except `/health` when the server has API keys. Keys are `<key_id>.<secret>` sent as
`Authorization: Bearer ...`, stored hashed with argon2. See `security.md` for roles and the key
store. When no keys exist, handlers get no auth context and everything is allowed.

### Explicit transactions over HTTP

1. `POST /transactions` -> 201 `{"transaction_id": n}` (`Database::begin`).
2. `POST /query` with header `X-Transaction-Id: n` runs the SQL inside that transaction
   (`Database::execute_in`). The transaction keeps the snapshot taken at begin.
3. `POST /transactions/n/commit` or `/rollback`.

Rules (`executor/engine.rs`):

- The transaction is bound to the API key that began it. Another key gets
  `TRANSACTION_NOT_FOUND` (404), as does any unknown id.
- If a statement fails, the transaction is rolled back and removed; later use is a 404.
- A transaction idle for 5 minutes (`Options::txn_idle_timeout`) is rolled back. Idle
  transactions are reaped lazily, on the next call into the database.
- `VACUUM` is rejected inside an explicit transaction. Checkpoint and vacuum return "not done"
  or `BUSY` while any transaction is active, so an abandoned transaction delays them until it
  times out.

### Static UI

If `ui_dir` is configured, any `GET` or `HEAD` that matches no API route is served from that
directory by `tower_http::ServeDir`, with `index.html` as the fallback (so single-page-app paths
work). Other methods still get the JSON 404. UI files and `/health` need no key. With no `ui_dir`,
every unmatched path is the JSON 404. Note that with a UI enabled, a mistyped GET on an API-like
path returns `index.html`, not a 404.

### Startup and graceful shutdown

`rustdb-server/src/main.rs`:

- `rustdb-server --version` prints the version; `rustdb-server create-key <admin|read-write|
  read-only>` stores a new key and prints `key_id.secret` once.
- If the key store is empty and `RUSTDB_BOOTSTRAP_KEY` (`<key_id>.<secret>`, secret at least
  32 characters) is set, it is stored as an admin key.
- Auth is on when any key exists or `require_auth` is set. `require_auth` with no keys fails
  startup. Binding a non-loopback address without auth also fails startup.
- When auth is on, an audit log is opened at `<data_dir>/audit.log`.
- The server opens the database (which replays the WAL), builds the router and serves.
- Shutdown: the server stops accepting on Ctrl+C (SIGINT) only; SIGTERM is not handled. After
  connections drain, it runs `Database::checkpoint`. If transactions are still active the
  checkpoint is skipped and a message says so.

## Configuration

`rustdb-server/src/config.rs`. Precedence, highest first: environment variable, TOML file named
by `RUSTDB_CONFIG`, built-in default. Unknown keys in the TOML file are an error.

| TOML key | Environment variable | Default |
|---|---|---|
| `data_dir` | `RUSTDB_DATA_DIR` | `./data` |
| `addr` | `RUSTDB_ADDR` | `127.0.0.1:5433` |
| `require_auth` | `RUSTDB_REQUIRE_AUTH` (`1` or `true`) | false |
| `slow_query_ms` | `RUSTDB_SLOW_QUERY_MS` | 1000 |
| `cache_pages` | `RUSTDB_CACHE_PAGES` | 4096 (8 KiB pages per table) |
| `ui_dir` | `RUSTDB_UI_DIR` | none |

Other variables: `RUSTDB_CONFIG` (path of the TOML file) and `RUSTDB_BOOTSTRAP_KEY`.
`configs/dev.toml`, `configs/staging.toml` and `configs/production.toml` set these same keys;
dev listens on loopback with auth optional, staging and production listen on `0.0.0.0:5433`
with `require_auth = true`.

## Client crate

`rustdb-client` is a blocking client built on `ureq`.

- `Client::new(url)` (30 second timeout), `.with_token("key_id.secret")`.
- `query(sql)` returns one `ResultSet` per statement; `query_one`, `execute` (sum of rows
  affected).
- `begin()` returns a `Transaction` with `query`, `execute`, `commit`, `rollback`. Dropping it
  without finishing sends a rollback.
- `tables()`, `models()`, `health()`, `checkpoint()`, `vacuum()`, `backup()`.
- Non-2xx responses become `Error::Server { status, code, message }`, taken from the JSON error
  body; connection failures are `Error::Transport`.

## CLI

`rustdb-cli` builds the `rustdb` binary (clap + rustyline).

- Flags: `--url` (env `RUSTDB_URL`, default `http://127.0.0.1:5433`), `--token` (env
  `RUSTDB_TOKEN`), `-c <sql>`, `-f <file>`, `--format table|csv|json`, `-o <file>`.
- With no `-c` or `-f` it starts a REPL with history in `~/.rustdb_history`; statements end
  with `;`.
- Meta commands: `\q`, `\?`, `\dt`, `\d <table>`, `\dm`, `\timing`, `\format <f>`, `\o [file]`,
  `\checkpoint`, `\vacuum`.
- A lone `BEGIN`, `COMMIT` or `ROLLBACK` drives the client's transaction API; the server itself
  has no `BEGIN` statement.

## Limits

- **No TLS.** The server speaks plain HTTP. Put it behind a reverse proxy that terminates TLS
  if it is reachable over an untrusted network.
- One database-wide mutex serialises statements, so throughput does not scale with cores.
- The client is blocking and synchronous; there is no async client.
- Only Ctrl+C triggers the clean shutdown path.
