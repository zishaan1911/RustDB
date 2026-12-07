//! Local-filesystem copy helpers.

use std::fs::{self, File, OpenOptions};
use std::path::Path;

use rustdb_server::error::DbResult;

/// Copy `src` to `dst` and fsync the copy. Returns the bytes copied.
pub fn copy_file(src: &Path, dst: &Path) -> DbResult<u64> {
    let bytes = fs::copy(src, dst)?;
    OpenOptions::new().write(true).open(dst)?.sync_all()?;
    Ok(bytes)
}

/// Best effort: Windows cannot open a directory for sync, and a failure here must not
/// fail a restore whose files are already synced.
pub fn sync_dir(dir: &Path) {
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("a"), dir.path().join("b"));
        fs::write(&src, b"hello").unwrap();
        assert_eq!(copy_file(&src, &dst).unwrap(), 5);
        assert_eq!(fs::read(&dst).unwrap(), b"hello");
        sync_dir(dir.path());
    }

    #[test]
    fn missing_source_errors() {
        let dir = tempfile::tempdir().unwrap();
        assert!(copy_file(&dir.path().join("nope"), &dir.path().join("b")).is_err());
    }
}
