use crate::catalog::Schema;
use crate::error::DbResult;
use crate::executor::operator::Operator;
use crate::executor::row::Row;
use crate::sql::Expr;

/// Evaluates `exprs` against each child row (laid out as `schema`); keeps `rid` and `header`.
pub struct Projection<'a> {
    child: Box<dyn Operator + 'a>,
    exprs: Vec<Expr>,
    schema: &'a Schema,
}

impl<'a> Projection<'a> {
    pub fn new(child: Box<dyn Operator + 'a>, exprs: Vec<Expr>, schema: &'a Schema) -> Projection<'a> {
        todo!()
    }
}

impl Operator for Projection<'_> {
    fn next(&mut self) -> DbResult<Option<Row>> {
        todo!()
    }
}
