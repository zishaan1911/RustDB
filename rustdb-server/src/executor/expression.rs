//! Expression evaluation with SQL three-valued logic.

use std::cmp::Ordering;

use crate::catalog::{DataType, Schema};
use crate::error::{DbError, DbResult};
use crate::executor::value::Value;
use crate::sql::{BinaryOp, Expr, ScalarFunc};

/// Evaluate `expr` against `row` (laid out as `schema`; pass an empty schema and row for
/// constant expressions).
///
/// - Column: resolved with `Schema::resolve` (not found / ambiguous errors surface).
/// - Comparisons (= <> < <= > >=): both sides the same type (Int/Float/Text/Bool; Int and Float
///   compare numerically; Text compares lexically, false < true), else `DbError::TypeMismatch`.
///   NaN is TypeMismatch. NULL on either side -> NULL.
/// - AND/OR/NOT: operands must be Bool or NULL (else TypeMismatch); Kleene logic
///   (FALSE AND NULL = FALSE, TRUE OR NULL = TRUE, otherwise NULL propagates).
/// - + - * / %: numbers only (else TypeMismatch); NULL propagates. Int op Int is checked integer
///   arithmetic (overflow is TypeMismatch("integer overflow"), `/` truncates); if either side is
///   Float the result is Float. Division or modulo by zero is TypeMismatch("division by zero").
/// - Neg: Int (checked) or Float. IsNull: never NULL itself.
/// - `||`, IN, BETWEEN, LIKE, CAST and scalar functions follow SQL semantics; NULL propagates
///   (except COALESCE and the IN rules).
/// - Aggregate and Predict are planned into operators and are errors here.
pub fn eval(expr: &Expr, schema: &Schema, row: &[Value]) -> DbResult<Value> {
    match expr {
        Expr::Literal(v) => Ok(v.clone()),
        Expr::Column(name) => {
            let i = schema.resolve(name)?;
            row.get(i)
                .cloned()
                .ok_or_else(|| DbError::Internal(format!("row has no value for column {name}")))
        }
        Expr::Not(e) => Ok(match bool_operand(eval(e, schema, row)?)? {
            Some(b) => Value::Bool(!b),
            None => Value::Null,
        }),
        Expr::Neg(e) => match eval(e, schema, row)? {
            Value::Null => Ok(Value::Null),
            Value::Int(i) => i.checked_neg().map(Value::Int).ok_or_else(overflow),
            Value::Float(f) => Ok(Value::Float(-f)),
            other => Err(mismatch("cannot negate", &other)),
        },
        Expr::IsNull { expr, negated } => {
            let is_null = eval(expr, schema, row)? == Value::Null;
            Ok(Value::Bool(is_null != *negated))
        }
        Expr::Binary { left, op, right } => {
            let l = eval(left, schema, row)?;
            let r = eval(right, schema, row)?;
            match op {
                BinaryOp::And | BinaryOp::Or => logic(*op, l, r),
                BinaryOp::Plus
                | BinaryOp::Minus
                | BinaryOp::Multiply
                | BinaryOp::Divide
                | BinaryOp::Modulo => arithmetic(*op, l, r),
                BinaryOp::Concat => concat(l, r),
                _ => compare(*op, l, r),
            }
        }
        Expr::InList { expr, list, negated } => {
            let lhs = eval(expr, schema, row)?;
            if lhs == Value::Null {
                return Ok(Value::Null);
            }
            let mut saw_null = false;
            let mut found = false;
            for item in list {
                match compare(BinaryOp::Eq, lhs.clone(), eval(item, schema, row)?)? {
                    Value::Bool(true) => {
                        found = true;
                        break;
                    }
                    Value::Null => saw_null = true,
                    _ => {}
                }
            }
            let res = if found {
                Value::Bool(true)
            } else if saw_null {
                Value::Null
            } else {
                Value::Bool(false)
            };
            Ok(if *negated { negate(res) } else { res })
        }
        Expr::Between { expr, low, high, negated } => {
            let x = eval(expr, schema, row)?;
            let lo = eval(low, schema, row)?;
            let hi = eval(high, schema, row)?;
            let res = logic(
                BinaryOp::And,
                compare(BinaryOp::GtEq, x.clone(), lo)?,
                compare(BinaryOp::LtEq, x, hi)?,
            )?;
            Ok(if *negated { negate(res) } else { res })
        }
        Expr::Like { expr, pattern, negated } => {
            let res = match (eval(expr, schema, row)?, eval(pattern, schema, row)?) {
                (Value::Null, Value::Null | Value::Text(_)) | (Value::Text(_), Value::Null) => {
                    Value::Null
                }
                (Value::Text(s), Value::Text(p)) => Value::Bool(like(&s, &p)),
                (l, r) => {
                    return Err(DbError::TypeMismatch(format!("LIKE needs text, got {l:?} and {r:?}")))
                }
            };
            Ok(if *negated { negate(res) } else { res })
        }
        Expr::Cast { expr, to } => cast(eval(expr, schema, row)?, *to),
        Expr::Function { func, args } => function(*func, args, schema, row),
        Expr::Predict { .. } => {
            Err(DbError::Internal("PREDICT must be planned by the ML operator".into()))
        }
        Expr::Aggregate { .. } => Err(DbError::Syntax(
            "aggregate functions are only allowed in the SELECT list".into(),
        )),
    }
}

