use crate::export;
use clap::ValueEnum;
use rustdb_client::{ResultSet, Value};

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
pub enum Format {
    Table,
    Csv,
    Json,
}

/// Renders every result set in the chosen format (no trailing newline).
pub fn render(format: Format, results: &[ResultSet]) -> String {
    let parts: Vec<String> = match format {
        Format::Table => results.iter().map(format_table).collect(),
        Format::Csv => results
            .iter()
            .filter(|r| !r.columns.is_empty())
            .map(export::to_csv)
            .collect(),
        Format::Json => results.iter().map(export::to_json).collect(),
    };
    parts.join(if format == Format::Table { "\n\n" } else { "\n" })
}

/// psql-like aligned table; writes (no columns) become an "OK" line.
pub fn format_table(rs: &ResultSet) -> String {
    if rs.columns.is_empty() {
        return format!("OK, {} rows affected", rs.rows_affected);
    }
    let cells: Vec<Vec<String>> = rs
        .rows
        .iter()
        .map(|r| r.iter().map(|v| v.to_string()).collect())
        .collect();
    // Width is counted in chars, not bytes, so unicode text still lines up.
    let mut widths: Vec<usize> = rs.columns.iter().map(|c| c.chars().count()).collect();
    for row in &cells {
        for (i, c) in row.iter().enumerate() {
            if let Some(w) = widths.get_mut(i) {
                *w = (*w).max(c.chars().count());
            }
        }
    }
    let mut lines = vec![join_line(&rs.columns, &widths, &vec![false; widths.len()])];
    lines.push(
        widths
            .iter()
            .map(|w| "-".repeat(*w))
            .collect::<Vec<_>>()
            .join("-+-"),
    );
    for (row, cell_row) in rs.rows.iter().zip(&cells) {
        let right: Vec<bool> = row
            .iter()
            .map(|v| matches!(v, Value::Int(_) | Value::Float(_)))
            .collect();
        lines.push(join_line(cell_row, &widths, &right));
    }
    lines.push(format!("({} rows)", rs.rows.len()));
    lines.join("\n")
}

fn join_line(cells: &[String], widths: &[usize], right: &[bool]) -> String {
    let padded: Vec<String> = cells
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let pad = widths[i].saturating_sub(c.chars().count());
            if right.get(i).copied().unwrap_or(false) {
                format!("{}{}", " ".repeat(pad), c)
            } else {
                format!("{}{}", c, " ".repeat(pad))
            }
        })
        .collect();
    padded.join(" | ").trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rs(columns: &[&str], rows: Vec<Vec<Value>>) -> ResultSet {
        ResultSet {
            columns: columns.iter().map(|c| c.to_string()).collect(),
            rows,
            rows_affected: 0,
        }
    }

    #[test]
    fn aligns_numbers_right_and_prints_null() {
        let r = rs(
            &["id", "name"],
            vec![
                vec![Value::Int(1), Value::Text("alice".into())],
                vec![Value::Int(100), Value::Null],
            ],
        );
        assert_eq!(
            format_table(&r),
            "id  | name\n----+------\n  1 | alice\n100 | NULL\n(2 rows)"
        );
    }

    #[test]
    fn width_counts_chars() {
        let r = rs(
            &["n", "v"],
            vec![
                vec![Value::Text("héllo".into()), Value::Int(1)],
                vec![Value::Text("a".into()), Value::Int(22)],
            ],
        );
        let out = format_table(&r);
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[1], "------+---");
        assert_eq!(lines[2], "héllo |  1");
        assert_eq!(lines[3], "a     | 22");
    }

    #[test]
    fn write_result_prints_ok() {
        let r = ResultSet {
            columns: vec![],
            rows: vec![],
            rows_affected: 3,
        };
        assert_eq!(format_table(&r), "OK, 3 rows affected");
    }
}
