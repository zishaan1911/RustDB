use rustdb_client::{Client, Error, Value};
use rustdb_server::executor::Database;
use std::sync::{mpsc, Arc};

/// Starts the real server on an ephemeral port in a background thread.
fn start() -> (Client, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(dir.path()).unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let app = rustdb_server::api::router(Arc::new(db), None, None);
            let server = axum::Server::bind(&"127.0.0.1:0".parse().unwrap()).serve(app.into_make_service());
            tx.send(server.local_addr()).unwrap();
            server.await.unwrap();
        });
    });
    let addr = rx.recv().unwrap();
    (Client::new(&format!("http://{addr}/")), dir)
}

#[test]
fn values_of_every_type() {
    let (c, _d) = start();
    c.health().unwrap();
    c.execute("CREATE TABLE t (i INT, f FLOAT, s TEXT, b BOOL)").unwrap();
    assert_eq!(c.execute("INSERT INTO t VALUES (1, 2.5, 'hi', true), (NULL, NULL, NULL, NULL)").unwrap(), 2);
    let rs = c.query_one("SELECT i, f, s, b FROM t ORDER BY i").unwrap();
    assert_eq!(rs.columns, vec!["i", "f", "s", "b"]);
    assert_eq!(rs.rows.len(), 2);
    let full = rs.rows.iter().find(|r| r[0] != Value::Null).unwrap();
    assert_eq!(full, &vec![Value::Int(1), Value::Float(2.5), Value::Text("hi".into()), Value::Bool(true)]);
    let nulls = rs.rows.iter().find(|r| r[0] == Value::Null).unwrap();
    assert!(nulls.iter().all(|v| *v == Value::Null));
}

#[test]
fn error_codes_map() {
    let (c, _d) = start();
    match c.query("SELECT * FROM missing").unwrap_err() {
        Error::Server { status, code, .. } => {
            assert_eq!(status, 404);
            assert_eq!(code, "TABLE_NOT_FOUND");
        }
        e => panic!("unexpected {e:?}"),
    }
    c.execute("CREATE TABLE t (a INT)").unwrap();
    assert_eq!(c.execute("CREATE TABLE t (a INT)").unwrap_err().code(), Some("TABLE_EXISTS"));
}

#[test]
fn transactions() {
    let (c, _d) = start();
    c.execute("CREATE TABLE t (a INT)").unwrap();
    let count = || c.query_one("SELECT COUNT(*) FROM t").unwrap().rows[0][0].clone();

    let tx = c.begin().unwrap();
    tx.execute("INSERT INTO t VALUES (1)").unwrap();
    tx.commit().unwrap();
    assert_eq!(count(), Value::Int(1));

    let tx = c.begin().unwrap();
    tx.execute("INSERT INTO t VALUES (2)").unwrap();
    tx.rollback().unwrap();
    assert_eq!(count(), Value::Int(1));

    {
        let tx = c.begin().unwrap();
        tx.execute("INSERT INTO t VALUES (3)").unwrap();
    } // dropped: rolled back
    assert_eq!(count(), Value::Int(1));
}

#[test]
fn tables_listing() {
    let (c, _d) = start();
    c.execute("CREATE TABLE t (id INT NOT NULL, name TEXT)").unwrap();
    c.execute("CREATE INDEX t_id ON t (id)").unwrap();
    let tables = c.tables().unwrap();
    let t = tables.iter().find(|t| t.name == "t").unwrap();
    assert_eq!(t.columns.len(), 2);
    assert_eq!(t.columns[0].data_type, "Int");
    assert!(!t.columns[0].nullable);
    assert_eq!(t.indexes[0].name, "t_id");
    assert!(c.models().unwrap().is_empty());
}
