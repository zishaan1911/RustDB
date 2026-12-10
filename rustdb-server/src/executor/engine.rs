//! The database: catalog + heap files + indexes + WAL + transactions behind one lock.
//!
//! Each `execute` call is one transaction; `begin`/`execute_in`/`commit` let one transaction
//! span several calls. Statements take the lock one at a time, so concurrent transactions
//! interleave and snapshot isolation decides what each one sees.
//!
//! Durability: WAL records are appended as rows change; commit fsyncs the WAL, then writes
//! dirty pages (so no page reaches disk before the log that describes it). The first change
//! to a page after a checkpoint logs a full image of the page, so a page torn by a crash can
//! be restored. Recovery redoes every logged change; MVCC hides changes whose transaction never
//! committed, so there is no undo. A checkpoint (when no transaction is active) vacuums dead
//! rows, fsyncs every table and starts a fresh log that carries the transaction state.
//!
//! DDL (CREATE/DROP TABLE/INDEX) takes effect immediately and is not rolled back with the
//! surrounding transaction. Indexes live in memory and are rebuilt from the tables at startup.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::catalog::{Catalog, Column, DataType, Schema, TableInfo};
use crate::error::{DbError, DbResult};
use crate::executor::expression::{display_name, eval};
use crate::executor::operator::Operator;
use crate::executor::operators::{
    Filter, HashAggregate, HashJoin, IndexScan, Limit, MlPredict, NestedLoopJoin, Projection, SeqScan, Sort,
};
use crate::executor::result_set::QueryResult;
use crate::executor::row::Row;
use crate::executor::value::Value;
use crate::index::OrderedIndex;
use crate::ml::{inference, serialization, trainer, Algorithm, Model, ModelInfo};
use crate::observability::metrics::{self, DbStats};
use crate::sql::{parse, AggFunc, BinaryOp, Expr, JoinKind, OrderBy, Select, SelectItem, Statement};
use crate::storage::heap::heap_file::TupleFate;
use crate::storage::heap::tuple::{decode_row, encode_row};
use crate::storage::heap::{HeapFile, Rid, TupleHeader, TUPLE_HEADER_SIZE};
use crate::txn::visibility::check_delete;
use crate::txn::{Snapshot, TxnManager, TxnStatus};
use crate::wal::{CheckpointState, Wal, WalRecord};

/// System table holding trained models; readable with SELECT, written only by TRAIN/DROP MODEL.
const MODELS: &str = "__models";

pub struct Database {
    inner: Mutex<Inner>,
}

/// Tuning knobs for `Database::open_with`.
#[derive(Debug, Clone)]
pub struct Options {
    /// Most clean pages each table keeps cached in memory (8 KiB each).
    pub cache_pages: usize,
    /// Checkpoint once the WAL holds this many bytes of records.
    pub checkpoint_bytes: u64,
    /// An explicit transaction idle this long is rolled back.
    pub txn_idle_timeout: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Options { cache_pages: 4096, checkpoint_bytes: 16 << 20, txn_idle_timeout: Duration::from_secs(300) }
    }
}

/// A user table as listed by `GET /tables`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct TableSummary {
    pub name: String,
    pub columns: Vec<crate::catalog::Column>,
    pub indexes: Vec<crate::catalog::IndexInfo>,
}

/// Where `Database::backup` wrote a consistent copy of the data directory.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct BackupReport {
    pub path: String,
    pub files: u64,
    pub bytes: u64,
}

struct Inner {
    dir: PathBuf,
    opts: Options,
    catalog: Catalog,
    /// Heap file per table id.
    heaps: HashMap<u32, HeapFile>,
    /// By index name.
    indexes: HashMap<String, IndexState>,
    wal: Wal,
    txns: TxnManager,
    /// Explicit transactions by id.
    sessions: HashMap<u64, Session>,
}

struct IndexState {
    table: u32,
    column: usize,
    index: OrderedIndex,
}

struct Session {
    snap: Snapshot,
    wrote: bool,
    owner: Option<String>,
    last_used: Instant,
}

impl Database {
    /// Open (or create) the database in `data_dir`, replaying the WAL after a crash.
    pub fn open(data_dir: &Path) -> DbResult<Database> {
        Database::open_with(data_dir, Options::default())
    }

    /// `open` with explicit options.
    pub fn open_with(data_dir: &Path, opts: Options) -> DbResult<Database> {
        let catalog = Catalog::open(data_dir)?;
        let mut heaps = HashMap::new();
        for t in catalog.tables() {
            let mut heap = open_heap(data_dir, t.id, &opts)?;
            heap.recovering = true;
            heaps.insert(t.id, heap);
        }
        remove_orphan_files(data_dir, &catalog);
        let (wal, state, records) = Wal::open(&data_dir.join("wal.log"))?;

        // Records for a table id that is no longer in the catalog belong to a dropped table.
        let (mut writers, mut committed) = (HashSet::new(), HashSet::new());
        let mut next = state.next_txn;
        for (lsn, rec) in &records {
            next = next.max(rec.txn() + 1);
            match rec {
                WalRecord::PageImage { table, page_id, image } => {
                    if let Some(h) = heaps.get_mut(table) {
                        h.restore_page(*page_id, image)?;
                    }
                }
                WalRecord::Insert { txn, table, rid, tuple } => {
                    writers.insert(*txn);
                    if let Some(h) = heaps.get_mut(table) {
                        h.redo_insert(*rid, tuple, *lsn)?;
                    }
                }
                WalRecord::Delete { txn, table, rid } => {
                    writers.insert(*txn);
                    if let Some(h) = heaps.get_mut(table) {
                        h.redo_set_xmax(*rid, *txn, *lsn)?;
                    }
                }
                WalRecord::Commit { txn } => {
                    committed.insert(*txn);
                }
                WalRecord::Abort { .. } => {}
            }
        }
        // Anything that wrote but did not commit before the crash is aborted.
        let mut aborted: HashSet<u64> = state.aborted.into_iter().collect();
        aborted.extend(writers.difference(&committed));
        for heap in heaps.values_mut() {
            heap.recovering = false;
        }

        let mut inner = Inner {
            dir: data_dir.to_path_buf(),
            opts,
            catalog,
            heaps,
            indexes: HashMap::new(),
            wal,
            txns: TxnManager::from_checkpoint(next, aborted),
            sessions: HashMap::new(),
        };
        // Make the recovered state durable and start from an empty log. (No vacuum here: a
        // corrupt page should fail the queries that touch it, not keep the server down.)
        inner.checkpoint()?;
        inner.ensure_models_table()?;
        inner.rebuild_indexes(None)?;
        Ok(Database { inner: Mutex::new(inner) })
    }

    /// Run every `;`-separated statement in `sql` as ONE transaction (snapshot isolation).
    /// Returns one result per statement. On any error the transaction is rolled back and the
    /// error returned. Safe to call from many threads.
    pub fn execute(&self, sql: &str) -> DbResult<Vec<QueryResult>> {
        let statements = parse(sql)?;
        if let [Statement::Vacuum] = statements[..] {
            let removed = self.vacuum()?;
            return Ok(vec![QueryResult { rows_affected: removed, ..Default::default() }]);
        }
        let snap = self.lock()?.txns.begin();
        let mut wrote = false;
        let mut results = Vec::with_capacity(statements.len());
        for stmt in &statements {
            let r = self.lock().and_then(|mut db| db.run(stmt, &snap, &mut wrote));
            match r {
                Ok(r) => results.push(r),
                Err(e) => {
                    // The statement's error is what the caller needs; a failed abort only
                    // means the txn stays uncommitted, which recovery treats as aborted.
                    if let Ok(mut db) = self.lock() {
                        let _ = db.finish(&snap, wrote, false);
                    }
                    return Err(e);
                }
            }
        }
        self.lock()?.finish(&snap, wrote, true)?;
        Ok(results)
    }

