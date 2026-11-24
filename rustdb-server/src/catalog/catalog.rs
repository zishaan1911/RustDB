//! Table definitions, persisted as JSON in `<data_dir>/catalog.json`.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::catalog::schema::Schema;
use crate::error::{DbError, DbResult};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexInfo {
    pub name: String,
    pub column: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableInfo {
    /// Stable id used by the WAL; never reused, even after DROP.
    pub id: u32,
    /// Lower-cased table name. The table's heap file is `<data_dir>/table_<name>.tbl`.
    pub name: String,
    pub schema: Schema,
    pub indexes: Vec<IndexInfo>,
}

#[derive(Deserialize)]
struct Stored {
    next_table_id: u32,
    tables: BTreeMap<String, TableInfo>,
}

#[derive(Debug)]
pub struct Catalog {
    path: PathBuf,
    next_table_id: u32,
    tables: BTreeMap<String, TableInfo>,
}

impl Catalog {
    /// Load `<data_dir>/catalog.json`, or start empty if it does not exist.
    /// Creates `data_dir` if missing. A file that exists but does not parse is a `DbError::Storage`.
    pub fn open(data_dir: &Path) -> DbResult<Catalog> {
        fs::create_dir_all(data_dir)?;
        let path = data_dir.join("catalog.json");
        let (next_table_id, tables) = match fs::read(&path) {
            Ok(bytes) => {
                let s: Stored = serde_json::from_slice(&bytes)
                    .map_err(|e| DbError::Storage(format!("corrupt catalog.json: {e}")))?;
                (s.next_table_id, s.tables)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (1, BTreeMap::new()),
            Err(e) => return Err(e.into()),
        };
        Ok(Catalog { path, next_table_id, tables })
    }

    /// Add a table and durably persist the catalog before returning its id.
    /// `DbError::TableExists` if the name is taken (names are compared lower-cased).
    /// Persist atomically: write `catalog.json.tmp`, fsync it, then rename over `catalog.json`.
    pub fn create_table(&mut self, name: &str, schema: Schema) -> DbResult<u32> {
        let name = name.to_lowercase();
        if self.tables.contains_key(&name) {
            return Err(DbError::TableExists(name));
        }
        let id = self.next_table_id;
        self.next_table_id += 1;
        self.tables.insert(
            name.clone(),
            TableInfo { id, name: name.clone(), schema, indexes: Vec::new() },
        );
        if let Err(e) = self.persist() {
            // Keep memory consistent with what is on disk.
            self.tables.remove(&name);
            self.next_table_id = id;
            return Err(e);
        }
        Ok(id)
    }

    /// Remove a table. `DbError::TableNotFound` if absent. Its id is never handed out again.
    pub fn drop_table(&mut self, name: &str) -> DbResult<TableInfo> {
        let key = name.to_lowercase();
        let info = self
            .tables
            .remove(&key)
            .ok_or_else(|| DbError::TableNotFound(name.to_string()))?;
        if let Err(e) = self.persist() {
            self.tables.insert(key, info);
            return Err(e);
        }
        Ok(info)
    }

    /// `DbError::TableNotFound` if absent. Lookup is case-insensitive.
    pub fn get(&self, name: &str) -> DbResult<&TableInfo> {
        self.tables
            .get(&name.to_lowercase())
            .ok_or_else(|| DbError::TableNotFound(name.to_string()))
    }

    pub fn get_by_id(&self, id: u32) -> Option<&TableInfo> {
        self.tables.values().find(|t| t.id == id)
    }

    pub fn tables(&self) -> impl Iterator<Item = &TableInfo> {
        self.tables.values()
    }

    /// Index names are unique across all tables (compared lower-cased).
    pub fn create_index(&mut self, table: &str, index: &str, column: &str) -> DbResult<()> {
        let index = index.to_lowercase();
        if self.tables.values().any(|t| t.indexes.iter().any(|i| i.name == index)) {
            return Err(DbError::IndexExists(index));
        }
        let key = table.to_lowercase();
        let info = self
            .tables
            .get_mut(&key)
            .ok_or_else(|| DbError::TableNotFound(table.to_string()))?;
        let col = info
            .schema
            .index_of(column)
            .ok_or_else(|| DbError::ColumnNotFound(column.to_string()))?;
        let column = info.schema.columns[col].name.clone();
        info.indexes.push(IndexInfo { name: index, column });
        if let Err(e) = self.persist() {
            if let Some(t) = self.tables.get_mut(&key) {
                t.indexes.pop();
            }
            return Err(e);
        }
        Ok(())
    }

    /// Drop an index by name; returns the name of the table it belonged to.
    pub fn drop_index(&mut self, index: &str) -> DbResult<String> {
        let index = index.to_lowercase();
        let (table, pos) = self
            .tables
            .values()
            .find_map(|t| t.indexes.iter().position(|i| i.name == index).map(|p| (t.name.clone(), p)))
            .ok_or_else(|| DbError::IndexNotFound(index.clone()))?;
        let removed = self.tables.get_mut(&table).unwrap().indexes.remove(pos);
        if let Err(e) = self.persist() {
            self.tables.get_mut(&table).unwrap().indexes.insert(pos, removed);
            return Err(e);
        }
        Ok(table)
    }

    fn persist(&self) -> DbResult<()> {
        let json = serde_json::to_vec(&serde_json::json!({
            "next_table_id": self.next_table_id,
            "tables": &self.tables,
        }))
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
    fn ids_increase_and_are_not_reused() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = Catalog::open(dir.path()).unwrap();
        assert_eq!(c.create_table("a", schema()).unwrap(), 1);
        assert_eq!(c.create_table("b", schema()).unwrap(), 2);
        c.drop_table("b").unwrap();
        assert_eq!(c.create_table("c", schema()).unwrap(), 3);
        assert_eq!(c.get_by_id(3).unwrap().name, "c");
        assert!(c.get_by_id(2).is_none());
        drop(c);
        let mut c = Catalog::open(dir.path()).unwrap();
        assert_eq!(c.create_table("d", schema()).unwrap(), 4);
    }

    #[test]
    fn drop_table_returns_info_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = Catalog::open(dir.path()).unwrap();
        c.create_table("t", schema()).unwrap();
        let info = c.drop_table("T").unwrap();
        assert_eq!((info.id, info.name.as_str()), (1, "t"));
        assert!(matches!(c.get("t"), Err(DbError::TableNotFound(_))));
        assert!(matches!(c.drop_table("t"), Err(DbError::TableNotFound(_))));
        drop(c);
        let c = Catalog::open(dir.path()).unwrap();
        assert!(matches!(c.get("t"), Err(DbError::TableNotFound(_))));
        assert_eq!(c.tables().count(), 0);
    }

    #[test]
    fn index_create_drop_and_errors() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = Catalog::open(dir.path()).unwrap();
        c.create_table("t", schema()).unwrap();
        c.create_table("u", schema()).unwrap();
        c.create_index("t", "idx", "ID").unwrap();
        assert_eq!(
            c.get("t").unwrap().indexes,
            vec![IndexInfo { name: "idx".into(), column: "id".into() }]
        );
        assert!(matches!(c.create_index("t", "idx", "id"), Err(DbError::IndexExists(_))));
        // The name clashes across tables too.
        assert!(matches!(c.create_index("u", "idx", "id"), Err(DbError::IndexExists(_))));
        assert!(matches!(c.create_index("t", "i2", "nope"), Err(DbError::ColumnNotFound(_))));
        assert!(matches!(c.create_index("zzz", "i2", "id"), Err(DbError::TableNotFound(_))));
        drop(c);

        let mut c = Catalog::open(dir.path()).unwrap();
        assert_eq!(c.get("t").unwrap().indexes.len(), 1);
        assert_eq!(c.drop_index("idx").unwrap(), "t");
        assert!(c.get("t").unwrap().indexes.is_empty());
        assert!(matches!(c.drop_index("idx"), Err(DbError::IndexNotFound(_))));
        c.create_index("u", "idx", "id").unwrap();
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
