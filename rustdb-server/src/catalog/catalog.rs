//! Table definitions, persisted as JSON in `<data_dir>/catalog.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::catalog::schema::Schema;
use crate::error::DbResult;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableInfo {
    /// Lower-cased table name. The table's heap file is `<data_dir>/<name>.tbl`.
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
        todo!()
    }

    /// Add a table and durably persist the catalog before returning.
    /// `DbError::TableExists` if the name is taken (names are compared lower-cased).
    /// Persist atomically: write `catalog.json.tmp`, fsync it, then rename over `catalog.json`.
    pub fn create_table(&mut self, name: &str, schema: Schema) -> DbResult<()> {
        todo!()
    }

    /// `DbError::TableNotFound` if absent. Lookup is case-insensitive.
    pub fn get(&self, name: &str) -> DbResult<&TableInfo> {
        todo!()
    }

    pub fn tables(&self) -> impl Iterator<Item = &TableInfo> {
        self.tables.values()
    }
}