    /// Start an explicit transaction that spans several `execute_in` calls. `owner` (the API
    /// key id, if any) must match on every later call, else TransactionNotFound.
    pub fn begin(&self, owner: Option<&str>) -> DbResult<u64> {
        let mut db = self.lock()?;
        db.reap_idle();
        let snap = db.txns.begin();
        let id = snap.txn;
        db.sessions.insert(id, Session { snap, wrote: false, owner: owner.map(String::from), last_used: Instant::now() });
        Ok(id)
    }

    /// Run statements inside an explicit transaction. On error the transaction is rolled back
    /// and ended (later calls get TransactionNotFound).
    pub fn execute_in(&self, txn: u64, owner: Option<&str>, sql: &str) -> DbResult<Vec<QueryResult>> {
        let parsed = parse(sql);
        let mut results = Vec::new();
        let statements = match parsed {
            Ok(s) => s,
            Err(e) => {
                self.lock()?.end_session(txn, owner, false)?;
                return Err(e);
            }
        };
        for stmt in &statements {
            let mut db = self.lock()?;
            db.reap_idle();
            let (snap, mut wrote) = {
                let s = db.session(txn, owner)?;
                (s.snap.clone(), s.wrote)
            };
            let r = if matches!(stmt, Statement::Vacuum) {
                Err(DbError::Unsupported("VACUUM inside an explicit transaction".into()))
            } else {
                db.run(stmt, &snap, &mut wrote)
            };
            let s = db.sessions.get_mut(&txn).expect("session checked above");
            s.wrote = wrote;
            s.last_used = Instant::now();
            match r {
                Ok(r) => results.push(r),
                Err(e) => {
                    db.end_session(txn, owner, false)?;
                    return Err(e);
                }
            }
        }
        Ok(results)
    }

    pub fn commit(&self, txn: u64, owner: Option<&str>) -> DbResult<()> {
        let mut db = self.lock()?;
        db.reap_idle();
        db.end_session(txn, owner, true)
    }

    pub fn rollback(&self, txn: u64, owner: Option<&str>) -> DbResult<()> {
        let mut db = self.lock()?;
        db.reap_idle();
        db.end_session(txn, owner, false)
    }

    /// User tables (system tables such as `__models` are hidden), sorted by name.
    pub fn tables(&self) -> DbResult<Vec<TableSummary>> {
        let db = self.lock()?;
        let mut out: Vec<TableSummary> = db
            .catalog
            .tables()
            .filter(|t| !is_system(&t.name))
            .map(|t| TableSummary { name: t.name.clone(), columns: t.schema.columns.clone(), indexes: t.indexes.clone() })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// Trained models visible to a fresh snapshot, sorted by name.
    pub fn models(&self) -> DbResult<Vec<ModelInfo>> {
        let mut db = self.lock()?;
        let snap = db.txns.begin();
        let r = db.read_models(&snap);
        db.txns.commit(snap.txn);
        let mut models = r?;
        models.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(models)
    }

    /// Checkpoint now. Returns false (and does nothing) while a transaction is active.
    pub fn checkpoint(&self) -> DbResult<bool> {
        let mut db = self.lock()?;
        db.reap_idle();
        if db.txns.has_active() {
            return Ok(false);
        }
        db.checkpoint()?;
        Ok(true)
    }

    /// Reclaim deleted and rolled-back rows, then checkpoint. Returns rows removed.
    /// `DbError::Busy` while any transaction is active.
    pub fn vacuum(&self) -> DbResult<u64> {
        let mut db = self.lock()?;
        db.reap_idle();
        if db.txns.has_active() {
            return Err(DbError::Busy("VACUUM needs no transaction to be active; retry shortly".into()));
        }
        db.vacuum_all()
    }

    /// Write a consistent copy of the database (catalog, tables, WAL; not API keys) to
    /// `<data_dir>/backups/<unix-seconds>/`, fsynced, and say where.
    pub fn backup(&self) -> DbResult<BackupReport> {
        self.lock()?.backup()
    }

    pub fn stats(&self) -> DbResult<DbStats> {
        let db = self.lock()?;
        Ok(DbStats {
            tables: db.catalog.tables().filter(|t| !is_system(&t.name)).count(),
            wal_bytes: db.wal.records_len(),
            active_transactions: db.txns.active_count(),
            cached_pages: db.heaps.values().map(|h| h.cached_pages()).sum(),
        })
    }

    fn lock(&self) -> DbResult<MutexGuard<'_, Inner>> {
        // A panic mid-statement may have left in-memory state half-updated: refuse to go on.
        self.inner
            .lock()
            .map_err(|_| DbError::Internal("database state poisoned by an earlier panic; restart the server".into()))
    }
}

impl Inner {
    fn run(&mut self, stmt: &Statement, snap: &Snapshot, wrote: &mut bool) -> DbResult<QueryResult> {
        match stmt {
            Statement::CreateTable { name, columns, if_not_exists } => {
                if self.catalog.get(name).is_ok() {
                    if *if_not_exists {
                        return Ok(QueryResult::default());
                    }
                    return Err(DbError::TableExists(name.clone()));
                }
                check_name("table", name)?;
                let id = self.catalog.create_table(name, Schema::new(columns.clone()))?;
                self.heaps.insert(id, open_heap(&self.dir, id, &self.opts)?);
                Ok(QueryResult::default())
            }
            Statement::DropTable { name, if_exists } => {
                if *if_exists && self.catalog.get(name).is_err() {
                    return Ok(QueryResult::default());
                }
                guard_system(name)?;
                let info = self.catalog.drop_table(name)?;
                self.heaps.remove(&info.id);
                self.indexes.retain(|_, s| s.table != info.id);
                // Best effort: an orphaned file is removed at the next startup.
                let _ = fs::remove_file(heap_path(&self.dir, info.id));
                Ok(QueryResult::default())
            }
            Statement::CreateIndex { name, table, column, if_not_exists } => {
                if self.indexes.contains_key(name) {
                    if *if_not_exists {
                        return Ok(QueryResult::default());
                    }
                    return Err(DbError::IndexExists(name.clone()));
                }
                guard_system(table)?;
                check_name("index", name)?;
                self.catalog.create_index(table, name, column)?;
                let info = self.catalog.get(table)?;
                let col = info.schema.resolve(column)?;
                self.indexes.insert(name.clone(), IndexState { table: info.id, column: col, index: OrderedIndex::new() });
                self.rebuild_indexes(Some(name))?;
                Ok(QueryResult::default())
            }
            Statement::DropIndex { name, if_exists } => {
                if *if_exists && !self.indexes.contains_key(name) {
                    return Ok(QueryResult::default());
                }
                self.catalog.drop_index(name)?;
                self.indexes.remove(name);
                Ok(QueryResult::default())
            }
            Statement::Insert { table, columns, rows } => {
                guard_system(table)?;
                self.insert(table, columns.as_deref(), rows, snap, wrote)
            }
            Statement::Select(select) => self.select(select, snap),
            Statement::Update { table, assignments, filter } => {
                guard_system(table)?;
                self.update(table, assignments, filter.as_ref(), snap, wrote)
            }
            Statement::Delete { table, filter } => {
                guard_system(table)?;
                let info = self.catalog.get(table)?.clone();
                let rows = self.scan_rows(&info, filter.as_ref(), snap, true)?;
                for row in &rows {
                    self.log_delete(info.id, row.rid.expect("scan rows carry rids"), snap, wrote)?;
                }
                Ok(QueryResult { rows_affected: rows.len() as u64, ..Default::default() })
            }
            Statement::TrainModel { name, algorithm, table, features, target, filter, options } => self.train(
                name,
                algorithm,
                table,
                features,
                target.as_deref(),
                filter.as_ref(),
                options,
                snap,
                wrote,
            ),
            Statement::DropModel { name, if_exists } => {
                let removed = self.delete_model(name, snap, wrote)?;
                if removed == 0 && !*if_exists {
                    return Err(DbError::ModelNotFound(name.clone()));
                }
                Ok(QueryResult { rows_affected: removed, ..Default::default() })
            }
            Statement::Vacuum => Err(DbError::Unsupported("VACUUM must be the only statement in its request".into())),
        }
    }

