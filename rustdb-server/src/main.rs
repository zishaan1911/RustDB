use std::sync::Arc;

use rustdb_server::api::router;
use rustdb_server::catalog::api_keys::FileKeyStore;
use rustdb_server::config::Config;
use rustdb_server::executor::Database;
use rustdb_server::security::auth::api_key::{generate_api_key, ApiRole};
use rustdb_server::security::auth::audit::init_audit_log;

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

#[tokio::main]
async fn main() {
    let config = Config::from_env().unwrap_or_else(|e| fail(format!("config error: {e}")));

    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("create-key") {
        create_key(&config, args.get(2).map(String::as_str));
        return;
    }

    let keys = FileKeyStore::open(&config.data_dir)
        .unwrap_or_else(|e| fail(format!("failed to open key store: {e}")));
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

    let db = Database::open(&config.data_dir)
        .unwrap_or_else(|e| fail(format!("failed to open database: {e}")));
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
    let app = router(Arc::new(db), auth_on.then(|| Arc::new(keys)));
    if let Err(e) = axum::Server::bind(&config.addr)
        .serve(app.into_make_service())
        .await
    {
        fail(format!("server error: {e}"));
    }
}
