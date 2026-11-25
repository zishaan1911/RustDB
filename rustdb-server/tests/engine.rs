use std::fs;

use rustdb_server::executor::{Database, QueryResult, Value};

fn rows(r: &QueryResult) -> Vec<Vec<Value>> {
    r.rows.clone()
}

fn t(s: &str) -> Value {
    Value::Text(s.into())
}

#[test]
fn create_insert_select_with_where_and_projection() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path()).unwrap();
    db.execute("CREATE TABLE users (id INT NOT NULL, name TEXT, active BOOLEAN)").unwrap();
    let r = db
        .execute("INSERT INTO users VALUES (1, 'ann', true), (2, 'bob', false); INSERT INTO users (id, name) VALUES (3, 'cy')")
        .unwrap();
    assert_eq!(r[0].rows_affected, 2);
    assert_eq!(r[1].rows_affected, 1);

    let r = &db.execute("SELECT * FROM users").unwrap()[0];
    assert_eq!(r.columns, vec!["id", "name", "active"]);
    assert_eq!(
        rows(r),
        vec![
            vec![Value::Int(1), t("ann"), Value::Bool(true)],
            vec![Value::Int(2), t("bob"), Value::Bool(false)],
            vec![Value::Int(3), t("cy"), Value::Null],
        ]
    );

    let r = &db.execute("SELECT name, id * 10 AS x FROM users WHERE id >= 2 AND active IS NULL OR id = 1").unwrap()[0];
    assert_eq!(r.columns, vec!["name", "x"]);
    assert_eq!(rows(r), vec![vec![t("ann"), Value::Int(10)], vec![t("cy"), Value::Int(30)]]);

    let r = &db.execute("SELECT 1 + 2 AS three").unwrap()[0];
    assert_eq!(rows(r), vec![vec![Value::Int(3)]]);
}

#[test]
fn errors_carry_codes() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path()).unwrap();
    db.execute("CREATE TABLE t (id INT NOT NULL)").unwrap();
    let code = |sql: &str| db.execute(sql).unwrap_err().code();
    assert_eq!(code("SELEC 1"), "SYNTAX_ERROR");
    assert_eq!(code("SELECT * FROM nope"), "TABLE_NOT_FOUND");
    assert_eq!(code("CREATE TABLE t (x INT)"), "TABLE_EXISTS");
    assert_eq!(code("SELECT nope FROM t"), "COLUMN_NOT_FOUND");
    assert_eq!(code("INSERT INTO t VALUES ('x')"), "TYPE_MISMATCH");
    assert_eq!(code("INSERT INTO t VALUES (NULL)"), "TYPE_MISMATCH");
    assert_eq!(code("SELECT id FROM t UNION SELECT id FROM t"), "UNSUPPORTED");
    assert_eq!(code("CREATE TABLE \"../evil\" (x INT)"), "UNSUPPORTED");
    let big = "x".repeat(9000);
    db.execute("CREATE TABLE b (s TEXT)").unwrap();
    assert_eq!(code(&format!("INSERT INTO b VALUES ('{big}')")), "ROW_TOO_LARGE");
    db.execute("CREATE TABLE IF NOT EXISTS t (x INT)").unwrap();
}

#[test]
fn failed_request_rolls_back_all_its_statements() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path()).unwrap();
    db.execute("CREATE TABLE t (id INT)").unwrap();
    db.execute("INSERT INTO t VALUES (1)").unwrap();
    let err = db.execute("INSERT INTO t VALUES (2); DELETE FROM t WHERE id = 1; SELECT nope FROM t").unwrap_err();
    assert_eq!(err.code(), "COLUMN_NOT_FOUND");
    assert_eq!(rows(&db.execute("SELECT id FROM t").unwrap()[0]), vec![vec![Value::Int(1)]]);

    drop(db);
    let db = Database::open(dir.path()).unwrap();
    assert_eq!(rows(&db.execute("SELECT id FROM t").unwrap()[0]), vec![vec![Value::Int(1)]]);
}

