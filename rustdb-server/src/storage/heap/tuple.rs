//! Row codec: `Vec<Value>` <-> bytes, according to a `Schema`. (No MVCC header here.)
//!
//! Format: a null bitmap of ceil(n/8) bytes (bit i of byte i/8 set = column i is NULL), then for
//! each non-null column in order: Int = 8 bytes i64 LE; Float = 8 bytes f64 LE; Bool = 1 byte (0/1);
//! Text = u32 LE byte length + UTF-8 bytes.

use crate::catalog::{DataType, Schema};
use crate::error::{DbError, DbResult};
use crate::executor::value::Value;

/// `DbError::TypeMismatch` if the value count differs from the schema, a value's type does not
/// match its column, or a NULL is given for a non-nullable column.
pub fn encode_row(schema: &Schema, values: &[Value]) -> DbResult<Vec<u8>> {
    let n = schema.columns.len();
    if values.len() != n {
        return Err(DbError::TypeMismatch(format!(
            "expected {} values, got {}",
            n,
            values.len()
        )));
    }
    let mut out = vec![0u8; n.div_ceil(8)];
    for (i, (col, v)) in schema.columns.iter().zip(values).enumerate() {
        match (col.data_type, v) {
            (_, Value::Null) => {
                if !col.nullable {
                    return Err(DbError::TypeMismatch(format!(
                        "column {} is NOT NULL",
                        col.name
                    )));
                }
                out[i / 8] |= 1 << (i % 8);
            }
            (DataType::Int, Value::Int(x)) => out.extend_from_slice(&x.to_le_bytes()),
            (DataType::Float, Value::Float(x)) => out.extend_from_slice(&x.to_le_bytes()),
            // An integer literal is a valid value for a Float column.
            (DataType::Float, Value::Int(x)) => out.extend_from_slice(&(*x as f64).to_le_bytes()),
            (DataType::Bool, Value::Bool(b)) => out.push(*b as u8),
            (DataType::Text, Value::Text(s)) => {
                let len = u32::try_from(s.len()).map_err(|_| {
                    DbError::TypeMismatch(format!("column {}: text too long", col.name))
                })?;
                out.extend_from_slice(&len.to_le_bytes());
                out.extend_from_slice(s.as_bytes());
            }
            _ => {
                return Err(DbError::TypeMismatch(format!(
                    "column {} expects {:?}",
                    col.name, col.data_type
                )))
            }
        }
    }
    Ok(out)
}

/// `DbError::Storage` if the bytes are truncated or malformed (including invalid UTF-8).
pub fn decode_row(schema: &Schema, bytes: &[u8]) -> DbResult<Vec<Value>> {
    let n = schema.columns.len();
    let bitmap = bytes
        .get(..n.div_ceil(8))
        .ok_or_else(|| DbError::Storage("truncated row: null bitmap".into()))?;
    let mut pos = bitmap.len();
    let mut take = |len: usize| take_bytes(bytes, &mut pos, len);
    let mut row = Vec::with_capacity(n);
    for (i, col) in schema.columns.iter().enumerate() {
        if bitmap[i / 8] & (1 << (i % 8)) != 0 {
            row.push(Value::Null);
            continue;
        }
        row.push(match col.data_type {
            DataType::Int => Value::Int(i64::from_le_bytes(take(8)?.try_into().unwrap())),
            DataType::Float => Value::Float(f64::from_le_bytes(take(8)?.try_into().unwrap())),
            DataType::Bool => match take(1)?[0] {
                0 => Value::Bool(false),
                1 => Value::Bool(true),
                b => return Err(DbError::Storage(format!("invalid bool byte {}", b))),
            },
            DataType::Text => {
                let len = u32::from_le_bytes(take(4)?.try_into().unwrap()) as usize;
                let s = std::str::from_utf8(take(len)?)
                    .map_err(|e| DbError::Storage(format!("invalid utf-8: {}", e)))?;
                Value::Text(s.to_string())
            }
        });
    }
    Ok(row)
}

