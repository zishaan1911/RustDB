//! The database: catalog + heap files + WAL + transactions behind one lock.
//!
//! Each `execute` call is one transaction. Statements take the lock one at a time, so
//! concurrent requests interleave and snapshot isolation decides what each one sees.
//!
//! Durability: WAL records are appended as rows change; commit fsyncs the WAL, then writes
//! dirty pages (so no page reaches disk before the log that describes it). The first change
//! to a page after a checkpoint logs a full image of the page, so a page torn by a crash can
//! be restored. Recovery redoes every logged change; MVCC hides changes whose transaction never
//! committed, so there is no undo. A checkpoint (when no transaction is active) fsyncs every
//! table and starts a fresh log that carries the transaction state.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use crate::catalog::{Catalog, Column, DataType, Schema};
use crate::error::{DbError, DbResult};
use crate::executor::expression::{display_name, eval};
use crate::executor::operator::Operator;
use crate::executor::operators::{Filter, HashAggregate, Limit, Projection, SeqScan, Sort};
use crate::executor::result_set::QueryResult;
use crate::executor::row::Row;
use crate::executor::value::Value;
use crate::sql::{parse, AggFunc, Expr, OrderBy, Select, SelectItem, Statement};
use crate::storage::heap::tuple::encode_row;
use crate::storage::heap::{HeapFile, Rid, TupleHeader, TUPLE_HEADER_SIZE};
use crate::txn::visibility::check_delete;
use crate::txn::{Snapshot, TxnManager};
use crate::wal::{CheckpointState, Wal, WalRecord};

/// Checkpoint once the log holds this many bytes of records (and no transaction is active).
const CHECKPOINT_BYTES: u64 = 16 << 20;

pub struct Database {
    inner: Mutex<Inner>,
}

struct Inner {
    dir: PathBuf,
    catalog: Catalog,
    heaps: HashMap<String, HeapFile>,
    wal: Wal,
    txns: TxnManager,
}

