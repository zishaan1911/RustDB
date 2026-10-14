//! Row codec: `Vec<Value>` <-> bytes, according to a `Schema`. (No MVCC header here.)
//!
//! Format: a null bitmap of ceil(n/8) bytes (bit i of byte i/8 set = column i is NULL), then for
//! each non-null column in order: Int = 8 bytes i64 LE; Bool = 1 byte (0/1);
//! Text = u32 LE byte length + UTF-8 bytes.

use crate::catalog::Schema;
use crate::error::DbResult;
use crate::executor::value::Value;

/// `DbError::TypeMismatch` if the value count differs from the schema, a value's type does not
/// match its column, or a NULL is given for a non-nullable column.
pub fn encode_row(schema: &Schema, values: &[Value]) -> DbResult<Vec<u8>> {
    todo!()
}

/// `DbError::Storage` if the bytes are truncated or malformed (including invalid UTF-8).
pub fn decode_row(schema: &Schema, bytes: &[u8]) -> DbResult<Vec<Value>> {
    todo!()
}