    fn insert(
        &mut self,
        table: &str,
        columns: Option<&[String]>,
        rows: &[Vec<Expr>],
        snap: &Snapshot,
        wrote: &mut bool,
    ) -> DbResult<QueryResult> {
        let info = self.catalog.get(table)?.clone();
        let schema = &info.schema;
        let targets: Vec<usize> = match columns {
            None => (0..schema.columns.len()).collect(),
            Some(cols) => {
                let mut idx = Vec::with_capacity(cols.len());
                for c in cols {
                    let i = schema.resolve(c)?;
                    if idx.contains(&i) {
                        return Err(DbError::Syntax(format!("column {c} listed twice")));
                    }
                    idx.push(i);
                }
                idx
            }
        };

        // Encode every row before touching storage, so a bad row writes nothing.
        let empty = Schema::default();
        let mut tuples = Vec::with_capacity(rows.len());
        for row in rows {
            if row.len() != targets.len() {
                return Err(DbError::TypeMismatch(format!(
                    "INSERT has {} values for {} columns",
                    row.len(),
                    targets.len()
                )));
            }
            let mut values = vec![Value::Null; schema.columns.len()];
            for (expr, &i) in row.iter().zip(&targets) {
                if has_predict(expr) {
                    return Err(DbError::Unsupported("PREDICT in INSERT ... VALUES".into()));
                }
                values[i] = eval(expr, &empty, &[])?;
            }
            let tuple = new_tuple(schema, &values, snap)?;
            tuples.push((tuple, values));
        }
        for (tuple, values) in tuples.iter() {
            self.log_insert(info.id, tuple.clone(), values, snap, wrote)?;
        }
        Ok(QueryResult { rows_affected: tuples.len() as u64, ..Default::default() })
    }