/// WHERE semantics: only `Bool(true)` passes; NULL and false do not.
pub fn is_true(v: &Value) -> bool {
    *v == Value::Bool(true)
}

/// Output column name for a projected expression with no alias: the bare column name for
/// `Expr::Column` (`t.col` -> `col`), the lower-case function name for aggregates and scalar
/// functions, `predict` for PREDICT, the inner expression's name for CAST, otherwise `"?column?"`.
pub fn display_name(expr: &Expr) -> String {
    match expr {
        Expr::Column(name) => name.rsplit_once('.').map_or(name.as_str(), |(_, c)| c).to_string(),
        Expr::Aggregate { func, .. } => format!("{func:?}").to_lowercase(),
        Expr::Function { func, .. } => format!("{func:?}").to_lowercase(),
        Expr::Predict { .. } => "predict".to_string(),
        Expr::Cast { expr, .. } => display_name(expr),
        _ => "?column?".to_string(),
    }
}

fn overflow() -> DbError {
    DbError::TypeMismatch("integer overflow".into())
}

fn mismatch(what: &str, v: &Value) -> DbError {
    DbError::TypeMismatch(format!("{what}: {v:?}"))
}

/// `Some(b)` for Bool, `None` for NULL, else a type error.
fn bool_operand(v: Value) -> DbResult<Option<bool>> {
    match v {
        Value::Null => Ok(None),
        Value::Bool(b) => Ok(Some(b)),
        other => Err(mismatch("expected boolean", &other)),
    }
}

/// NOT for a boolean result; NULL stays NULL.
fn negate(v: Value) -> Value {
    match v {
        Value::Bool(b) => Value::Bool(!b),
        other => other,
    }
}

fn to_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Int(i) => Some(*i as f64),
        Value::Float(f) => Some(*f),
        _ => None,
    }
}

fn logic(op: BinaryOp, l: Value, r: Value) -> DbResult<Value> {
    let (l, r) = (bool_operand(l)?, bool_operand(r)?);
    // The dominating value (false for AND, true for OR) wins even against NULL.
    let dominant = op == BinaryOp::Or;
    Ok(if l == Some(dominant) || r == Some(dominant) {
        Value::Bool(dominant)
    } else if l.is_none() || r.is_none() {
        Value::Null
    } else {
        Value::Bool(!dominant)
    })
}

fn cmp_f64(a: f64, b: f64) -> DbResult<Ordering> {
    a.partial_cmp(&b)
        .ok_or_else(|| DbError::TypeMismatch("cannot compare NaN".into()))
}

