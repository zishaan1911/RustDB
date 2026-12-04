//! Blocking Rust client for the RustDB HTTP API.
mod client;
mod error;
mod result;
mod transaction;
mod types;

pub use client::Client;
pub use error::Error;
pub use result::ResultSet;
pub use transaction::Transaction;
pub use types::{ColumnInfo, IndexInfo, ModelInfo, TableInfo, Value};

pub type Result<T> = std::result::Result<T, Error>;
