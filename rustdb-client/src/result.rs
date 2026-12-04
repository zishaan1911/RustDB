use crate::types::Value;
use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct ResultSet {
    #[serde(default)]
    pub columns: Vec<String>,
    #[serde(default)]
    pub rows: Vec<Vec<Value>>,
    #[serde(default)]
    pub rows_affected: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_result_set() {
        let rs: ResultSet =
            serde_json::from_str(r#"{"columns":["a"],"rows":[[1],[null]],"rows_affected":0}"#).unwrap();
        assert_eq!(rs.columns, vec!["a"]);
        assert_eq!(rs.rows, vec![vec![Value::Int(1)], vec![Value::Null]]);
    }
}
