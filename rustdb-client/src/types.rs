use serde::{Deserialize, Deserializer};
use std::collections::HashMap;
use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
    Bool(bool),
}

impl<'de> Deserialize<'de> for Value {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Value, D::Error> {
        use serde::de::Error;
        match serde_json::Value::deserialize(d)? {
            serde_json::Value::Null => Ok(Value::Null),
            serde_json::Value::Bool(b) => Ok(Value::Bool(b)),
            serde_json::Value::String(s) => Ok(Value::Text(s)),
            serde_json::Value::Number(n) => match n.as_i64() {
                Some(i) => Ok(Value::Int(i)),
                None => n.as_f64().map(Value::Float).ok_or_else(|| D::Error::custom("bad number")),
            },
            other => Err(D::Error::custom(format!("unsupported value: {other}"))),
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => f.write_str("NULL"),
            Value::Int(i) => write!(f, "{i}"),
            Value::Float(x) => write!(f, "{x}"),
            Value::Text(s) => f.write_str(s),
            Value::Bool(b) => write!(f, "{b}"),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ColumnInfo {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IndexInfo {
    pub name: String,
    pub column: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TableInfo {
    pub name: String,
    pub columns: Vec<ColumnInfo>,
    #[serde(default)]
    pub indexes: Vec<IndexInfo>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ModelInfo {
    pub name: String,
    pub algorithm: String,
    pub table: String,
    pub features: Vec<String>,
    pub target: Option<String>,
    pub rows: u64,
    #[serde(default)]
    pub metrics: HashMap<String, f64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn deserializes_every_type() {
        assert_eq!(v("null"), Value::Null);
        assert_eq!(v("7"), Value::Int(7));
        assert_eq!(v("-3"), Value::Int(-3));
        assert_eq!(v("1.5"), Value::Float(1.5));
        assert_eq!(v("2.0"), Value::Float(2.0));
        assert_eq!(v("\"hi\""), Value::Text("hi".into()));
        assert_eq!(v("true"), Value::Bool(true));
        assert!(serde_json::from_str::<Value>("[1]").is_err());
    }

    #[test]
    fn display() {
        assert_eq!(Value::Null.to_string(), "NULL");
        assert_eq!(Value::Int(4).to_string(), "4");
        assert_eq!(Value::Text("x".into()).to_string(), "x");
        assert_eq!(Value::Bool(false).to_string(), "false");
    }

    #[test]
    fn table_info_shape() {
        let t: TableInfo = serde_json::from_str(
            r#"{"name":"t","columns":[{"name":"id","data_type":"Int","nullable":false}],"indexes":[{"name":"t_id","column":"id"}]}"#,
        )
        .unwrap();
        assert_eq!(t.columns[0].data_type, "Int");
        assert_eq!(t.indexes[0].column, "id");
    }
}