impl Database {
    /// Open (or create) the database in `data_dir`, replaying the WAL after a crash.
    pub fn open(data_dir: &Path) -> DbResult<Database> {
        let catalog = Catalog::open(data_dir)?;
        let mut heaps = HashMap::new();
        for t in catalog.tables() {
            let mut heap = HeapFile::open(&heap_path(data_dir, &t.name))?;
            heap.recovering = true;
            heaps.insert(t.name.clone(), heap);
        }
        let (wal, state, records) = Wal::open(&data_dir.join("wal.log"))?;

        let (mut writers, mut committed) = (HashSet::new(), HashSet::new());
        let mut next = state.next_txn;
        for (lsn, rec) in &records {
            next = next.max(rec.txn() + 1);
            match rec {
                WalRecord::PageImage { table, page_id, image } => {
                    heap_mut(&mut heaps, table)?.restore_page(*page_id, image)?
                }
                WalRecord::Insert { txn, table, rid, tuple } => {
                    writers.insert(*txn);
                    heap_mut(&mut heaps, table)?.redo_insert(*rid, tuple, *lsn)?
                }
                WalRecord::Delete { txn, table, rid } => {
                    writers.insert(*txn);
                    heap_mut(&mut heaps, table)?.redo_set_xmax(*rid, *txn, *lsn)?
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

        let mut inner = Inner {
            dir: data_dir.to_path_buf(),
            catalog,
            heaps,
            wal,
            txns: TxnManager::from_checkpoint(next, aborted),
        };
        // Make the recovered state durable and start from an empty log.
        inner.checkpoint()?;
        for heap in inner.heaps.values_mut() {
            heap.recovering = false;
        }
        Ok(Database { inner: Mutex::new(inner) })
    }

    /// Run every `;`-separated statement in `sql` as ONE transaction (snapshot isolation).
    /// Returns one result per statement. On any error the transaction is rolled back and the
    /// error returned. Safe to call from many threads.
    pub fn execute(&self, sql: &str) -> DbResult<Vec<QueryResult>> {
        let statements = parse(sql)?;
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

    /// Checkpoint now. Returns false (and does nothing) while a transaction is active.
    pub fn checkpoint(&self) -> DbResult<bool> {
        let mut db = self.lock()?;
        if db.txns.has_active() {
            return Ok(false);
        }
        db.checkpoint()?;
        Ok(true)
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
                // The name becomes a file name: keep it to identifier characters.
                if name.is_empty()
                    || name.len() > 63
                    || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    return Err(DbError::Unsupported(format!(
                        "table name {name:?}: use 1-63 letters, digits or underscores"
                    )));
                }
                let heap = HeapFile::open(&heap_path(&self.dir, name))?;
                self.catalog.create_table(name, Schema::new(columns.clone()))?;
                self.heaps.insert(name.clone(), heap);
                Ok(QueryResult::default())
            }
            Statement::Insert { table, columns, rows } => self.insert(table, columns.as_deref(), rows, snap, wrote),
            Statement::Select(select) => self.select(select, snap),
            Statement::Update { table, assignments, filter } => {
                self.update(table, assignments, filter.as_ref(), snap, wrote)
            }
            Statement::Delete { table, filter } => self.delete(table, filter.as_ref(), snap, wrote),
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
        let schema = self.catalog.get(table)?.schema.clone();
        let targets: Vec<usize> = match columns {
            None => (0..schema.columns.len()).collect(),
            Some(cols) => {
                let mut idx = Vec::with_capacity(cols.len());
                for c in cols {
                    let i = schema.index_of(c).ok_or_else(|| DbError::ColumnNotFound(c.clone()))?;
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
                values[i] = eval(expr, &empty, &[])?;
            }
            tuples.push(new_tuple(&schema, &values, snap)?);
        }
        for tuple in tuples.iter() {
            self.log_insert(table, tuple.clone(), snap, wrote)?;
        }
        Ok(QueryResult { rows_affected: tuples.len() as u64, ..Default::default() })
    }

    fn select(&mut self, sel: &Select, snap: &Snapshot) -> DbResult<QueryResult> {
        let empty = Schema::default();
        let base = match &sel.from {
            Some(t) => &self.catalog.get(t)?.schema,
            None => &empty,
        };
        for e in sel.filter.iter().chain(&sel.group_by) {
            check_columns(e, base)?;
        }
        let (mut exprs, columns) = expand(&sel.projection, base)?;
        let mut keys = resolve_order_by(&sel.order_by, &exprs, &columns, base)?;

        // Aggregation: the aggregate operator emits [group values.., aggregate values..];
        // everything above it is rewritten to read those slots.
        let aggregating = !sel.group_by.is_empty()
            || exprs.iter().chain(keys.iter().map(|k| &k.expr)).any(has_aggregate);
        let mut aggs: Vec<(AggFunc, Option<Expr>)> = Vec::new();
        if aggregating {
            if sel.projection.iter().any(|i| matches!(i, SelectItem::Wildcard)) {
                return Err(DbError::Syntax("SELECT * cannot be used with GROUP BY or aggregates".into()));
            }
            for e in exprs.iter_mut().chain(keys.iter_mut().map(|k| &mut k.expr)) {
                *e = rewrite_grouped(e, &sel.group_by, &mut aggs, base)?;
            }
        }
        let agg_schema = Schema::new(
            (0..sel.group_by.len())
                .map(|i| format!("#grp{i}"))
                .chain((0..aggs.len()).map(|i| format!("#agg{i}")))
                // Only names matter to expression evaluation.
                .map(|name| Column { name, data_type: DataType::Int, nullable: true })
                .collect(),
        );

        let mut op: Box<dyn Operator + '_> = match &sel.from {
            Some(t) => Box::new(SeqScan::new(heap_mut(&mut self.heaps, t)?, base, snap, &self.txns)),
            None => Box::new(OneRow(true)),
        };
        if let Some(f) = &sel.filter {
            op = Box::new(Filter::new(op, f.clone(), base));
        }
        let mut schema = base;
        if aggregating {
            op = Box::new(HashAggregate::new(op, sel.group_by.clone(), aggs, base));
            schema = &agg_schema;
        }
        if !keys.is_empty() {
            op = Box::new(Sort::new(op, keys, schema));
        }
        if sel.limit.is_some() || sel.offset.is_some() {
            op = Box::new(Limit::new(op, sel.offset.unwrap_or(0), sel.limit));
        }
        let mut op = Projection::new(op, exprs, schema);
        let mut rows = Vec::new();
        while let Some(row) = op.next()? {
            rows.push(row.values);
        }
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
        let schema = self.catalog.get(table)?.schema.clone();
        let mut sets = Vec::with_capacity(assignments.len());
        for (col, expr) in assignments {
            let i = schema.index_of(col).ok_or_else(|| DbError::ColumnNotFound(col.clone()))?;
            check_columns(expr, &schema)?;
            sets.push((i, expr));
        }
        // Compute and encode every new version before writing anything.
        let mut changes = Vec::new();
        for (rid, old) in self.scan_for_write(table, filter, snap)? {
            let mut new = old.clone();
            for (i, expr) in &sets {
                new[*i] = eval(expr, &schema, &old)?;
            }
            changes.push((rid, new_tuple(&schema, &new, snap)?));
        }
        // An update is a delete of the old version plus an insert of the new one.
        for (rid, tuple) in &changes {
            self.log_delete(table, *rid, snap, wrote)?;
            self.log_insert(table, tuple.clone(), snap, wrote)?;
        }
        Ok(QueryResult { rows_affected: changes.len() as u64, ..Default::default() })
    }

    fn delete(&mut self, table: &str, filter: Option<&Expr>, snap: &Snapshot, wrote: &mut bool) -> DbResult<QueryResult> {
        let targets = self.scan_for_write(table, filter, snap)?;
        for (rid, _) in &targets {
            self.log_delete(table, *rid, snap, wrote)?;
        }
        Ok(QueryResult { rows_affected: targets.len() as u64, ..Default::default() })
    }

    /// Rows matching `filter` that this transaction may change. Collected up front: the scan
    /// borrows the heap that the writes then modify (and must not see the new versions).
    fn scan_for_write(&mut self, table: &str, filter: Option<&Expr>, snap: &Snapshot) -> DbResult<Vec<(Rid, Vec<Value>)>> {
        let schema = &self.catalog.get(table)?.schema;
        if let Some(f) = filter {
            check_columns(f, schema)?;
        }
        let heap = heap_mut(&mut self.heaps, table)?;
        let mut op: Box<dyn Operator + '_> = Box::new(SeqScan::new(heap, schema, snap, &self.txns));
        if let Some(f) = filter {
            op = Box::new(Filter::new(op, f.clone(), schema));
        }
        let mut out = Vec::new();
        while let Some(row) = op.next()? {
            let (Some(rid), Some(h)) = (row.rid, row.header) else {
                return Err(DbError::Internal("scan row without rid".into()));
            };
            check_delete(&h, snap, &self.txns)?;
            out.push((rid, row.values));
        }
        Ok(out)
    }

    fn log_insert(&mut self, table: &str, tuple: Vec<u8>, snap: &Snapshot, wrote: &mut bool) -> DbResult<Rid> {
        *wrote = true;
        let heap = heap_mut(&mut self.heaps, table)?;
        let pid = heap.insert_target(tuple.len())?;
        log_image(heap, &mut self.wal, table, pid)?;
        let rid = heap.insert(&tuple, 0)?;
        let lsn = self.wal.append(&WalRecord::Insert { txn: snap.txn, table: table.to_string(), rid, tuple })?;
        // The rid is only known after the insert, so the page LSN is stamped afterwards.
        heap.set_page_lsn(rid.page_id, lsn)?;
        Ok(rid)
    }

    fn log_delete(&mut self, table: &str, rid: Rid, snap: &Snapshot, wrote: &mut bool) -> DbResult<()> {
        *wrote = true;
        let heap = heap_mut(&mut self.heaps, table)?;
        log_image(heap, &mut self.wal, table, rid.page_id)?;
        let lsn = self.wal.append(&WalRecord::Delete { txn: snap.txn, table: table.to_string(), rid })?;
        heap.set_xmax(rid, snap.txn, lsn)
    }

    /// End the transaction. A commit is acknowledged only after its Commit record is fsynced.
    fn finish(&mut self, snap: &Snapshot, wrote: bool, commit: bool) -> DbResult<()> {
        if !wrote {
            // Read-only: owns no tuples, so it never needs to be remembered as aborted.
            self.txns.commit(snap.txn);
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
                return Err(e);
            }
            self.txns.commit(snap.txn);
            // The WAL is durable up to here, so dirty pages may now be written.
            for heap in self.heaps.values_mut() {
                heap.flush()?;
            }
        } else {
            self.txns.abort(snap.txn);
            // Best effort: without the record the txn is still treated as aborted on recovery.
            let _ = self.wal.append(&WalRecord::Abort { txn: snap.txn });
        }
        if !self.txns.has_active() && self.wal.records_len() >= CHECKPOINT_BYTES {
            // The transaction is already finished; a failed checkpoint is retried next time.
            if let Err(e) = self.checkpoint() {
                eprintln!("checkpoint failed: {e}");
            }
        }
        Ok(())
    }

    /// Requires no active transaction: their log records would be discarded.
    fn checkpoint(&mut self) -> DbResult<()> {
        self.wal.sync()?;
        for heap in self.heaps.values_mut() {
            heap.checkpoint()?;
        }
        let mut aborted: Vec<u64> = self.txns.aborted().iter().copied().collect();
        aborted.sort_unstable();
        self.wal.checkpoint(&CheckpointState { next_txn: self.txns.next_id(), aborted })
    }
}

/// Yields a single empty row: the input of a SELECT without FROM.
struct OneRow(bool);

impl Operator for OneRow {
    fn next(&mut self) -> DbResult<Option<Row>> {
        Ok(std::mem::take(&mut self.0).then(|| Row { rid: None, header: None, values: vec![] }))
    }
}

fn new_tuple(schema: &Schema, values: &[Value], snap: &Snapshot) -> DbResult<Vec<u8>> {
    let mut tuple = vec![0u8; TUPLE_HEADER_SIZE];
    TupleHeader { xmin: snap.txn, xmax: 0 }.write(&mut tuple);
    tuple.extend(encode_row(schema, values)?);
    Ok(tuple)
}

/// Log the page's pre-change image if this is its first change since the last checkpoint.
fn log_image(heap: &mut HeapFile, wal: &mut Wal, table: &str, page_id: u32) -> DbResult<()> {
    if let Some(image) = heap.first_touch(page_id)? {
        wal.append(&WalRecord::PageImage { table: table.to_string(), page_id, image })?;
    }
    Ok(())
}

fn heap_path(dir: &Path, table: &str) -> PathBuf {
    // Prefixed so names like `con` or `nul` never become reserved Windows file names.
    dir.join(format!("table_{table}.tbl"))
}

fn heap_mut<'a>(heaps: &'a mut HashMap<String, HeapFile>, table: &str) -> DbResult<&'a mut HeapFile> {
    heaps
        .get_mut(table)
        .ok_or_else(|| DbError::Storage(format!("no heap file open for table {table}")))
}

