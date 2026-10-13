use serde::{Deserialize, Serialize};

/// Column types supported by the MVP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DataType {
    /// 64-bit signed integer (SQL INT, INTEGER, BIGINT, SMALLINT).
    Int,
    /// UTF-8 string (SQL TEXT, VARCHAR(n), CHAR(n), STRING; the length is not enforced).
    Text,
    /// SQL BOOLEAN / BOOL.
    Bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Column {
    /// Lower-cased column name.
    pub name: String,
    pub data_type: DataType,
    /// False when declared NOT NULL (or PRIMARY KEY).
    pub nullable: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Schema {
    pub columns: Vec<Column>,
}

impl Schema {
    pub fn new(columns: Vec<Column>) -> Schema {
        Schema { columns }
    }

    /// Position of the column with this name, compared case-insensitively.
    pub fn index_of(&self, name: &str) -> Option<usize> {
        todo!()
    }

    pub fn column_names(&self) -> Vec<String> {
        todo!()
    }
}
