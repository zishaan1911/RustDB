use std::collections::HashMap;

use crate::catalog::Schema;
use crate::error::{DbError, DbResult};
use crate::executor::expression::eval;
use crate::executor::operator::Operator;
use crate::executor::operators::sort::compare;
use crate::executor::row::Row;
use crate::executor::value::Value;
use crate::sql::{AggFunc, Expr};

/// Groups the child's rows by `group_by` and computes `aggs` per group.
///
/// Output row values = the group-by values, then one value per aggregate (rid/header None).
/// Groups come out in order of first appearance. With no `group_by`, exactly one row is
/// produced even for empty input; with `group_by` and empty input, none.
/// - COUNT(*) (`arg: None`) counts rows; COUNT(x) counts non-NULL x. Result Int, never NULL.
/// - SUM(x): Int only (else TypeMismatch), checked (overflow is TypeMismatch("integer
///   overflow")); NULL if no non-NULL input.
/// - MIN/MAX(x): via `sort::compare`, ignoring NULLs; NULL if no non-NULL input.
/// Group keys compare by value; NULL keys form one group.
pub struct HashAggregate<'a> {
    child: Box<dyn Operator + 'a>,
    group_by: Vec<Expr>,
    aggs: Vec<(AggFunc, Option<Expr>)>,
    schema: &'a Schema,
    output: Option<std::vec::IntoIter<Row>>,
}

/// Running state of one aggregate: `count` serves COUNT, `val` serves SUM/MIN/MAX.
#[derive(Default)]
struct Acc {
    count: i64,
    val: Option<Value>,
}

impl Acc {
    /// `v` is the evaluated argument, `None` for COUNT(*).
    fn update(&mut self, func: AggFunc, v: Option<Value>) -> DbResult<()> {
        let v = match (func, v) {
            (AggFunc::Count, None) => {
                self.count += 1;
                return Ok(());
            }
            (AggFunc::Count, Some(Value::Null)) | (_, Some(Value::Null)) => return Ok(()),
            (AggFunc::Count, Some(_)) => {
                self.count += 1;
                return Ok(());
            }
            (_, None) => return Err(DbError::TypeMismatch(format!("{func:?} requires an argument"))),
            (_, Some(v)) => v,
        };
        match func {
            AggFunc::Sum => {
                let Value::Int(i) = v else {
                    return Err(DbError::TypeMismatch(format!("SUM needs an integer, got {v:?}")));
                };
                let sum = match self.val {
                    Some(Value::Int(acc)) => acc
                        .checked_add(i)
                        .ok_or_else(|| DbError::TypeMismatch("integer overflow".into()))?,
                    _ => i,
                };
                self.val = Some(Value::Int(sum));
            }
            AggFunc::Min | AggFunc::Max => {
                let replace = match &self.val {
                    None => true,
                    Some(cur) => {
                        let ord = compare(&v, cur)?;
                        if func == AggFunc::Min { ord.is_lt() } else { ord.is_gt() }
                    }
                };
                if replace {
                    self.val = Some(v);
                }
            }
            AggFunc::Count => unreachable!(),
        }
        Ok(())
    }

    fn finish(self, func: AggFunc) -> Value {
        match func {
            AggFunc::Count => Value::Int(self.count),
            _ => self.val.unwrap_or(Value::Null),
        }
    }
}

