use rustyline::completion::{Completer, Pair};
use rustyline::highlight::Highlighter;
use rustyline::hint::Hinter;
use rustyline::validate::Validator;
use rustyline::{Context, Helper};

const KEYWORDS: &[&str] = &[
    "ALTER", "AND", "AS", "ASC", "AVG", "BETWEEN", "BOOL", "BY", "CAST", "COALESCE", "COUNT",
    "CREATE", "CROSS", "DECISION_TREE", "DELETE", "DESC", "DISTINCT", "DROP", "EXISTS", "FALSE",
    "FEATURES", "FIRST", "FLOAT", "FROM", "GROUP", "HAVING", "IF", "IN", "INDEX", "INNER",
    "INSERT", "INT", "INTO", "IS", "JOIN", "KMEANS", "LAST", "LEFT", "LIKE", "LIMIT",
    "LINEAR_REGRESSION", "LOGISTIC_REGRESSION", "MAX", "MIN", "MODEL", "NOT", "NULL", "NULLS",
    "OFFSET", "ON", "OR", "ORDER", "PREDICT", "SELECT", "SET", "SUM", "TABLE", "TARGET", "TEXT",
    "TRAIN", "TRUE", "UPDATE", "USING", "VACUUM", "VALUES", "WHERE", "WITH",
];

/// Keywords (upper-case) and table names whose prefix matches `word`, ignoring case.
pub fn candidates(word: &str, tables: &[String]) -> Vec<String> {
    if word.is_empty() {
        return Vec::new();
    }
    let upper = word.to_ascii_uppercase();
    let lower = word.to_lowercase();
    let mut out: Vec<String> = KEYWORDS
        .iter()
        .filter(|k| k.starts_with(&upper))
        .map(|k| k.to_string())
        .collect();
    out.extend(
        tables
            .iter()
            .filter(|t| t.to_lowercase().starts_with(&lower))
            .cloned(),
    );
    out
}

#[derive(Default)]
pub struct SqlHelper {
    pub tables: Vec<String>,
}

impl Completer for SqlHelper {
    type Candidate = Pair;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        _ctx: &Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        let before = &line.as_bytes()[..pos];
        let len = before
            .iter()
            .rev()
            .take_while(|b| b.is_ascii_alphanumeric() || **b == b'_')
            .count();
        let start = pos - len;
        let pairs = candidates(&line[start..pos], &self.tables)
            .into_iter()
            .map(|c| Pair {
                display: c.clone(),
                replacement: c,
            })
            .collect();
        Ok((start, pairs))
    }
}

impl Hinter for SqlHelper {
    type Hint = String;
}
impl Highlighter for SqlHelper {}
impl Validator for SqlHelper {}
impl Helper for SqlHelper {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keywords_are_uppercase_and_case_insensitive() {
        assert_eq!(candidates("sel", &[]), vec!["SELECT"]);
        assert!(candidates("Or", &[]).contains(&"ORDER".to_string()));
        assert!(candidates("", &[]).is_empty());
    }

    #[test]
    fn includes_matching_tables() {
        let tables = vec!["users".to_string(), "orders".to_string()];
        let c = candidates("us", &tables);
        assert!(c.contains(&"users".to_string()));
        assert!(c.contains(&"USING".to_string()));
        assert!(!c.contains(&"orders".to_string()));
    }
}
