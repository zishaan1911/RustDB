//! The database: catalog + heap files + WAL + transactions behind one lock.

use std::path::Path;

use crate::error::DbResult;
use crate::executor::result_set::QueryResult;

pub struct Database {}

impl Database {
    /// Open (or create) the database in `data_dir`, replaying the WAL after a crash.
    pub fn open(data_dir: &Path) -> DbResult<Database> {
        todo!()
    }

    /// Run every `;`-separated statement in `sql` as ONE transaction (snapshot isolation).
    /// Returns one result per statement. On any error the transaction is rolled back and the
    /// error returned. Safe to call from many threads.
    pub fn execute(&self, sql: &str) -> DbResult<Vec<QueryResult>> {
        todo!()
    }
}
