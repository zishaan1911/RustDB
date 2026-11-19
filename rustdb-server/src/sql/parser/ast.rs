//! RustDB's own small statement tree. `parser.rs` lowers sqlparser's AST into this.
//! All identifiers are lower-cased.

use crate::catalog::{Column, DataType};
use crate::executor::value::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum Statement {
    CreateTable { name: String, columns: Vec<Column>, if_not_exists: bool },
    DropTable { name: String, if_exists: bool },
    /// Single-column ordered index.
    CreateIndex { name: String, table: String, column: String, if_not_exists: bool },
    DropIndex { name: String, if_exists: bool },
    /// `columns: None` means all columns in schema order. Each row is a list of expressions
    /// (literals or constant expressions; they are evaluated with no input row).
    Insert { table: String, columns: Option<Vec<String>>, rows: Vec<Vec<Expr>> },
    Select(Select),
    /// `SET col = expr, ...`; expressions may reference the row's current values.
    Update { table: String, assignments: Vec<(String, Expr)>, filter: Option<Expr> },
    Delete { table: String, filter: Option<Expr> },
    /// `TRAIN MODEL name USING algorithm FROM table FEATURES (a, b) [TARGET y]
    ///  [WHERE expr] [WITH (key = literal, ...)]`. Retraining an existing name replaces it.
    TrainModel {
        name: String,
        algorithm: String,
        table: String,
        features: Vec<String>,
        target: Option<String>,
        filter: Option<Expr>,
        options: Vec<(String, Value)>,
    },
    DropModel { name: String, if_exists: bool },
    /// Reclaim space held by deleted and rolled-back rows.
    Vacuum,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableRef {
    pub name: String,
    /// Lower-cased alias; columns are then qualified by the alias instead of the name.
    pub alias: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinKind {
    Inner,
    Left,
    /// Also used for comma-separated FROM lists.
    Cross,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Join {
    pub kind: JoinKind,
    pub table: TableRef,
    /// `None` only for Cross.
    pub on: Option<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Select {
    pub distinct: bool,
    /// `None` for a table-less SELECT such as `SELECT 1 + 1`.
    pub from: Option<TableRef>,
    /// Joined to `from`, left to right.
    pub joins: Vec<Join>,
    pub projection: Vec<SelectItem>,
    pub filter: Option<Expr>,
    pub group_by: Vec<Expr>,
    pub having: Option<Expr>,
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
    Avg,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SelectItem {
    /// `*`
    Wildcard,
    /// `t.*` (lower-cased table name or alias).
    QualifiedWildcard(String),
    /// `alias` is the lower-cased `AS` name, if given.
    Expr { expr: Expr, alias: Option<String> },
}

/// Built-in scalar functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarFunc {
    /// ABS(num)
    Abs,
    /// ROUND(num) or ROUND(num, digits): Float result for Float input, Int stays Int.
    Round,
    /// LOWER(text), UPPER(text), LENGTH(text) (characters)
    Lower,
    Upper,
    Length,
    /// COALESCE(a, b, ...): first non-NULL argument.
    Coalesce,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Literal(Value),
    /// Lower-cased column name. Qualified references keep the qualifier: `t.col`.
    Column(String),
    Binary { left: Box<Expr>, op: BinaryOp, right: Box<Expr> },
    Not(Box<Expr>),
    /// Unary minus.
    Neg(Box<Expr>),
    IsNull { expr: Box<Expr>, negated: bool },
    /// `expr [NOT] IN (list)`
    InList { expr: Box<Expr>, list: Vec<Expr>, negated: bool },
    /// `expr [NOT] BETWEEN low AND high` (inclusive)
    Between { expr: Box<Expr>, low: Box<Expr>, high: Box<Expr>, negated: bool },
    /// `expr [NOT] LIKE pattern` with `%` and `_` wildcards, case-sensitive, no ESCAPE.
    Like { expr: Box<Expr>, pattern: Box<Expr>, negated: bool },
    /// `CAST(expr AS type)`
    Cast { expr: Box<Expr>, to: DataType },
    Function { func: ScalarFunc, args: Vec<Expr> },
    /// Aggregate call; `arg: None` only for `COUNT(*)`. Evaluated by the aggregate operator,
    /// never by `expression::eval`.
    Aggregate { func: AggFunc, arg: Option<Box<Expr>> },
    /// `PREDICT(model, feature, ...)`: inference with a trained model. Evaluated by the
    /// ML-predict operator, never by `expression::eval`.
    Predict { model: String, args: Vec<Expr> },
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
    /// `||` string concatenation (Text only; NULL propagates).
    Concat,
}
