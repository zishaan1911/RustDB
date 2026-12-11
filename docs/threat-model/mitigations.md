# Mitigations

Each row ties a threat from `attack-surfaces.md` to the code that addresses it
and says how complete the mitigation is. "Partial" means a gap remains; the gaps
are collected in `security-review.md`.

## HTTP API

| Threat | Mitigation | Code | Status |
|---|---|---|---|
| Unauthenticated access | Bearer key required on every route except `/health` and UI files when keys exist | `api/routes.rs` (`route_layer(require_auth)`), `security/auth/middleware.rs` | Done |
| Exposed without auth | Server refuses to start on a non-loopback address without keys; `RUSTDB_REQUIRE_AUTH` refuses to start with no keys | `rustdb-server/src/main.rs` | Done |
| Stolen key store reveals secrets | Only Argon2id hashes stored; secrets are 32 random bytes | `security/auth/hashing.rs`, `security/auth/api_key.rs` | Done |
| Online guessing | 256-bit secrets; token bucket of 100 per key id, 10 per second refill | `security/auth/rate_limit.rs` | Partial: keyed on the claimed id, never pruned |
| Slow hash stalls server | Verification runs in `spawn_blocking` | `security/auth/middleware.rs` | Done |
| Role bypass by read_only | Every statement of the request must be a SELECT; VACUUM needs admin | `api/handlers/query.rs` (`check_role`) | Done for roles; no per-table grants |
| Admin endpoints reachable by others | `Permission::Admin` required for `/admin/*` | `api/handlers/admin.rs`, `api/middleware/auth.rs` | Done |
| Using another key's transaction | Session owner is the key id; mismatch gives `TRANSACTION_NOT_FOUND` | `executor/engine.rs` (`session`), `api/middleware/auth.rs` (`owner`) | Done |
| Abandoned transactions | Idle explicit transactions rolled back after 5 minutes | `executor/engine.rs` (`reap_idle`) | Partial: any role can hold snapshots for up to 5 minutes |
| Oversized requests | 1 MiB body limit | `api/routes.rs` | Done for bodies; results are not capped |
| Malicious object names | Names limited to 63 ASCII letters, digits, `_`; `__` prefix reserved | `executor/engine.rs` (`check_name`) | Done |
| Tampering with system tables | Writes to `__` tables refused; hidden from `/tables` | `executor/engine.rs` (`guard_system`, `is_system`) | Done |
| SQL injection inside the server | Parsed to a typed AST; no SQL built from user strings | `rustdb-server/src/sql/` | Done |
| Request correlation | `X-Request-Id` echoed if 1-128 visible ASCII, else a UUID | `api/middleware/request_id.rs` | Done |
| Repudiation | `auth_success` / `auth_failed` lines in `audit.log`; per-request line on stderr | `security/auth/audit.rs`, `api/middleware/request_id.rs` | Partial: see below |
| Errors leak internals | Fixed JSON shape with stable codes; no stack traces | `api/dto/error.rs` | Partial: messages include names and parser text |
| Cross-origin browser access | No CORS headers sent | `api/routes.rs` (no CORS layer) | Done by omission |
| Cleartext transport | None in the server | n/a | Not implemented: use a TLS reverse proxy |

## Data directory

| Threat | Mitigation | Code | Status |
|---|---|---|---|
| Torn or corrupt pages | CRC per 8 KiB page; page image logged at first touch after a checkpoint; verified on read | `storage/page/`, `wal/` | Detects accidents only |
| Half-written key file | Temp file, fsync, atomic rename | `catalog/api_keys.rs` (`add`) | Done |
| Corrupt key file silently disabling auth | Open fails with `STORAGE_ERROR`; set `RUSTDB_REQUIRE_AUTH` so an empty store also fails | `catalog/api_keys.rs`, `main.rs` | Done |
| Bootstrap secret quality | Secret must be at least 32 characters; id charset checked; secret never printed | `main.rs` (`bootstrap_key`) | Done |
| File disclosure or tampering | None in code; rely on file permissions | n/a | Not implemented |
| Disk theft | No encryption at rest. `security/crypto/` is not wired into storage | n/a | Not implemented: use disk or volume encryption |

## Backups

| Threat | Mitigation | Code | Status |
|---|---|---|---|
| Inconsistent backup | WAL synced and pages flushed under the database lock, then files copied and fsynced | `executor/engine.rs` (`backup`) | Done |
| Corrupt backup restored | `verify` checks page CRCs and the WAL; `restore` verifies first, refuses a non-empty target and writes nothing on failure | `rustdb-backup/src/verify.rs`, `restore.rs` | Detects damage, not tampering |
| Keys restored by accident | `api_keys.json` restored only with `--with-keys` | `rustdb-backup/src/restore.rs` | Done |
| Backup readable by others | None in code | n/a | Not implemented |

## Web UI and CLI

| Threat | Mitigation | Code | Status |
|---|---|---|---|
| UI storage failure | Reads and writes of `localStorage` are wrapped in try/catch | `frontend/src/App.tsx` | Convenience only |
| Token in UI storage | None; token is kept until cleared | `frontend/src/App.tsx` | Residual risk |
| CLI token on the command line | `RUSTDB_TOKEN` environment variable supported as the alternative to `--token` | `rustdb-cli/src/main.rs`, `rustdb-backup/src/main.rs` | Operator's choice |
| REPL history | Written only to `~/.rustdb_history` of the user | `rustdb-cli/src/repl.rs` | No redaction |

## Audit log gaps

What the log has: `<unix_ns>|<key_id>|<action>|<ip>|<success>` for correct and
incorrect secrets of known key ids. What it lacks: missing or malformed
headers, unknown ids, rate limiting, 403s, statement text, and a trustworthy
client address (the `ip` field is the client's `X-Forwarded-For`). Pipe stderr
request lines and the audit file to a log collector the server account cannot
edit if you need an audit trail.
