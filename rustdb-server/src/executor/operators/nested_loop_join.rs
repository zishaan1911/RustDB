use crate::catalog::Schema;
use crate::error::DbResult;
use crate::executor::expression::{eval, is_true};
use crate::executor::operator::Operator;
use crate::executor::row::Row;
use crate::executor::value::Value;
use crate::sql::{Expr, JoinKind};

/// Materialises `right` on first use, then for each left row emits left.values ++ right.values
/// for every right row where `on` (evaluated against `schema` = left columns then right
/// columns) is TRUE (`on: None` = always). Left: a left row with no match is emitted once
/// with `right_width` NULLs. Inner/Cross: matches only. rid/header of output rows: None.
pub struct NestedLoopJoin<'a> {
    left: Box<dyn Operator + 'a>,
    right: Box<dyn Operator + 'a>,
    kind: JoinKind,
    on: Option<Expr>,
    schema: &'a Schema,
    right_width: usize,
    /// `None` until the first `next` call.
    right_rows: Option<Vec<Vec<Value>>>,
    /// Current left row, the next right row to try for it, and whether it has matched yet.
    cur: Option<Vec<Value>>,
    pos: usize,
    matched: bool,
}

impl<'a> NestedLoopJoin<'a> {
    pub fn new(
        left: Box<dyn Operator + 'a>,
        right: Box<dyn Operator + 'a>,
        kind: JoinKind,
        on: Option<Expr>,
        schema: &'a Schema,
        right_width: usize,
    ) -> Self {
        NestedLoopJoin {
            left,
            right,
            kind,
            on,
            schema,
            right_width,
            right_rows: None,
            cur: None,
            pos: 0,
            matched: false,
        }
    }
}

impl Operator for NestedLoopJoin<'_> {
    fn next(&mut self) -> DbResult<Option<Row>> {
        if self.right_rows.is_none() {
            let mut rows = Vec::new();
            while let Some(r) = self.right.next()? {
                rows.push(r.values);
            }
            self.right_rows = Some(rows);
        }
        let Some(right) = self.right_rows.as_ref() else { return Ok(None) };
        loop {
            if self.cur.is_none() {
                let Some(r) = self.left.next()? else { return Ok(None) };
                self.cur = Some(r.values);
                self.pos = 0;
                self.matched = false;
            }
            let Some(left) = self.cur.as_ref() else { continue };
            while self.pos < right.len() {
                let mut values = left.clone();
                values.extend(right[self.pos].iter().cloned());
                self.pos += 1;
                let ok = match &self.on {
                    None => true,
                    Some(e) => is_true(&eval(e, self.schema, &values)?),
                };
                if ok {
                    self.matched = true;
                    return Ok(Some(Row { rid: None, header: None, values }));
                }
            }
            // Right side exhausted for this left row.
            let mut values = self.cur.take().unwrap_or_default();
            if self.kind == JoinKind::Left && !self.matched {
                values.extend(std::iter::repeat(Value::Null).take(self.right_width));
                return Ok(Some(Row { rid: None, header: None, values }));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Column, DataType};
    use crate::sql::BinaryOp;

    struct Mock(std::vec::IntoIter<Row>);

    impl Operator for Mock {
        fn next(&mut self) -> DbResult<Option<Row>> {
            Ok(self.0.next())
        }
    }

    fn col(name: &str) -> Column {
        Column { name: name.into(), data_type: DataType::Int, nullable: true }
    }

    fn schema() -> Schema {
        Schema::new(vec![col("a"), col("b")])
    }

    fn op(vals: Vec<Value>) -> Box<dyn Operator> {
        let rows: Vec<Row> =
            vals.into_iter().map(|v| Row { rid: None, header: None, values: vec![v] }).collect();
        Box::new(Mock(rows.into_iter()))
    }

    fn eq() -> Expr {
        Expr::Binary {
            left: Box::new(Expr::Column("a".into())),
            op: BinaryOp::Eq,
            right: Box::new(Expr::Column("b".into())),
        }
    }

    fn run(mut j: NestedLoopJoin) -> Vec<Vec<Value>> {
        let mut out = Vec::new();
        while let Some(r) = j.next().unwrap() {
            assert!(r.rid.is_none() && r.header.is_none());
            out.push(r.values);
        }
        out
    }

    fn ints(v: &[i64]) -> Vec<Value> {
        v.iter().map(|i| Value::Int(*i)).collect()
    }

    #[test]
    fn inner_join_matches_only() {
        let s = schema();
        let j = NestedLoopJoin::new(op(ints(&[1, 2, 3])), op(ints(&[3, 1, 1])), JoinKind::Inner, Some(eq()), &s, 1);
        assert_eq!(
            run(j),
            vec![ints(&[1, 1]), ints(&[1, 1]), ints(&[3, 3])]
        );
    }

    #[test]
    fn left_join_pads_unmatched() {
        let s = schema();
        let j = NestedLoopJoin::new(op(ints(&[1, 2])), op(ints(&[1])), JoinKind::Left, Some(eq()), &s, 1);
        assert_eq!(run(j), vec![ints(&[1, 1]), vec![Value::Int(2), Value::Null]]);
    }

    #[test]
    fn left_join_with_empty_right() {
        let s = schema();
        let j = NestedLoopJoin::new(op(ints(&[1])), op(vec![]), JoinKind::Left, Some(eq()), &s, 1);
        assert_eq!(run(j), vec![vec![Value::Int(1), Value::Null]]);
    }

    #[test]
    fn cross_join_is_product() {
        let s = schema();
        let j = NestedLoopJoin::new(op(ints(&[1, 2])), op(ints(&[7, 8])), JoinKind::Cross, None, &s, 1);
        assert_eq!(run(j), vec![ints(&[1, 7]), ints(&[1, 8]), ints(&[2, 7]), ints(&[2, 8])]);
    }

    #[test]
    fn null_never_satisfies_on() {
        let s = schema();
        let l = vec![Value::Null, Value::Int(1)];
        let r = vec![Value::Null, Value::Int(1)];
        let j = NestedLoopJoin::new(op(l.clone()), op(r.clone()), JoinKind::Inner, Some(eq()), &s, 1);
        assert_eq!(run(j), vec![ints(&[1, 1])]);
        let j = NestedLoopJoin::new(op(l), op(r), JoinKind::Left, Some(eq()), &s, 1);
        assert_eq!(run(j), vec![vec![Value::Null, Value::Null], ints(&[1, 1])]);
    }
}
