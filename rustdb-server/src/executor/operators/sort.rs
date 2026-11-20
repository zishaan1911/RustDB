use std::cmp::Ordering;

use crate::catalog::Schema;
use crate::error::{DbError, DbResult};
use crate::executor::expression::eval;
use crate::executor::operator::Operator;
use crate::executor::row::Row;
use crate::executor::value::Value;
use crate::sql::OrderBy;

/// Total order for two non-NULL values of the same type: Int and Float numerically (they mix;
/// floats use `total_cmp`), Text by bytes, false < true. `DbError::TypeMismatch` for other
/// type pairs. NULLs are the caller's job
/// (`Sort` places them per `OrderBy::nulls_first`; MIN/MAX skip them).
pub fn compare(a: &Value, b: &Value) -> DbResult<Ordering> {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => Ok(x.cmp(y)),
        (Value::Float(x), Value::Float(y)) => Ok(x.total_cmp(y)),
        (Value::Int(x), Value::Float(y)) => Ok((*x as f64).total_cmp(y)),
        (Value::Float(x), Value::Int(y)) => Ok(x.total_cmp(&(*y as f64))),
        (Value::Text(x), Value::Text(y)) => Ok(x.as_bytes().cmp(y.as_bytes())),
        (Value::Bool(x), Value::Bool(y)) => Ok(x.cmp(y)),
        _ => Err(DbError::TypeMismatch(format!("cannot compare {a:?} with {b:?}"))),
    }
}

/// Materialises the child, then yields its rows ordered by `keys` (evaluated against each row
/// laid out as `schema`). Stable: ties keep input order. The first comparison or evaluation
/// error is returned from `next`.
pub struct Sort<'a> {
    child: Box<dyn Operator + 'a>,
    keys: Vec<OrderBy>,
    schema: &'a Schema,
    sorted: Option<std::vec::IntoIter<Row>>,
}

