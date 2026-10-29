use std::sync::Arc;

use rustdb_server::api::router;
use rustdb_server::config::Config;
use rustdb_server::executor::Database;

#[tokio::main]
async fn main() {
    let config = Config::from_env().unwrap_or_else(|e| {
        eprintln!("config error: {e}");
        std::process::exit(1);
    });
    let db = Database::open(&config.data_dir).unwrap_or_else(|e| {
        eprintln!("failed to open database: {e}");
        std::process::exit(1);
    });
    println!(
        "rustdb listening on {} (data: {})",
        config.addr,
        config.data_dir.display()
    );
    if let Err(e) = axum::Server::bind(&config.addr)
        .serve(router(Arc::new(db)).into_make_service())
        .await
    {
        eprintln!("server error: {e}");
        std::process::exit(1);
    }
}
