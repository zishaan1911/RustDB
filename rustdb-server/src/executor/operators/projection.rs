use crate::catalog::Schema;
use crate::error::DbResult;
use crate::executor::expression::eval;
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
        Projection { child, exprs, schema }
    }
}

impl Operator for Projection<'_> {
    fn next(&mut self) -> DbResult<Option<Row>> {
        let Some(row) = self.child.next()? else {
            return Ok(None);
        };
        let values = self
            .exprs
            .iter()
            .map(|e| eval(e, self.schema, &row.values))
            .collect::<DbResult<Vec<_>>>()?;
        Ok(Some(Row { rid: row.rid, header: row.header, values }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Column, DataType};
    use crate::error::DbError;
    use crate::executor::value::Value;
    use crate::sql::BinaryOp;
    use crate::storage::heap::{Rid, TupleHeader};

    struct Mock(std::vec::IntoIter<Row>);

    impl Operator for Mock {
        fn next(&mut self) -> DbResult<Option<Row>> {
            Ok(self.0.next())
        }
    }

    fn schema() -> Schema {
        let col = |name: &str, data_type| Column { name: name.into(), data_type, nullable: true };
        Schema::new(vec![col("a", DataType::Int), col("b", DataType::Text)])
    }

    fn child() -> Box<dyn Operator> {
        let row = Row {
            rid: Some(Rid { page_id: 2, slot_id: 7 }),
            header: Some(TupleHeader { xmin: 4, xmax: 0 }),
            values: vec![Value::Int(10), Value::Text("x".into())],
        };
        Box::new(Mock(vec![row].into_iter()))
    }

    #[test]
    fn evaluates_exprs_and_keeps_rid_and_header() {
        let s = schema();
        let exprs = vec![
            Expr::Column("b".into()),
            Expr::Binary {
                left: Box::new(Expr::Column("a".into())),
                op: BinaryOp::Plus,
                right: Box::new(Expr::Literal(Value::Int(1))),
            },
            Expr::Literal(Value::Null),
        ];
        let mut p = Projection::new(child(), exprs, &s);
        let out = p.next().unwrap().unwrap();
        assert_eq!(out.values, vec![Value::Text("x".into()), Value::Int(11), Value::Null]);
        assert_eq!(out.rid, Some(Rid { page_id: 2, slot_id: 7 }));
        assert_eq!(out.header, Some(TupleHeader { xmin: 4, xmax: 0 }));
        assert_eq!(p.next().unwrap(), None);
    }

    #[test]
    fn unknown_column_errors() {
        let s = schema();
        let mut p = Projection::new(child(), vec![Expr::Column("zzz".into())], &s);
        assert_eq!(p.next(), Err(DbError::ColumnNotFound("zzz".into())));
    }
}
