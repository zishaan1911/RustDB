//! Expression evaluation with SQL three-valued logic.

use std::cmp::Ordering;

use crate::catalog::Schema;
use crate::error::{DbError, DbResult};
use crate::executor::value::Value;
use crate::sql::{BinaryOp, Expr};

/// Evaluate `expr` against `row` (laid out as `schema`; pass an empty schema and row for
/// constant expressions).
///
/// - Column: `DbError::ColumnNotFound` if not in `schema`.
/// - Comparisons (= <> < <= > >=): both sides the same type (Int/Text/Bool; Text compares
///   lexically, false < true), else `DbError::TypeMismatch`. NULL on either side -> NULL.
/// - AND/OR/NOT: operands must be Bool or NULL (else TypeMismatch); Kleene logic
///   (FALSE AND NULL = FALSE, TRUE OR NULL = TRUE, otherwise NULL propagates).
/// - + - * / %: Int only (else TypeMismatch); NULL propagates; checked arithmetic, overflow
///   is TypeMismatch("integer overflow"); division or modulo by zero is TypeMismatch("division by zero").
/// - Neg: Int only, checked. IsNull: never NULL itself.
pub fn eval(expr: &Expr, schema: &Schema, row: &[Value]) -> DbResult<Value> {
    match expr {
        Expr::Literal(v) => Ok(v.clone()),
        Expr::Column(name) => {
            let i = schema
                .index_of(name)
                .ok_or_else(|| DbError::ColumnNotFound(name.clone()))?;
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
                _ => compare(*op, l, r),
            }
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

/// Output column name for a projected expression with no alias: the column name for
/// `Expr::Column`, the function name for an aggregate, otherwise `"?column?"`.
pub fn display_name(expr: &Expr) -> String {
    match expr {
        Expr::Column(name) => name.clone(),
        Expr::Aggregate { func, .. } => format!("{func:?}").to_lowercase(),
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

fn compare(op: BinaryOp, l: Value, r: Value) -> DbResult<Value> {
    let ord = match (&l, &r) {
        (Value::Null, _) | (_, Value::Null) => return Ok(Value::Null),
        (Value::Int(a), Value::Int(b)) => a.cmp(b),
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
    let (a, b) = match (&l, &r) {
        (Value::Null, Value::Null | Value::Int(_)) | (Value::Int(_), Value::Null) => {
            return Ok(Value::Null)
        }
        (Value::Int(a), Value::Int(b)) => (*a, *b),
        _ => {
            return Err(DbError::TypeMismatch(format!(
                "arithmetic needs integers, got {l:?} and {r:?}"
            )))
        }
    };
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
    res.map(Value::Int).ok_or_else(overflow)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Column, DataType};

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

    const T: Value = Value::Bool(true);
    const F: Value = Value::Bool(false);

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
        let i = Value::Int;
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
    fn is_true_only_for_true() {
        assert!(is_true(&T));
        assert!(!is_true(&F));
        assert!(!is_true(&Value::Null));
        assert!(!is_true(&Value::Int(1)));
    }

    #[test]
    fn display_names() {
        assert_eq!(display_name(&Expr::Column("id".into())), "id");
        assert_eq!(display_name(&Expr::Literal(Value::Int(1))), "?column?");
        assert_eq!(display_name(&bin(Value::Int(1), BinaryOp::Plus, Value::Int(1))), "?column?");
    }
}
