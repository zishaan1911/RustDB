use std::sync::Arc;

use crate::catalog::Schema;
use crate::error::DbResult;
use crate::executor::expression::eval;
use crate::executor::operator::Operator;
use crate::executor::row::Row;
use crate::ml::inference::predict;
use crate::ml::Model;
use crate::sql::Expr;

/// Appends one `PREDICT` result per entry in `preds` to each child row; keeps `rid` and `header`.
pub struct MlPredict<'a> {
    child: Box<dyn Operator + 'a>,
    preds: Vec<(Arc<Model>, Vec<Expr>)>,
    schema: &'a Schema,
}

impl<'a> MlPredict<'a> {
    pub fn new(child: Box<dyn Operator + 'a>, preds: Vec<(Arc<Model>, Vec<Expr>)>, schema: &'a Schema) -> Self {
        MlPredict { child, preds, schema }
    }
}

impl Operator for MlPredict<'_> {
    fn next(&mut self) -> DbResult<Option<Row>> {
        let Some(mut row) = self.child.next()? else {
            return Ok(None);
        };
        for (model, args) in &self.preds {
            let x = args
                .iter()
                .map(|e| eval(e, self.schema, &row.values))
                .collect::<DbResult<Vec<_>>>()?;
            let out = predict(model, &x)?;
            row.values.push(out);
        }
        Ok(Some(row))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Column, DataType};
    use crate::error::DbError;
    use crate::executor::value::Value;
    use crate::ml::algorithms::linear_regression::LinearModel;
    use crate::storage::heap::Rid;

    struct Mock(std::vec::IntoIter<Row>);

    impl Operator for Mock {
        fn next(&mut self) -> DbResult<Option<Row>> {
            Ok(self.0.next())
        }
    }

    fn schema() -> Schema {
        Schema::new(vec![Column { name: "a".into(), data_type: DataType::Int, nullable: true }])
    }

    fn child(values: Vec<Value>) -> Box<dyn Operator> {
        let row = Row { rid: Some(Rid { page_id: 1, slot_id: 2 }), header: None, values };
        Box::new(Mock(vec![row].into_iter()))
    }

    fn model() -> Arc<Model> {
        Arc::new(Model::Linear(LinearModel { weights: vec![2.0], intercept: 1.0 }))
    }

    #[test]
    fn appends_predictions_in_order_and_keeps_rid() {
        let s = schema();
        let col = || vec![Expr::Column("a".into())];
        let mut op = MlPredict::new(child(vec![Value::Int(3)]), vec![(model(), col()), (model(), vec![Expr::Literal(Value::Int(0))])], &s);
        let out = op.next().unwrap().unwrap();
        assert_eq!(out.values, vec![Value::Int(3), Value::Float(7.0), Value::Float(1.0)]);
        assert_eq!(out.rid, Some(Rid { page_id: 1, slot_id: 2 }));
        assert_eq!(op.next().unwrap(), None);
    }

    #[test]
    fn null_argument_gives_null_and_arity_errors() {
        let s = schema();
        let mut op = MlPredict::new(child(vec![Value::Null]), vec![(model(), vec![Expr::Column("a".into())])], &s);
        assert_eq!(op.next().unwrap().unwrap().values, vec![Value::Null, Value::Null]);
        let mut bad = MlPredict::new(child(vec![Value::Int(1)]), vec![(model(), vec![])], &s);
        assert!(matches!(bad.next(), Err(DbError::TypeMismatch(_))));
    }
}