impl<'a> HashAggregate<'a> {
    pub fn new(
        child: Box<dyn Operator + 'a>,
        group_by: Vec<Expr>,
        aggs: Vec<(AggFunc, Option<Expr>)>,
        schema: &'a Schema,
    ) -> HashAggregate<'a> {
        HashAggregate { child, group_by, aggs, schema, output: None }
    }

    fn build(&mut self) -> DbResult<std::vec::IntoIter<Row>> {
        let mut groups: Vec<(Vec<Value>, Vec<Acc>)> = Vec::new();
        // `Value` has no Hash/Eq; Debug output distinguishes Int(1), Text("1"), Null and Bool.
        let mut index: HashMap<String, usize> = HashMap::new();
        while let Some(row) = self.child.next()? {
            let key = self
                .group_by
                .iter()
                .map(|e| eval(e, self.schema, &row.values))
                .collect::<DbResult<Vec<_>>>()?;
            let i = *index.entry(format!("{key:?}")).or_insert_with(|| {
                groups.push((key, self.aggs.iter().map(|_| Acc::default()).collect()));
                groups.len() - 1
            });
            for ((func, arg), acc) in self.aggs.iter().zip(groups[i].1.iter_mut()) {
                let v = arg.as_ref().map(|e| eval(e, self.schema, &row.values)).transpose()?;
                acc.update(*func, v)?;
            }
        }
        if self.group_by.is_empty() && groups.is_empty() {
            groups.push((vec![], self.aggs.iter().map(|_| Acc::default()).collect()));
        }
        let rows: Vec<Row> = groups
            .into_iter()
            .map(|(mut values, accs)| {
                values.extend(self.aggs.iter().zip(accs).map(|((func, _), acc)| acc.finish(*func)));
                Row { rid: None, header: None, values }
            })
            .collect();
        Ok(rows.into_iter())
    }
}

