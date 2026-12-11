# Security

This document describes what RustDB does today to authenticate and authorize
callers, and what it does not do. The threat analysis built on it is in
`docs/threat-model/`. The HTTP contract is in `docs/api/openapi.yaml`.

## Summary

```
client --HTTP (plain text)--> axum router
                                |  request_id middleware        (api/middleware/request_id.rs)
                                |  body limit 1 MiB             (api/routes.rs)
                                |  require_auth, if keys exist  (security/auth/middleware.rs)
                                |    1. parse Authorization header
                                |    2. token bucket per key id (security/auth/rate_limit.rs)
                                |    3. look up key, verify argon2 hash (spawn_blocking)
                                |    4. audit line (security/auth/audit.rs)
                                v
                              handler --> role check --> Database (one mutex)
```

Not implemented:

- TLS. The server speaks plain HTTP. Terminate TLS at a reverse proxy.
- Encryption at rest. Table files, the WAL, `catalog.json`, backups and
  `audit.log` are plain files. `rustdb-server/src/security/crypto/` contains
  AES-256-GCM and XChaCha20-Poly1305 helpers, but nothing in the server, the
  storage engine or the backup tool calls them.
- Hot reload of keys. Keys added while the server runs take effect after a
  restart.
- Key revocation or rotation commands. See "Keys" below.

## Authentication

### Key format

A credential is `<key_id>.<secret>`, sent as

```
Authorization: Bearer <key_id>.<secret>
```

`split_bearer` (`security/auth/verification.rs`) strips the `Bearer ` prefix and
splits at the first `.`. The key id therefore cannot contain a dot; the secret
may.

`generate_api_key` (`security/auth/api_key.rs`) makes the key id a random UUID
(v4) and the secret 32 bytes from the OS random number generator, encoded as
unpadded URL-safe base64 (43 characters).

### Hashing and the key store

Only a hash of the secret is stored. `hash_api_key` (`security/auth/hashing.rs`)
uses Argon2id with the `argon2` crate's default parameters and a random salt.
Verification runs inside `tokio::task::spawn_blocking` so the slow hash does
not stall async workers.

Keys live in `<data_dir>/api_keys.json`, a JSON array handled by `FileKeyStore`
(`rustdb-server/src/catalog/api_keys.rs`). Each entry holds `id`, `key_hash`
(an Argon2 PHC string), `role` (`Admin`, `ReadWrite` or `ReadOnly`),
`created_at` (nanoseconds since the Unix epoch) and `revoked`.

- The file is read once at startup (`FileKeyStore::open`). A missing file means
  no keys; a file that is not valid JSON stops the server.
- `add` writes a temporary file, fsyncs it and renames it over the old one, so
  a crash leaves either the old or the new file. The code sets no file
  permissions; the file gets the process umask defaults.
- The store is handed to the router as an `Arc` and is never modified while the
  server runs.

### Creating keys

```
rustdb-server create-key <admin|read-write|read-only>
```

It opens the key store in `RUSTDB_DATA_DIR`, adds a key and prints
`<key_id>.<secret>` once. The secret cannot be recovered later. If a server is
already running on that directory, restart it to load the key.

### Bootstrap key

On startup, if the store has no non-revoked key and `RUSTDB_BOOTSTRAP_KEY` is
set, the server stores that value as an `Admin` key (`bootstrap_key` in
`rustdb-server/src/main.rs`). Rules: `<key_id>.<secret>`, key id 1-64 characters
of `[A-Za-z0-9_-]`, secret at least 32 characters. Anything else stops the
server. The secret is hashed and never printed. The variable is ignored once a
usable key exists, but it stays in the process environment; remove it from the
service definition after the first start.

### When auth is on

In `main.rs`:

- `auth_on` is true if the store has a non-revoked key or `RUSTDB_REQUIRE_AUTH`
  is `1` or `true`.
- `RUSTDB_REQUIRE_AUTH` with no keys is a startup error.
- A non-loopback `RUSTDB_ADDR` with auth off is a startup error. This is the
  loopback rule: on `127.0.0.1` or `::1` with no keys, every route is open to
  any local process with full admin rights.
- When auth is on, `GET /health` and the static web UI files stay public. All
  other routes are behind `require_auth`. Unknown routes return 404 without
  authentication.

Failure answers are all `401 UNAUTHORIZED`: missing header, wrong format,
unknown key id, wrong secret, revoked key. The message is the same for an
unknown id and a wrong secret.

`security/auth/middleware.rs` also has a process-wide `set_dev_mode` switch that
skips authentication. Only the tests call it; `main.rs` never does.

## Roles

Defined in `security/auth/rbac.rs`; enforced by `api/middleware/auth.rs`
(`require`) and `api/handlers/query.rs` (`check_role`).

