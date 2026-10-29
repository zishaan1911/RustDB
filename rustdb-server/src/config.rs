use std::net::SocketAddr;
use std::path::PathBuf;

/// Server settings, read from the environment.
#[derive(Debug, Clone)]
pub struct Config {
    /// Directory holding the catalog, table files and WAL. Env `RUSTDB_DATA_DIR`, default `./data`.
    pub data_dir: PathBuf,
    /// Listen address. Env `RUSTDB_ADDR`, default `127.0.0.1:5433` (loopback: the API has no auth yet).
    pub addr: SocketAddr,
}

impl Config {
    pub fn from_env() -> Result<Config, String> {
        Self::parse(
            std::env::var("RUSTDB_DATA_DIR").ok(),
            std::env::var("RUSTDB_ADDR").ok(),
        )
    }

    fn parse(data_dir: Option<String>, addr: Option<String>) -> Result<Config, String> {
        let addr = addr.unwrap_or_else(|| "127.0.0.1:5433".to_string());
        let addr = addr
            .parse::<SocketAddr>()
            .map_err(|e| format!("invalid RUSTDB_ADDR '{addr}': {e}"))?;
        let data_dir = PathBuf::from(data_dir.unwrap_or_else(|| "./data".to_string()));
        Ok(Config { data_dir, addr })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults() {
        let c = Config::parse(None, None).unwrap();
        assert_eq!(c.data_dir, PathBuf::from("./data"));
        assert_eq!(c.addr, "127.0.0.1:5433".parse::<SocketAddr>().unwrap());
    }

    #[test]
    fn overrides() {
        let c = Config::parse(Some("/tmp/x".into()), Some("0.0.0.0:8080".into())).unwrap();
        assert_eq!(c.data_dir, PathBuf::from("/tmp/x"));
        assert_eq!(c.addr.port(), 8080);
    }

    #[test]
    fn bad_address_is_error() {
        let err = Config::parse(None, Some("not-an-addr".into())).unwrap_err();
        assert!(err.contains("RUSTDB_ADDR"));
    }
}