    fn select(&mut self, sel: &Select, snap: &Snapshot) -> DbResult<QueryResult> {
        // Every table in FROM/JOIN with the name its columns are qualified by.
        let mut sources: Vec<(TableInfo, Schema)> = Vec::new();
        for t in sel.from.iter().chain(sel.joins.iter().map(|j| &j.table)) {
            let info = self.catalog.get(&t.name)?.clone();
            let q = t.alias.clone().unwrap_or_else(|| info.name.clone());
            if sources.iter().any(|(_, s)| s.columns.first().map(|c| qualifier(&c.name)) == Some(q.as_str())) {
                return Err(DbError::Syntax(format!("table name {q} specified more than once")));
            }
            let schema = qualify(&info.schema, &q);
            sources.push((info, schema));
        }
        // Schema after each join step: steps[i] = sources[0..=i] concatenated.
        let mut steps: Vec<Schema> = Vec::new();
        for (_, s) in &sources {
            let mut cols = steps.last().map(|p: &Schema| p.columns.clone()).unwrap_or_default();
            cols.extend(s.columns.iter().cloned());
            steps.push(Schema::new(cols));
        }
        let empty = Schema::default();
        let base = steps.last().unwrap_or(&empty);
        for (j, join) in sel.joins.iter().enumerate() {
            if let Some(on) = &join.on {
                if has_predict(on) {
                    return Err(DbError::Unsupported("PREDICT in JOIN ... ON".into()));
                }
                check_columns(on, &steps[j + 1])?;
            }
        }

        // PREDICT calls are computed once per input row by MlPredict, into #predN columns.
        let (mut exprs, columns) = expand(&sel.projection, base)?;
        let mut preds: Vec<(String, Vec<Expr>)> = Vec::new();
        for e in exprs.iter_mut() {
            *e = rewrite_predicts(e, &mut preds)?;
        }
        let filter = sel.filter.as_ref().map(|f| rewrite_predicts(f, &mut preds)).transpose()?;
        let group_by: Vec<Expr> = sel.group_by.iter().map(|g| rewrite_predicts(g, &mut preds)).collect::<DbResult<_>>()?;
        let having = sel.having.as_ref().map(|h| rewrite_predicts(h, &mut preds)).transpose()?;
        let mut keys: Vec<OrderBy> = sel
            .order_by
            .iter()
            .map(|k| Ok(OrderBy { expr: rewrite_predicts(&k.expr, &mut preds)?, ..k.clone() }))
            .collect::<DbResult<_>>()?;
        let ext = Schema::new(
            base.columns
                .iter()
                .cloned()
                .chain((0..preds.len()).map(|i| hidden_column(format!("#pred{i}"))))
                .collect(),
        );
        for (_, args) in &preds {
            for a in args {
                check_columns(a, base)?;
            }
        }
        for e in filter.iter().chain(&group_by) {
            check_columns(e, &ext)?;
        }
        keys = resolve_order_by(&keys, &exprs, &columns, &ext)?;
        for e in exprs.iter().chain(keys.iter().map(|k| &k.expr)) {
            check_columns(e, &ext)?;
        }

        // Aggregation: the aggregate operator emits [group values.., aggregate values..];
        // everything above it is rewritten to read those slots.
        let aggregating = !group_by.is_empty()
            || having.is_some()
            || exprs.iter().chain(keys.iter().map(|k| &k.expr)).any(has_aggregate);
        let mut aggs: Vec<(AggFunc, Option<Expr>)> = Vec::new();
        let mut having_expr = None;
        if aggregating {
            if sel.projection.iter().any(|i| !matches!(i, SelectItem::Expr { .. })) {
                return Err(DbError::Syntax("SELECT * cannot be used with GROUP BY or aggregates".into()));
            }
            for e in exprs.iter_mut().chain(keys.iter_mut().map(|k| &mut k.expr)) {
                *e = rewrite_grouped(e, &group_by, &mut aggs, &ext)?;
            }
            having_expr = having.as_ref().map(|h| rewrite_grouped(h, &group_by, &mut aggs, &ext)).transpose()?;
        }
        let agg_schema = Schema::new(
            (0..group_by.len())
                .map(|i| format!("#grp{i}"))
                .chain((0..aggs.len()).map(|i| format!("#agg{i}")))
                .map(hidden_column)
                .collect(),
        );
        let out_schema = Schema::new((0..exprs.len()).map(|i| hidden_column(format!("#out{i}"))).collect());
        if sel.distinct {
            // DISTINCT sorts its output, so ORDER BY may only name output columns.
            for k in keys.iter_mut() {
                let i = exprs.iter().position(|e| *e == k.expr).ok_or_else(|| {
                    DbError::Syntax("for SELECT DISTINCT, ORDER BY expressions must appear in the select list".into())
                })?;
                k.expr = Expr::Column(format!("#out{i}"));
            }
        }
        let models = preds
            .iter()
            .map(|(name, _)| self.load_model(name, snap))
            .collect::<DbResult<Vec<Arc<Model>>>>()?;

        // Build the operator pipeline.
        let mut op: Box<dyn Operator + '_> = if sources.is_empty() {
            Box::new(OneRow(true))
        } else if sources.len() == 1 {
            let (info, schema) = &sources[0];
            let rids = self.index_rids(info.id, schema, filter.as_ref());
            let heap = heap_mut(&mut self.heaps, info.id)?;
            match rids {
                Some(rids) => Box::new(IndexScan::new(heap, schema, snap, &self.txns, rids)),
                None => Box::new(SeqScan::new(heap, schema, snap, &self.txns)),
            }
        } else {
            // Joined inputs are read up front: a table may appear twice (self-join), and the
            // join operators materialise their right side anyway.
            let mut inputs = Vec::with_capacity(sources.len());
            for (info, schema) in &sources {
                let heap = heap_mut(&mut self.heaps, info.id)?;
                inputs.push(collect(Box::new(SeqScan::new(heap, schema, snap, &self.txns)))?);
            }
            let mut inputs = inputs.into_iter();
            let mut op: Box<dyn Operator + '_> = Box::new(Rows(inputs.next().unwrap_or_default().into_iter()));
            for (j, (join, right)) in sel.joins.iter().zip(inputs).enumerate() {
                let (left_schema, right_schema, schema) = (&steps[j], &sources[j + 1].1, &steps[j + 1]);
                let right: Box<dyn Operator + '_> = Box::new(Rows(right.into_iter()));
                let width = right_schema.columns.len();
                let (lk, rk, residual) = match (&join.on, join.kind) {
                    (Some(on), JoinKind::Inner | JoinKind::Left) => split_equi(on, left_schema, right_schema),
                    _ => (vec![], vec![], None),
                };
                op = if lk.is_empty() {
                    Box::new(NestedLoopJoin::new(op, right, join.kind, join.on.clone(), schema, width))
                } else {
                    Box::new(HashJoin::new(op, right, join.kind, lk, rk, residual, left_schema, right_schema, schema, width))
                };
            }
            op
        };
        if !preds.is_empty() {
            let preds = models.into_iter().zip(preds.into_iter().map(|(_, args)| args)).collect();
            op = Box::new(MlPredict::new(op, preds, base));
        }
        if let Some(f) = filter {
            op = Box::new(Filter::new(op, f, &ext));
        }
        let mut schema = &ext;
        if aggregating {
            op = Box::new(HashAggregate::new(op, group_by, aggs, &ext));
            schema = &agg_schema;
            if let Some(h) = having_expr {
                op = Box::new(Filter::new(op, h, &agg_schema));
            }
        }
        if sel.distinct {
            op = Box::new(Projection::new(op, exprs, schema));
            let all = (0..out_schema.columns.len()).map(|i| Expr::Column(format!("#out{i}"))).collect();
            op = Box::new(HashAggregate::new(op, all, vec![], &out_schema));
            if !keys.is_empty() {
                op = Box::new(Sort::new(op, keys, &out_schema));
            }
            if sel.limit.is_some() || sel.offset.is_some() {
                op = Box::new(Limit::new(op, sel.offset.unwrap_or(0), sel.limit));
            }
        } else {
            if !keys.is_empty() {
                op = Box::new(Sort::new(op, keys, schema));
            }
            if sel.limit.is_some() || sel.offset.is_some() {
                op = Box::new(Limit::new(op, sel.offset.unwrap_or(0), sel.limit));
            }
            op = Box::new(Projection::new(op, exprs, schema));
        }
        let rows = collect(op)?.into_iter().map(|r| r.values).collect();
        Ok(QueryResult { columns, rows, rows_affected: 0 })
    }

    fn update(
        &mut self,
        table: &str,
        assignments: &[(String, Expr)],
        filter: Option<&Expr>,
        snap: &Snapshot,
        wrote: &mut bool,
    ) -> DbResult<QueryResult> {
        let info = self.catalog.get(table)?.clone();
        let schema = &info.schema;
        let mut preds = Vec::new();
        let mut sets = Vec::with_capacity(assignments.len());
        for (col, expr) in assignments {
            sets.push((schema.resolve(col)?, rewrite_predicts(expr, &mut preds)?));
        }
        let ext = Schema::new(
            schema.columns.iter().cloned().chain((0..preds.len()).map(|i| hidden_column(format!("#pred{i}")))).collect(),
        );
        for (_, e) in &sets {
            check_columns(e, &ext)?;
        }
        let models = preds.iter().map(|(m, _)| self.load_model(m, snap)).collect::<DbResult<Vec<_>>>()?;
        let rows = self.scan_rows(&info, filter, snap, true)?;

        // Compute and encode every new version before writing anything.
        let mut changes = Vec::with_capacity(rows.len());
        for row in rows {
            let mut ext_row = row.values.clone();
            for (model, (_, args)) in models.iter().zip(&preds) {
                let x = args.iter().map(|a| eval(a, schema, &row.values)).collect::<DbResult<Vec<_>>>()?;
                ext_row.push(inference::predict(model, &x)?);
            }
            let mut new = row.values.clone();
            for (i, expr) in &sets {
                new[*i] = eval(expr, &ext, &ext_row)?;
            }
            changes.push((row.rid.expect("scan rows carry rids"), new_tuple(schema, &new, snap)?, new));
        }
        // An update is a delete of the old version plus an insert of the new one.
        for (rid, tuple, values) in &changes {
            self.log_delete(info.id, *rid, snap, wrote)?;
            self.log_insert(info.id, tuple.clone(), values, snap, wrote)?;
        }
        Ok(QueryResult { rows_affected: changes.len() as u64, ..Default::default() })
    }

    #[allow(clippy::too_many_arguments)]
    fn train(
        &mut self,
        name: &str,
        algorithm: &str,
        table: &str,
        features: &[String],
        target: Option<&str>,
        filter: Option<&Expr>,
        options: &[(String, Value)],
        snap: &Snapshot,
        wrote: &mut bool,
    ) -> DbResult<QueryResult> {
        check_name("model", name)?;
        let algo = Algorithm::parse(algorithm)?;
        guard_system(table)?;
        let info = self.catalog.get(table)?.clone();
        let feat_idx = features.iter().map(|f| info.schema.resolve(f)).collect::<DbResult<Vec<_>>>()?;
        let target_idx = target.map(|t| info.schema.resolve(t)).transpose()?;
        match (algo.needs_target(), target_idx) {
            (true, None) => return Err(DbError::Training(format!("{} needs a TARGET column", algo.as_str()))),
            (false, Some(_)) => return Err(DbError::Training(format!("{} takes no TARGET", algo.as_str()))),
            _ => {}
        }

        // Rows with a NULL feature or target are skipped.
        let (mut x, mut y) = (Vec::new(), Vec::new());
        for row in self.scan_rows(&info, filter, snap, false)? {
            let feats: Vec<Value> = feat_idx.iter().map(|&i| row.values[i].clone()).collect();
            let Some(f) = inference::to_features(&feats)? else { continue };
            if let Some(t) = target_idx {
                let Some(v) = inference::to_features(&[row.values[t].clone()])? else { continue };
                y.push(v[0]);
            }
            x.push(f);
        }
        let (model, model_metrics) = trainer::train(algo, &x, target_idx.map(|_| y.as_slice()), options)?;

        let models = self.catalog.get(MODELS)?.clone();
        let json = |v: serde_json::Result<String>| v.map_err(|e| DbError::Internal(e.to_string()));
        let values = vec![
            Value::Text(name.to_string()),
            Value::Text(algo.as_str().to_string()),
            Value::Text(info.name.clone()),
            Value::Text(json(serde_json::to_string(features))?),
            target.map_or(Value::Null, |t| Value::Text(t.to_string())),
            Value::Int(x.len() as i64),
            Value::Text(json(serde_json::to_string(&model_metrics))?),
            Value::Text(serialization::encode(&model)?),
        ];
        let tuple = new_tuple(&models.schema, &values, snap).map_err(|e| match e {
            DbError::RowTooLarge(n) => DbError::Training(format!("model is too large to store ({n} bytes); simplify it")),
            e => e,
        })?;
        // Retraining replaces the previous version, transactionally.
        self.delete_model(name, snap, wrote)?;
        self.log_insert(models.id, tuple, &values, snap, wrote)?;
        Ok(QueryResult {
            columns: vec!["metric".into(), "value".into()],
            rows: model_metrics.into_iter().map(|(k, v)| vec![Value::Text(k), Value::Float(v)]).collect(),
            rows_affected: x.len() as u64,
        })
    }

    fn delete_model(&mut self, name: &str, snap: &Snapshot, wrote: &mut bool) -> DbResult<u64> {
        let info = self.catalog.get(MODELS)?.clone();
        let rows = self.scan_rows(&info, Some(&name_is(name)), snap, true)?;
        for row in &rows {
            self.log_delete(info.id, row.rid.expect("scan rows carry rids"), snap, wrote)?;
        }
        Ok(rows.len() as u64)
    }

    fn load_model(&mut self, name: &str, snap: &Snapshot) -> DbResult<Arc<Model>> {
        let info = self.catalog.get(MODELS)?.clone();
        let rows = self.scan_rows(&info, Some(&name_is(name)), snap, false)?;
        let row = rows.first().ok_or_else(|| DbError::ModelNotFound(name.to_string()))?;
        match &row.values[7] {
            Value::Text(t) => Ok(Arc::new(serialization::decode(t)?)),
            _ => Err(DbError::Storage(format!("model {name} has no stored parameters"))),
        }
    }

    fn read_models(&mut self, snap: &Snapshot) -> DbResult<Vec<ModelInfo>> {
        let info = self.catalog.get(MODELS)?.clone();
        let text = |v: &Value| match v {
            Value::Text(t) => t.clone(),
            _ => String::new(),
        };
        let bad = |e: serde_json::Error| DbError::Storage(format!("corrupt model metadata: {e}"));
        self.scan_rows(&info, None, snap, false)?
            .into_iter()
            .map(|r| {
                let v = &r.values;
                Ok(ModelInfo {
                    name: text(&v[0]),
                    algorithm: text(&v[1]),
                    table: text(&v[2]),
                    features: serde_json::from_str(&text(&v[3])).map_err(bad)?,
                    target: match &v[4] {
                        Value::Text(t) => Some(t.clone()),
                        _ => None,
                    },
                    rows: match v[5] {
                        Value::Int(n) => n as u64,
                        _ => 0,
                    },
                    metrics: serde_json::from_str(&text(&v[6])).map_err(bad)?,
                })
            })
            .collect()
    }

    /// Visible rows of one table matching `filter`, via an index when one applies. Rows carry
    /// rids. With `for_write`, every row has passed `check_delete`, so the caller may modify it.
    fn scan_rows(&mut self, info: &TableInfo, filter: Option<&Expr>, snap: &Snapshot, for_write: bool) -> DbResult<Vec<Row>> {
        let schema = &info.schema;
        if let Some(f) = filter {
            if has_predict(f) {
                return Err(DbError::Unsupported("PREDICT in the WHERE clause of UPDATE, DELETE or TRAIN MODEL".into()));
            }
            check_columns(f, schema)?;
        }
        let rids = self.index_rids(info.id, schema, filter);
        let heap = heap_mut(&mut self.heaps, info.id)?;
        let mut op: Box<dyn Operator + '_> = match rids {
            Some(rids) => Box::new(IndexScan::new(heap, schema, snap, &self.txns, rids)),
            None => Box::new(SeqScan::new(heap, schema, snap, &self.txns)),
        };
        if let Some(f) = filter {
            op = Box::new(Filter::new(op, f.clone(), schema));
        }
        let rows = collect(op)?;
        for row in rows.iter().filter(|_| for_write) {
            check_delete(&row.header.expect("scan rows carry headers"), snap, &self.txns)?;
        }
        Ok(rows)
    }

    /// Candidate rids from an index for one conjunct `col <op> literal` (or BETWEEN) of the
    /// filter on an indexed column. The full filter still runs on every fetched row.
    fn index_rids(&self, table: u32, schema: &Schema, filter: Option<&Expr>) -> Option<Vec<Rid>> {
        let conjuncts = filter.map(conjuncts).unwrap_or_default();
        let index_on = |c: &str| {
            let col = schema.resolve(c).ok()?;
            self.indexes.values().find(|s| s.table == table && s.column == col)
        };
        let mut best: Option<(bool, Vec<Rid>)> = None;
        for c in conjuncts {
            let found = match c {
                Expr::Binary { left, op, right } => {
                    let (col, lit, op) = match (left.as_ref(), right.as_ref()) {
                        (Expr::Column(c), Expr::Literal(v)) => (c, v, *op),
                        (Expr::Literal(v), Expr::Column(c)) => (c, v, flip(*op)?),
                        _ => continue,
                    };
                    if *lit == Value::Null {
                        continue;
                    }
                    let Some(ix) = index_on(col) else { continue };
                    let (lo, hi) = match op {
                        BinaryOp::Eq => (Bound::Included(lit), Bound::Included(lit)),
                        BinaryOp::Lt => (Bound::Unbounded, Bound::Excluded(lit)),
                        BinaryOp::LtEq => (Bound::Unbounded, Bound::Included(lit)),
                        BinaryOp::Gt => (Bound::Excluded(lit), Bound::Unbounded),
                        BinaryOp::GtEq => (Bound::Included(lit), Bound::Unbounded),
                        _ => continue,
                    };
                    Some((op == BinaryOp::Eq, ix.index.range(lo, hi)))
                }
                Expr::Between { expr, low, high, negated: false } => match (expr.as_ref(), low.as_ref(), high.as_ref()) {
                    (Expr::Column(c), Expr::Literal(lo), Expr::Literal(hi)) if *lo != Value::Null && *hi != Value::Null => {
                        index_on(c).map(|ix| (false, ix.index.range(Bound::Included(lo), Bound::Included(hi))))
                    }
                    _ => None,
                },
                _ => None,
            };
            // Prefer an equality lookup over a range.
            if let Some(f) = found {
                if best.as_ref().map_or(true, |(eq, _)| f.0 && !eq) {
                    best = Some(f);
                }
            }
        }
        best.map(|(_, rids)| rids)
    }

    fn log_insert(&mut self, table: u32, tuple: Vec<u8>, values: &[Value], snap: &Snapshot, wrote: &mut bool) -> DbResult<Rid> {
        *wrote = true;
        let heap = heap_mut(&mut self.heaps, table)?;
        let pid = heap.insert_target(tuple.len())?;
        log_image(heap, &mut self.wal, table, pid)?;
        let rid = heap.insert(&tuple, 0)?;
        let lsn = self.wal.append(&WalRecord::Insert { txn: snap.txn, table, rid, tuple })?;
        // The rid is only known after the insert, so the page LSN is stamped afterwards.
        heap.set_page_lsn(rid.page_id, lsn)?;
        for ix in self.indexes.values_mut().filter(|s| s.table == table) {
            ix.index.insert(&values[ix.column], rid);
        }
        Ok(rid)
    }

    fn log_delete(&mut self, table: u32, rid: Rid, snap: &Snapshot, wrote: &mut bool) -> DbResult<()> {
        *wrote = true;
        let heap = heap_mut(&mut self.heaps, table)?;
        log_image(heap, &mut self.wal, table, rid.page_id)?;
        let lsn = self.wal.append(&WalRecord::Delete { txn: snap.txn, table, rid })?;
        heap.set_xmax(rid, snap.txn, lsn)
    }

    /// End the transaction. A commit is acknowledged only after its Commit record is fsynced.
    fn finish(&mut self, snap: &Snapshot, wrote: bool, commit: bool) -> DbResult<()> {
        if !wrote {
            // Read-only: owns no tuples, so it never needs to be remembered as aborted.
            self.txns.commit(snap.txn);
            if commit {
                metrics::record_commit();
            } else {
                metrics::record_abort();
            }
            return Ok(());
        }
        if commit {
            let logged = self
                .wal
                .append(&WalRecord::Commit { txn: snap.txn })
                .and_then(|_| self.wal.sync());
            if let Err(e) = logged {
                // shortcut: if the fsync failed after the record reached disk, recovery will still
                // treat the txn as committed (the usual "commit outcome unknown" case).
                self.txns.abort(snap.txn);
                metrics::record_abort();
                return Err(e);
            }
            self.txns.commit(snap.txn);
            metrics::record_commit();
            // The WAL is durable up to here, so dirty pages may now be written.
            for heap in self.heaps.values_mut() {
                heap.flush()?;
            }
        } else {
            self.txns.abort(snap.txn);
            metrics::record_abort();
            // Best effort: without the record the txn is still treated as aborted on recovery.
            let _ = self.wal.append(&WalRecord::Abort { txn: snap.txn });
        }
        if !self.txns.has_active() && self.wal.records_len() >= self.opts.checkpoint_bytes {
            // The transaction is already finished; a failed checkpoint is retried next time.
            if let Err(e) = self.vacuum_all() {
                eprintln!("checkpoint failed: {e}");
            }
        }
        Ok(())
    }

    fn session(&self, txn: u64, owner: Option<&str>) -> DbResult<&Session> {
        self.sessions
            .get(&txn)
            .filter(|s| s.owner.as_deref() == owner)
            .ok_or(DbError::TransactionNotFound(txn))
    }

    fn end_session(&mut self, txn: u64, owner: Option<&str>, commit: bool) -> DbResult<()> {
        self.session(txn, owner)?;
        let s = self.sessions.remove(&txn).expect("session checked above");
        self.finish(&s.snap, s.wrote, commit)
    }

    /// Roll back explicit transactions nobody has used for `txn_idle_timeout`.
    fn reap_idle(&mut self) {
        let timeout = self.opts.txn_idle_timeout;
        let idle: Vec<u64> = self.sessions.iter().filter(|(_, s)| s.last_used.elapsed() > timeout).map(|(id, _)| *id).collect();
        for id in idle {
            if let Some(s) = self.sessions.remove(&id) {
                let _ = self.finish(&s.snap, s.wrote, false);
            }
        }
    }

    /// Requires no active transaction: their log records would be discarded.
    fn checkpoint(&mut self) -> DbResult<()> {
        self.wal.sync()?;
        for heap in self.heaps.values_mut() {
            heap.checkpoint()?;
        }
        let mut aborted: Vec<u64> = self.txns.aborted().iter().copied().collect();
        aborted.sort_unstable();
        self.wal.checkpoint(&CheckpointState { next_txn: self.txns.next_id(), aborted })?;
        metrics::record_checkpoint();
        Ok(())
    }

    /// Requires no active transaction, so every committed deletion is invisible to all future
    /// snapshots and every aborted transaction is final.
    fn vacuum_all(&mut self) -> DbResult<u64> {
        let Inner { heaps, txns, wal, .. } = self;
        let classify = |h: &TupleHeader| {
            if txns.status(h.xmin) == TxnStatus::Aborted {
                TupleFate::Remove
            } else if h.xmax == 0 {
                TupleFate::Keep
            } else {
                match txns.status(h.xmax) {
                    TxnStatus::Committed => TupleFate::Remove,
                    TxnStatus::Aborted => TupleFate::ClearXmax,
                    TxnStatus::Active => TupleFate::Keep,
                }
            }
        };
        let mut removed = 0;
        for (&table, heap) in heaps.iter_mut() {
            // Vacuum changes pages without a per-row log record; the page image is what makes
            // a crash before the next checkpoint safe.
            removed += heap.vacuum(&classify, &mut |page_id, image| {
                wal.append(&WalRecord::PageImage { table, page_id, image }).map(|_| ())
            })?;
        }
        txns.clear_aborted();
        self.rebuild_indexes(None)?;
        self.checkpoint()?;
        metrics::record_vacuum(removed);
        Ok(removed)
    }

    /// Rebuild one index (or all) from every tuple physically present; visibility is checked
    /// when rows are fetched through the index.
    fn rebuild_indexes(&mut self, only: Option<&str>) -> DbResult<()> {
        for (name, ix) in self.indexes.iter_mut().filter(|(n, _)| only.map_or(true, |o| o == n.as_str())) {
            let info = self
                .catalog
                .get_by_id(ix.table)
                .ok_or_else(|| DbError::Internal(format!("index {name} on a missing table")))?;
            let heap = heap_mut(&mut self.heaps, ix.table)?;
            ix.index = OrderedIndex::new();
            for page in 0..heap.num_pages() {
                for (rid, bytes) in heap.page_tuples(page)? {
                    let values = decode_row(&info.schema, &bytes[TUPLE_HEADER_SIZE..])?;
                    ix.index.insert(&values[ix.column], rid);
                }
            }
        }
        if only.is_none() {
            // Startup: register every index the catalog knows about.
            let mut missing = Vec::new();
            for t in self.catalog.tables() {
                for i in &t.indexes {
                    if !self.indexes.contains_key(&i.name) {
                        missing.push((i.name.clone(), t.id, t.schema.resolve(&i.column)?));
                    }
                }
            }
            for (name, table, column) in missing {
                self.indexes.insert(name.clone(), IndexState { table, column, index: OrderedIndex::new() });
                self.rebuild_indexes(Some(&name))?;
            }
        }
        Ok(())
    }

    fn ensure_models_table(&mut self) -> DbResult<()> {
        if self.catalog.get(MODELS).is_ok() {
            return Ok(());
        }
        let col = |name: &str, data_type, nullable| Column { name: name.into(), data_type, nullable };
        let schema = Schema::new(vec![
            col("name", DataType::Text, false),
            col("algorithm", DataType::Text, false),
            col("source_table", DataType::Text, false),
            col("features", DataType::Text, false),
            col("target", DataType::Text, true),
            col("rows", DataType::Int, false),
            col("metrics", DataType::Text, false),
            col("model", DataType::Text, false),
        ]);
        let id = self.catalog.create_table(MODELS, schema)?;
        self.heaps.insert(id, open_heap(&self.dir, id, &self.opts)?);
        Ok(())
    }

    fn backup(&mut self) -> DbResult<BackupReport> {
        // Under the lock with the WAL synced and pages written, the files are consistent;
        // restoring them recovers like a crash (open transactions count as aborted).
        self.wal.sync()?;
        for heap in self.heaps.values_mut() {
            heap.flush()?;
        }
        let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let root = self.dir.join("backups");
        let mut dest = root.join(secs.to_string());
        let mut n = 1;
        while dest.exists() {
            dest = root.join(format!("{secs}-{n}"));
            n += 1;
        }
        fs::create_dir_all(&dest)?;
        let mut names = vec!["catalog.json".to_string(), "wal.log".to_string()];
        names.extend(self.catalog.tables().map(|t| format!("table_{}.tbl", t.id)));
        let (mut files, mut bytes) = (0, 0);
        for name in names {
            let src = self.dir.join(&name);
            if !src.exists() {
                continue;
            }
            bytes += fs::copy(&src, dest.join(&name))?;
            // Windows refuses to flush a handle opened read-only.
            fs::OpenOptions::new().write(true).open(dest.join(&name))?.sync_all()?;
            files += 1;
        }
        Ok(BackupReport { path: dest.display().to_string(), files, bytes })
    }
}

