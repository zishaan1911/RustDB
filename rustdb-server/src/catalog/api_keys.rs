use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use crate::error::{DbError, DbResult};
use crate::security::auth::api_key::ApiKey;
use crate::security::auth::middleware::ApiKeyStore;

/// API keys persisted as a JSON array in `<data_dir>/api_keys.json`.
///
/// The file is read once in `open`: keys added afterwards (for example by the `create-key` CLI
/// while a server is running) take effect on the next server restart.
#[derive(Debug)]
pub struct FileKeyStore {
    path: PathBuf,
    keys: Vec<ApiKey>,
}

impl FileKeyStore {
    /// A missing file means no keys.
    pub fn open(data_dir: &Path) -> DbResult<FileKeyStore> {
        let path = data_dir.join("api_keys.json");
        let keys = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| DbError::Storage(format!("corrupt {}: {e}", path.display())))?,
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(FileKeyStore { path, keys })
    }

    /// Persists atomically (tmp file + fsync + rename); on failure the key is not kept in memory.
    pub fn add(&mut self, key: ApiKey) -> DbResult<()> {
        let mut keys = self.keys.clone();
        keys.push(key);
        let json = serde_json::to_vec_pretty(&keys).map_err(|e| DbError::Internal(e.to_string()))?;
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        let mut f = File::create(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, &self.path)?;
        self.keys = keys;
        Ok(())
    }

    /// True when there is no non-revoked key.
    pub fn is_empty(&self) -> bool {
        self.keys.iter().all(|k| k.revoked)
    }
}

impl ApiKeyStore for FileKeyStore {
    fn find_by_id(&self, id: &str) -> Result<Option<ApiKey>, ()> {
        Ok(self.keys.iter().find(|k| k.id == id).cloned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::auth::api_key::{generate_api_key, ApiRole};

    #[test]
    fn missing_file_is_empty_and_keys_persist() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = FileKeyStore::open(dir.path()).unwrap();
        assert!(store.is_empty());

        let (key, _) = generate_api_key(ApiRole::ReadOnly).unwrap();
        let id = key.id.clone();
        store.add(key).unwrap();
        assert!(!store.is_empty());

        let reopened = FileKeyStore::open(dir.path()).unwrap();
        assert!(!reopened.is_empty());
        assert_eq!(reopened.find_by_id(&id).unwrap().unwrap().role, ApiRole::ReadOnly);
        assert!(reopened.find_by_id("nope").unwrap().is_none());
    }

    #[test]
    fn revoked_only_counts_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = FileKeyStore::open(dir.path()).unwrap();
        let (mut key, _) = generate_api_key(ApiRole::Admin).unwrap();
        key.revoked = true;
        store.add(key).unwrap();
        assert!(store.is_empty());
    }

    #[test]
    fn corrupt_file_is_error() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("api_keys.json"), b"not json").unwrap();
        assert!(matches!(FileKeyStore::open(dir.path()), Err(DbError::Storage(_))));
    }
}
