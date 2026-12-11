# Attack surfaces

Scope: rustdb-server and its tools (`rustdb-cli`, `rustdb-backup`, the web UI in
`frontend/`). Mechanisms are described in `docs/architecture/security.md`;
mitigations are mapped to code in `mitigations.md`; the review summary is in
`security-review.md`.

## Assets

| Asset | Where | Why it matters |
|---|---|---|
| User data | `table_<id>.tbl`, `wal.log`, `catalog.json` in the data directory | Confidentiality and integrity of the database. The WAL holds page images and row data too. |
| API key hashes | `<data_dir>/api_keys.json` | Argon2 hashes; theft allows offline guessing, but secrets are 256-bit random. Write access allows adding a key with a known hash. |
| API key secrets | Client config, `RUSTDB_TOKEN`, browser `localStorage`, shell history | Full access at the key's role. |
| Trained models | `__models` system table | Predictions depend on them. |
| Audit log | `<data_dir>/audit.log` | Only record of authentication events. |
| Backups | `<data_dir>/backups/<secs>/` and wherever operators copy them | Full copy of the data, unencrypted. |
| Availability | One process, one database-wide mutex | Statements interleave under one lock, so one slow statement delays all. |

## Trust boundaries

```
 [browser / app / CLI] --(1) HTTP, no TLS--> [reverse proxy, optional]
                                                   |
                                                   v
                                     [rustdb-server process] --(2) file I/O--> [data directory]
                                                                                    |
                                                    (3) copy of files <-------------+--> [backups]
 [rustdb-cli, rustdb-backup] --(1)--> server        [operator shell: create-key, restore]
```

1. Network to server. Everything the client sends is untrusted: SQL text,
   headers, bodies, header values such as `X-Forwarded-For`.
2. Server to disk. The server trusts the contents of its data directory. It
   checks page checksums, but anyone who can write the directory can change
   data, keys and the audit log.
3. Data leaving the data directory (backups) loses the process's access
   controls.

The code has three principals: an unauthenticated caller, a keyed caller with a
role, and a local operator with file system access (who is trusted).

## Threats per surface

STRIDE letters: S spoofing, T tampering, R repudiation, I information
disclosure, D denial of service, E elevation of privilege.

### 1. HTTP API

| Threat | Detail |
|---|---|
| S: credentials in clear | No TLS. Bearer secrets and data cross the network unencrypted unless a proxy terminates TLS. |
| S: guessing keys | Secrets are 256-bit random; online guessing is not practical. Unknown key ids are rejected before the hash runs, so response time can tell a valid key id from an invalid one. |
| S: auth off on loopback | With no keys and a loopback address, every local process is admin. |
| T/E: role bypass | A read_only key must not change data. Enforcement is by parsing the request and checking every statement is a SELECT. |
| E: read_write does DDL | read_write can DROP any table; there are no per-table grants. |
| E: cross-session transactions | One key must not use another's explicit transaction. Ownership is checked by key id. |
| R: weak audit | Only `auth_success` and `auth_failed` are logged; 403s, unknown ids, and the statements themselves are not. The `ip` field is the client-supplied `X-Forwarded-For`. |
| I: error text | Error messages echo names and parser text; `/metrics` and `/tables` expose schema and counters to any valid key. |
| I: SQL in logs | Queries over `RUSTDB_SLOW_QUERY_MS` log the first 200 characters of SQL to stderr, including literal values. |
| D: lock hold | One database mutex. A large scan, sort or `TRAIN MODEL` delays every other caller. The server logs slow queries but does not cancel them. |
| D: open transactions | Any role can begin transactions. They pin snapshots, make `/admin/vacuum` return BUSY and block checkpoints until closed or reaped after 5 minutes. |
| D: rate limit state | Buckets are created per claimed key id and never removed, so requests with many distinct fake ids grow memory. Rate limiting does not apply when auth is off. |
| D: big requests | Bodies are capped at 1 MiB; result sets are built in memory with no row cap. |
| T: log injection | `|` and other text in `X-Forwarded-For` can forge fields in an audit line. Request ids are limited to visible ASCII, 128 characters. |
| I: CORS | No CORS headers are sent, so browsers block cross-origin reads, but non-browser clients are unaffected. |

### 2. Data directory

| Threat | Detail |
|---|---|
| I | Table files, WAL and catalog are plain files. Anyone who can read the directory reads all data. No encryption at rest. |
| T | Anyone who can write the directory can alter rows (page checksums detect accidents, not deliberate edits with a recomputed CRC), add a key to `api_keys.json`, or truncate `audit.log`. |
| E | `api_keys.json` and `audit.log` are created with default permissions; the code does not restrict them. |
| D | Corrupt `api_keys.json` stops startup (`STORAGE_ERROR`); a corrupt WAL is handled by recovery rules, not by this doc. |
| I | `RUSTDB_BOOTSTRAP_KEY` stays in the process environment and may be visible to same-user processes or in container definitions. |

### 3. Backups

| Threat | Detail |
|---|---|
| I | `POST /admin/backup` copies `catalog.json`, `wal.log` and table files unencrypted into `<data_dir>/backups/<secs>/` with default permissions. Copies made by operators inherit whatever protection their destination gives. |
| T | `rustdb-backup verify` checks page checksums and the WAL, not authenticity. A modified backup with valid checksums restores cleanly. |
| E | `rustdb-backup restore --with-keys` copies `api_keys.json` from the backup directory if one exists; `/admin/backup` does not create one. |
| S | `rustdb-backup create` takes an admin token from `--token` or `RUSTDB_TOKEN`. |
| D | Backups sit inside the data directory by default and share its disk. |

There is no S3 upload and no WAL shipping; backups are local directories.

### 4. Web UI

| Threat | Detail |
|---|---|
| I | The token is stored in `localStorage` (`rustdb.token`) and the query history under `rustdb.history`; any script running in the page's origin can read both. |
| I | The static files are served without authentication when `RUSTDB_UI_DIR` is set. They contain no data. |
| T | If an attacker injects markup into rendered query results, it runs with the user's token. The UI is a React app; React escapes text by default, and this review did not audit each component. |
| E | The UI sends the user's own key, so it has the key's role. It does not add privileges. |

### 5. CLI token handling

| Threat | Detail |
|---|---|
| I | `rustdb-cli` and `rustdb-backup` take the token from `--token` or `RUSTDB_TOKEN`. A `--token` argument shows in the process list and shell history; the environment variable shows to same-user processes. |
| I | The REPL saves its history to `~/.rustdb_history` (`rustdb-cli/src/repl.rs`), including SQL with literal values and secrets pasted into statements. |
| I | Plain HTTP unless the URL points at a TLS proxy. |
| I | `rustdb-server create-key` prints the full credential to stdout; terminal scrollback and CI logs keep it. |

## Out of scope

SQL injection through client libraries (callers build SQL text themselves),
side channels in the host, and physical access.
