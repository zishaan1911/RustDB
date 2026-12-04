use crate::client::Client;
use crate::result::ResultSet;
use crate::Result;

/// An explicit server-side transaction. Dropping it without commit/rollback rolls it back.
pub struct Transaction<'a> {
    client: &'a Client,
    id: u64,
    done: bool,
}

impl<'a> Transaction<'a> {
    pub(crate) fn new(client: &'a Client, id: u64) -> Transaction<'a> {
        Transaction { client, id, done: false }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn query(&self, sql: &str) -> Result<Vec<ResultSet>> {
        self.client.run(sql, Some(self.id))
    }

    pub fn execute(&self, sql: &str) -> Result<u64> {
        Ok(self.query(sql)?.iter().map(|r| r.rows_affected).sum())
    }

    pub fn commit(mut self) -> Result<()> {
        self.finish("commit")
    }

    pub fn rollback(mut self) -> Result<()> {
        self.finish("rollback")
    }

    fn finish(&mut self, action: &str) -> Result<()> {
        self.done = true;
        self.client
            .call::<serde_json::Value>("POST", &format!("/transactions/{}/{action}", self.id), "", None)
            .map(|_| ())
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        if !self.done {
            let _ = self.finish("rollback");
        }
    }
}
