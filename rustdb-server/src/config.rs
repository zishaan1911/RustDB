use std::net::SocketAddr;
use std::path::PathBuf;

/// Server settings: an optional TOML file (`RUSTDB_CONFIG`), overridden by environment variables.
#[derive(Debug, Clone)]
pub struct Config {
    /// Directory holding the catalog, table files and WAL. Env `RUSTDB_DATA_DIR`, default `./data`.
    pub data_dir: PathBuf,
    /// Listen address. Env `RUSTDB_ADDR`, default `127.0.0.1:5433` (loopback: auth is optional there).
    pub addr: SocketAddr,
    /// Require API keys on `/query` even if none exist yet (startup then fails until one is
    /// created). Env `RUSTDB_REQUIRE_AUTH` ("1"/"true"), default false.
    pub require_auth: bool,
    /// Queries slower than this many milliseconds are logged. Env `RUSTDB_SLOW_QUERY_MS`, default 1000.
    pub slow_query_ms: u64,
    /// Most clean pages each table caches (8 KiB each). Env `RUSTDB_CACHE_PAGES`, default 4096.
    pub cache_pages: usize,
    /// Directory of static web UI files to serve. Env `RUSTDB_UI_DIR`, default none.
    pub ui_dir: Option<PathBuf>,
}

/// Same keys as `Config`, all optional; unknown keys are rejected so typos do not pass silently.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    data_dir: Option<PathBuf>,
    addr: Option<String>,
    require_auth: Option<bool>,
    slow_query_ms: Option<u64>,
    cache_pages: Option<usize>,
    ui_dir: Option<PathBuf>,
}

fn number<T: std::str::FromStr>(name: &str, value: &str) -> Result<T, String> {
    value.parse().map_err(|_| format!("invalid {name} '{value}': expected a non-negative integer"))
}

impl Config {
    pub fn from_env() -> Result<Config, String> {
        let file = match std::env::var("RUSTDB_CONFIG") {
            Ok(path) => Some(
                std::fs::read_to_string(&path).map_err(|e| format!("cannot read config file '{path}': {e}"))?,
            ),
            Err(_) => None,
        };
        Self::parse(file.as_deref(), &|k| std::env::var(k).ok())
    }

