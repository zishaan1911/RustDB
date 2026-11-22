use std::collections::{HashMap, VecDeque};

use crate::catalog::Schema;
use crate::error::DbResult;
use crate::executor::expression::{eval, is_true};
use crate::executor::operator::Operator;
use crate::executor::row::Row;
use crate::executor::value::Value;
use crate::sql::{Expr, JoinKind};

/// A join key value canonicalised so that Int(2) and Float(2.0) are equal.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Int(i64),
    Bits(u64),
    Text(String),
    Bool(bool),
}

/// `None` for NULL: a NULL never matches anything.
fn canon(v: Value) -> Option<Key> {
    match v {
        Value::Null => None,
        Value::Int(i) => Some(Key::Int(i)),
        // 2^63 is exactly representable, so `< 2^63` keeps the cast lossless.
        Value::Float(f) if f.fract() == 0.0 && f >= -9.223372036854775808e18 && f < 9.223372036854775808e18 => {
            Some(Key::Int(f as i64))
        }
        Value::Float(f) => Some(Key::Bits(f.to_bits())),
        Value::Text(s) => Some(Key::Text(s)),
        Value::Bool(b) => Some(Key::Bool(b)),
    }
}

/// `None` if any key expression is NULL.
fn key_of(exprs: &[Expr], schema: &Schema, row: &[Value]) -> DbResult<Option<Vec<Key>>> {
    let mut key = Vec::with_capacity(exprs.len());
    for e in exprs {
        match canon(eval(e, schema, row)?) {
            Some(k) => key.push(k),
            None => return Ok(None),
        }
    }
    Ok(Some(key))
}

/// Equi-join: builds a hash table on `right` keyed by `right_keys` (evaluated against
/// `right_schema`), probes with `left_keys` (against `left_schema`); `residual` (against the
/// combined `schema`) must also be TRUE. A NULL in any key never matches. Key equality:
/// canonicalise each value: Int(i) -> int key; Float(f) integral and within i64 -> the same
/// int key; other Float -> its bits; Text; Bool. Output order: left order, then right
/// insertion order. kind is Inner or Left (Left pads `right_width` NULLs).
pub struct HashJoin<'a> {
    left: Box<dyn Operator + 'a>,
    right: Box<dyn Operator + 'a>,
    kind: JoinKind,
    left_keys: Vec<Expr>,
    right_keys: Vec<Expr>,
    residual: Option<Expr>,
    left_schema: &'a Schema,
    right_schema: &'a Schema,
    schema: &'a Schema,
    right_width: usize,
    /// Right rows in insertion order, and key -> indexes into them. `None` until first `next`.
    built: Option<(Vec<Vec<Value>>, HashMap<Vec<Key>, Vec<usize>>)>,
    /// Output rows of the current left row.
    out: VecDeque<Row>,
}

impl<'a> HashJoin<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        left: Box<dyn Operator + 'a>,
        right: Box<dyn Operator + 'a>,
        kind: JoinKind,
        left_keys: Vec<Expr>,
        right_keys: Vec<Expr>,
        residual: Option<Expr>,
        left_schema: &'a Schema,
        right_schema: &'a Schema,
        schema: &'a Schema,
        right_width: usize,
    ) -> Self {
        HashJoin {
            left,
            right,
            kind,
            left_keys,
            right_keys,
            residual,
            left_schema,
            right_schema,
            schema,
            right_width,
            built: None,
            out: VecDeque::new(),
        }
    }
}

