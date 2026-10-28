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
    assert_eq!(code("SELECT * FROM t ORDER BY id"), "UNSUPPORTED");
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
    let tbl = dir.path().join("table_t.tbl");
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
    let tbl = dir.path().join("table_t.tbl");
    let mut bytes = fs::read(&tbl).unwrap();
    bytes[8000] ^= 0xff;
    fs::write(&tbl, &bytes).unwrap();

    let db = Database::open(dir.path()).unwrap();
    assert_eq!(rows(&db.execute("SELECT id FROM t").unwrap()[0]), vec![vec![Value::Int(2)]]);
}
