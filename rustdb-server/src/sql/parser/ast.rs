//! RustDB's own small statement tree. `parser.rs` lowers sqlparser's AST into this.
//! All identifiers are lower-cased.

use crate::catalog::Column;
use crate::executor::value::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    CreateTable { name: String, columns: Vec<Column>, if_not_exists: bool },
    /// `columns: None` means all columns in schema order. Each row is a list of expressions
    /// (literals or constant expressions; they are evaluated with no input row).
    Insert { table: String, columns: Option<Vec<String>>, rows: Vec<Vec<Expr>> },
    /// `from: None` for a table-less SELECT such as `SELECT 1 + 1`.
    Select { from: Option<String>, projection: Vec<SelectItem>, filter: Option<Expr> },
    Delete { table: String, filter: Option<Expr> },
}

#[derive(Debug, Clone, PartialEq)]
pub enum SelectItem {
    /// `*`
    Wildcard,
    /// `alias` is the lower-cased `AS` name, if given.
    Expr { expr: Expr, alias: Option<String> },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Literal(Value),
    /// Lower-cased column name (a `t.col` qualifier is dropped).
    Column(String),
    Binary { left: Box<Expr>, op: BinaryOp, right: Box<Expr> },
    Not(Box<Expr>),
    /// Unary minus.
    Neg(Box<Expr>),
    IsNull { expr: Box<Expr>, negated: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    And,
    Or,
    Plus,
    Minus,
    Multiply,
    Divide,
    Modulo,
}