impl Operator for HashJoin<'_> {
    fn next(&mut self) -> DbResult<Option<Row>> {
        if self.built.is_none() {
            let mut rows = Vec::new();
            let mut table: HashMap<Vec<Key>, Vec<usize>> = HashMap::new();
            while let Some(r) = self.right.next()? {
                if let Some(k) = key_of(&self.right_keys, self.right_schema, &r.values)? {
                    table.entry(k).or_default().push(rows.len());
                }
                rows.push(r.values);
            }
            self.built = Some((rows, table));
        }
        let Some((rows, table)) = self.built.as_ref() else { return Ok(None) };
        loop {
            if let Some(r) = self.out.pop_front() {
                return Ok(Some(r));
            }
            let Some(l) = self.left.next()? else { return Ok(None) };
            let mut matched = false;
            if let Some(k) = key_of(&self.left_keys, self.left_schema, &l.values)? {
                for &i in table.get(&k).map(Vec::as_slice).unwrap_or(&[]) {
                    let mut values = l.values.clone();
                    values.extend(rows[i].iter().cloned());
                    let ok = match &self.residual {
                        None => true,
                        Some(e) => is_true(&eval(e, self.schema, &values)?),
                    };
                    if ok {
                        matched = true;
                        self.out.push_back(Row { rid: None, header: None, values });
                    }
                }
            }
            if !matched && self.kind == JoinKind::Left {
                let mut values = l.values;
                values.extend(std::iter::repeat(Value::Null).take(self.right_width));
                self.out.push_back(Row { rid: None, header: None, values });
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

    /// Rows of (key, tag).
    fn op(rows: Vec<(Value, i64)>) -> Box<dyn Operator> {
        let rows: Vec<Row> = rows
            .into_iter()
            .map(|(k, t)| Row { rid: None, header: None, values: vec![k, Value::Int(t)] })
            .collect();
        Box::new(Mock(rows.into_iter()))
    }

    fn i(v: i64) -> Value {
        Value::Int(v)
    }

    fn column(n: &str) -> Expr {
        Expr::Column(n.into())
    }

    /// Joins left(lk, lt) with right(rk, rt) on lk = rk.
    fn run(
        kind: JoinKind,
        l: Vec<(Value, i64)>,
        r: Vec<(Value, i64)>,
        residual: Option<Expr>,
    ) -> Vec<Vec<Value>> {
        let ls = Schema::new(vec![col("lk"), col("lt")]);
        let rs = Schema::new(vec![col("rk"), col("rt")]);
        let all = Schema::new(vec![col("lk"), col("lt"), col("rk"), col("rt")]);
        let mut j = HashJoin::new(
            op(l),
            op(r),
            kind,
            vec![column("lk")],
            vec![column("rk")],
            residual,
            &ls,
            &rs,
            &all,
            2,
        );
        let mut out = Vec::new();
        while let Some(row) = j.next().unwrap() {
            assert!(row.rid.is_none() && row.header.is_none());
            out.push(row.values);
        }
        out
    }

    #[test]
    fn inner_with_duplicate_keys_on_both_sides() {
        let out = run(
            JoinKind::Inner,
            vec![(i(1), 10), (i(2), 11), (i(1), 12)],
            vec![(i(1), 20), (i(3), 21), (i(1), 22)],
            None,
        );
        assert_eq!(
            out,
            vec![
                vec![i(1), i(10), i(1), i(20)],
                vec![i(1), i(10), i(1), i(22)],
                vec![i(1), i(12), i(1), i(20)],
                vec![i(1), i(12), i(1), i(22)],
            ]
        );
    }

    #[test]
    fn null_keys_never_match() {
        let out = run(JoinKind::Inner, vec![(Value::Null, 1)], vec![(Value::Null, 2)], None);
        assert!(out.is_empty());
        let out = run(JoinKind::Left, vec![(Value::Null, 1)], vec![(Value::Null, 2)], None);
        assert_eq!(out, vec![vec![Value::Null, i(1), Value::Null, Value::Null]]);
    }

    #[test]
    fn int_matches_integral_float_only() {
        let out = run(
            JoinKind::Inner,
            vec![(i(2), 1), (i(3), 2)],
            vec![(Value::Float(2.0), 7), (Value::Float(3.5), 8)],
            None,
        );
        assert_eq!(out, vec![vec![i(2), i(1), Value::Float(2.0), i(7)]]);
        let out = run(JoinKind::Inner, vec![(Value::Float(1.5), 1)], vec![(Value::Float(1.5), 2)], None);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn text_and_bool_keys() {
        let t = |s: &str| Value::Text(s.into());
        assert_eq!(run(JoinKind::Inner, vec![(t("a"), 1), (t("b"), 2)], vec![(t("b"), 3)], None).len(), 1);
        assert_eq!(
            run(JoinKind::Inner, vec![(Value::Bool(true), 1)], vec![(Value::Bool(true), 2), (Value::Bool(false), 3)], None).len(),
            1
        );
    }

    #[test]
    fn residual_filters_matches() {
        // Keep only pairs where lt < rt.
        let residual = Expr::Binary {
            left: Box::new(column("lt")),
            op: BinaryOp::Lt,
            right: Box::new(column("rt")),
        };
        let out = run(JoinKind::Inner, vec![(i(1), 15)], vec![(i(1), 10), (i(1), 20)], Some(residual.clone()));
        assert_eq!(out, vec![vec![i(1), i(15), i(1), i(20)]]);
        // Left join: a left row whose matches all fail the residual is padded.
        let out = run(JoinKind::Left, vec![(i(1), 30)], vec![(i(1), 10)], Some(residual));
        assert_eq!(out, vec![vec![i(1), i(30), Value::Null, Value::Null]]);
    }

    #[test]
    fn left_join_pads_unmatched_in_order() {
        let out = run(JoinKind::Left, vec![(i(1), 1), (i(2), 2), (i(3), 3)], vec![(i(2), 9)], None);
        assert_eq!(
            out,
            vec![
                vec![i(1), i(1), Value::Null, Value::Null],
                vec![i(2), i(2), i(2), i(9)],
                vec![i(3), i(3), Value::Null, Value::Null],
            ]
        );
    }
}