#[test]
fn data_survives_restart_and_many_pages() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = Database::open(dir.path()).unwrap();
        db.execute("CREATE TABLE t (id INT, pad TEXT)").unwrap();
        let pad = "p".repeat(200);
        let values: Vec<String> = (0..500).map(|i| format!("({i}, '{pad}')")).collect();
        db.execute(&format!("INSERT INTO t VALUES {}", values.join(","))).unwrap();
        db.execute("DELETE FROM t WHERE id % 2 = 1").unwrap();
    }
    let db = Database::open(dir.path()).unwrap();
    let r = &db.execute("SELECT id FROM t").unwrap()[0];
    assert_eq!(r.rows.len(), 250);
    assert_eq!(r.rows[1], vec![Value::Int(2)]);
    // New transactions keep working after a restart.
    db.execute("INSERT INTO t VALUES (1000, 'x')").unwrap();
    assert_eq!(db.execute("SELECT id FROM t WHERE id = 1000").unwrap()[0].rows.len(), 1);
}

#[test]
fn recovery_redoes_committed_work_from_the_wal() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = Database::open(dir.path()).unwrap();
        db.execute("CREATE TABLE t (id INT, s TEXT)").unwrap();
        db.execute("INSERT INTO t VALUES (1, 'a'), (2, 'b'), (3, 'c')").unwrap();
        db.execute("DELETE FROM t WHERE id = 2").unwrap();
        // Rolled back: must stay invisible after recovery too.
        db.execute("INSERT INTO t VALUES (4, 'd'); SELECT nope FROM t").unwrap_err();
    }
    // Simulate losing every data page write: only the WAL survives.
    let tbl = dir.path().join("table_2.tbl"); // table 1 is __models
    fs::write(&tbl, b"").unwrap();

    let db = Database::open(dir.path()).unwrap();
    assert_eq!(
        rows(&db.execute("SELECT id, s FROM t").unwrap()[0]),
        vec![vec![Value::Int(1), t("a")], vec![Value::Int(3), t("c")]]
    );
}

#[test]
fn torn_wal_tail_is_ignored() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = Database::open(dir.path()).unwrap();
        db.execute("CREATE TABLE t (id INT)").unwrap();
        db.execute("INSERT INTO t VALUES (1)").unwrap();
    }
    let wal = dir.path().join("wal.log");
    let mut bytes = fs::read(&wal).unwrap();
    bytes.extend_from_slice(&[0x40, 0, 0, 0, 1, 2, 3]); // half-written frame
    fs::write(&wal, &bytes).unwrap();

    let db = Database::open(dir.path()).unwrap();
    db.execute("INSERT INTO t VALUES (2)").unwrap();
    drop(db);
    let db = Database::open(dir.path()).unwrap();
    assert_eq!(db.execute("SELECT id FROM t").unwrap()[0].rows.len(), 2);
}