/// Expand `*` and name every output column.
fn expand(projection: &[SelectItem], schema: &Schema) -> DbResult<(Vec<Expr>, Vec<String>)> {
    let mut exprs = Vec::new();
    let mut names = Vec::new();
    for item in projection {
        match item {
            SelectItem::Wildcard => {
                if schema.columns.is_empty() {
                    return Err(DbError::Syntax("SELECT * needs a FROM table".into()));
                }
                for c in &schema.columns {
                    exprs.push(Expr::Column(c.name.clone()));
                    names.push(c.name.clone());
                }
            }
            SelectItem::Expr { expr, alias } => {
                check_columns(expr, schema)?;
                names.push(alias.clone().unwrap_or_else(|| display_name(expr)));
                exprs.push(expr.clone());
            }
        }
    }
    Ok((exprs, names))
}

/// ORDER BY keys may name an output column (`ORDER BY 2`, or an alias that is not a table
/// column); anything else is an expression over the input row.
fn resolve_order_by(keys: &[OrderBy], exprs: &[Expr], names: &[String], base: &Schema) -> DbResult<Vec<OrderBy>> {
    keys.iter()
        .map(|k| {
            let expr = match &k.expr {
                Expr::Literal(Value::Int(n)) => {
                    let i = usize::try_from(*n).ok().filter(|i| (1..=exprs.len()).contains(i)).ok_or_else(|| {
                        DbError::Syntax(format!("ORDER BY position {n} is not in the select list"))
                    })?;
                    exprs[i - 1].clone()
                }
                Expr::Column(c) if base.index_of(c).is_none() => match names.iter().position(|n| n == c) {
                    Some(i) => exprs[i].clone(),
                    None => return Err(DbError::ColumnNotFound(c.clone())),
                },
                e => {
                    check_columns(e, base)?;
                    e.clone()
                }
            };
            Ok(OrderBy { expr, ..k.clone() })
        })
        .collect()
}

