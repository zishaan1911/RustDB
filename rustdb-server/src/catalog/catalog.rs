//! Table definitions, persisted as JSON in `<data_dir>/catalog.json`.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::catalog::schema::Schema;
use crate::error::{DbError, DbResult};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableInfo {
    /// Lower-cased table name. The table's heap file is `<data_dir>/table_<name>.tbl`.
    pub name: String,
    pub schema: Schema,
}

#[derive(Debug)]
pub struct Catalog {
    path: PathBuf,
    tables: BTreeMap<String, TableInfo>,
}

impl Catalog {
    /// Load `<data_dir>/catalog.json`, or start empty if it does not exist.
    /// Creates `data_dir` if missing. A file that exists but does not parse is a `DbError::Storage`.
    pub fn open(data_dir: &Path) -> DbResult<Catalog> {
        fs::create_dir_all(data_dir)?;
        let path = data_dir.join("catalog.json");
        let tables = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| DbError::Storage(format!("corrupt catalog.json: {e}")))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(Catalog { path, tables })
    }

    /// Add a table and durably persist the catalog before returning.
    /// `DbError::TableExists` if the name is taken (names are compared lower-cased).
    /// Persist atomically: write `catalog.json.tmp`, fsync it, then rename over `catalog.json`.
    pub fn create_table(&mut self, name: &str, schema: Schema) -> DbResult<()> {
        let name = name.to_lowercase();
        if self.tables.contains_key(&name) {
            return Err(DbError::TableExists(name));
        }
        self.tables.insert(
            name.clone(),
            TableInfo {
                name: name.clone(),
                schema,
            },
        );
        if let Err(e) = self.persist() {
            // Keep memory consistent with what is on disk.
            self.tables.remove(&name);
            return Err(e);
        }
        Ok(())
    }

    /// `DbError::TableNotFound` if absent. Lookup is case-insensitive.
    pub fn get(&self, name: &str) -> DbResult<&TableInfo> {
        self.tables
            .get(&name.to_lowercase())
            .ok_or_else(|| DbError::TableNotFound(name.to_string()))
    }

    pub fn tables(&self) -> impl Iterator<Item = &TableInfo> {
        self.tables.values()
    }

    fn persist(&self) -> DbResult<()> {
        let json = serde_json::to_vec(&self.tables)
            .map_err(|e| DbError::Internal(format!("serialize catalog: {e}")))?;
        let tmp = self.path.with_extension("json.tmp");
        let mut f = File::create(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, &self.path)?;
        // Make the rename itself durable. Windows cannot open a directory for sync: ignore that only.
        if let Some(dir) = self.path.parent() {
            match File::open(dir) {
                Ok(d) => d.sync_all()?,
                Err(_) if cfg!(windows) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::schema::{Column, DataType};

    fn schema() -> Schema {
        Schema::new(vec![Column {
            name: "id".into(),
            data_type: DataType::Int,
            nullable: false,
        }])
    }

    #[test]
    fn create_and_get_case_insensitive() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = Catalog::open(dir.path()).unwrap();
        c.create_table("Users", schema()).unwrap();
        assert_eq!(c.get("uSERS").unwrap().name, "users");
        assert_eq!(c.get("users").unwrap().schema, schema());
        assert_eq!(c.tables().count(), 1);
    }

    #[test]
    fn duplicate_and_missing() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = Catalog::open(dir.path()).unwrap();
        c.create_table("t", schema()).unwrap();
        assert!(matches!(
            c.create_table("T", schema()),
            Err(DbError::TableExists(_))
        ));
        assert!(matches!(c.get("nope"), Err(DbError::TableNotFound(_))));
    }

    #[test]
    fn reopen_keeps_tables() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut c = Catalog::open(dir.path()).unwrap();
            c.create_table("t", schema()).unwrap();
        }
        let c = Catalog::open(dir.path()).unwrap();
        assert_eq!(c.get("t").unwrap().schema, schema());
    }

    #[test]
    fn open_creates_missing_dir() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("a").join("b");
        let c = Catalog::open(&sub).unwrap();
        assert_eq!(c.tables().count(), 0);
        assert!(sub.is_dir());
    }

    #[test]
    fn corrupt_catalog_is_storage_error() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("catalog.json"), b"{not json").unwrap();
        assert!(matches!(
            Catalog::open(dir.path()),
            Err(DbError::Storage(_))
        ));
    }
}
