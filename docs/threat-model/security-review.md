# Security review

A read-through of the server's security-relevant code, written for the people
who will operate or change it. It lists what holds, what does not, and how to
deploy given that. No penetration test or fuzzing was done, and the unit tests
were not re-run for this document.

Reviewed: `rustdb-server/src/security/**`, `api/**`, `catalog/api_keys.rs`,
`main.rs`, the session and name checks in `executor/engine.rs`, plus token
handling in `rustdb-cli`, `rustdb-backup` and `frontend/src/App.tsx`.

## What holds

- Secrets are random (256 bits), shown once and stored only as Argon2id hashes.
- Auth is mandatory off loopback: startup fails otherwise.
- Authentication runs before every protected handler; admin routes and VACUUM
  need an admin key; a read_only key cannot run anything but SELECT.
- Explicit transactions cannot be used by a different key.
- The key file is replaced atomically.
- Object names cannot hold path characters; `__` tables are read-only to SQL.
- Bodies are capped at 1 MiB.

## Findings

Severity is relative to a server exposed beyond localhost.

| # | Finding | Severity | Where |
|---|---|---|---|
| 1 | No TLS: keys and data travel in clear text | High unless proxied | whole server |
| 2 | No encryption at rest for data files, WAL, backups, audit log | Medium | storage, `security/crypto/` unused |
| 3 | Auth is off by default on loopback; every local process is admin | Medium | `main.rs` |
| 4 | Key files and audit log created with default permissions | Medium | `catalog/api_keys.rs`, `audit.rs` |
| 5 | Audit `ip` is the client-supplied `X-Forwarded-For`; it can forge or inject `|` fields | Medium | `security/auth/middleware.rs`, `audit.rs` |
| 6 | Audit log covers only `auth_success` / `auth_failed` for known ids; not rotated; not tamper-resistant | Medium | `security/auth/audit.rs` |
| 7 | Rate limiter is keyed on the claimed key id before verification, never pruned, in memory only | Low-Medium | `security/auth/rate_limit.rs` |
| 8 | Unknown key ids return before the Argon2 check, so timing distinguishes valid ids from invalid ones | Low | `security/auth/middleware.rs` |
| 9 | Any role can begin transactions; open ones block vacuum and checkpoint for up to 5 minutes | Low-Medium | `api/handlers/transaction.rs` |
| 10 | One database mutex and no statement timeout; a long query delays everyone | Medium (availability) | `executor/engine.rs` |
| 11 | No per-table permissions; read_write can drop any table | Low | `rbac.rs`, `query.rs` |
| 12 | Keys are only loaded at startup; there is no revoke or rotate command. Revoking means editing `api_keys.json` (`"revoked": true`) and restarting | Medium (operations) | `catalog/api_keys.rs`; `security/auth/rotation.rs` has helpers nothing calls |
| 13 | Slow-query log writes the first 200 characters of SQL, including literals, to stderr | Low | `api/handlers/query.rs` |
| 14 | Web UI keeps the token and query history in `localStorage` | Low | `frontend/src/App.tsx` |
| 15 | CLI history file records all SQL; `--token` is visible in process listings | Low | `rustdb-cli/src/repl.rs`, `main.rs` |
| 16 | Backups are unencrypted copies in the data directory; `verify` detects corruption only | Medium | `engine.rs` (`backup`), `rustdb-backup/` |
| 17 | `RUSTDB_BOOTSTRAP_KEY` remains in the process environment | Low | `main.rs` |
| 18 | `set_dev_mode` is a global switch that disables auth; only tests call it | Low (latent) | `security/auth/middleware.rs` |

Other facts that matter to reviewers:

- The tests in `rustdb-server/tests/security/` cover the auth middleware and
  the crypto helpers. The crypto helpers are not used by the server.
- No SQL parameter binding exists. Applications must not build SQL from untrusted
  input without escaping; the server cannot tell data from code in the text it
  receives.

## Residual risks after the recommended deployment

Even with a TLS proxy, a private network and strict file permissions:

- A leaked key gives its role's full access until the file is edited and the
  server restarted.
- An operator with access to the data directory can read data and keys' hashes
  and can edit the audit log.
- A single heavy statement can stall the service.
- Backups are readable by whoever can read them.

## Recommended deployment

1. Run `rustdb-server` as its own user. Make the data directory mode 0700 and
   `api_keys.json`, `audit.log` and `backups/` readable only by that user.
2. Bind to loopback or a private interface (`RUSTDB_ADDR`), set
   `RUSTDB_REQUIRE_AUTH=1`, and put a reverse proxy with TLS in front. The proxy
   should overwrite `X-Forwarded-For`, cap body size and request rate per client
   address, and expose only `/query`, `/transactions*`, `/tables` and `/models`
   if admin routes are not needed externally. Block `/admin/*` and `/metrics`
   from the public side.
3. Create one admin key for operators and read_write or read_only keys per
   application. Use `RUSTDB_BOOTSTRAP_KEY` only for the first start and remove it
   afterward. Restart after adding or revoking keys.
4. Use disk or volume encryption for the data directory and for wherever
   backups are copied. Copy backups off the host and run
   `rustdb-backup verify` on them.
5. Prefer `RUSTDB_TOKEN` over `--token`, and clear `~/.rustdb_history` on shared
   machines. Do not use the web UI over untrusted networks without TLS.
6. Ship stderr and `audit.log` to a collector the service account cannot edit.
7. Set `RUSTDB_SLOW_QUERY_MS` knowing it will log SQL text.

## Suggested follow-up work

In rough priority: 1) file modes on `api_keys.json`, `audit.log` and backups;
2) take the client address from the socket and log 403s and unknown ids;
3) prune and bound the rate limiter, and verify a dummy hash for unknown ids;
4) a `revoke-key` command; 5) a statement timeout and a cap on open transactions
per key; 6) in-server TLS or encryption at rest if a proxy is not acceptable.
