use serde::{Deserialize, Serialize};

use crate::error::{DbError, DbResult};

/// Column types supported by the MVP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DataType {
    /// 64-bit signed integer (SQL INT, INTEGER, BIGINT, SMALLINT).
    Int,
    /// 64-bit IEEE float (SQL DOUBLE, FLOAT, REAL, DECIMAL, NUMERIC).
    Float,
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
        self.resolve(name).ok()
    }

    /// Resolve a column reference. Columns of a join are named `table.col`; a reference may
    /// be `table.col` or a bare `col`, which must then be unambiguous. A qualified reference
    /// also matches a bare column (single-table statements such as `UPDATE t ... WHERE t.id`).
    pub fn resolve(&self, name: &str) -> DbResult<usize> {
        let exact: Vec<usize> = self.matching(|c| c.eq_ignore_ascii_case(name));
        let found = if !exact.is_empty() {
            exact
        } else {
            let (qualified, short) = match name.rsplit_once('.') {
                Some((_, s)) => (true, s),
                None => (false, name),
            };
            self.matching(|c| match c.rsplit_once('.') {
                Some((_, cs)) => !qualified && cs.eq_ignore_ascii_case(short),
                None => c.eq_ignore_ascii_case(short),
            })
        };
        match found[..] {
            [i] => Ok(i),
            [] => Err(DbError::ColumnNotFound(name.to_string())),
            _ => Err(DbError::Syntax(format!("column reference {name} is ambiguous"))),
        }
    }

    fn matching(&self, pred: impl Fn(&str) -> bool) -> Vec<usize> {
        (0..self.columns.len()).filter(|&i| pred(&self.columns[i].name)).collect()
    }

    pub fn column_names(&self) -> Vec<String> {
        self.columns.iter().map(|c| c.name.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(name: &str) -> Column {
        Column {
            name: name.into(),
            data_type: DataType::Int,
            nullable: true,
        }
    }

    #[test]
    fn index_of_is_case_insensitive() {
        let s = Schema::new(vec![col("id"), col("name")]);
        assert_eq!(s.index_of("NAME"), Some(1));
        assert_eq!(s.index_of("id"), Some(0));
        assert_eq!(s.index_of("x"), None);
    }

    #[test]
    fn column_names_in_order() {
        let s = Schema::new(vec![col("a"), col("b")]);
        assert_eq!(s.column_names(), vec!["a".to_string(), "b".to_string()]);
    }
}
