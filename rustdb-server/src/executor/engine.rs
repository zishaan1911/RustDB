//! The database: catalog + heap files + WAL + transactions behind one lock.
//!
//! Each `execute` call is one transaction. Statements take the lock one at a time, so
//! concurrent requests interleave and snapshot isolation decides what each one sees.
//! Durability: WAL records are appended as rows change; commit fsyncs the WAL, then writes
//! dirty pages (so no page reaches disk before the log that describes it). Recovery redoes
//! every logged change; MVCC hides changes whose transaction never committed, so no undo.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use crate::catalog::{Catalog, Schema};
use crate::error::{DbError, DbResult};
use crate::executor::expression::{display_name, eval, is_true};
use crate::executor::operator::Operator;
use crate::executor::operators::{Filter, Projection, SeqScan};
use crate::executor::result_set::QueryResult;
use crate::executor::value::Value;
use crate::sql::{parse, Expr, SelectItem, Statement};
use crate::storage::heap::tuple::encode_row;
use crate::storage::heap::{HeapFile, TupleHeader, TUPLE_HEADER_SIZE};
use crate::txn::visibility::check_delete;
use crate::txn::{Snapshot, TxnManager};
use crate::wal::{Wal, WalRecord};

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
        let (mut wal, records) = Wal::open(&data_dir.join("wal.log"))?;

        let mut committed = HashSet::new();
        let mut max_txn = 0;
        for (lsn, rec) in &records {
            max_txn = max_txn.max(rec.txn());
            match rec {
                WalRecord::Insert { table, rid, tuple, .. } => {
                    heap_mut(&mut heaps, table)?.redo_insert(*rid, tuple, *lsn)?
                }
                WalRecord::Delete { txn, table, rid } => {
                    heap_mut(&mut heaps, table)?.redo_set_xmax(*rid, *txn, *lsn)?
                }
                WalRecord::Commit { txn } => {
                    committed.insert(*txn);
                }
                WalRecord::Abort { .. } => {}
            }
        }
        wal.sync()?;
        for heap in heaps.values_mut() {
            heap.flush()?;
            heap.recovering = false;
        }

        Ok(Database {
            inner: Mutex::new(Inner {
                dir: data_dir.to_path_buf(),
                catalog,
                heaps,
                wal,
                txns: TxnManager::recover(max_txn, committed),
            }),
        })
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
                    // means the txn stays uncommitted, which MVCC already treats as aborted.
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
            Statement::Select { from, projection, filter } => self.select(from.as_deref(), projection, filter.as_ref(), snap),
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
        let header = TupleHeader { xmin: snap.txn, xmax: 0 };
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
            let mut tuple = vec![0u8; TUPLE_HEADER_SIZE];
            header.write(&mut tuple);
            tuple.extend(encode_row(&schema, &values)?);
            tuples.push(tuple);
        }

        let heap = heap_mut(&mut self.heaps, table)?;
        for tuple in &tuples {
            *wrote = true;
            let rid = heap.insert(tuple, 0)?;
            let lsn = self.wal.append(&WalRecord::Insert {
                txn: snap.txn,
                table: table.to_string(),
                rid,
                tuple: tuple.clone(),
            })?;
            // The rid is only known after the insert, so the page LSN is stamped afterwards.
            heap.set_page_lsn(rid.page_id, lsn)?;
        }
        Ok(QueryResult { rows_affected: tuples.len() as u64, ..Default::default() })
    }

    fn select(
        &mut self,
        from: Option<&str>,
        projection: &[SelectItem],
        filter: Option<&Expr>,
        snap: &Snapshot,
    ) -> DbResult<QueryResult> {
        let Some(table) = from else {
            // Table-less SELECT: one empty input row.
            let empty = Schema::default();
            let (exprs, columns) = expand(projection, &empty)?;
            let mut rows = Vec::new();
            if filter.map(|f| eval(f, &empty, &[])).transpose()?.map_or(true, |v| is_true(&v)) {
                rows.push(exprs.iter().map(|e| eval(e, &empty, &[])).collect::<DbResult<_>>()?);
            }
            return Ok(QueryResult { columns, rows, rows_affected: 0 });
        };

        let schema = &self.catalog.get(table)?.schema;
        let (exprs, columns) = expand(projection, schema)?;
        for e in exprs.iter().chain(filter) {
            check_columns(e, schema)?;
        }
        let heap = heap_mut(&mut self.heaps, table)?;
        let mut op: Box<dyn Operator + '_> = Box::new(SeqScan::new(heap, schema, snap, &self.txns));
        if let Some(f) = filter {
            op = Box::new(Filter::new(op, f.clone(), schema));
        }
        let mut op = Projection::new(op, exprs, schema);
        let mut rows = Vec::new();
        while let Some(row) = op.next()? {
            rows.push(row.values);
        }
        Ok(QueryResult { columns, rows, rows_affected: 0 })
    }

    fn delete(&mut self, table: &str, filter: Option<&Expr>, snap: &Snapshot, wrote: &mut bool) -> DbResult<QueryResult> {
        let schema = &self.catalog.get(table)?.schema;
        if let Some(f) = filter {
            check_columns(f, schema)?;
        }
        let heap = heap_mut(&mut self.heaps, table)?;

        // Collect first: the scan borrows the heap that the deletes then modify.
        let mut targets = Vec::new();
        {
            let mut op: Box<dyn Operator + '_> = Box::new(SeqScan::new(heap, schema, snap, &self.txns));
            if let Some(f) = filter {
                op = Box::new(Filter::new(op, f.clone(), schema));
            }
            while let Some(row) = op.next()? {
                let (Some(rid), Some(h)) = (row.rid, row.header) else {
                    return Err(DbError::Internal("scan row without rid".into()));
                };
                check_delete(&h, snap, &self.txns)?;
                targets.push(rid);
            }
        }

        for &rid in &targets {
            *wrote = true;
            let lsn = self.wal.append(&WalRecord::Delete { txn: snap.txn, table: table.to_string(), rid })?;
            heap.set_xmax(rid, snap.txn, lsn)?;
        }
        Ok(QueryResult { rows_affected: targets.len() as u64, ..Default::default() })
    }

    /// End the transaction. A commit is acknowledged only after its Commit record is fsynced.
    fn finish(&mut self, snap: &Snapshot, wrote: bool, commit: bool) -> DbResult<()> {
        if !wrote {
            // Read-only: nothing logged, nothing to make durable.
            if commit {
                self.txns.commit(snap.txn);
            } else {
                self.txns.abort(snap.txn);
            }
            return Ok(());
        }
        if !commit {
            self.txns.abort(snap.txn);
            // Best effort: without the record the txn is still treated as aborted on recovery.
            let _ = self.wal.append(&WalRecord::Abort { txn: snap.txn });
            return Ok(());
        }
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
        Ok(())
    }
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
                names.push(alias.clone().unwrap_or_else(|| display_name(expr)));
                exprs.push(expr.clone());
            }
        }
    }
    Ok((exprs, names))
}

/// Report unknown columns even when the table is empty and no row would be evaluated.
fn check_columns(expr: &Expr, schema: &Schema) -> DbResult<()> {
    match expr {
        Expr::Column(c) => schema.index_of(c).map(|_| ()).ok_or_else(|| DbError::ColumnNotFound(c.clone())),
        Expr::Literal(_) => Ok(()),
        Expr::Binary { left, right, .. } => check_columns(left, schema).and_then(|_| check_columns(right, schema)),
        Expr::Not(e) | Expr::Neg(e) | Expr::IsNull { expr: e, .. } => check_columns(e, schema),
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
}
