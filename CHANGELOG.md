_Released on 2026/06/11 21:40_

_Bug Fixed_
- Fixed compiler warning regarding unused mutable variable `page` in `rustdb-server/src/storage/page/checksum.rs`.

_Released on 2026/06/12 10:00_

_Enhancements_

- Refactored Frame representation and accessors (rustdb-server/cpp/include/rustdb/frame.h, rustdb-server/cpp/src/frame.cpp):
PageData is now aligned to 512 bytes to support O_DIRECT/DMA-friendly IO and is heap-allocated.
Frame is move-constructible and move-assignable but not copyable to allow vector resizing without accidental copies.
pin_count_ and dirty_ are implemented as atomics; lock-free accessors were added for page id, dirty flag, and pin count.
Implemented move constructor and move-assignment operator; added reset() which zeroes storage and resets metadata.

_New feature_

- Implemented BufferPool (rustdb-server/cpp/include/rustdb/buffer_pool.h, rustdb-server/cpp/src/buffer_pool.cpp):
Public API: fetch_page, unpin_page, flush_all_pages, new_page, pinned_count.
FetchResult struct returns success and a data_ptr (uint64_t) that callers should cast to a pointer.
Internal design: LRU-K(2) eviction history, free-list for free frames, page_table for lookup, and std::shared_mutex for concurrent access. Eviction selection implemented via a priority queue using backward-K distance as the key.


_Released on 2026/12/12_

_New feature_

- MVP database end to end: CREATE TABLE / INSERT / SELECT / DELETE over HTTP `POST /query` (rustdb-server/src/api/), JSON results and coded JSON errors.
- Heap files of slotted pages with a row codec and MVCC tuple headers (rustdb-server/src/storage/heap/).
- Transaction manager with snapshot isolation and first-writer-wins delete conflicts (rustdb-server/src/txn/).
- Append-only, CRC-framed WAL with crash recovery: LSN-guarded redo, torn-tail truncation, and torn-page rebuild (rustdb-server/src/wal/, rustdb-server/src/executor/engine.rs).
- SQL frontend on sqlparser-rs and a Volcano executor with SeqScan, Filter and Projection (rustdb-server/src/sql/, rustdb-server/src/executor/).
- JSON catalog persisted atomically (rustdb-server/src/catalog/).

_Bug Fixed_

- rustdb-server/src/wal/checksum.rs did not compile (stray comment line, slice concat in a test); it was hidden because the module was never built.
- disk_manager.rs used `thiserror` and `tempfile` without declaring them.

_New feature_

- SQL: UPDATE, GROUP BY with COUNT/SUM/MIN/MAX, ORDER BY (expressions, aliases, positions, NULLS FIRST/LAST), LIMIT/OFFSET (rustdb-server/src/sql/, rustdb-server/src/executor/operators/{sort,limit,aggregate}.rs).
- Checkpoints: the WAL now starts with a header carrying the transaction state; a checkpoint fsyncs every table and atomically swaps in a fresh log, so the WAL no longer grows forever. Full-page images after each checkpoint keep torn pages recoverable (rustdb-server/src/wal/, rustdb-server/src/storage/heap/heap_file.rs).
- The transaction manager tracks aborted ids instead of every committed id (rustdb-server/src/txn/manager.rs).
- API-key auth wired into the HTTP API: `rustdb-server create-key <role>`, a key store in `api_keys.json`, JSON 401/403/429 errors, read-only keys limited to SELECT, and a refusal to serve a non-loopback address without keys (rustdb-server/src/catalog/api_keys.rs, rustdb-server/src/security/auth/, rustdb-server/src/main.rs).

_Bug Fixed_

- The audit log was written to `audit.log` in whatever directory the process started from; it now lives in the data directory and is only opened when auth is on.

_New feature_

- SQL: INNER/LEFT/CROSS JOIN (hash join for equi-joins, nested loop otherwise), HAVING, DISTINCT, AVG, a FLOAT type, IN, BETWEEN, LIKE, CAST, `||`, and ABS/ROUND/LOWER/UPPER/LENGTH/COALESCE (rustdb-server/src/sql/, rustdb-server/src/executor/).
- DROP TABLE, CREATE/DROP INDEX: in-memory ordered indexes, rebuilt at startup and used for `=`, range and BETWEEN filters on literals (rustdb-server/src/index/, rustdb-server/src/executor/operators/index_scan.rs).
- Machine learning in SQL: TRAIN MODEL / PREDICT() / DROP MODEL with linear and logistic regression, decision trees and k-means; models persist in the `__models` system table (rustdb-server/src/ml/).
- VACUUM reclaims dead and rolled-back rows and reuses free pages; automatic checkpoints vacuum first, which also bounds the aborted-transaction set (rustdb-server/src/storage/heap/heap_file.rs, rustdb-server/src/executor/engine.rs).
- Explicit multi-request transactions over HTTP, owned by the API key that began them, with an idle timeout. Also new: GET /tables, GET /models, GET /metrics (Prometheus) and POST /admin/{checkpoint,vacuum,backup}; X-Request-Id on every response (rustdb-server/src/api/).
- Server config file (RUSTDB_CONFIG, configs/*.toml), bootstrap admin key from RUSTDB_BOOTSTRAP_KEY, slow-query log, bounded page cache, graceful shutdown with a final checkpoint, `--version` (rustdb-server/src/config.rs, rustdb-server/src/main.rs).
- Rust client library, `rustdb` interactive CLI (REPL, meta-commands, table/CSV/JSON output) and `rustdb-backup` (create, verify, restore) (rustdb-client/, rustdb-cli/, rustdb-backup/).
- Web console served by the server (frontend/), Docker image, docker-compose and Helm chart (Dockerfile, docker-compose.yml, helm/).
- Architecture docs, ADRs, OpenAPI spec and threat model (docs/).

_Bug Fixed_

- SELECT did not report an unknown column in the select list or ORDER BY when the table was empty.
- A read-write key could run VACUUM through /query although /admin/vacuum needs an admin key.
- PREDICT, model listing and training-data scans failed with WRITE_CONFLICT while another transaction was retraining or changing the rows they read; reads no longer conflict.

_Removed_

- 159 empty placeholder source files from the original scaffold (unbuilt logical/physical planner, optimizer, B+tree/hash index, TLS, encryption, S3 and WAL-shipping stubs) and the empty configs/logging.toml.