impl Operator for HashAggregate<'_> {
    fn next(&mut self) -> DbResult<Option<Row>> {
        if self.output.is_none() {
            self.output = Some(self.build()?);
        }
        Ok(self.output.as_mut().and_then(|it| it.next()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Column, DataType};

    struct Mock(std::vec::IntoIter<Row>);

    impl Operator for Mock {
        fn next(&mut self) -> DbResult<Option<Row>> {
            Ok(self.0.next())
        }
    }

    fn schema() -> Schema {
        Schema::new(vec![
            Column { name: "g".into(), data_type: DataType::Int, nullable: true },
            Column { name: "x".into(), data_type: DataType::Int, nullable: true },
        ])
    }

    fn rows(vals: Vec<(Value, Value)>) -> Box<dyn Operator> {
        let rows: Vec<Row> = vals
            .into_iter()
            .map(|(g, x)| Row { rid: None, header: None, values: vec![g, x] })
            .collect();
        Box::new(Mock(rows.into_iter()))
    }

    fn col(n: &str) -> Option<Expr> {
        Some(Expr::Column(n.into()))
    }

    fn run(
        data: Vec<(Value, Value)>,
        group_by: Vec<Expr>,
        aggs: Vec<(AggFunc, Option<Expr>)>,
    ) -> DbResult<Vec<Vec<Value>>> {
        let s = schema();
        let mut op = HashAggregate::new(rows(data), group_by, aggs, &s);
        let mut out = vec![];
        while let Some(r) = op.next()? {
            assert!(r.rid.is_none() && r.header.is_none());
            out.push(r.values);
        }
        Ok(out)
    }

    fn i(n: i64) -> Value {
        Value::Int(n)
    }

    fn all_aggs() -> Vec<(AggFunc, Option<Expr>)> {
        vec![
            (AggFunc::Count, None),
            (AggFunc::Count, col("x")),
            (AggFunc::Sum, col("x")),
            (AggFunc::Min, col("x")),
            (AggFunc::Max, col("x")),
        ]
    }

    #[test]
    fn no_group_by() {
        let data = vec![(i(1), i(4)), (i(1), Value::Null), (i(2), i(10))];
        let out = run(data, vec![], all_aggs()).unwrap();
        assert_eq!(out, vec![vec![i(3), i(2), i(14), i(4), i(10)]]);
    }

    #[test]
    fn empty_input_without_group_by_yields_one_row() {
        let out = run(vec![], vec![], all_aggs()).unwrap();
        assert_eq!(out, vec![vec![i(0), i(0), Value::Null, Value::Null, Value::Null]]);
    }

    #[test]
    fn empty_input_with_group_by_yields_nothing() {
        let out = run(vec![], vec![Expr::Column("g".into())], all_aggs()).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn group_by_in_first_appearance_order() {
        let data = vec![(i(2), i(1)), (i(1), i(2)), (i(2), i(3)), (i(1), i(4))];
        let aggs = vec![(AggFunc::Sum, col("x")), (AggFunc::Count, None)];
        let out = run(data, vec![Expr::Column("g".into())], aggs).unwrap();
        assert_eq!(out, vec![vec![i(2), i(4), i(2)], vec![i(1), i(6), i(2)]]);
    }

    #[test]
    fn count_star_vs_count_column() {
        let data = vec![(i(1), Value::Null), (i(1), Value::Null), (i(1), i(5))];
        let aggs = vec![(AggFunc::Count, None), (AggFunc::Count, col("x"))];
        assert_eq!(run(data, vec![], aggs).unwrap(), vec![vec![i(3), i(1)]]);
    }

    #[test]
    fn all_null_inputs_give_null_sum_min_max() {
        let data = vec![(i(1), Value::Null), (i(1), Value::Null)];
        let out = run(data, vec![], all_aggs()).unwrap();
        assert_eq!(out, vec![vec![i(2), i(0), Value::Null, Value::Null, Value::Null]]);
    }

    #[test]
    fn null_group_key_forms_one_group() {
        let data = vec![(Value::Null, i(1)), (i(1), i(2)), (Value::Null, i(3))];
        let aggs = vec![(AggFunc::Sum, col("x"))];
        let out = run(data, vec![Expr::Column("g".into())], aggs).unwrap();
        assert_eq!(out, vec![vec![Value::Null, i(4)], vec![i(1), i(2)]]);
    }

    #[test]
    fn group_keys_of_different_types_stay_apart() {
        let data = vec![
            (i(1), i(1)),
            (Value::Text("1".into()), i(1)),
            (Value::Bool(true), i(1)),
            (Value::Null, i(1)),
        ];
        let out = run(data, vec![Expr::Column("g".into())], vec![(AggFunc::Count, None)]).unwrap();
        assert_eq!(out.len(), 4);
    }

    #[test]
    fn sum_overflow() {
        let data = vec![(i(1), i(i64::MAX)), (i(1), i(1))];
        let err = run(data, vec![], vec![(AggFunc::Sum, col("x"))]).unwrap_err();
        assert_eq!(err, DbError::TypeMismatch("integer overflow".into()));
    }

    #[test]
    fn sum_on_text_is_type_mismatch() {
        let data = vec![(i(1), Value::Text("a".into()))];
        let err = run(data, vec![], vec![(AggFunc::Sum, col("x"))]).unwrap_err();
        assert!(matches!(err, DbError::TypeMismatch(_)));
    }

    #[test]
    fn min_max_on_text() {
        let t = |s: &str| Value::Text(s.into());
        let data = vec![(i(1), t("b")), (i(1), Value::Null), (i(1), t("a")), (i(1), t("c"))];
        let aggs = vec![(AggFunc::Min, col("x")), (AggFunc::Max, col("x"))];
        assert_eq!(run(data, vec![], aggs).unwrap(), vec![vec![t("a"), t("c")]]);
    }

    #[test]
    fn min_max_mixed_types_error() {
        let data = vec![(i(1), i(1)), (i(1), Value::Text("a".into()))];
        let err = run(data, vec![], vec![(AggFunc::Max, col("x"))]).unwrap_err();
        assert!(matches!(err, DbError::TypeMismatch(_)));
    }

    #[test]
    fn eval_error_propagates() {
        let err = run(vec![(i(1), i(1))], vec![], vec![(AggFunc::Sum, col("zzz"))]).unwrap_err();
        assert_eq!(err, DbError::ColumnNotFound("zzz".into()));
    }
}
