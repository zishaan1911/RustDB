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
        todo!()
    }
}
