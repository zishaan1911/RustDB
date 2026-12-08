//! `verify`: check a backup directory without modifying it.

use std::fs;
use std::path::Path;

use rustdb_server::catalog::Catalog;
use rustdb_server::error::{DbError, DbResult};
use rustdb_server::storage::page::verify_checksum;
use rustdb_server::wal::reader::read_log;

const PAGE_SIZE: usize = 8192;

/// Outcome of checking one file: `error` is `None` when it is sound.
#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub file: String,
    pub error: Option<String>,
}

/// Names of the table files the backup's catalog expects.
/// Catalog::open would create a missing directory or catalog, so require catalog.json first.
pub fn table_files(dir: &Path) -> DbResult<Vec<String>> {
    if !dir.join("catalog.json").is_file() {
        return Err(DbError::Storage("catalog.json is missing".into()));
    }
    let catalog = Catalog::open(dir)?;
    Ok(catalog.tables().map(|t| format!("table_{}.tbl", t.id)).collect())
}

fn check_table(path: &Path) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    if bytes.len() % PAGE_SIZE != 0 {
        return Err(format!("length {} is not a multiple of {PAGE_SIZE}", bytes.len()));
    }
    for (i, page) in bytes.chunks(PAGE_SIZE).enumerate() {
        if page.iter().any(|&b| b != 0) {
            verify_checksum(page).map_err(|e| format!("page {i}: {e}"))?;
        }
    }
    Ok(())
}

fn check_wal(path: &Path) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    let (_, _, _, valid_len) = read_log(&bytes).map_err(|e| e.to_string())?;
    if valid_len as u64 != bytes.len() as u64 {
        return Err(format!("torn tail: valid up to byte {valid_len} of {}", bytes.len()));
    }
    Ok(())
}

pub fn verify(dir: &Path) -> Vec<Check> {
    let check = |file: &str, r: Result<(), String>| Check { file: file.to_string(), error: r.err() };
    let tables = match table_files(dir) {
        Ok(t) => t,
        Err(e) => return vec![check("catalog.json", Err(e.to_string()))],
    };
    let mut out = vec![check("catalog.json", Ok(()))];
    for t in tables {
        let r = check_table(&dir.join(&t));
        out.push(check(&t, r));
    }
    out.push(check("wal.log", check_wal(&dir.join("wal.log"))));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::sample_backup;

    /// A table file with pages in it (the `__models` system table is empty).
    fn first_table(dir: &Path) -> std::path::PathBuf {
        table_files(dir)
            .unwrap()
            .into_iter()
            .map(|t| dir.join(t))
            .find(|p| fs::metadata(p).map_or(false, |m| m.len() > 0))
            .expect("sample backup has a non-empty table")
    }

    #[test]
    fn good_backup_passes() {
        let data = tempfile::tempdir().unwrap();
        let backup = sample_backup(data.path());
        let checks = verify(&backup);
        assert!(checks.len() >= 3);
        assert!(checks.iter().all(|c| c.error.is_none()), "{checks:?}");
    }

    #[test]
    fn flipped_page_byte_fails() {
        let data = tempfile::tempdir().unwrap();
        let backup = sample_backup(data.path());
        let t = first_table(&backup);
        let mut bytes = fs::read(&t).unwrap();
        bytes[100] ^= 0xFF;
        fs::write(&t, bytes).unwrap();
        let bad: Vec<_> = verify(&backup).into_iter().filter(|c| c.error.is_some()).collect();
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].file, t.file_name().unwrap().to_str().unwrap());
    }

    #[test]
    fn partial_page_fails() {
        let data = tempfile::tempdir().unwrap();
        let backup = sample_backup(data.path());
        let t = first_table(&backup);
        let mut bytes = fs::read(&t).unwrap();
        bytes.pop();
        fs::write(&t, bytes).unwrap();
        assert!(verify(&backup).iter().any(|c| c.error.is_some()));
    }

    #[test]
    fn truncated_wal_fails() {
        let data = tempfile::tempdir().unwrap();
        let backup = sample_backup(data.path());
        let wal = backup.join("wal.log");
        let mut bytes = fs::read(&wal).unwrap();
        bytes.pop();
        fs::write(&wal, bytes).unwrap();
        let checks = verify(&backup);
        assert!(checks.iter().find(|c| c.file == "wal.log").unwrap().error.is_some());
    }

    #[test]
    fn missing_catalog_fails_without_creating_files() {
        let dir = tempfile::tempdir().unwrap();
        assert!(verify(dir.path())[0].error.is_some());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