fn compare(op: BinaryOp, l: Value, r: Value) -> DbResult<Value> {
    let ord = match (&l, &r) {
        (Value::Null, _) | (_, Value::Null) => return Ok(Value::Null),
        (Value::Int(a), Value::Int(b)) => a.cmp(b),
        (Value::Int(_) | Value::Float(_), Value::Int(_) | Value::Float(_)) => {
            cmp_f64(to_f64(&l).unwrap_or_default(), to_f64(&r).unwrap_or_default())?
        }
        (Value::Text(a), Value::Text(b)) => a.cmp(b),
        (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
        _ => return Err(DbError::TypeMismatch(format!("cannot compare {l:?} with {r:?}"))),
    };
    Ok(Value::Bool(match op {
        BinaryOp::Eq => ord == Ordering::Equal,
        BinaryOp::NotEq => ord != Ordering::Equal,
        BinaryOp::Lt => ord == Ordering::Less,
        BinaryOp::LtEq => ord != Ordering::Greater,
        BinaryOp::Gt => ord == Ordering::Greater,
        BinaryOp::GtEq => ord != Ordering::Less,
        _ => return Err(DbError::Internal(format!("not a comparison: {op:?}"))),
    }))
}

fn arithmetic(op: BinaryOp, l: Value, r: Value) -> DbResult<Value> {
    let numeric = |v: &Value| matches!(v, Value::Null | Value::Int(_) | Value::Float(_));
    if !numeric(&l) || !numeric(&r) {
        return Err(DbError::TypeMismatch(format!(
            "arithmetic needs numbers, got {l:?} and {r:?}"
        )));
    }
    if l == Value::Null || r == Value::Null {
        return Ok(Value::Null);
    }
    if let (Value::Int(a), Value::Int(b)) = (&l, &r) {
        let (a, b) = (*a, *b);
        let res = match op {
            BinaryOp::Plus => a.checked_add(b),
            BinaryOp::Minus => a.checked_sub(b),
            BinaryOp::Multiply => a.checked_mul(b),
            BinaryOp::Divide | BinaryOp::Modulo => {
                if b == 0 {
                    return Err(DbError::TypeMismatch("division by zero".into()));
                }
                if op == BinaryOp::Divide {
                    a.checked_div(b)
                } else {
                    a.checked_rem(b)
                }
            }
            _ => return Err(DbError::Internal(format!("not arithmetic: {op:?}"))),
        };
        return res.map(Value::Int).ok_or_else(overflow);
    }
    // Both numeric and at least one Float: promote to f64.
    let (a, b) = (to_f64(&l).unwrap_or_default(), to_f64(&r).unwrap_or_default());
    let res = match op {
        BinaryOp::Plus => a + b,
        BinaryOp::Minus => a - b,
        BinaryOp::Multiply => a * b,
        BinaryOp::Divide | BinaryOp::Modulo => {
            if b == 0.0 {
                return Err(DbError::TypeMismatch("division by zero".into()));
            }
            if op == BinaryOp::Divide {
                a / b
            } else {
                a % b
            }
        }
        _ => return Err(DbError::Internal(format!("not arithmetic: {op:?}"))),
    };
    Ok(Value::Float(res))
}

fn concat(l: Value, r: Value) -> DbResult<Value> {
    match (l, r) {
        (Value::Null, Value::Null | Value::Text(_)) | (Value::Text(_), Value::Null) => Ok(Value::Null),
        (Value::Text(a), Value::Text(b)) => Ok(Value::Text(a + &b)),
        (l, r) => Err(DbError::TypeMismatch(format!("|| needs text, got {l:?} and {r:?}"))),
    }
}

/// SQL LIKE over chars: `%` matches any run, `_` exactly one char. Iterative with a single
/// backtrack point for the last `%`, so it is linear in practice and never recurses.
fn like(s: &str, p: &str) -> bool {
    let (s, p): (Vec<char>, Vec<char>) = (s.chars().collect(), p.chars().collect());
    let (mut i, mut j) = (0, 0);
    let mut star: Option<usize> = None;
    let mut mark = 0;
    while i < s.len() {
        if j < p.len() && p[j] == '%' {
            star = Some(j);
            mark = i;
            j += 1;
        } else if j < p.len() && (p[j] == '_' || p[j] == s[i]) {
            i += 1;
            j += 1;
        } else if let Some(sj) = star {
            j = sj + 1;
            mark += 1;
            i = mark;
        } else {
            return false;
        }
    }
    p[j..].iter().all(|&c| c == '%')
}

fn cast(v: Value, to: DataType) -> DbResult<Value> {
    if v == Value::Null || v.data_type() == Some(to) {
        return Ok(v);
    }
    let bad = || DbError::TypeMismatch(format!("cannot cast {v:?} to {to:?}"));
    Ok(match (to, &v) {
        (DataType::Int, Value::Float(f)) => {
            const LIMIT: f64 = 9_223_372_036_854_775_808.0; // 2^63
            // Written so NaN fails the range test too.
            if !(*f >= -LIMIT && *f < LIMIT) {
                return Err(bad());
            }
            Value::Int(f.trunc() as i64)
        }
        (DataType::Int, Value::Text(s)) => Value::Int(s.trim().parse().map_err(|_| bad())?),
        (DataType::Int, Value::Bool(b)) => Value::Int(*b as i64),
        (DataType::Float, Value::Int(i)) => Value::Float(*i as f64),
        (DataType::Float, Value::Text(s)) => Value::Float(s.trim().parse().map_err(|_| bad())?),
        (DataType::Float, Value::Bool(b)) => Value::Float(*b as i64 as f64),
        (DataType::Text, Value::Int(i)) => Value::Text(i.to_string()),
        (DataType::Text, Value::Float(f)) => Value::Text(f.to_string()),
        (DataType::Text, Value::Bool(b)) => Value::Text(b.to_string()),
        (DataType::Bool, Value::Int(i)) => Value::Bool(*i != 0),
        (DataType::Bool, Value::Text(s)) => match s.to_ascii_lowercase().as_str() {
            "true" | "t" | "1" => Value::Bool(true),
            "false" | "f" | "0" => Value::Bool(false),
            _ => return Err(bad()),
        },
        _ => return Err(bad()),
    })
}

/// Round half away from zero to `digits` decimals (negative digits round to tens, hundreds...).
fn round_to(f: f64, digits: i64) -> f64 {
    let p = 10f64.powi(digits.unsigned_abs().min(308) as i32);
    let r = if digits >= 0 { (f * p).round() / p } else { (f / p).round() * p };
    // Scaling can overflow for huge values or digits; rounding is then a no-op.
    if r.is_finite() {
        r
    } else {
        f
    }
}

fn function(func: ScalarFunc, args: &[Expr], schema: &Schema, row: &[Value]) -> DbResult<Value> {
    if func == ScalarFunc::Coalesce {
        for a in args {
            let v = eval(a, schema, row)?;
            if v != Value::Null {
                return Ok(v);
            }
        }
        return Ok(Value::Null);
    }
    let vals = args
        .iter()
        .map(|a| eval(a, schema, row))
        .collect::<DbResult<Vec<_>>>()?;
    if vals.contains(&Value::Null) {
        return Ok(Value::Null);
    }
    match (func, &vals[..]) {
        (ScalarFunc::Abs, [Value::Int(i)]) => i.checked_abs().map(Value::Int).ok_or_else(overflow),
        (ScalarFunc::Abs, [Value::Float(f)]) => Ok(Value::Float(f.abs())),
        (ScalarFunc::Round, [v @ Value::Int(_)] | [v @ Value::Int(_), Value::Int(_)]) => Ok(v.clone()),
        (ScalarFunc::Round, [Value::Float(f)]) => Ok(Value::Float(round_to(*f, 0))),
        (ScalarFunc::Round, [Value::Float(f), Value::Int(d)]) => Ok(Value::Float(round_to(*f, *d))),
        (ScalarFunc::Lower, [Value::Text(s)]) => Ok(Value::Text(s.to_lowercase())),
        (ScalarFunc::Upper, [Value::Text(s)]) => Ok(Value::Text(s.to_uppercase())),
        (ScalarFunc::Length, [Value::Text(s)]) => Ok(Value::Int(s.chars().count() as i64)),
        _ => Err(DbError::TypeMismatch(format!("bad arguments for {func:?}: {vals:?}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Column;

    fn lit(v: Value) -> Box<Expr> {
        Box::new(Expr::Literal(v))
    }

    fn bin(l: Value, op: BinaryOp, r: Value) -> Expr {
        Expr::Binary { left: lit(l), op, right: lit(r) }
    }

    fn ev(e: &Expr) -> DbResult<Value> {
        eval(e, &Schema::default(), &[])
    }

    fn is_mismatch(r: DbResult<Value>) -> bool {
        matches!(r, Err(DbError::TypeMismatch(_)))
    }

    fn i(n: i64) -> Value {
        Value::Int(n)
    }

    fn f(x: f64) -> Value {
        Value::Float(x)
    }

    fn t(s: &str) -> Value {
        Value::Text(s.into())
    }

    const T: Value = Value::Bool(true);
    const F: Value = Value::Bool(false);
    const N: Value = Value::Null;

    fn in_list(x: Value, list: Vec<Value>, negated: bool) -> Expr {
        Expr::InList { expr: lit(x), list: list.into_iter().map(Expr::Literal).collect(), negated }
    }

    fn between(x: Value, lo: Value, hi: Value, negated: bool) -> Expr {
        Expr::Between { expr: lit(x), low: lit(lo), high: lit(hi), negated }
    }

    fn like_e(s: Value, p: Value, negated: bool) -> Expr {
        Expr::Like { expr: lit(s), pattern: lit(p), negated }
    }

    fn cast_e(v: Value, to: DataType) -> DbResult<Value> {
        ev(&Expr::Cast { expr: lit(v), to })
    }

    fn call(func: ScalarFunc, args: Vec<Value>) -> DbResult<Value> {
        ev(&Expr::Function { func, args: args.into_iter().map(Expr::Literal).collect() })
    }

    #[test]
    fn comparisons() {
        use BinaryOp::*;
        for (op, expect) in [(Eq, false), (NotEq, true), (Lt, true), (LtEq, true), (Gt, false), (GtEq, false)] {
            assert_eq!(ev(&bin(Value::Int(1), op, Value::Int(2))).unwrap(), Value::Bool(expect), "{op:?}");
        }
        assert_eq!(ev(&bin(Value::Int(2), GtEq, Value::Int(2))).unwrap(), T);
        assert_eq!(ev(&bin(Value::Text("a".into()), Lt, Value::Text("b".into()))).unwrap(), T);
        assert_eq!(ev(&bin(F, Lt, T)).unwrap(), T);
        assert_eq!(ev(&bin(T, Eq, T)).unwrap(), T);
    }

    #[test]
    fn comparison_null_and_mismatch() {
        assert_eq!(ev(&bin(Value::Null, BinaryOp::Eq, Value::Int(1))).unwrap(), Value::Null);
        assert_eq!(ev(&bin(Value::Int(1), BinaryOp::Lt, Value::Null)).unwrap(), Value::Null);
        assert_eq!(ev(&bin(Value::Null, BinaryOp::Eq, Value::Null)).unwrap(), Value::Null);
        assert!(is_mismatch(ev(&bin(Value::Int(1), BinaryOp::Eq, Value::Text("1".into())))));
        assert!(is_mismatch(ev(&bin(T, BinaryOp::Eq, Value::Int(1)))));
        assert!(is_mismatch(ev(&bin(f(1.0), BinaryOp::Eq, t("1")))));
    }

    #[test]
    fn int_float_comparisons() {
        use BinaryOp::*;
        assert_eq!(ev(&bin(i(1), Lt, f(1.5))).unwrap(), T);
        assert_eq!(ev(&bin(f(2.0), Eq, i(2))).unwrap(), T);
        assert_eq!(ev(&bin(i(3), Gt, f(2.9))).unwrap(), T);
        assert_eq!(ev(&bin(f(1.5), GtEq, f(1.5))).unwrap(), T);
        assert_eq!(ev(&bin(f(1.5), NotEq, f(2.5))).unwrap(), T);
        assert_eq!(ev(&bin(f(1.0), Eq, N)).unwrap(), N);
        assert!(is_mismatch(ev(&bin(f(f64::NAN), Eq, f(1.0)))));
        assert!(is_mismatch(ev(&bin(i(1), Lt, f(f64::NAN)))));
    }

    #[test]
    fn kleene_and_or() {
        use BinaryOp::*;
        let n = Value::Null;
        assert_eq!(ev(&bin(F, And, n.clone())).unwrap(), F);
        assert_eq!(ev(&bin(n.clone(), And, F)).unwrap(), F);
        assert_eq!(ev(&bin(T, And, n.clone())).unwrap(), Value::Null);
        assert_eq!(ev(&bin(T, And, T)).unwrap(), T);
        assert_eq!(ev(&bin(T, Or, n.clone())).unwrap(), T);
        assert_eq!(ev(&bin(n.clone(), Or, T)).unwrap(), T);
        assert_eq!(ev(&bin(F, Or, n.clone())).unwrap(), Value::Null);
        assert_eq!(ev(&bin(F, Or, F)).unwrap(), F);
        assert_eq!(ev(&bin(n.clone(), And, n.clone())).unwrap(), Value::Null);
        assert!(is_mismatch(ev(&bin(Value::Int(1), And, T))));
        assert!(is_mismatch(ev(&bin(T, Or, Value::Text("x".into())))));
    }

    #[test]
    fn not() {
        assert_eq!(ev(&Expr::Not(lit(T))).unwrap(), F);
        assert_eq!(ev(&Expr::Not(lit(Value::Null))).unwrap(), Value::Null);
        assert!(is_mismatch(ev(&Expr::Not(lit(Value::Int(1))))));
    }

    #[test]
    fn arithmetic_ops() {
        use BinaryOp::*;
        assert_eq!(ev(&bin(i(7), Plus, i(2))).unwrap(), i(9));
        assert_eq!(ev(&bin(i(7), Minus, i(2))).unwrap(), i(5));
        assert_eq!(ev(&bin(i(7), Multiply, i(2))).unwrap(), i(14));
        assert_eq!(ev(&bin(i(7), Divide, i(2))).unwrap(), i(3));
        assert_eq!(ev(&bin(i(7), Modulo, i(2))).unwrap(), i(1));
        assert_eq!(ev(&bin(Value::Null, Plus, i(1))).unwrap(), Value::Null);
        assert_eq!(ev(&bin(i(1), Multiply, Value::Null)).unwrap(), Value::Null);
        assert!(is_mismatch(ev(&bin(i(1), Plus, Value::Text("a".into())))));
        assert!(is_mismatch(ev(&bin(T, Minus, i(1)))));
        assert!(is_mismatch(ev(&bin(Value::Null, Plus, T))));
    }

    #[test]
    fn mixed_and_float_arithmetic() {
        use BinaryOp::*;
        assert_eq!(ev(&bin(i(1), Plus, f(2.5))).unwrap(), f(3.5));
        assert_eq!(ev(&bin(f(2.0), Multiply, i(3))).unwrap(), f(6.0));
        assert_eq!(ev(&bin(f(1.5), Minus, f(0.5))).unwrap(), f(1.0));
        assert_eq!(ev(&bin(f(7.5), Modulo, i(2))).unwrap(), f(1.5));
        assert_eq!(ev(&bin(f(-7.5), Modulo, f(2.0))).unwrap(), f(-1.5));
        assert_eq!(ev(&bin(N, Plus, f(1.5))).unwrap(), N);
        assert_eq!(ev(&bin(f(1.5), Multiply, N)).unwrap(), N);
        assert!(is_mismatch(ev(&bin(f(1.0), Plus, t("a")))));
        assert!(is_mismatch(ev(&bin(N, Plus, t("a")))));
    }

    #[test]
    fn integer_vs_float_division() {
        use BinaryOp::*;
        assert_eq!(ev(&bin(i(7), Divide, i(2))).unwrap(), i(3));
        assert_eq!(ev(&bin(f(7.0), Divide, i(2))).unwrap(), f(3.5));
        assert_eq!(ev(&bin(i(7), Divide, f(2.0))).unwrap(), f(3.5));
        assert_eq!(ev(&bin(f(7.0), Divide, f(2.0))).unwrap(), f(3.5));
    }

    #[test]
    fn float_division_by_zero() {
        use BinaryOp::*;
        let err = Err(DbError::TypeMismatch("division by zero".into()));
        assert_eq!(ev(&bin(f(1.0), Divide, f(0.0))), err);
        assert_eq!(ev(&bin(i(1), Divide, f(0.0))), err);
        assert_eq!(ev(&bin(f(1.0), Divide, i(0))), err);
        assert_eq!(ev(&bin(f(1.0), Modulo, f(0.0))), err);
    }

    #[test]
    fn overflow_and_division_by_zero() {
        use BinaryOp::*;
        let max = Value::Int(i64::MAX);
        let min = Value::Int(i64::MIN);
        assert_eq!(ev(&bin(max.clone(), Plus, Value::Int(1))), Err(DbError::TypeMismatch("integer overflow".into())));
        assert_eq!(ev(&bin(min.clone(), Minus, Value::Int(1))), Err(DbError::TypeMismatch("integer overflow".into())));
        assert_eq!(ev(&bin(max, Multiply, Value::Int(2))), Err(DbError::TypeMismatch("integer overflow".into())));
        assert_eq!(ev(&bin(min.clone(), Divide, Value::Int(-1))), Err(DbError::TypeMismatch("integer overflow".into())));
        assert_eq!(ev(&Expr::Neg(lit(min))), Err(DbError::TypeMismatch("integer overflow".into())));
        assert_eq!(ev(&bin(Value::Int(1), Divide, Value::Int(0))), Err(DbError::TypeMismatch("division by zero".into())));
        assert_eq!(ev(&bin(Value::Int(1), Modulo, Value::Int(0))), Err(DbError::TypeMismatch("division by zero".into())));
    }

    #[test]
    fn neg() {
        assert_eq!(ev(&Expr::Neg(lit(Value::Int(5)))).unwrap(), Value::Int(-5));
        assert_eq!(ev(&Expr::Neg(lit(f(2.5)))).unwrap(), f(-2.5));
        assert_eq!(ev(&Expr::Neg(lit(Value::Null))).unwrap(), Value::Null);
        assert!(is_mismatch(ev(&Expr::Neg(lit(T)))));
    }

    #[test]
    fn is_null() {
        let e = |v, negated| Expr::IsNull { expr: lit(v), negated };
        assert_eq!(ev(&e(Value::Null, false)).unwrap(), T);
        assert_eq!(ev(&e(Value::Null, true)).unwrap(), F);
        assert_eq!(ev(&e(Value::Int(1), false)).unwrap(), F);
        assert_eq!(ev(&e(Value::Int(1), true)).unwrap(), T);
    }

    #[test]
    fn concat() {
        use BinaryOp::Concat;
        assert_eq!(ev(&bin(t("ab"), Concat, t("cd"))).unwrap(), t("abcd"));
        assert_eq!(ev(&bin(t(""), Concat, t("é"))).unwrap(), t("é"));
        assert_eq!(ev(&bin(N, Concat, t("a"))).unwrap(), N);
        assert_eq!(ev(&bin(t("a"), Concat, N)).unwrap(), N);
        assert_eq!(ev(&bin(N, Concat, N)).unwrap(), N);
        assert!(is_mismatch(ev(&bin(t("a"), Concat, i(1)))));
        assert!(is_mismatch(ev(&bin(i(1), Concat, N))));
    }

    #[test]
    fn in_list_three_valued() {
        // NULL lhs -> NULL, regardless of list or negation.
        assert_eq!(ev(&in_list(N, vec![i(1)], false)).unwrap(), N);
        assert_eq!(ev(&in_list(N, vec![i(1)], true)).unwrap(), N);
        // Found.
        assert_eq!(ev(&in_list(i(2), vec![i(1), i(2)], false)).unwrap(), T);
        assert_eq!(ev(&in_list(i(2), vec![i(1), i(2)], true)).unwrap(), F);
        // Found even when the list holds a NULL.
        assert_eq!(ev(&in_list(i(2), vec![N, i(2)], false)).unwrap(), T);
        assert_eq!(ev(&in_list(i(2), vec![N, i(2)], true)).unwrap(), F);
        // Not found, no NULLs.
        assert_eq!(ev(&in_list(i(3), vec![i(1), i(2)], false)).unwrap(), F);
        assert_eq!(ev(&in_list(i(3), vec![i(1), i(2)], true)).unwrap(), T);
        // Not found, a NULL present -> NULL.
        assert_eq!(ev(&in_list(i(3), vec![i(1), N], false)).unwrap(), N);
        assert_eq!(ev(&in_list(i(3), vec![i(1), N], true)).unwrap(), N);
        // Equality uses the comparison rules (Int vs Float numeric).
        assert_eq!(ev(&in_list(i(2), vec![f(2.0)], false)).unwrap(), T);
        assert!(is_mismatch(ev(&in_list(i(2), vec![t("2")], false))));
    }

    #[test]
    fn between_three_valued() {
        assert_eq!(ev(&between(i(5), i(1), i(10), false)).unwrap(), T);
        assert_eq!(ev(&between(i(1), i(1), i(10), false)).unwrap(), T);
        assert_eq!(ev(&between(i(10), i(1), i(10), false)).unwrap(), T);
        assert_eq!(ev(&between(i(11), i(1), i(10), false)).unwrap(), F);
        assert_eq!(ev(&between(i(11), i(1), i(10), true)).unwrap(), T);
        assert_eq!(ev(&between(i(5), i(1), i(10), true)).unwrap(), F);
        assert_eq!(ev(&between(f(1.5), i(1), f(2.0), false)).unwrap(), T);
        // NULL bound: FALSE dominates, otherwise NULL.
        assert_eq!(ev(&between(i(11), N, i(10), false)).unwrap(), F);
        assert_eq!(ev(&between(i(5), N, i(10), false)).unwrap(), N);
        assert_eq!(ev(&between(i(5), i(1), N, false)).unwrap(), N);
        assert_eq!(ev(&between(i(5), i(1), N, true)).unwrap(), N);
        assert_eq!(ev(&between(N, i(1), i(10), false)).unwrap(), N);
        assert_eq!(ev(&between(N, i(1), i(10), true)).unwrap(), N);
        assert!(is_mismatch(ev(&between(t("a"), i(1), i(10), false))));
    }

    #[test]
    fn like_patterns() {
        let m = |s: &str, p: &str| ev(&like_e(t(s), t(p), false)).unwrap();
        assert_eq!(m("abc", "a%"), T);
        assert_eq!(m("xbc", "a%"), F);
        assert_eq!(m("aab", "%b"), T);
        assert_eq!(m("abc", "%b"), F);
        assert_eq!(m("abc", "a_c"), T);
        assert_eq!(m("ac", "a_c"), F);
        assert_eq!(m("abbc", "a_c"), F);
        assert_eq!(m("xxabcxx", "%a_c%"), T);
        assert_eq!(m("xxacxx", "%a_c%"), F);
        assert_eq!(m("abc", "abc"), T);
        assert_eq!(m("abc", "ABC"), F);
        assert_eq!(m("abc", "%"), T);
        assert_eq!(m("abc", "%%c"), T);
        // Empty string and empty pattern.
        assert_eq!(m("", ""), T);
        assert_eq!(m("", "%"), T);
        assert_eq!(m("", "_"), F);
        assert_eq!(m("a", ""), F);
        // Backtracking.
        assert_eq!(m("aaab", "%a%b"), T);
        assert_eq!(m("abab", "%ab"), T);
        assert_eq!(m("mississippi", "m%iss%pi"), T);
        // `_` is one char, not one byte.
        assert_eq!(m("é", "_"), T);
        assert_eq!(m("héllo", "h_llo"), T);
        assert_eq!(m("日本語", "日_語"), T);
        assert_eq!(m("日本語", "%語"), T);
        // NOT LIKE and NULLs.
        assert_eq!(ev(&like_e(t("abc"), t("a%"), true)).unwrap(), F);
        assert_eq!(ev(&like_e(t("abc"), t("z%"), true)).unwrap(), T);
        assert_eq!(ev(&like_e(N, t("a%"), false)).unwrap(), N);
        assert_eq!(ev(&like_e(t("a"), N, false)).unwrap(), N);
        assert_eq!(ev(&like_e(N, t("a%"), true)).unwrap(), N);
        assert!(is_mismatch(ev(&like_e(i(1), t("1"), false))));
        assert!(is_mismatch(ev(&like_e(t("1"), i(1), false))));
    }

    #[test]
    fn cast_to_int() {
        let c = |v| cast_e(v, DataType::Int);
        assert_eq!(c(i(4)).unwrap(), i(4));
        assert_eq!(c(f(3.9)).unwrap(), i(3));
        assert_eq!(c(f(-3.9)).unwrap(), i(-3));
        assert!(is_mismatch(c(f(1e19))));
        assert!(is_mismatch(c(f(-1e19))));
        assert!(is_mismatch(c(f(f64::NAN))));
        assert!(is_mismatch(c(f(f64::INFINITY))));
        assert_eq!(c(f(-9_223_372_036_854_775_808.0)).unwrap(), i(i64::MIN));
        assert_eq!(c(t(" 42 ")).unwrap(), i(42));
        assert_eq!(c(t("-7")).unwrap(), i(-7));
        assert!(is_mismatch(c(t("x"))));
        assert!(is_mismatch(c(t("1.5"))));
        assert_eq!(c(T).unwrap(), i(1));
        assert_eq!(c(F).unwrap(), i(0));
        assert_eq!(c(N).unwrap(), N);
    }

    #[test]
    fn cast_to_float() {
        let c = |v| cast_e(v, DataType::Float);
        assert_eq!(c(f(1.5)).unwrap(), f(1.5));
        assert_eq!(c(i(2)).unwrap(), f(2.0));
        assert_eq!(c(t(" 1.5 ")).unwrap(), f(1.5));
        assert_eq!(c(t("3")).unwrap(), f(3.0));
        assert!(is_mismatch(c(t("z"))));
        assert_eq!(c(T).unwrap(), f(1.0));
        assert_eq!(c(F).unwrap(), f(0.0));
        assert_eq!(c(N).unwrap(), N);
    }

    #[test]
    fn cast_to_text() {
        let c = |v| cast_e(v, DataType::Text);
        assert_eq!(c(t("a")).unwrap(), t("a"));
        assert_eq!(c(i(-5)).unwrap(), t("-5"));
        assert_eq!(c(f(1.5)).unwrap(), t("1.5"));
        assert_eq!(c(f(2.0)).unwrap(), t("2"));
        assert_eq!(c(T).unwrap(), t("true"));
        assert_eq!(c(F).unwrap(), t("false"));
        assert_eq!(c(N).unwrap(), N);
    }

    #[test]
    fn cast_to_bool() {
        let c = |v| cast_e(v, DataType::Bool);
        assert_eq!(c(T).unwrap(), T);
        assert_eq!(c(i(0)).unwrap(), F);
        assert_eq!(c(i(5)).unwrap(), T);
        assert_eq!(c(i(-1)).unwrap(), T);
        for s in ["true", "TRUE", "t", "T", "1"] {
            assert_eq!(c(t(s)).unwrap(), T, "{s}");
        }
        for s in ["false", "False", "f", "F", "0"] {
            assert_eq!(c(t(s)).unwrap(), F, "{s}");
        }
        assert!(is_mismatch(c(t("maybe"))));
        assert!(is_mismatch(c(t(""))));
        assert!(is_mismatch(c(f(1.0))));
        assert_eq!(c(N).unwrap(), N);
    }

    #[test]
    fn functions() {
        use ScalarFunc::*;
        assert_eq!(call(Abs, vec![i(-3)]).unwrap(), i(3));
        assert_eq!(call(Abs, vec![f(-2.5)]).unwrap(), f(2.5));
        assert_eq!(call(Abs, vec![i(i64::MIN)]), Err(DbError::TypeMismatch("integer overflow".into())));
        assert!(is_mismatch(call(Abs, vec![t("a")])));
        assert_eq!(call(Abs, vec![N]).unwrap(), N);

        assert_eq!(call(Round, vec![i(7)]).unwrap(), i(7));
        assert_eq!(call(Round, vec![i(7), i(-1)]).unwrap(), i(7));
        assert_eq!(call(Round, vec![f(2.5)]).unwrap(), f(3.0));
        assert_eq!(call(Round, vec![f(-2.5)]).unwrap(), f(-3.0));
        assert_eq!(call(Round, vec![f(2.4)]).unwrap(), f(2.0));
        assert_eq!(call(Round, vec![f(1234.5678), i(2)]).unwrap(), f(1234.57));
        assert_eq!(call(Round, vec![f(1234.5678), i(0)]).unwrap(), f(1235.0));
        assert_eq!(call(Round, vec![f(1234.5), i(-2)]).unwrap(), f(1200.0));
        assert_eq!(call(Round, vec![f(1250.0), i(-2)]).unwrap(), f(1300.0));
        assert_eq!(call(Round, vec![f(-1250.0), i(-2)]).unwrap(), f(-1300.0));
        assert_eq!(call(Round, vec![f(1.5), N]).unwrap(), N);
        assert_eq!(call(Round, vec![N]).unwrap(), N);
        assert!(is_mismatch(call(Round, vec![t("a")])));
        assert!(is_mismatch(call(Round, vec![f(1.5), f(1.0)])));
        assert!(is_mismatch(call(Round, vec![])));

        assert_eq!(call(Lower, vec![t("AbÉ")]).unwrap(), t("abé"));
        assert_eq!(call(Upper, vec![t("aBé")]).unwrap(), t("ABÉ"));
        assert_eq!(call(Lower, vec![N]).unwrap(), N);
        assert!(is_mismatch(call(Upper, vec![i(1)])));
        assert_eq!(call(Length, vec![t("héllo")]).unwrap(), i(5));
        assert_eq!(call(Length, vec![t("")]).unwrap(), i(0));
        assert_eq!(call(Length, vec![N]).unwrap(), N);
        assert!(is_mismatch(call(Length, vec![i(12)])));
    }

    #[test]
    fn coalesce() {
        use ScalarFunc::Coalesce;
        assert_eq!(call(Coalesce, vec![N, N, i(3), i(4)]).unwrap(), i(3));
        assert_eq!(call(Coalesce, vec![i(1), N]).unwrap(), i(1));
        assert_eq!(call(Coalesce, vec![N, N]).unwrap(), N);
        assert_eq!(call(Coalesce, vec![]).unwrap(), N);
        assert_eq!(call(Coalesce, vec![N, t("x")]).unwrap(), t("x"));
    }

    #[test]
    fn predict_and_aggregate_are_errors() {
        let p = Expr::Predict { model: "m".into(), args: vec![] };
        assert_eq!(
            ev(&p),
            Err(DbError::Internal("PREDICT must be planned by the ML operator".into()))
        );
        let a = Expr::Aggregate { func: crate::sql::AggFunc::Avg, arg: None };
        assert!(matches!(ev(&a), Err(DbError::Syntax(_))));
    }

    #[test]
    fn column_lookup() {
        let col = |name: &str, data_type| Column { name: name.into(), data_type, nullable: true };
        let schema = Schema::new(vec![col("id", DataType::Int), col("name", DataType::Text)]);
        let row = vec![Value::Int(3), Value::Text("bob".into())];
        assert_eq!(eval(&Expr::Column("name".into()), &schema, &row).unwrap(), Value::Text("bob".into()));
        let sum = Expr::Binary {
            left: Box::new(Expr::Column("id".into())),
            op: BinaryOp::Plus,
            right: lit(Value::Int(1)),
        };
        assert_eq!(eval(&sum, &schema, &row).unwrap(), Value::Int(4));
        assert_eq!(
            eval(&Expr::Column("nope".into()), &schema, &row),
            Err(DbError::ColumnNotFound("nope".into()))
        );
    }

    #[test]
    fn ambiguous_column_via_resolve() {
        let col = |name: &str| Column { name: name.into(), data_type: DataType::Int, nullable: true };
        let schema = Schema::new(vec![col("a.id"), col("b.id"), col("b.x")]);
        let row = vec![i(1), i(2), i(3)];
        let c = |n: &str| eval(&Expr::Column(n.into()), &schema, &row);
        assert!(matches!(c("id"), Err(DbError::Syntax(m)) if m.contains("ambiguous")));
        assert_eq!(c("a.id").unwrap(), i(1));
        assert_eq!(c("b.id").unwrap(), i(2));
        assert_eq!(c("x").unwrap(), i(3));
        assert_eq!(c("a.x"), Err(DbError::ColumnNotFound("a.x".into())));
    }

    #[test]
    fn is_true_only_for_true() {
        assert!(is_true(&T));
        assert!(!is_true(&F));
        assert!(!is_true(&Value::Null));
        assert!(!is_true(&Value::Int(1)));
    }

    #[test]
    fn display_names() {
        assert_eq!(display_name(&Expr::Column("id".into())), "id");
        assert_eq!(display_name(&Expr::Column("t.col".into())), "col");
        assert_eq!(display_name(&Expr::Literal(Value::Int(1))), "?column?");
        assert_eq!(display_name(&bin(Value::Int(1), BinaryOp::Plus, Value::Int(1))), "?column?");
        let agg = |func| Expr::Aggregate { func, arg: None };
        assert_eq!(display_name(&agg(crate::sql::AggFunc::Avg)), "avg");
        assert_eq!(display_name(&agg(crate::sql::AggFunc::Count)), "count");
        let func = |func| Expr::Function { func, args: vec![] };
        assert_eq!(display_name(&func(ScalarFunc::Round)), "round");
        assert_eq!(display_name(&func(ScalarFunc::Coalesce)), "coalesce");
        assert_eq!(display_name(&func(ScalarFunc::Length)), "length");
        assert_eq!(display_name(&Expr::Predict { model: "m".into(), args: vec![] }), "predict");
        let cast = Expr::Cast { expr: Box::new(Expr::Column("t.age".into())), to: DataType::Float };
        assert_eq!(display_name(&cast), "age");
    }
}
