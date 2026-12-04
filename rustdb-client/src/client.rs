use crate::result::ResultSet;
use crate::transaction::Transaction;
use crate::types::{ModelInfo, TableInfo};
use crate::{Error, Result};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct Client {
    agent: ureq::Agent,
    base: String,
    token: Option<String>,
}

#[derive(Deserialize)]
struct Results {
    results: Vec<ResultSet>,
}

impl Client {
    pub fn new(base_url: &str) -> Client {
        Client {
            agent: ureq::AgentBuilder::new().timeout(Duration::from_secs(30)).build(),
            base: base_url.trim_end_matches('/').to_string(),
            token: None,
        }
    }

    pub fn with_token(mut self, token: &str) -> Client {
        self.token = Some(token.to_string());
        self
    }

    /// Sends one request and decodes the JSON body; non-2xx becomes `Error::Server`.
    pub(crate) fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: &str,
        txn: Option<u64>,
    ) -> Result<T> {
        let mut req = self.agent.request(method, &format!("{}{}", self.base, path));
        if let Some(t) = &self.token {
            req = req.set("Authorization", &format!("Bearer {t}"));
        }
        if let Some(id) = txn {
            req = req.set("X-Transaction-Id", &id.to_string());
        }
        let resp = match req.send_string(body) {
            Ok(r) => r,
            Err(ureq::Error::Status(status, r)) => return Err(server_error(status, r)),
            Err(ureq::Error::Transport(t)) => return Err(Error::Transport(t.to_string())),
        };
        resp.into_json().map_err(|e| Error::Decode(e.to_string()))
    }

    pub(crate) fn run(&self, sql: &str, txn: Option<u64>) -> Result<Vec<ResultSet>> {
        Ok(self.call::<Results>("POST", "/query", sql, txn)?.results)
    }

    pub fn query(&self, sql: &str) -> Result<Vec<ResultSet>> {
        self.run(sql, None)
    }

    /// The last statement's result set (convenience).
    pub fn query_one(&self, sql: &str) -> Result<ResultSet> {
        self.query(sql)?.pop().ok_or_else(|| Error::Decode("empty results".into()))
    }

    /// Sum of rows_affected.
    pub fn execute(&self, sql: &str) -> Result<u64> {
        Ok(self.query(sql)?.iter().map(|r| r.rows_affected).sum())
    }

    pub fn begin(&self) -> Result<Transaction<'_>> {
        #[derive(Deserialize)]
        struct Begin {
            transaction_id: u64,
        }
        let b: Begin = self.call("POST", "/transactions", "", None)?;
        Ok(Transaction::new(self, b.transaction_id))
    }

    pub fn tables(&self) -> Result<Vec<TableInfo>> {
        #[derive(Deserialize)]
        struct T {
            tables: Vec<TableInfo>,
        }
        Ok(self.call::<T>("GET", "/tables", "", None)?.tables)
    }

    pub fn models(&self) -> Result<Vec<ModelInfo>> {
        #[derive(Deserialize)]
        struct M {
            models: Vec<ModelInfo>,
        }
        Ok(self.call::<M>("GET", "/models", "", None)?.models)
    }

    pub fn health(&self) -> Result<()> {
        self.call::<serde_json::Value>("GET", "/health", "", None).map(|_| ())
    }

    pub fn checkpoint(&self) -> Result<bool> {
        #[derive(Deserialize)]
        struct C {
            checkpointed: bool,
        }
        Ok(self.call::<C>("POST", "/admin/checkpoint", "", None)?.checkpointed)
    }

    pub fn vacuum(&self) -> Result<u64> {
        #[derive(Deserialize)]
        struct V {
            removed: u64,
        }
        Ok(self.call::<V>("POST", "/admin/vacuum", "", None)?.removed)
    }

    /// (server-side path, files, bytes)
    pub fn backup(&self) -> Result<(String, u64, u64)> {
        #[derive(Deserialize)]
        struct B {
            path: String,
            files: u64,
            bytes: u64,
        }
        let b: B = self.call("POST", "/admin/backup", "", None)?;
        Ok((b.path, b.files, b.bytes))
    }
}

fn server_error(status: u16, resp: ureq::Response) -> Error {
    let text = resp.into_string().unwrap_or_default();
    let parsed = serde_json::from_str::<serde_json::Value>(&text).ok().and_then(|v| {
        let e = v.get("error")?;
        Some((e.get("code")?.as_str()?.to_string(), e.get("message")?.as_str()?.to_string()))
    });
    match parsed {
        Some((code, message)) => Error::Server { status, code, message },
        None => Error::Server { status, code: format!("HTTP_{status}"), message: text },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_trailing_slash() {
        assert_eq!(Client::new("http://h:1//").base, "http://h:1");
    }

    #[test]
    fn unreachable_server_is_transport_error() {
        let c = Client::new("http://127.0.0.1:1");
        assert!(matches!(c.health(), Err(Error::Transport(_))));
    }
}
