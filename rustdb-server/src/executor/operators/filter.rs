use crate::catalog::Schema;
use crate::error::DbResult;
use crate::executor::operator::Operator;
use crate::executor::row::Row;
use crate::sql::Expr;

/// Passes through the child's rows for which `predicate` evaluates to TRUE (`expression::is_true`).
pub struct Filter<'a> {
    child: Box<dyn Operator + 'a>,
    predicate: Expr,
    /// Schema of the child's rows.
    schema: &'a Schema,
}

impl<'a> Filter<'a> {
    pub fn new(child: Box<dyn Operator + 'a>, predicate: Expr, schema: &'a Schema) -> Filter<'a> {
        todo!()
    }
}

impl Operator for Filter<'_> {
    fn next(&mut self) -> DbResult<Option<Row>> {
        todo!()
    }
}