/// Yields a single empty row: the input of a SELECT without FROM.
struct OneRow(bool);

impl Operator for OneRow {
    fn next(&mut self) -> DbResult<Option<Row>> {
        Ok(std::mem::take(&mut self.0).then(|| Row { rid: None, header: None, values: vec![] }))
    }
}

/// Rows already in memory.
struct Rows(std::vec::IntoIter<Row>);

impl Operator for Rows {
    fn next(&mut self) -> DbResult<Option<Row>> {
        Ok(self.0.next())
    }
}

fn collect(mut op: Box<dyn Operator + '_>) -> DbResult<Vec<Row>> {
    let mut rows = Vec::new();
    while let Some(r) = op.next()? {
        rows.push(r);
    }
    Ok(rows)
}

fn new_tuple(schema: &Schema, values: &[Value], snap: &Snapshot) -> DbResult<Vec<u8>> {
    let mut tuple = vec![0u8; TUPLE_HEADER_SIZE];
    TupleHeader { xmin: snap.txn, xmax: 0 }.write(&mut tuple);
    tuple.extend(encode_row(schema, values)?);
    Ok(tuple)
}

/// Log the page's pre-change image if this is its first change since the last checkpoint.
fn log_image(heap: &mut HeapFile, wal: &mut Wal, table: u32, page_id: u32) -> DbResult<()> {
    if let Some(image) = heap.first_touch(page_id)? {
        wal.append(&WalRecord::PageImage { table, page_id, image })?;
    }
    Ok(())
}

