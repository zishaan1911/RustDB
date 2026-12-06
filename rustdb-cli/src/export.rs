use rustdb_client::{ResultSet, Value};

/// RFC 4180 CSV: header row, fields quoted when they hold `,`, `"` or a line break; NULL is empty.
pub fn to_csv(rs: &ResultSet) -> String {
    let mut lines = vec![rs.columns.iter().map(|c| csv_field(c)).collect::<Vec<_>>().join(",")];
    for row in &rs.rows {
        let fields: Vec<String> = row
            .iter()
            .map(|v| match v {
                Value::Null => String::new(),
                v => csv_field(&v.to_string()),
            })
            .collect();
        lines.push(fields.join(","));
    }
    lines.join("\n")
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// A JSON array of row objects (column order kept); a write becomes `{"rows_affected":n}`.
pub fn to_json(rs: &ResultSet) -> String {
    if rs.columns.is_empty() {
        return format!("{{\"rows_affected\":{}}}", rs.rows_affected);
    }
    let objects: Vec<String> = rs
        .rows
        .iter()
        .map(|row| {
            let fields: Vec<String> = rs
                .columns
                .iter()
                .zip(row)
                .map(|(c, v)| format!("{}:{}", json_str(c), json_value(v)))
                .collect();
            format!("{{{}}}", fields.join(","))
        })
        .collect();
    format!("[{}]", objects.join(","))
}

fn json_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

fn json_value(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Int(i) => i.to_string(),
        // NaN / infinity have no JSON form.
        Value::Float(f) => serde_json::Number::from_f64(*f)
            .map(|n| n.to_string())
            .unwrap_or_else(|| "null".into()),
        Value::Text(s) => json_str(s),
        Value::Bool(b) => b.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> ResultSet {
        ResultSet {
            columns: vec!["id".into(), "note".into()],
            rows: vec![
                vec![Value::Int(1), Value::Text("a,b".into())],
                vec![Value::Int(2), Value::Text("say \"hi\"".into())],
                vec![Value::Null, Value::Bool(true)],
            ],
            rows_affected: 0,
        }
    }

    #[test]
    fn csv_quotes_and_nulls() {
        assert_eq!(
            to_csv(&sample()),
            "id,note\n1,\"a,b\"\n2,\"say \"\"hi\"\"\"\n,true"
        );
    }

    #[test]
    fn json_objects() {
        assert_eq!(
            to_json(&sample()),
            "[{\"id\":1,\"note\":\"a,b\"},{\"id\":2,\"note\":\"say \\\"hi\\\"\"},{\"id\":null,\"note\":true}]"
        );
    }

    #[test]
    fn json_float_and_write() {
        let rs = ResultSet {
            columns: vec!["x".into()],
            rows: vec![vec![Value::Float(1.5)]],
            rows_affected: 0,
        };
        assert_eq!(to_json(&rs), "[{\"x\":1.5}]");
        let w = ResultSet {
            columns: vec![],
            rows: vec![],
            rows_affected: 2,
        };
        assert_eq!(to_json(&w), "{\"rows_affected\":2}");
    }
}