#[test]
fn concurrent_requests_from_many_threads() {
    let dir = tempfile::tempdir().unwrap();
    let db = std::sync::Arc::new(Database::open(dir.path()).unwrap());
    db.execute("CREATE TABLE t (id INT)").unwrap();
    let handles: Vec<_> = (0..8)
        .map(|n| {
            let db = db.clone();
            std::thread::spawn(move || {
                for i in 0..25 {
                    db.execute(&format!("INSERT INTO t VALUES ({})", n * 100 + i)).unwrap();
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(db.execute("SELECT id FROM t").unwrap()[0].rows.len(), 200);
}

#[test]
fn torn_data_page_is_rebuilt_from_the_wal() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = Database::open(dir.path()).unwrap();
        db.execute("CREATE TABLE t (id INT)").unwrap();
        db.execute("INSERT INTO t VALUES (1), (2)").unwrap();
        db.execute("DELETE FROM t WHERE id = 1").unwrap();
    }
    // A half-finished page write: the checksum no longer matches.
    let tbl = dir.path().join("table_2.tbl"); // table 1 is __models
    let mut bytes = fs::read(&tbl).unwrap();
    bytes[8000] ^= 0xff;
    fs::write(&tbl, &bytes).unwrap();

    let db = Database::open(dir.path()).unwrap();
    assert_eq!(rows(&db.execute("SELECT id FROM t").unwrap()[0]), vec![vec![Value::Int(2)]]);
}

fn i(n: i64) -> Value {
    Value::Int(n)
}

fn setup_sales(db: &Database) {
    db.execute(
        "CREATE TABLE sales (id INT NOT NULL, region TEXT, amount INT);
         INSERT INTO sales VALUES (1, 'north', 10), (2, 'south', 5), (3, 'north', 7),
                                  (4, NULL, 3), (5, 'south', NULL), (6, 'east', 1)",
    )
    .unwrap();
}

#[test]
fn order_by_limit_offset() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path()).unwrap();
    setup_sales(&db);
    let q = |sql: &str| rows(&db.execute(sql).unwrap()[0]);
    assert_eq!(
        q("SELECT id FROM sales ORDER BY amount DESC LIMIT 3"),
        vec![vec![i(5)], vec![i(1)], vec![i(3)]] // NULL sorts first when descending
    );
    assert_eq!(q("SELECT id FROM sales ORDER BY amount NULLS FIRST, id LIMIT 2 OFFSET 1"), vec![vec![i(6)], vec![i(4)]]);
    // By alias, by position, and by a column that is not selected.
    assert_eq!(q("SELECT id, amount * 2 AS dbl FROM sales WHERE amount IS NOT NULL ORDER BY dbl LIMIT 1"), vec![vec![i(6), i(2)]]);
    assert_eq!(q("SELECT region, id FROM sales WHERE id < 4 ORDER BY 1 DESC, 2"), vec![
        vec![t("south"), i(2)],
        vec![t("north"), i(1)],
        vec![t("north"), i(3)],
    ]);
    assert_eq!(q("SELECT region FROM sales ORDER BY id DESC LIMIT 1"), vec![vec![t("east")]]);
    assert_eq!(db.execute("SELECT id FROM sales ORDER BY 3").unwrap_err().code(), "SYNTAX_ERROR");
}

#[test]
fn group_by_and_aggregates() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path()).unwrap();
    setup_sales(&db);
    let q = |sql: &str| rows(&db.execute(sql).unwrap()[0]);
    let r = &db.execute("SELECT COUNT(*), COUNT(amount), SUM(amount), MIN(region), MAX(amount) FROM sales").unwrap()[0];
    assert_eq!(r.columns, vec!["count", "count", "sum", "min", "max"]);
    assert_eq!(r.rows, vec![vec![i(6), i(5), i(26), t("east"), i(10)]]);
    assert_eq!(
        q("SELECT region, SUM(amount) AS total, COUNT(*) FROM sales GROUP BY region ORDER BY total DESC NULLS LAST"),
        vec![
            vec![t("north"), i(17), i(2)],
            vec![t("south"), i(5), i(2)],
            vec![Value::Null, i(3), i(1)],
            vec![t("east"), i(1), i(1)],
        ]
    );
    // Expressions over group keys and aggregates; ORDER BY an aggregate not in the select list.
    assert_eq!(
        q("SELECT region IS NULL, MAX(amount) - MIN(amount) FROM sales WHERE id <= 4 GROUP BY region IS NULL ORDER BY COUNT(*)"),
        vec![vec![Value::Bool(true), i(0)], vec![Value::Bool(false), i(5)]]
    );
    assert_eq!(q("SELECT COUNT(*), SUM(amount) FROM sales WHERE id > 100"), vec![vec![i(0), Value::Null]]);
    assert!(q("SELECT region, COUNT(*) FROM sales WHERE id > 100 GROUP BY region").is_empty());
    let code = |sql: &str| db.execute(sql).unwrap_err().code();
    assert_eq!(code("SELECT region, COUNT(*) FROM sales"), "SYNTAX_ERROR");
    assert_eq!(code("SELECT * FROM sales GROUP BY region"), "SYNTAX_ERROR");
    assert_eq!(code("SELECT SUM(region) FROM sales"), "TYPE_MISMATCH");
    assert_eq!(code("SELECT id FROM sales WHERE COUNT(*) > 1"), "SYNTAX_ERROR");
}

