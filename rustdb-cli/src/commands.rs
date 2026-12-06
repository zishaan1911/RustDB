use crate::formatting::{render, Format};
use crate::repl::Session;
use clap::ValueEnum;
use rustdb_client::{ResultSet, Value};

#[derive(Debug, PartialEq)]
pub enum Meta {
    Quit,
    Help,
    Tables,
    Describe(String),
    Models,
    Timing,
    Format(Format),
    Output(Option<String>),
    Checkpoint,
    Vacuum,
}

pub const HELP: &str = "\\q            quit
\\?            this help
\\dt           list tables
\\d <table>    columns and indexes of a table
\\dm           list models
\\timing       toggle timing of statements
\\format <f>   output format: table, csv or json
\\o [file]     send output to a file (no argument: back to stdout)
\\checkpoint   checkpoint the WAL
\\vacuum       remove dead row versions
BEGIN; COMMIT; ROLLBACK;   explicit transactions";

pub fn parse(line: &str) -> Result<Meta, String> {
    let line = line.trim().trim_end_matches(';').trim_end();
    let mut parts = line.splitn(2, char::is_whitespace);
    let cmd = parts.next().unwrap_or("");
    let arg = parts.next().map(str::trim).filter(|s| !s.is_empty());
    match (cmd, arg) {
        ("\\q", _) => Ok(Meta::Quit),
        ("\\?", _) => Ok(Meta::Help),
        ("\\dt", _) => Ok(Meta::Tables),
        ("\\d", Some(t)) => Ok(Meta::Describe(t.to_string())),
        ("\\d", None) => Err("usage: \\d <table>".into()),
        ("\\dm", _) => Ok(Meta::Models),
        ("\\timing", _) => Ok(Meta::Timing),
        ("\\format", Some(f)) => Format::from_str(f, true)
            .map(Meta::Format)
            .map_err(|_| "format must be table, csv or json".to_string()),
        ("\\format", None) => Err("usage: \\format table|csv|json".into()),
        ("\\o", a) => Ok(Meta::Output(a.map(String::from))),
        ("\\checkpoint", _) => Ok(Meta::Checkpoint),
        ("\\vacuum", _) => Ok(Meta::Vacuum),
        _ => Err(format!("unknown command {cmd} (try \\?)")),
    }
}

fn set(columns: &[&str], rows: Vec<Vec<Value>>) -> ResultSet {
    ResultSet {
        columns: columns.iter().map(|c| c.to_string()).collect(),
        rows,
        rows_affected: 0,
    }
}

/// Runs one meta command; Ok(false) means quit.
pub fn run(meta: Meta, s: &mut Session) -> Result<bool, String> {
    match meta {
        Meta::Quit => return Ok(false),
        Meta::Help => println!("{HELP}"),
        Meta::Tables => {
            let tables = s.client.tables().map_err(|e| e.to_string())?;
            let rows = tables
                .iter()
                .map(|t| {
                    vec![
                        Value::Text(t.name.clone()),
                        Value::Int(t.columns.len() as i64),
                        Value::Int(t.indexes.len() as i64),
                    ]
                })
                .collect();
            s.show(&[set(&["name", "columns", "indexes"], rows)])?;
        }
        Meta::Describe(name) => {
            let tables = s.client.tables().map_err(|e| e.to_string())?;
            let t = tables
                .iter()
                .find(|t| t.name.eq_ignore_ascii_case(&name))
                .ok_or(format!("table {name} not found"))?;
            let cols = t
                .columns
                .iter()
                .map(|c| {
                    vec![
                        Value::Text(c.name.clone()),
                        Value::Text(c.data_type.clone()),
                        Value::Bool(c.nullable),
                    ]
                })
                .collect();
            let mut sets = vec![set(&["column", "type", "nullable"], cols)];
            if !t.indexes.is_empty() {
                let idx = t
                    .indexes
                    .iter()
                    .map(|i| vec![Value::Text(i.name.clone()), Value::Text(i.column.clone())])
                    .collect();
                sets.push(set(&["index", "column"], idx));
            }
            s.show(&sets)?;
        }
        Meta::Models => {
            let models = s.client.models().map_err(|e| e.to_string())?;
            let rows = models
                .iter()
                .map(|m| {
                    vec![
                        Value::Text(m.name.clone()),
                        Value::Text(m.algorithm.clone()),
                        Value::Text(m.table.clone()),
                        Value::Text(m.features.join(", ")),
                        m.target.clone().map_or(Value::Null, Value::Text),
                        Value::Int(m.rows as i64),
                    ]
                })
                .collect();
            s.show(&[set(
                &["name", "algorithm", "table", "features", "target", "rows"],
                rows,
            )])?;
        }
        Meta::Timing => {
            s.timing = !s.timing;
            println!("Timing is {}.", if s.timing { "on" } else { "off" });
        }
        Meta::Format(f) => s.format = f,
        Meta::Output(path) => s.set_output(path.as_deref())?,
        Meta::Checkpoint => {
            if s.client.checkpoint().map_err(|e| e.to_string())? {
                println!("CHECKPOINT");
            } else {
                println!("checkpoint skipped: transactions are active");
            }
        }
        Meta::Vacuum => {
            let n = s.client.vacuum().map_err(|e| e.to_string())?;
            println!("VACUUM, {n} removed");
        }
    }
    Ok(true)
}

/// Shared by meta commands that print result sets.
impl Session<'_> {
    pub fn show(&mut self, sets: &[ResultSet]) -> Result<(), String> {
        let text = render(self.format, sets);
        self.emit(&text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_simple_commands() {
        assert_eq!(parse("\\q"), Ok(Meta::Quit));
        assert_eq!(parse("\\dt;"), Ok(Meta::Tables));
        assert_eq!(parse("\\timing"), Ok(Meta::Timing));
        assert_eq!(parse("\\?"), Ok(Meta::Help));
    }

    #[test]
    fn parses_arguments() {
        assert_eq!(parse("\\d  users"), Ok(Meta::Describe("users".into())));
        assert_eq!(parse("\\format csv"), Ok(Meta::Format(Format::Csv)));
        assert_eq!(parse("\\o out.txt"), Ok(Meta::Output(Some("out.txt".into()))));
        assert_eq!(parse("\\o"), Ok(Meta::Output(None)));
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse("\\d").is_err());
        assert!(parse("\\format xml").is_err());
        assert!(parse("\\nope").is_err());
    }
}