| Capability | read_only | read_write | admin |
|---|---|---|---|
| `POST /query` with SELECT only | yes | yes | yes |
| `POST /query` with INSERT, UPDATE, DELETE, DDL, TRAIN MODEL, DROP MODEL | no (403) | yes | yes |
| `POST /query` with VACUUM | no | no | yes |
| `POST /transactions`, `/commit`, `/rollback` (own transactions) | yes | yes | yes |
| `GET /tables`, `GET /models`, `GET /metrics` | yes | yes | yes |
| `POST /admin/checkpoint`, `/admin/vacuum`, `/admin/backup` | no | no | yes |

Notes:

- For `/query` the SQL is parsed first. If any statement in the request is not
  a SELECT, a read-only key is refused for the whole request; any non-admin key
  is refused if it contains VACUUM. If the text does not parse, the check is
  skipped and execution returns `SYNTAX_ERROR`.
- A read-only key may begin explicit transactions. They hold a snapshot but
  cannot write.
- Roles cannot restrict by table or column. DDL (CREATE, DROP) is open to
  read_write.
- With auth off, `require` and `check_role` allow everything.

## Transaction ownership

`POST /transactions` records the calling key id as the owner of the session
(`Session.owner` in `executor/engine.rs`). `X-Transaction-Id` on `/query`,
`/commit` and `/rollback` must come from the same key id. A different key gets
`404 TRANSACTION_NOT_FOUND`, the same answer as for an id that does not exist,
so ids cannot be probed for existence. With auth off the owner is `None`.
Explicit transactions idle for 5 minutes are rolled back
(`Options.txn_idle_timeout`).

## Audit log

When auth is on, `main.rs` opens `<data_dir>/audit.log` in append mode
(`init_audit_log`). Each line is

```
<unix_ns>|<key_id>|<action>|<ip>|<success>
```

Events written: `auth_success` and `auth_failed` (wrong secret or revoked key).
Not logged: missing or malformed headers, unknown key ids, rate-limited requests,
authorization failures (403), and what each request did. `<ip>` is the value of
the `X-Forwarded-For` header or `unknown`; the server does not read the socket
address, so a client can put any text there, including `|`. The file is not
rotated and not protected against edits by anyone who can write to the data
directory. Write failures go to stderr and the request proceeds.

Separately, `request_id` middleware prints one line per request to stderr
(method, path, status, duration, request id), and queries slower than
`RUSTDB_SLOW_QUERY_MS` (default 1000) print the first 200 characters of the
SQL.

## Rate limiting

`security/auth/rate_limit.rs` keeps an in-memory token bucket per key id: 100
tokens, 10 refilled per second (whole seconds). Each request that passes header
parsing takes a token before the key lookup, so the bucket is keyed on the id the
client claims, not a verified identity. Exceeding it gives `429 RATE_LIMITED`.
State is per process and is not cleared. There is no limit per IP and none when
auth is off.

## Request limits and input rules

- Body limit: 1 MiB (`DefaultBodyLimit::max(1 << 20)` in `api/routes.rs`).
  Larger bodies are refused by axum with 413.
- Object names (table, index and model names) must be
  1-63 characters of ASCII letters, digits and underscore and must not start
  with `__` (`check_name` in `executor/engine.rs`). Names become file names and
  catalog keys.
- System tables are names starting with `__` (currently `__models`). They are
  hidden from `GET /tables`, and SQL that writes to them is refused with
  `UNSUPPORTED` (`guard_system`); models change only through `TRAIN MODEL` and
  `DROP MODEL`.
- SQL is parsed by `sqlparser-rs` and lowered to RustDB's own AST; there is no
  string concatenation of user input into SQL inside the server. Requests do not
  take parameters; clients send complete SQL text.
- Transaction ids from a URL or header must parse as `u64`, else `SYNTAX_ERROR`.
- `X-Request-Id` is echoed only if it is 1-128 visible ASCII characters.

## CORS and the web UI

The router sets no CORS headers. If `RUSTDB_UI_DIR` is set, GET and HEAD
requests that match no API route are served from that directory with
`index.html` as the fallback; those files need no key. The UI keeps the token in
the browser's `localStorage` under `rustdb.token` and sends it as a bearer
header (`frontend/src/api.ts`).

## Operational checklist

1. Create an admin key with `create-key admin` (or set `RUSTDB_BOOTSTRAP_KEY` once).
2. Set `RUSTDB_REQUIRE_AUTH=1` so a lost key file cannot silently turn auth off.
3. Keep `RUSTDB_ADDR` on loopback or a private interface and put a TLS reverse
   proxy in front. Have it set `X-Forwarded-For`, and strip any value the client
   sent.
4. Restrict the data directory (`api_keys.json`, `audit.log`, table files,
   `backups/`) to the service account.
5. Give applications read_only or read_write keys; keep admin keys for
   operations.
