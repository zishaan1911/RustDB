//! Process-wide counters, rendered in the Prometheus text format at `GET /metrics`.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::Duration;

/// Gauges read from the database at scrape time.
#[derive(Debug, Clone, Default)]
pub struct DbStats {
    pub tables: usize,
    pub wal_bytes: u64,
    pub active_transactions: usize,
    pub cached_pages: usize,
}

const BOUNDS: [f64; 11] = [0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0];

#[allow(clippy::declare_interior_mutable_const)]
const ZERO: AtomicU64 = AtomicU64::new(0);

static QUERIES: AtomicU64 = ZERO;
static ERRORS: Mutex<BTreeMap<&'static str, u64>> = Mutex::new(BTreeMap::new());
/// Per-bucket (non-cumulative) counts; the last slot is the overflow (+Inf only) bucket.
static BUCKETS: [AtomicU64; 12] = [ZERO; 12];
static DURATION_NANOS: AtomicU64 = ZERO;
static COMMITS: AtomicU64 = ZERO;
static ABORTS: AtomicU64 = ZERO;
static CHECKPOINTS: AtomicU64 = ZERO;
static VACUUMED: AtomicU64 = ZERO;

/// One HTTP query request finished (`error_code` = `DbError::code()` on failure).
pub fn record_query(duration: Duration, error_code: Option<&'static str>) {
    QUERIES.fetch_add(1, Relaxed);
    if let Some(code) = error_code {
        // A poisoned lock only means another thread panicked mid-increment; the map is still usable.
        *ERRORS.lock().unwrap_or_else(|e| e.into_inner()).entry(code).or_insert(0) += 1;
    }
    let secs = duration.as_secs_f64();
    let slot = BOUNDS.iter().position(|b| secs <= *b).unwrap_or(BOUNDS.len());
    BUCKETS[slot].fetch_add(1, Relaxed);
    DURATION_NANOS.fetch_add(duration.as_nanos().min(u64::MAX as u128) as u64, Relaxed);
}

pub fn record_commit() {
    COMMITS.fetch_add(1, Relaxed);
}

pub fn record_abort() {
    ABORTS.fetch_add(1, Relaxed);
}

pub fn record_checkpoint() {
    CHECKPOINTS.fetch_add(1, Relaxed);
}

/// Rows removed by one vacuum pass.
pub fn record_vacuum(removed: u64) {
    VACUUMED.fetch_add(removed, Relaxed);
}

fn metric(out: &mut String, name: &str, kind: &str, help: &str, value: impl std::fmt::Display) {
    let _ = writeln!(out, "# HELP {name} {help}\n# TYPE {name} {kind}\n{name} {value}");
}