fn open_heap(dir: &Path, id: u32, opts: &Options) -> DbResult<HeapFile> {
    let mut heap = HeapFile::open(&heap_path(dir, id))?;
    heap.set_cache_capacity(opts.cache_pages);
    Ok(heap)
}

fn heap_path(dir: &Path, id: u32) -> PathBuf {
    dir.join(format!("table_{id}.tbl"))
}

/// Table files left behind by a DROP TABLE that crashed before deleting them.
fn remove_orphan_files(dir: &Path, catalog: &Catalog) {
    let ids: HashSet<u32> = catalog.tables().map(|t| t.id).collect();
    let Ok(entries) = fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let id = name.strip_prefix("table_").and_then(|r| r.strip_suffix(".tbl")).and_then(|n| n.parse::<u32>().ok());
        if id.is_some_and(|id| !ids.contains(&id)) {
            let _ = fs::remove_file(e.path());
        }
    }
}

fn heap_mut(heaps: &mut HashMap<u32, HeapFile>, table: u32) -> DbResult<&mut HeapFile> {
    heaps
        .get_mut(&table)
        .ok_or_else(|| DbError::Storage(format!("no heap file open for table id {table}")))
}

fn is_system(name: &str) -> bool {
    name.starts_with("__")
}

fn guard_system(table: &str) -> DbResult<()> {
    if is_system(table) {
        return Err(DbError::Unsupported(format!(
            "{table} is a system table; use TRAIN MODEL / DROP MODEL to change models"
        )));
    }
    Ok(())
}

