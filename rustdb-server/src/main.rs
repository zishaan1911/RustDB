use std::sync::Arc;

use rustdb_server::api::router;
use rustdb_server::catalog::api_keys::FileKeyStore;
use rustdb_server::config::Config;
use rustdb_server::executor::engine::Options;
use rustdb_server::executor::Database;
use rustdb_server::security::auth::api_key::{generate_api_key, ApiKey, ApiRole};
use rustdb_server::security::auth::audit::init_audit_log;
use rustdb_server::security::auth::hashing::hash_api_key;

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("{msg}");
    std::process::exit(1);
}

fn create_key(config: &Config, role: Option<&str>) {
    let role = match role {
        Some("admin") => ApiRole::Admin,
        Some("read-write") => ApiRole::ReadWrite,
        Some("read-only") => ApiRole::ReadOnly,
        _ => fail("usage: rustdb-server create-key <admin|read-write|read-only>"),
    };
    let mut store = FileKeyStore::open(&config.data_dir)
        .unwrap_or_else(|e| fail(format!("failed to open key store: {e}")));
    let (key, pair) =
        generate_api_key(role).unwrap_or_else(|e| fail(format!("failed to generate key: {e}")));
    store.add(key).unwrap_or_else(|e| fail(format!("failed to store key: {e}")));
    // The secret is only ever shown here; restart a running server to load the new key.
    println!("{}.{}", pair.key_id, pair.secret);
}

/// Store `RUSTDB_BOOTSTRAP_KEY` (`<key_id>.<secret>`) as an admin key. The secret is never printed.
fn bootstrap_key(store: &mut FileKeyStore, token: &str) {
    let (id, secret) = token.split_once('.').unwrap_or_else(|| {
        fail("RUSTDB_BOOTSTRAP_KEY must be <key_id>.<secret>")
    });
    if id.is_empty()
        || id.len() > 64
        || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        fail("RUSTDB_BOOTSTRAP_KEY: key_id must be 1-64 characters of [A-Za-z0-9_-]");
    }
    if secret.len() < 32 {
        fail("RUSTDB_BOOTSTRAP_KEY: secret must be at least 32 characters");
    }
    let key_hash =
        hash_api_key(secret).unwrap_or_else(|e| fail(format!("failed to hash bootstrap key: {e}")));
    let created_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0);
    let key = ApiKey { id: id.to_string(), key_hash, role: ApiRole::Admin, created_at, revoked: false };
    store.add(key).unwrap_or_else(|e| fail(format!("failed to store bootstrap key: {e}")));
    println!("bootstrap admin key '{id}' stored");
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--version") {
        println!("rustdb-server {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    let config = Config::from_env().unwrap_or_else(|e| fail(format!("config error: {e}")));

    if args.get(1).map(String::as_str) == Some("create-key") {
        create_key(&config, args.get(2).map(String::as_str));
        return;
    }

    let mut keys = FileKeyStore::open(&config.data_dir)
        .unwrap_or_else(|e| fail(format!("failed to open key store: {e}")));
    if keys.is_empty() {
        if let Ok(token) = std::env::var("RUSTDB_BOOTSTRAP_KEY") {
            bootstrap_key(&mut keys, &token);
        }
    }
    let auth_on = !keys.is_empty() || config.require_auth;
    if config.require_auth && keys.is_empty() {
        fail("RUSTDB_REQUIRE_AUTH is set but there are no API keys: run `rustdb-server create-key <role>` first");
    }
    if !config.addr.ip().is_loopback() && !auth_on {
        fail(format!(
            "refusing to listen on non-loopback address {} without auth: create an API key with `rustdb-server create-key <role>`",
            config.addr
        ));
    }

    let db = Database::open_with(&config.data_dir, Options { cache_pages: config.cache_pages, ..Default::default() })
        .unwrap_or_else(|e| fail(format!("failed to open database: {e}")));
    let db = Arc::new(db);
    if auth_on {
        let path = config.data_dir.join("audit.log");
        init_audit_log(&path).unwrap_or_else(|e| fail(format!("failed to open {}: {e}", path.display())));
    }
    println!(
        "rustdb listening on {} (data: {}, auth: {})",
        config.addr,
        config.data_dir.display(),
        if auth_on { "on" } else { "off" }
    );
    // The API reads the slow-query threshold from the environment when it builds the router.
    std::env::set_var("RUSTDB_SLOW_QUERY_MS", config.slow_query_ms.to_string());
    let app = router(db.clone(), auth_on.then(|| Arc::new(keys)), config.ui_dir.clone());
    if let Err(e) = axum::Server::bind(&config.addr)
        .serve(app.into_make_service())
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
    {
        fail(format!("server error: {e}"));
    }

    match db.checkpoint() {
        Ok(true) => println!("shutdown: checkpoint complete"),
        Ok(false) => println!("shutdown: checkpoint skipped (transactions still active)"),
        Err(e) => fail(format!("shutdown checkpoint failed: {e}")),
    }
}