fn has_aggregate(e: &Expr) -> bool {
    match e {
        Expr::Aggregate { .. } => true,
        Expr::Literal(_) | Expr::Column(_) => false,
        Expr::Binary { left, right, .. } => has_aggregate(left) || has_aggregate(right),
        Expr::Not(e) | Expr::Neg(e) | Expr::IsNull { expr: e, .. } => has_aggregate(e),
    }
}

/// Rewrite an expression evaluated above the aggregate operator: a GROUP BY expression becomes
/// `#grpN`, an aggregate call becomes `#aggN` (registered in `aggs`). A column left over is
/// neither grouped nor aggregated, which SQL forbids.
fn rewrite_grouped(e: &Expr, group_by: &[Expr], aggs: &mut Vec<(AggFunc, Option<Expr>)>, base: &Schema) -> DbResult<Expr> {
    if let Some(i) = group_by.iter().position(|g| g == e) {
        return Ok(Expr::Column(format!("#grp{i}")));
    }
    Ok(match e {
        Expr::Aggregate { func, arg } => {
            let arg = arg.as_deref().cloned();
            if let Some(a) = &arg {
                check_columns(a, base)?;
            }
            let i = aggs.iter().position(|(f, a)| f == func && *a == arg).unwrap_or_else(|| {
                aggs.push((*func, arg));
                aggs.len() - 1
            });
            Expr::Column(format!("#agg{i}"))
        }
        Expr::Column(c) => {
            return Err(DbError::Syntax(format!(
                "column {c} must appear in the GROUP BY clause or be used in an aggregate function"
            )))
        }
        Expr::Literal(_) => e.clone(),
        Expr::Binary { left, op, right } => Expr::Binary {
            left: Box::new(rewrite_grouped(left, group_by, aggs, base)?),
            op: *op,
            right: Box::new(rewrite_grouped(right, group_by, aggs, base)?),
        },
        Expr::Not(x) => Expr::Not(Box::new(rewrite_grouped(x, group_by, aggs, base)?)),
        Expr::Neg(x) => Expr::Neg(Box::new(rewrite_grouped(x, group_by, aggs, base)?)),
        Expr::IsNull { expr, negated } => Expr::IsNull {
            expr: Box::new(rewrite_grouped(expr, group_by, aggs, base)?),
            negated: *negated,
        },
    })
}

/// Report unknown columns even when the table is empty and no row would be evaluated.
fn check_columns(expr: &Expr, schema: &Schema) -> DbResult<()> {
    match expr {
        Expr::Column(c) => schema.index_of(c).map(|_| ()).ok_or_else(|| DbError::ColumnNotFound(c.clone())),
        Expr::Literal(_) => Ok(()),
        Expr::Binary { left, right, .. } => check_columns(left, schema).and_then(|_| check_columns(right, schema)),
        Expr::Not(e) | Expr::Neg(e) | Expr::IsNull { expr: e, .. } => check_columns(e, schema),
        Expr::Aggregate { arg, .. } => arg.as_deref().map_or(Ok(()), |a| check_columns(a, schema)),
    }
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
    fn checkpoint_waits_for_active_transactions() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path()).unwrap();
        let snap = db.lock().unwrap().txns.begin();
        assert!(!db.checkpoint().unwrap());
        db.lock().unwrap().finish(&snap, false, true).unwrap();
        assert!(db.checkpoint().unwrap());
    }
}
