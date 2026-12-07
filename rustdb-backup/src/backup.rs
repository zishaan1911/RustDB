//! `create`: ask a running server to write a backup.

use rustdb_client::Client;

/// Returns the server-side `(path, files, bytes)` of the new backup.
pub fn create(url: &str, token: Option<&str>) -> rustdb_client::Result<(String, u64, u64)> {
    let mut client = Client::new(url);
    if let Some(t) = token {
        client = client.with_token(t);
    }
    client.backup()
}

/// A real data directory with two tables, and a backup of it. Shared by the other modules' tests.
#[cfg(test)]
pub(crate) fn sample_backup(data_dir: &std::path::Path) -> std::path::PathBuf {
    let db = rustdb_server::executor::Database::open(data_dir).unwrap();
    db.execute("CREATE TABLE a (id INT, name TEXT); INSERT INTO a VALUES (1, 'x'), (2, 'y'), (3, 'z')").unwrap();
    db.execute("CREATE TABLE b (id INT); INSERT INTO b VALUES (10)").unwrap();
    std::path::PathBuf::from(db.backup().unwrap().path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreachable_server_is_an_error() {
        assert!(create("http://127.0.0.1:1", None).is_err());
    }
}
