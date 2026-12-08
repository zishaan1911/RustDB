//! `restore`: verify a backup, then copy it into a fresh data directory.

use std::fs;
use std::path::Path;

use rustdb_server::error::{DbError, DbResult};

use crate::storage::local::{copy_file, sync_dir};
use crate::verify::{table_files, verify};

/// Copied `(files, bytes)`.
pub fn restore(backup: &Path, data_dir: &Path, with_keys: bool) -> DbResult<(u64, u64)> {
    let failed: Vec<String> = verify(backup)
        .into_iter()
        .filter_map(|c| c.error.map(|e| format!("{}: {e}", c.file)))
        .collect();
    if !failed.is_empty() {
        return Err(DbError::Storage(format!("backup failed verification: {}", failed.join("; "))));
    }
    // Refuse to mix a restore into live data.
    if data_dir.exists() && fs::read_dir(data_dir)?.next().is_some() {
        return Err(DbError::Storage(format!("{} is not empty", data_dir.display())));
    }
    fs::create_dir_all(data_dir)?;

    let mut names = vec!["catalog.json".to_string()];
    names.extend(table_files(backup)?);
    names.push("wal.log".into());
    if with_keys && backup.join("api_keys.json").is_file() {
        names.push("api_keys.json".into());
    }
    let mut bytes = 0;
    for n in &names {
        bytes += copy_file(&backup.join(n), &data_dir.join(n))?;
    }
    sync_dir(data_dir);
    Ok((names.len() as u64, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::sample_backup;
    use rustdb_server::executor::Database;

    #[test]
    fn restores_and_opens() {
        let data = tempfile::tempdir().unwrap();
        let backup = sample_backup(data.path());
        let target = tempfile::tempdir().unwrap();
        let (files, bytes) = restore(&backup, target.path(), false).unwrap();
        assert!(files >= 4 && bytes > 0);
        let db = Database::open(target.path()).unwrap();
        let r = db.execute("SELECT id FROM a").unwrap();
        assert_eq!(r[0].rows.len(), 3);
        assert_eq!(db.execute("SELECT id FROM b").unwrap()[0].rows.len(), 1);
    }

    #[test]
    fn restores_into_missing_dir() {
        let data = tempfile::tempdir().unwrap();
        let backup = sample_backup(data.path());
        let target = tempfile::tempdir().unwrap();
        assert!(restore(&backup, &target.path().join("new"), false).is_ok());
    }

    #[test]
    fn non_empty_target_is_refused() {
        let data = tempfile::tempdir().unwrap();
        let backup = sample_backup(data.path());
        let target = tempfile::tempdir().unwrap();
        fs::write(target.path().join("x"), b"1").unwrap();
        assert!(restore(&backup, target.path(), false).is_err());
        assert!(!target.path().join("catalog.json").exists());
    }

    #[test]
    fn corrupt_backup_is_refused_and_nothing_written() {
        let data = tempfile::tempdir().unwrap();
        let backup = sample_backup(data.path());
        let wal = backup.join("wal.log");
        let mut bytes = fs::read(&wal).unwrap();
        bytes.pop();
        fs::write(&wal, bytes).unwrap();
        let target = tempfile::tempdir().unwrap();
        assert!(restore(&backup, target.path(), false).is_err());
        assert_eq!(fs::read_dir(target.path()).unwrap().count(), 0);
    }

    #[test]
    fn keys_copied_only_with_flag() {
        let data = tempfile::tempdir().unwrap();
        let backup = sample_backup(data.path());
        fs::write(backup.join("api_keys.json"), b"[]").unwrap();
        let without = tempfile::tempdir().unwrap();
        restore(&backup, without.path(), false).unwrap();
        assert!(!without.path().join("api_keys.json").exists());
        let with = tempfile::tempdir().unwrap();
        restore(&backup, with.path(), true).unwrap();
        assert!(with.path().join("api_keys.json").exists());
    }
}
