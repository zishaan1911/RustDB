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
    Select(Select),
    /// `SET col = expr, ...`; expressions may reference the row's current values.
    Update { table: String, assignments: Vec<(String, Expr)>, filter: Option<Expr> },
    Delete { table: String, filter: Option<Expr> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Select {
    /// `None` for a table-less SELECT such as `SELECT 1 + 1`.
    pub from: Option<String>,
    pub projection: Vec<SelectItem>,
    pub filter: Option<Expr>,
    pub group_by: Vec<Expr>,
    /// An integer literal key (`ORDER BY 2`) is a 1-based output column position.
    pub order_by: Vec<OrderBy>,
    pub limit: Option<u64>,
    pub offset: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OrderBy {
    pub expr: Expr,
    pub asc: bool,
    /// `None` = SQL default: NULLs last when ascending, first when descending.
    pub nulls_first: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggFunc {
    Count,
    Sum,
    Min,
    Max,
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
    /// Aggregate call; `arg: None` only for `COUNT(*)`. Evaluated by the aggregate operator,
    /// never by `expression::eval`.
    Aggregate { func: AggFunc, arg: Option<Box<Expr>> },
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