fn take_bytes<'a>(bytes: &'a [u8], pos: &mut usize, len: usize) -> DbResult<&'a [u8]> {
    let end = pos
        .checked_add(len)
        .ok_or_else(|| DbError::Storage("row length overflow".into()))?;
    let s = bytes
        .get(*pos..end)
        .ok_or_else(|| DbError::Storage("truncated row".into()))?;
    *pos = end;
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Column;

    fn col(name: &str, data_type: DataType, nullable: bool) -> Column {
        Column { name: name.into(), data_type, nullable }
    }

    fn schema() -> Schema {
        Schema::new(vec![
            col("id", DataType::Int, false),
            col("name", DataType::Text, true),
            col("ok", DataType::Bool, true),
        ])
    }

    #[test]
    fn round_trip_with_nulls() {
        let s = schema();
        for row in [
            vec![Value::Int(-5), Value::Text("héllo".into()), Value::Bool(true)],
            vec![Value::Int(1), Value::Null, Value::Bool(false)],
            vec![Value::Int(i64::MAX), Value::Text(String::new()), Value::Null],
            vec![Value::Int(0), Value::Null, Value::Null],
        ] {
            let bytes = encode_row(&s, &row).unwrap();
            assert_eq!(decode_row(&s, &bytes).unwrap(), row);
        }
    }

    #[test]
    fn float_round_trip_and_int_coercion() {
        let s = Schema::new(vec![col("f", DataType::Float, true), col("g", DataType::Float, true)]);
        let row = vec![Value::Float(-1.5e300), Value::Null];
        let bytes = encode_row(&s, &row).unwrap();
        assert_eq!(bytes.len(), 1 + 8);
        assert_eq!(decode_row(&s, &bytes).unwrap(), row);
        let bytes = encode_row(&s, &[Value::Int(3), Value::Float(0.25)]).unwrap();
        assert_eq!(decode_row(&s, &bytes).unwrap(), vec![Value::Float(3.0), Value::Float(0.25)]);
        assert!(matches!(
            encode_row(&s, &[Value::Text("x".into()), Value::Null]),
            Err(DbError::TypeMismatch(_))
        ));
        assert!(matches!(decode_row(&s, &bytes[..bytes.len() - 1]), Err(DbError::Storage(_))));
    }

    #[test]
    fn float_into_int_column_is_mismatch() {
        let s = Schema::new(vec![col("i", DataType::Int, true)]);
        assert!(matches!(encode_row(&s, &[Value::Float(1.0)]), Err(DbError::TypeMismatch(_))));
    }

    #[test]
    fn encode_rejects_bad_input() {
        let s = schema();
        let wrong_type = [Value::Text("x".into()), Value::Null, Value::Null];
        assert!(matches!(encode_row(&s, &wrong_type), Err(DbError::TypeMismatch(m)) if m.contains("id")));
        let null_pk = [Value::Null, Value::Null, Value::Null];
        assert!(matches!(encode_row(&s, &null_pk), Err(DbError::TypeMismatch(m)) if m.contains("id")));
        assert!(matches!(encode_row(&s, &[Value::Int(1)]), Err(DbError::TypeMismatch(_))));
    }

    #[test]
    fn decode_rejects_truncated_and_malformed() {
        let s = schema();
        let bytes = encode_row(&s, &[Value::Int(9), Value::Text("abc".into()), Value::Bool(true)]).unwrap();
        for cut in 0..bytes.len() {
            assert!(matches!(decode_row(&s, &bytes[..cut]), Err(DbError::Storage(_))), "cut {}", cut);
        }
        // Text length claims far more bytes than exist.
        let mut bad = bytes.clone();
        bad[9..13].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(decode_row(&s, &bad), Err(DbError::Storage(_))));
        // Invalid UTF-8.
        let mut bad = bytes;
        bad[13] = 0xFF;
        assert!(matches!(decode_row(&s, &bad), Err(DbError::Storage(_))));
    }
}