#[test]
fn update_rows() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path()).unwrap();
    setup_sales(&db);
    let r = db.execute("UPDATE sales SET amount = amount + 100, region = 'west' WHERE region = 'north'").unwrap();
    assert_eq!(r[0].rows_affected, 2);
    let q = |sql: &str| rows(&db.execute(sql).unwrap()[0]);
    assert_eq!(q("SELECT id, region, amount FROM sales WHERE region = 'west' ORDER BY id"), vec![
        vec![i(1), t("west"), i(110)],
        vec![i(3), t("west"), i(107)],
    ]);
    assert_eq!(q("SELECT COUNT(*) FROM sales"), vec![vec![i(6)]]);
    // A failed UPDATE changes nothing.
    assert_eq!(db.execute("UPDATE sales SET id = NULL").unwrap_err().code(), "TYPE_MISMATCH");
    assert_eq!(db.execute("UPDATE sales SET nope = 1").unwrap_err().code(), "COLUMN_NOT_FOUND");
    assert_eq!(q("SELECT COUNT(id) FROM sales"), vec![vec![i(6)]]);
    // Updates survive restart and recovery from the WAL alone.
    db.execute("UPDATE sales SET amount = 0 WHERE id = 6").unwrap();
    drop(db);
    let db = Database::open(dir.path()).unwrap();
    assert_eq!(rows(&db.execute("SELECT amount FROM sales WHERE id = 6").unwrap()[0]), vec![vec![i(0)]]);
}

#[test]
fn checkpoint_truncates_the_wal_and_keeps_everything() {
    let dir = tempfile::tempdir().unwrap();
    let wal = dir.path().join("wal.log");
    {
        let db = Database::open(dir.path()).unwrap();
        db.execute("CREATE TABLE t (id INT)").unwrap();
        db.execute("INSERT INTO t VALUES (1), (2), (3)").unwrap();
        db.execute("INSERT INTO t VALUES (99); SELECT nope FROM t").unwrap_err(); // aborted
        let before = fs::metadata(&wal).unwrap().len();
        assert!(db.checkpoint().unwrap());
        assert!(fs::metadata(&wal).unwrap().len() < before);
        db.execute("DELETE FROM t WHERE id = 2").unwrap();
    }
    // The aborted transaction's tuple is still on disk; its status must survive the checkpoint.
    let db = Database::open(dir.path()).unwrap();
    assert_eq!(rows(&db.execute("SELECT id FROM t ORDER BY id").unwrap()[0]), vec![vec![i(1)], vec![i(3)]]);
    db.execute("INSERT INTO t VALUES (4)").unwrap();
    assert_eq!(db.execute("SELECT COUNT(*) FROM t").unwrap()[0].rows, vec![vec![i(3)]]);
}

#[test]
fn page_torn_after_a_checkpoint_is_restored_from_its_image() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = Database::open(dir.path()).unwrap(); // opening checkpoints, emptying the WAL
        db.execute("CREATE TABLE t (id INT)").unwrap();
        db.execute("INSERT INTO t VALUES (1), (2)").unwrap();
        assert!(db.checkpoint().unwrap());
        db.execute("INSERT INTO t VALUES (3)").unwrap(); // logs a pre-image of page 0
    }
    let tbl = dir.path().join("table_2.tbl"); // table 1 is __models
    let mut bytes = fs::read(&tbl).unwrap();
    bytes[8100] ^= 0xff;
    fs::write(&tbl, &bytes).unwrap();
    let db = Database::open(dir.path()).unwrap();
    assert_eq!(rows(&db.execute("SELECT id FROM t ORDER BY id").unwrap()[0]), vec![vec![i(1)], vec![i(2)], vec![i(3)]]);
}

#[test]
fn corruption_outside_a_crash_window_is_reported_not_hidden() {
    let dir = tempfile::tempdir().unwrap();
    {
        let db = Database::open(dir.path()).unwrap();
        db.execute("CREATE TABLE t (id INT); INSERT INTO t VALUES (1)").unwrap();
    }
    Database::open(dir.path()).unwrap(); // checkpoint: nothing left in the WAL for page 0
    let tbl = dir.path().join("table_2.tbl"); // table 1 is __models
    let mut bytes = fs::read(&tbl).unwrap();
    bytes[8100] ^= 0xff;
    fs::write(&tbl, &bytes).unwrap();
    let db = Database::open(dir.path()).unwrap();
    assert_eq!(db.execute("SELECT id FROM t").unwrap_err().code(), "STORAGE_ERROR");
}