/// Prometheus text exposition (version 0.0.4) of every counter plus `stats`.
pub fn render(stats: &DbStats) -> String {
    let mut out = String::new();
    metric(&mut out, "rustdb_queries_total", "counter", "Query requests handled.", QUERIES.load(Relaxed));

    out.push_str("# HELP rustdb_query_errors_total Failed query requests by error code.\n");
    out.push_str("# TYPE rustdb_query_errors_total counter\n");
    for (code, n) in ERRORS.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        let _ = writeln!(out, "rustdb_query_errors_total{{code=\"{code}\"}} {n}");
    }

    out.push_str("# HELP rustdb_query_duration_seconds Query request latency.\n");
    out.push_str("# TYPE rustdb_query_duration_seconds histogram\n");
    let mut cumulative = 0;
    for (bound, bucket) in BOUNDS.iter().zip(&BUCKETS) {
        cumulative += bucket.load(Relaxed);
        let _ = writeln!(out, "rustdb_query_duration_seconds_bucket{{le=\"{bound}\"}} {cumulative}");
    }
    cumulative += BUCKETS[BOUNDS.len()].load(Relaxed);
    let _ = writeln!(out, "rustdb_query_duration_seconds_bucket{{le=\"+Inf\"}} {cumulative}");
    let _ = writeln!(out, "rustdb_query_duration_seconds_sum {}", DURATION_NANOS.load(Relaxed) as f64 / 1e9);
    let _ = writeln!(out, "rustdb_query_duration_seconds_count {cumulative}");

    metric(&mut out, "rustdb_transactions_committed_total", "counter", "Transactions committed.", COMMITS.load(Relaxed));
    metric(&mut out, "rustdb_transactions_aborted_total", "counter", "Transactions aborted.", ABORTS.load(Relaxed));
    metric(&mut out, "rustdb_checkpoints_total", "counter", "Checkpoints completed.", CHECKPOINTS.load(Relaxed));
    metric(&mut out, "rustdb_vacuum_removed_rows_total", "counter", "Rows removed by vacuum.", VACUUMED.load(Relaxed));
    metric(&mut out, "rustdb_tables", "gauge", "User tables.", stats.tables);
    metric(&mut out, "rustdb_wal_bytes", "gauge", "Bytes of records in the WAL.", stats.wal_bytes);
    metric(&mut out, "rustdb_active_transactions", "gauge", "Open transactions.", stats.active_transactions);
    metric(&mut out, "rustdb_cached_pages", "gauge", "Pages held in table caches.", stats.cached_pages);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(text: &str, series: &str) -> f64 {
        text.lines()
            .find_map(|l| l.strip_prefix(series).and_then(|r| r.strip_prefix(' ')))
            .unwrap_or_else(|| panic!("missing {series}"))
            .parse()
            .unwrap()
    }

    #[test]
    fn render_has_every_metric_and_cumulative_buckets() {
        let before = render(&DbStats::default());
        let b = |t: &str, le: &str| value(t, &format!("rustdb_query_duration_seconds_bucket{{le=\"{le}\"}}"));
        record_query(Duration::from_millis(3), None);
        record_query(Duration::from_millis(30), Some("syntax_error"));
        record_query(Duration::from_secs(60), Some("syntax_error"));
        record_commit();
        record_abort();
        record_checkpoint();
        record_vacuum(7);
        let stats = DbStats { tables: 2, wal_bytes: 100, active_transactions: 1, cached_pages: 5 };
        let after = render(&stats);

        for name in [
            "rustdb_queries_total",
            "rustdb_query_errors_total",
            "rustdb_query_duration_seconds",
            "rustdb_transactions_committed_total",
            "rustdb_transactions_aborted_total",
            "rustdb_checkpoints_total",
            "rustdb_vacuum_removed_rows_total",
            "rustdb_tables",
            "rustdb_wal_bytes",
            "rustdb_active_transactions",
            "rustdb_cached_pages",
        ] {
            assert!(after.contains(&format!("# HELP {name} ")), "{name}");
            assert!(after.contains(&format!("# TYPE {name} ")), "{name}");
        }
        assert!(after.contains("rustdb_query_errors_total{code=\"syntax_error\"}"));
        assert!(b(&after, "0.005") - b(&before, "0.005") >= 1.0);
        assert!(b(&after, "0.05") - b(&before, "0.05") >= 2.0);
        assert!(b(&after, "10") - b(&before, "10") >= 2.0);
        assert!(b(&after, "+Inf") - b(&before, "+Inf") >= 3.0);
        assert!(b(&after, "+Inf") >= value(&after, "rustdb_query_duration_seconds_count"));
        assert!(value(&after, "rustdb_query_duration_seconds_sum") >= 60.0);
        assert!(value(&after, "rustdb_queries_total") >= 3.0);
        assert!(value(&after, "rustdb_transactions_committed_total") >= 1.0);
        assert!(value(&after, "rustdb_transactions_aborted_total") >= 1.0);
        assert!(value(&after, "rustdb_checkpoints_total") >= 1.0);
        assert!(value(&after, "rustdb_vacuum_removed_rows_total") >= 7.0);
        assert!(after.contains("rustdb_tables 2\n"));
        assert!(after.contains("rustdb_wal_bytes 100\n"));
        assert!(after.contains("rustdb_active_transactions 1\n"));
        assert!(after.contains("rustdb_cached_pages 5\n"));
    }
}