impl<'a> Sort<'a> {
    pub fn new(child: Box<dyn Operator + 'a>, keys: Vec<OrderBy>, schema: &'a Schema) -> Sort<'a> {
        Sort { child, keys, schema, sorted: None }
    }

    fn materialise(&mut self) -> DbResult<std::vec::IntoIter<Row>> {
        // Keys are evaluated once per row, not once per comparison.
        let mut rows: Vec<(Vec<Value>, Row)> = Vec::new();
        while let Some(row) = self.child.next()? {
            let key = self
                .keys
                .iter()
                .map(|k| eval(&k.expr, self.schema, &row.values))
                .collect::<DbResult<Vec<_>>>()?;
            rows.push((key, row));
        }
        let mut err: Option<DbError> = None;
        rows.sort_by(|(ka, _), (kb, _)| {
            if err.is_some() {
                return Ordering::Equal;
            }
            for (i, k) in self.keys.iter().enumerate() {
                let ord = match (&ka[i], &kb[i]) {
                    (Value::Null, Value::Null) => Ordering::Equal,
                    (Value::Null, _) => null_order(k),
                    (_, Value::Null) => null_order(k).reverse(),
                    (a, b) => match compare(a, b) {
                        Ok(o) if k.asc => o,
                        Ok(o) => o.reverse(),
                        Err(e) => {
                            err = Some(e);
                            return Ordering::Equal;
                        }
                    },
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            Ordering::Equal
        });
        match err {
            Some(e) => Err(e),
            None => Ok(rows.into_iter().map(|(_, r)| r).collect::<Vec<_>>().into_iter()),
        }
    }
}

/// Ordering of a NULL relative to a non-NULL value under `k` (Less = NULL first).
fn null_order(k: &OrderBy) -> Ordering {
    if k.nulls_first.unwrap_or(!k.asc) {
        Ordering::Less
    } else {
        Ordering::Greater
    }
}

impl Operator for Sort<'_> {
    fn next(&mut self) -> DbResult<Option<Row>> {
        if self.sorted.is_none() {
            self.sorted = Some(self.materialise()?);
        }
        Ok(self.sorted.as_mut().and_then(|it| it.next()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Column, DataType};
    use crate::sql::Expr;

    struct Mock(std::vec::IntoIter<Row>);

    impl Operator for Mock {
        fn next(&mut self) -> DbResult<Option<Row>> {
            Ok(self.0.next())
        }
    }

    fn schema() -> Schema {
        Schema::new(vec![
            Column { name: "a".into(), data_type: DataType::Int, nullable: true },
            Column { name: "b".into(), data_type: DataType::Int, nullable: true },
        ])
    }

    fn rows(vals: Vec<Vec<Value>>) -> Box<dyn Operator> {
        let rows: Vec<Row> = vals.into_iter().map(|values| Row { rid: None, header: None, values }).collect();
        Box::new(Mock(rows.into_iter()))
    }

    fn key(col: &str, asc: bool, nulls_first: Option<bool>) -> OrderBy {
        OrderBy { expr: Expr::Column(col.into()), asc, nulls_first }
    }

    fn ints(v: &[Option<i64>]) -> Vec<Vec<Value>> {
        v.iter().map(|x| vec![x.map_or(Value::Null, Value::Int), Value::Int(0)]).collect()
    }

    fn drain(s: &mut Sort) -> Vec<Vec<Value>> {
        let mut out = vec![];
        while let Some(r) = s.next().unwrap() {
            out.push(r.values);
        }
        out
    }

    fn firsts(out: Vec<Vec<Value>>) -> Vec<Value> {
        out.into_iter().map(|mut r| r.remove(0)).collect()
    }

    #[test]
    fn compare_same_types() {
        assert_eq!(compare(&Value::Int(1), &Value::Int(2)), Ok(Ordering::Less));
        assert_eq!(compare(&Value::Int(-5), &Value::Int(-9)), Ok(Ordering::Greater));
        assert_eq!(compare(&Value::Text("a".into()), &Value::Text("b".into())), Ok(Ordering::Less));
        assert_eq!(compare(&Value::Text("B".into()), &Value::Text("a".into())), Ok(Ordering::Less));
        assert_eq!(compare(&Value::Bool(false), &Value::Bool(true)), Ok(Ordering::Less));
        assert_eq!(compare(&Value::Bool(true), &Value::Bool(true)), Ok(Ordering::Equal));
    }

    #[test]
    fn compare_floats() {
        assert_eq!(compare(&Value::Float(1.5), &Value::Float(2.5)), Ok(Ordering::Less));
        assert_eq!(compare(&Value::Int(2), &Value::Float(1.5)), Ok(Ordering::Greater));
        assert_eq!(compare(&Value::Float(2.0), &Value::Int(2)), Ok(Ordering::Equal));
        assert_eq!(compare(&Value::Float(f64::NAN), &Value::Float(1.0)), Ok(Ordering::Greater));
    }

    #[test]
    fn compare_across_types_errors() {
        assert!(matches!(compare(&Value::Int(1), &Value::Text("1".into())), Err(DbError::TypeMismatch(_))));
        assert!(matches!(compare(&Value::Bool(true), &Value::Int(1)), Err(DbError::TypeMismatch(_))));
    }

    #[test]
    fn asc_and_desc() {
        let s = schema();
        let data = ints(&[Some(3), Some(1), Some(2)]);
        let mut asc = Sort::new(rows(data.clone()), vec![key("a", true, None)], &s);
        assert_eq!(firsts(drain(&mut asc)), vec![Value::Int(1), Value::Int(2), Value::Int(3)]);
        let mut desc = Sort::new(rows(data), vec![key("a", false, None)], &s);
        assert_eq!(firsts(drain(&mut desc)), vec![Value::Int(3), Value::Int(2), Value::Int(1)]);
    }

    #[test]
    fn null_defaults() {
        let s = schema();
        let data = ints(&[Some(2), None, Some(1)]);
        let mut asc = Sort::new(rows(data.clone()), vec![key("a", true, None)], &s);
        assert_eq!(firsts(drain(&mut asc)), vec![Value::Int(1), Value::Int(2), Value::Null]);
        let mut desc = Sort::new(rows(data), vec![key("a", false, None)], &s);
        assert_eq!(firsts(drain(&mut desc)), vec![Value::Null, Value::Int(2), Value::Int(1)]);
    }

    #[test]
    fn explicit_null_placement() {
        let s = schema();
        let data = ints(&[Some(2), None, Some(1), None]);
        let mut first = Sort::new(rows(data.clone()), vec![key("a", true, Some(true))], &s);
        assert_eq!(
            firsts(drain(&mut first)),
            vec![Value::Null, Value::Null, Value::Int(1), Value::Int(2)]
        );
        let mut last = Sort::new(rows(data), vec![key("a", false, Some(false))], &s);
        assert_eq!(
            firsts(drain(&mut last)),
            vec![Value::Int(2), Value::Int(1), Value::Null, Value::Null]
        );
    }

    #[test]
    fn multi_key() {
        let s = schema();
        let data = vec![
            vec![Value::Int(1), Value::Int(1)],
            vec![Value::Int(2), Value::Int(1)],
            vec![Value::Int(1), Value::Int(2)],
            vec![Value::Int(2), Value::Int(2)],
        ];
        let mut sort = Sort::new(rows(data), vec![key("a", true, None), key("b", false, None)], &s);
        assert_eq!(
            drain(&mut sort),
            vec![
                vec![Value::Int(1), Value::Int(2)],
                vec![Value::Int(1), Value::Int(1)],
                vec![Value::Int(2), Value::Int(2)],
                vec![Value::Int(2), Value::Int(1)],
            ]
        );
    }

    #[test]
    fn stable_on_ties() {
        let s = schema();
        let data = vec![
            vec![Value::Int(1), Value::Int(10)],
            vec![Value::Int(0), Value::Int(11)],
            vec![Value::Int(1), Value::Int(12)],
            vec![Value::Int(0), Value::Int(13)],
        ];
        let mut sort = Sort::new(rows(data), vec![key("a", true, None)], &s);
        let bs: Vec<Value> = drain(&mut sort).into_iter().map(|mut r| r.remove(1)).collect();
        assert_eq!(bs, vec![Value::Int(11), Value::Int(13), Value::Int(10), Value::Int(12)]);
    }

    #[test]
    fn empty_input() {
        let s = schema();
        let mut sort = Sort::new(rows(vec![]), vec![key("a", true, None)], &s);
        assert_eq!(sort.next(), Ok(None));
    }

    #[test]
    fn type_mismatch_errors() {
        let s = schema();
        let data = vec![
            vec![Value::Int(1), Value::Int(0)],
            vec![Value::Text("x".into()), Value::Int(0)],
        ];
        let mut sort = Sort::new(rows(data), vec![key("a", true, None)], &s);
        assert!(matches!(sort.next(), Err(DbError::TypeMismatch(_))));
    }

    #[test]
    fn eval_error_propagates() {
        let s = schema();
        let mut sort = Sort::new(rows(ints(&[Some(1)])), vec![key("zzz", true, None)], &s);
        assert_eq!(sort.next(), Err(DbError::ColumnNotFound("zzz".into())));
    }
}
