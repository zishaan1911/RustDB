use crate::commands;
use crate::completion::SqlHelper;
use crate::formatting::{render, Format};
use rustdb_client::{Client, Transaction};
use rustyline::error::ReadlineError;
use rustyline::history::DefaultHistory;
use rustyline::{Config, Editor};
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::time::Instant;

pub struct Session<'a> {
    pub client: &'a Client,
    pub tx: Option<Transaction<'a>>,
    pub format: Format,
    pub timing: bool,
    /// None means stdout.
    pub out: Option<File>,
}

impl<'a> Session<'a> {
    pub fn new(client: &'a Client, format: Format, out: Option<File>) -> Self {
        Session {
            client,
            tx: None,
            format,
            timing: false,
            out,
        }
    }

    pub fn emit(&mut self, text: &str) -> Result<(), String> {
        match &mut self.out {
            Some(f) => writeln!(f, "{text}").map_err(|e| e.to_string()),
            None => {
                println!("{text}");
                Ok(())
            }
        }
    }

    pub fn set_output(&mut self, path: Option<&str>) -> Result<(), String> {
        self.out = match path {
            Some(p) => Some(File::create(p).map_err(|e| format!("{p}: {e}"))?),
            None => None,
        };
        Ok(())
    }

    fn table_names(&self) -> Vec<String> {
        self.client
            .tables()
            .map(|t| t.into_iter().map(|t| t.name).collect())
            .unwrap_or_default()
    }

    /// Runs SQL; a lone BEGIN/COMMIT/ROLLBACK drives the client's transaction API.
    pub fn run_sql(&mut self, sql: &str) -> Result<(), String> {
        let start = Instant::now();
        let word = sql.trim().trim_end_matches(';').trim();
        if word.eq_ignore_ascii_case("begin") {
            if self.tx.is_some() {
                return Err("a transaction is already open".into());
            }
            self.tx = Some(self.client.begin().map_err(|e| e.to_string())?);
            println!("BEGIN");
            return Ok(());
        }
        if word.eq_ignore_ascii_case("commit") || word.eq_ignore_ascii_case("rollback") {
            let tx = self.tx.take().ok_or("no transaction is open")?;
            if word.eq_ignore_ascii_case("commit") {
                tx.commit().map_err(|e| e.to_string())?;
                println!("COMMIT");
            } else {
                tx.rollback().map_err(|e| e.to_string())?;
                println!("ROLLBACK");
            }
            return Ok(());
        }
        let res = match &self.tx {
            Some(tx) => tx.query(sql),
            None => self.client.query(sql),
        };
        let results = match res {
            Ok(r) => r,
            Err(e) => {
                let mut msg = e.to_string();
                // The server discards a transaction whose statement failed.
                if self.tx.take().is_some() {
                    msg.push_str("\ntransaction rolled back");
                }
                return Err(msg);
            }
        };
        let text = render(self.format, &results);
        if !text.is_empty() {
            self.emit(&text)?;
        }
        if self.timing {
            println!("Time: {:.3} ms", start.elapsed().as_secs_f64() * 1000.0);
        }
        Ok(())
    }
}

/// True when the buffer ends with `;` outside quotes and comments.
pub fn is_complete(buf: &str) -> bool {
    let mut quote: Option<char> = None;
    let mut ended = false;
    let mut chars = buf.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                    ended = false;
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    ended = false;
                }
                '-' if chars.peek() == Some(&'-') => {
                    for n in chars.by_ref() {
                        if n == '\n' {
                            break;
                        }
                    }
                }
                ';' => ended = true,
                c if c.is_whitespace() => {}
                _ => ended = false,
            },
        }
    }
    quote.is_none() && ended
}

fn history_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    Some(PathBuf::from(home).join(".rustdb_history"))
}

pub fn run(s: &mut Session) -> Result<(), String> {
    let config = Config::builder().auto_add_history(false).build();
    let mut rl: Editor<SqlHelper, DefaultHistory> =
        Editor::with_config(config).map_err(|e| e.to_string())?;
    rl.set_helper(Some(SqlHelper {
        tables: s.table_names(),
    }));
    let history = history_path();
    if let Some(p) = &history {
        let _ = rl.load_history(p); // best effort: absent on first run
    }
    println!("RustDB shell. Type \\? for help, \\q to quit.");
    let mut buf = String::new();
    loop {
        let prompt = if !buf.is_empty() {
            "...> "
        } else if s.tx.is_some() {
            "rustdb*> "
        } else {
            "rustdb=> "
        };
        match rl.readline(prompt) {
            Ok(line) => {
                if buf.is_empty() && line.trim().is_empty() {
                    continue;
                }
                if buf.is_empty() && line.trim_start().starts_with('\\') {
                    let _ = rl.add_history_entry(line.trim());
                    match commands::parse(&line).and_then(|m| commands::run(m, s)) {
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(e) => eprintln!("ERROR: {e}"),
                    }
                    continue;
                }
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(&line);
                if !is_complete(&buf) {
                    continue;
                }
                let sql = std::mem::take(&mut buf);
                let _ = rl.add_history_entry(sql.trim());
                if let Err(e) = s.run_sql(&sql) {
                    eprintln!("ERROR: {e}");
                }
                let lower = sql.to_ascii_lowercase();
                if lower.contains("create") || lower.contains("drop") {
                    let names = s.table_names();
                    if let Some(h) = rl.helper_mut() {
                        h.tables = names;
                    }
                }
            }
            Err(ReadlineError::Interrupted) => buf.clear(),
            Err(ReadlineError::Eof) => break,
            Err(e) => return Err(e.to_string()),
        }
    }
    if let Some(p) = &history {
        let _ = rl.save_history(p);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_needs_trailing_semicolon() {
        assert!(is_complete("select 1;"));
        assert!(is_complete("select 1;  \n"));
        assert!(!is_complete("select 1"));
        assert!(!is_complete(""));
    }

    #[test]
    fn semicolon_in_quotes_does_not_end() {
        assert!(!is_complete("select ';'"));
        assert!(!is_complete("select 'a;"));
        assert!(is_complete("select 'a;b';"));
        assert!(!is_complete("select \"x;\" "));
        assert!(is_complete("select 'it''s;';"));
    }

    #[test]
    fn comments_are_ignored() {
        assert!(is_complete("select 1; -- done"));
        assert!(!is_complete("select 1 -- not yet;"));
    }
}