/// Names become file names or keys: keep them to identifier characters, and `__` is reserved.
fn check_name(kind: &str, name: &str) -> DbResult<()> {
    if name.is_empty()
        || name.len() > 63
        || is_system(name)
        || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return Err(DbError::Unsupported(format!(
            "{kind} name {name:?}: use 1-63 letters, digits or underscores, not starting with __"
        )));
    }
    Ok(())
}

fn hidden_column(name: String) -> Column {
    // Only names matter to expression evaluation.
    Column { name, data_type: DataType::Int, nullable: true }
}

/// The table's columns named `q.col`.
fn qualify(schema: &Schema, q: &str) -> Schema {
    Schema::new(
        schema
            .columns
            .iter()
            .map(|c| Column { name: format!("{q}.{}", c.name), ..c.clone() })
            .collect(),
    )
}

fn qualifier(name: &str) -> &str {
    name.rsplit_once('.').map_or("", |(q, _)| q)
}

fn short_name(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(_, s)| s)
}

fn name_is(name: &str) -> Expr {
    Expr::Binary {
        left: Box::new(Expr::Column("name".into())),
        op: BinaryOp::Eq,
        right: Box::new(Expr::Literal(Value::Text(name.to_string()))),
    }
}

fn flip(op: BinaryOp) -> Option<BinaryOp> {
    Some(match op {
        BinaryOp::Eq => BinaryOp::Eq,
        BinaryOp::Lt => BinaryOp::Gt,
        BinaryOp::LtEq => BinaryOp::GtEq,
        BinaryOp::Gt => BinaryOp::Lt,
        BinaryOp::GtEq => BinaryOp::LtEq,
        _ => return None,
    })
}

fn conjuncts(e: &Expr) -> Vec<&Expr> {
    match e {
        Expr::Binary { left, op: BinaryOp::And, right } => {
            let mut v = conjuncts(left);
            v.extend(conjuncts(right));
            v
        }
        e => vec![e],
    }
}

/// Split a join condition into equality keys (`left_col = right_col`) and the rest.
fn split_equi(on: &Expr, left: &Schema, right: &Schema) -> (Vec<Expr>, Vec<Expr>, Option<Expr>) {
    let side = |c: &str| (left.resolve(c).is_ok(), right.resolve(c).is_ok());
    let (mut lk, mut rk, mut rest) = (Vec::new(), Vec::new(), Vec::new());
    for c in conjuncts(on) {
        if let Expr::Binary { left: a, op: BinaryOp::Eq, right: b } = c {
            if let (Expr::Column(x), Expr::Column(y)) = (a.as_ref(), b.as_ref()) {
                match (side(x), side(y)) {
                    ((true, false), (false, true)) => {
                        lk.push((**a).clone());
                        rk.push((**b).clone());
                        continue;
                    }
                    ((false, true), (true, false)) => {
                        lk.push((**b).clone());
                        rk.push((**a).clone());
                        continue;
                    }
                    _ => {}
                }
            }
        }
        rest.push(c.clone());
    }
    let residual = rest.into_iter().reduce(|a, b| Expr::Binary { left: Box::new(a), op: BinaryOp::And, right: Box::new(b) });
    (lk, rk, residual)
}

/// Expand `*` / `t.*` and name every output column.
fn expand(projection: &[SelectItem], schema: &Schema) -> DbResult<(Vec<Expr>, Vec<String>)> {
    let mut exprs = Vec::new();
    let mut names = Vec::new();
    for item in projection {
        match item {
            SelectItem::Wildcard | SelectItem::QualifiedWildcard(_) => {
                if schema.columns.is_empty() {
                    return Err(DbError::Syntax("SELECT * needs a FROM table".into()));
                }
                let q = match item {
                    SelectItem::QualifiedWildcard(q) => Some(q.as_str()),
                    _ => None,
                };
                let before = exprs.len();
                for c in schema.columns.iter().filter(|c| q.map_or(true, |q| qualifier(&c.name) == q)) {
                    exprs.push(Expr::Column(c.name.clone()));
                    names.push(short_name(&c.name).to_string());
                }
                if exprs.len() == before {
                    return Err(DbError::TableNotFound(q.unwrap_or_default().to_string()));
                }
            }
            SelectItem::Expr { expr, alias } => {
                names.push(alias.clone().unwrap_or_else(|| display_name(expr)));
                exprs.push(expr.clone());
            }
        }
    }
    Ok((exprs, names))
}

/// ORDER BY keys may name an output column (`ORDER BY 2`, or an alias that is not an input
/// column); anything else is an expression over the input row.
fn resolve_order_by(keys: &[OrderBy], exprs: &[Expr], names: &[String], input: &Schema) -> DbResult<Vec<OrderBy>> {
    keys.iter()
        .map(|k| {
            let expr = match &k.expr {
                Expr::Literal(Value::Int(n)) => {
                    let i = usize::try_from(*n).ok().filter(|i| (1..=exprs.len()).contains(i)).ok_or_else(|| {
                        DbError::Syntax(format!("ORDER BY position {n} is not in the select list"))
                    })?;
                    exprs[i - 1].clone()
                }
                Expr::Column(c) if input.resolve(c).is_err() && names.iter().any(|n| n == c) => {
                    exprs[names.iter().position(|n| n == c).expect("checked")].clone()
                }
                e => e.clone(),
            };
            Ok(OrderBy { expr, ..k.clone() })
        })
        .collect()
}

/// Rebuild `e` with each direct child replaced by `f(child)`.
fn map_children(e: &Expr, f: &mut dyn FnMut(&Expr) -> DbResult<Expr>) -> DbResult<Expr> {
    let mut b = |x: &Expr| f(x).map(Box::new);
    Ok(match e {
        Expr::Literal(_) | Expr::Column(_) => e.clone(),
        Expr::Binary { left, op, right } => Expr::Binary { left: b(left)?, op: *op, right: b(right)? },
        Expr::Not(x) => Expr::Not(b(x)?),
        Expr::Neg(x) => Expr::Neg(b(x)?),
        Expr::IsNull { expr, negated } => Expr::IsNull { expr: b(expr)?, negated: *negated },
        Expr::InList { expr, list, negated } => Expr::InList {
            expr: b(expr)?,
            list: list.iter().map(&mut *f).collect::<DbResult<_>>()?,
            negated: *negated,
        },
        Expr::Between { expr, low, high, negated } => {
            Expr::Between { expr: b(expr)?, low: b(low)?, high: b(high)?, negated: *negated }
        }
        Expr::Like { expr, pattern, negated } => Expr::Like { expr: b(expr)?, pattern: b(pattern)?, negated: *negated },
        Expr::Cast { expr, to } => Expr::Cast { expr: b(expr)?, to: *to },
        Expr::Function { func, args } => {
            Expr::Function { func: *func, args: args.iter().map(&mut *f).collect::<DbResult<_>>()? }
        }
        Expr::Aggregate { func, arg } => Expr::Aggregate { func: *func, arg: arg.as_deref().map(&mut b).transpose()? },
        Expr::Predict { model, args } => {
            Expr::Predict { model: model.clone(), args: args.iter().map(&mut *f).collect::<DbResult<_>>()? }
        }
    })
}

/// True if `pred` holds for `e` or any expression inside it.
fn any_expr(e: &Expr, pred: &dyn Fn(&Expr) -> bool) -> bool {
    let mut found = pred(e);
    let _ = map_children(e, &mut |c| {
        found |= any_expr(c, pred);
        Ok(c.clone())
    });
    found
}

