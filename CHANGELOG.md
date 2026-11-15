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
