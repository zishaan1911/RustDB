//! Expression evaluation with SQL three-valued logic.

use crate::catalog::Schema;
use crate::error::DbResult;
use crate::executor::value::Value;
use crate::sql::Expr;

/// Evaluate `expr` against `row` (laid out as `schema`; pass an empty schema and row for
/// constant expressions).
///
/// - Column: `DbError::ColumnNotFound` if not in `schema`.
/// - Comparisons (= <> < <= > >=): both sides the same type (Int/Text/Bool; Text compares
///   lexically, false < true), else `DbError::TypeMismatch`. NULL on either side -> NULL.
/// - AND/OR/NOT: operands must be Bool or NULL (else TypeMismatch); Kleene logic
///   (FALSE AND NULL = FALSE, TRUE OR NULL = TRUE, otherwise NULL propagates).
/// - + - * / %: Int only (else TypeMismatch); NULL propagates; checked arithmetic, overflow
///   is TypeMismatch("integer overflow"); division or modulo by zero is TypeMismatch("division by zero").
/// - Neg: Int only, checked. IsNull: never NULL itself.
pub fn eval(expr: &Expr, schema: &Schema, row: &[Value]) -> DbResult<Value> {
    todo!()
}

/// WHERE semantics: only `Bool(true)` passes; NULL and false do not.
pub fn is_true(v: &Value) -> bool {
    todo!()
}

/// Output column name for a projected expression with no alias: the column name for
/// `Expr::Column`, otherwise `"?column?"`.
pub fn display_name(expr: &Expr) -> String {
    todo!()
}