    /// `file` is the TOML text, `env` looks up an environment variable.
    pub fn parse(file: Option<&str>, env: &dyn Fn(&str) -> Option<String>) -> Result<Config, String> {
        let f = match file {
            Some(text) => toml::from_str::<FileConfig>(text).map_err(|e| format!("invalid config file: {e}"))?,
            None => FileConfig {
                data_dir: None,
                addr: None,
                require_auth: None,
                slow_query_ms: None,
                cache_pages: None,
                ui_dir: None,
            },
        };

        let addr = env("RUSTDB_ADDR").or(f.addr).unwrap_or_else(|| "127.0.0.1:5433".to_string());
        let addr = addr
            .parse::<SocketAddr>()
            .map_err(|e| format!("invalid RUSTDB_ADDR '{addr}': {e}"))?;
        let require_auth = match env("RUSTDB_REQUIRE_AUTH") {
            Some(v) => matches!(v.as_str(), "1" | "true"),
            None => f.require_auth.unwrap_or(false),
        };
        let slow_query_ms = match env("RUSTDB_SLOW_QUERY_MS") {
            Some(v) => number("RUSTDB_SLOW_QUERY_MS", &v)?,
            None => f.slow_query_ms.unwrap_or(1000),
        };
        let cache_pages = match env("RUSTDB_CACHE_PAGES") {
            Some(v) => number("RUSTDB_CACHE_PAGES", &v)?,
            None => f.cache_pages.unwrap_or(4096),
        };
        Ok(Config {
            data_dir: env("RUSTDB_DATA_DIR").map(PathBuf::from).or(f.data_dir).unwrap_or_else(|| PathBuf::from("./data")),
            addr,
            require_auth,
            slow_query_ms,
            cache_pages,
            ui_dir: env("RUSTDB_UI_DIR").map(PathBuf::from).or(f.ui_dir),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn defaults() {
        let c = Config::parse(None, &no_env).unwrap();
        assert_eq!(c.data_dir, PathBuf::from("./data"));
        assert_eq!(c.addr, "127.0.0.1:5433".parse::<SocketAddr>().unwrap());
        assert!(!c.require_auth);
        assert_eq!(c.slow_query_ms, 1000);
        assert_eq!(c.cache_pages, 4096);
        assert_eq!(c.ui_dir, None);
    }

    #[test]
    fn file_only() {
        let toml = r#"
            data_dir = "/var/lib/rustdb"
            addr = "0.0.0.0:8080"
            require_auth = true
            slow_query_ms = 200
            cache_pages = 10
            ui_dir = "/ui"
        "#;
        let c = Config::parse(Some(toml), &no_env).unwrap();
        assert_eq!(c.data_dir, PathBuf::from("/var/lib/rustdb"));
        assert_eq!(c.addr.port(), 8080);
        assert!(c.require_auth);
        assert_eq!(c.slow_query_ms, 200);
        assert_eq!(c.cache_pages, 10);
        assert_eq!(c.ui_dir, Some(PathBuf::from("/ui")));
    }

    #[test]
    fn partial_file_keeps_defaults() {
        let c = Config::parse(Some("cache_pages = 7"), &no_env).unwrap();
        assert_eq!(c.cache_pages, 7);
        assert_eq!(c.slow_query_ms, 1000);
    }

    #[test]
    fn env_overrides_file() {
        let toml = "data_dir = \"/a\"\naddr = \"0.0.0.0:1\"\nrequire_auth = true\nslow_query_ms = 5\ncache_pages = 6\nui_dir = \"/u\"";
        let env = |k: &str| match k {
            "RUSTDB_DATA_DIR" => Some("/tmp/x".to_string()),
            "RUSTDB_ADDR" => Some("127.0.0.1:9".to_string()),
            "RUSTDB_REQUIRE_AUTH" => Some("0".to_string()),
            "RUSTDB_SLOW_QUERY_MS" => Some("50".to_string()),
            "RUSTDB_CACHE_PAGES" => Some("60".to_string()),
            "RUSTDB_UI_DIR" => Some("/other".to_string()),
            _ => None,
        };
        let c = Config::parse(Some(toml), &env).unwrap();
        assert_eq!(c.data_dir, PathBuf::from("/tmp/x"));
        assert_eq!(c.addr.port(), 9);
        assert!(!c.require_auth);
        assert_eq!(c.slow_query_ms, 50);
        assert_eq!(c.cache_pages, 60);
        assert_eq!(c.ui_dir, Some(PathBuf::from("/other")));
    }

    #[test]
    fn require_auth_values() {
        assert!(Config::parse(None, &|k| (k == "RUSTDB_REQUIRE_AUTH").then(|| "true".to_string())).unwrap().require_auth);
        assert!(Config::parse(None, &|k| (k == "RUSTDB_REQUIRE_AUTH").then(|| "1".to_string())).unwrap().require_auth);
        assert!(!Config::parse(None, &|k| (k == "RUSTDB_REQUIRE_AUTH").then(|| "no".to_string())).unwrap().require_auth);
    }

    #[test]
    fn bad_toml_is_error() {
        let err = Config::parse(Some("addr = = 1"), &no_env).unwrap_err();
        assert!(err.contains("invalid config file"));
    }

    #[test]
    fn unknown_key_is_error() {
        let err = Config::parse(Some("adress = \"x\""), &no_env).unwrap_err();
        assert!(err.contains("invalid config file"));
    }

    #[test]
    fn bad_address_is_error() {
        let err = Config::parse(Some("addr = \"not-an-addr\""), &no_env).unwrap_err();
        assert!(err.contains("RUSTDB_ADDR"));
    }

    #[test]
    fn bad_numbers_are_errors() {
        let env = |k: &str| (k == "RUSTDB_CACHE_PAGES").then(|| "many".to_string());
        assert!(Config::parse(None, &env).unwrap_err().contains("RUSTDB_CACHE_PAGES"));
        let env = |k: &str| (k == "RUSTDB_SLOW_QUERY_MS").then(|| "-1".to_string());
        assert!(Config::parse(None, &env).unwrap_err().contains("RUSTDB_SLOW_QUERY_MS"));
        assert!(Config::parse(Some("cache_pages = \"x\""), &no_env).is_err());
    }
}
