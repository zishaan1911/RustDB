use crate::catalog::Schema;
use crate::error::DbResult;
use crate::executor::expression::{eval, is_true};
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
        Filter { child, predicate, schema }
    }
}

impl Operator for Filter<'_> {
    fn next(&mut self) -> DbResult<Option<Row>> {
        while let Some(row) = self.child.next()? {
            if is_true(&eval(&self.predicate, self.schema, &row.values)?) {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Column, DataType};
    use crate::error::DbError;
    use crate::executor::value::Value;
    use crate::sql::BinaryOp;

    struct Mock(std::vec::IntoIter<Row>);

    impl Operator for Mock {
        fn next(&mut self) -> DbResult<Option<Row>> {
            Ok(self.0.next())
        }
    }

    fn schema() -> Schema {
        Schema::new(vec![Column { name: "n".into(), data_type: DataType::Int, nullable: true }])
    }

    fn rows(vals: Vec<Value>) -> Box<dyn Operator> {
        let rows: Vec<Row> = vals.into_iter().map(|v| Row { rid: None, header: None, values: vec![v] }).collect();
        Box::new(Mock(rows.into_iter()))
    }

    fn gt(n: i64) -> Expr {
        Expr::Binary {
            left: Box::new(Expr::Column("n".into())),
            op: BinaryOp::Gt,
            right: Box::new(Expr::Literal(Value::Int(n))),
        }
    }

    #[test]
    fn keeps_only_true_rows() {
        let s = schema();
        let child = rows(vec![Value::Int(1), Value::Null, Value::Int(5), Value::Int(3)]);
        let mut f = Filter::new(child, gt(2), &s);
        assert_eq!(f.next().unwrap().unwrap().values, vec![Value::Int(5)]);
        assert_eq!(f.next().unwrap().unwrap().values, vec![Value::Int(3)]);
        assert_eq!(f.next().unwrap(), None);
    }

    #[test]
    fn propagates_eval_errors() {
        let s = schema();
        let mut f = Filter::new(rows(vec![Value::Int(1)]), Expr::Column("zzz".into()), &s);
        assert_eq!(f.next(), Err(DbError::ColumnNotFound("zzz".into())));
    }
}