fn has_aggregate(e: &Expr) -> bool {
    any_expr(e, &|x| matches!(x, Expr::Aggregate { .. }))
}

fn has_predict(e: &Expr) -> bool {
    any_expr(e, &|x| matches!(x, Expr::Predict { .. }))
}

/// Replace each PREDICT call with `#predN`, registering it (deduplicated) in `preds`.
fn rewrite_predicts(e: &Expr, preds: &mut Vec<(String, Vec<Expr>)>) -> DbResult<Expr> {
    if let Expr::Predict { model, args } = e {
        let i = preds.iter().position(|(m, a)| m == model && a == args).unwrap_or_else(|| {
            preds.push((model.clone(), args.clone()));
            preds.len() - 1
        });
        return Ok(Expr::Column(format!("#pred{i}")));
    }
    map_children(e, &mut |c| rewrite_predicts(c, preds))
}

/// Rewrite an expression evaluated above the aggregate operator: a GROUP BY expression becomes
/// `#grpN`, an aggregate call becomes `#aggN` (registered in `aggs`). A column left over is
/// neither grouped nor aggregated, which SQL forbids.
fn rewrite_grouped(e: &Expr, group_by: &[Expr], aggs: &mut Vec<(AggFunc, Option<Expr>)>, input: &Schema) -> DbResult<Expr> {
    if let Some(i) = group_by.iter().position(|g| g == e) {
        return Ok(Expr::Column(format!("#grp{i}")));
    }
    match e {
        Expr::Aggregate { func, arg } => {
            let arg = arg.as_deref().cloned();
            if let Some(a) = &arg {
                check_columns(a, input)?;
            }
            let i = aggs.iter().position(|(f, a)| f == func && *a == arg).unwrap_or_else(|| {
                aggs.push((*func, arg));
                aggs.len() - 1
            });
            Ok(Expr::Column(format!("#agg{i}")))
        }
        Expr::Column(c) => Err(DbError::Syntax(format!(
            "column {} must appear in the GROUP BY clause or be used in an aggregate function",
            short_name(c)
        ))),
        _ => map_children(e, &mut |c| rewrite_grouped(c, group_by, aggs, input)),
    }
}

/// Report unknown or ambiguous columns even when no row will be evaluated.
fn check_columns(expr: &Expr, schema: &Schema) -> DbResult<()> {
    if let Expr::Column(c) = expr {
        schema.resolve(c)?;
    }
    map_children(expr, &mut |c| check_columns(c, schema).map(|_| c.clone())).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ints(r: &QueryResult) -> Vec<i64> {
        r.rows
            .iter()
            .map(|row| match row[0] {
                Value::Int(i) => i,
                ref v => panic!("not an int: {v:?}"),
            })
            .collect()
    }

    #[test]
    fn concurrent_delete_is_a_write_conflict_and_snapshots_are_stable() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.execute("CREATE TABLE t (id INT NOT NULL); INSERT INTO t VALUES (1), (2)").unwrap();

        let mut g = db.lock().unwrap();
        let a = g.txns.begin();
        let b = g.txns.begin();
        let (mut wa, mut wb) = (false, false);
        let del = parse("DELETE FROM t WHERE id = 1").unwrap().remove(0);
        let sel = parse("SELECT id FROM t").unwrap().remove(0);

        assert_eq!(g.run(&del, &a, &mut wa).unwrap().rows_affected, 1);
        // b still sees row 1 (a has not committed) and may not delete it: a got there first.
        assert_eq!(ints(&g.run(&sel, &b, &mut wb).unwrap()), vec![1, 2]);
        assert_eq!(g.run(&del, &b, &mut wb).unwrap_err().code(), "WRITE_CONFLICT");
        g.finish(&a, wa, true).unwrap();
        // Still a conflict once a has committed after b's snapshot.
        assert_eq!(g.run(&del, &b, &mut wb).unwrap_err().code(), "WRITE_CONFLICT");
        assert_eq!(ints(&g.run(&sel, &b, &mut wb).unwrap()), vec![1, 2]);
        g.finish(&b, wb, false).unwrap();
        drop(g);
        assert_eq!(ints(&db.execute("SELECT id FROM t").unwrap()[0]), vec![2]);
    }

    #[test]
    fn concurrent_update_is_a_write_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.execute("CREATE TABLE t (id INT, n INT); INSERT INTO t VALUES (1, 0)").unwrap();
        let mut g = db.lock().unwrap();
        let a = g.txns.begin();
        let b = g.txns.begin();
        let (mut wa, mut wb) = (false, false);
        let upd = parse("UPDATE t SET n = n + 1").unwrap().remove(0);
        g.run(&upd, &a, &mut wa).unwrap();
        assert_eq!(g.run(&upd, &b, &mut wb).unwrap_err().code(), "WRITE_CONFLICT");
        g.finish(&b, wb, false).unwrap();
        g.finish(&a, wa, true).unwrap();
        drop(g);
        let r = &db.execute("SELECT n FROM t").unwrap()[0];
        assert_eq!(ints(r), vec![1]);
    }

    #[test]
    fn delete_by_aborted_txn_does_not_block_or_hide() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.execute("CREATE TABLE t (id INT); INSERT INTO t VALUES (1)").unwrap();
        let mut g = db.lock().unwrap();
        let a = g.txns.begin();
        let mut wa = false;
        g.run(&parse("DELETE FROM t").unwrap()[0], &a, &mut wa).unwrap();
        g.finish(&a, wa, false).unwrap();
        drop(g);
        assert_eq!(ints(&db.execute("SELECT id FROM t").unwrap()[0]), vec![1]);
        assert_eq!(db.execute("DELETE FROM t").unwrap()[0].rows_affected, 1);
    }

    #[test]
    fn checkpoint_and_vacuum_wait_for_active_transactions() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let t = db.begin(None).unwrap();
        assert!(!db.checkpoint().unwrap());
        assert_eq!(db.vacuum().unwrap_err().code(), "BUSY");
        db.commit(t, None).unwrap();
        assert!(db.checkpoint().unwrap());
    }

    #[test]
    fn predict_reads_the_old_model_while_another_transaction_retrains_it() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        db.execute(
            "CREATE TABLE p (x FLOAT, y FLOAT); INSERT INTO p VALUES (1.0, 2.0), (2.0, 4.0), (3.0, 6.0);
             TRAIN MODEL m USING linear_regression FROM p FEATURES (x) TARGET y",
        )
        .unwrap();
        let mut g = db.lock().unwrap();
        let a = g.txns.begin();
        let b = g.txns.begin();
        let (mut wa, mut wb) = (false, false);
        let retrain = parse("TRAIN MODEL m USING linear_regression FROM p FEATURES (x) TARGET y").unwrap().remove(0);
        g.run(&retrain, &a, &mut wa).unwrap();
        // Reads never conflict: b still sees the committed model.
        let predict = parse("SELECT ROUND(PREDICT(m, 4.0)) FROM p LIMIT 1").unwrap().remove(0);
        assert_eq!(g.run(&predict, &b, &mut wb).unwrap().rows, vec![vec![Value::Float(8.0)]]);
        g.finish(&b, wb, true).unwrap();
        g.finish(&a, wa, true).unwrap();
    }

    #[test]
    fn idle_explicit_transactions_are_rolled_back() {
        let dir = tempfile::tempdir().unwrap();
        let opts = Options { txn_idle_timeout: Duration::from_millis(1), ..Default::default() };
        let db = Database::open_with(dir.path(), opts).unwrap();
        db.execute("CREATE TABLE t (id INT)").unwrap();
        let t = db.begin(None).unwrap();
        db.execute_in(t, None, "INSERT INTO t VALUES (1)").unwrap();
        std::thread::sleep(Duration::from_millis(20));
        assert!(db.checkpoint().unwrap()); // reaps the idle transaction first
        assert_eq!(db.commit(t, None).unwrap_err().code(), "TRANSACTION_NOT_FOUND");
        assert!(db.execute("SELECT id FROM t").unwrap()[0].rows.is_empty());
    }
}
