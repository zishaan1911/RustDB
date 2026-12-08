mod backup;
mod restore;
mod storage;
mod verify;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "rustdb-backup", about = "Create, verify and restore RustDB backups")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Ask a running server to write a backup
    Create {
        #[arg(long, env = "RUSTDB_URL", default_value = "http://127.0.0.1:5433")]
        url: String,
        #[arg(long, env = "RUSTDB_TOKEN")]
        token: Option<String>,
    },
    /// Check a backup directory (read-only)
    Verify { dir: PathBuf },
    /// Verify a backup, then copy it into an empty data directory
    Restore {
        backup_dir: PathBuf,
        data_dir: PathBuf,
        /// Also restore api_keys.json
        #[arg(long)]
        with_keys: bool,
    },
}

fn run(cmd: Cmd) -> Result<(), String> {
    match cmd {
        Cmd::Create { url, token } => {
            let (path, files, bytes) = backup::create(&url, token.as_deref()).map_err(|e| e.to_string())?;
            println!("backup written to {path}: {files} files, {bytes} bytes");
        }
        Cmd::Verify { dir } => {
            let checks = verify::verify(&dir);
            for c in &checks {
                match &c.error {
                    None => println!("ok    {}", c.file),
                    Some(e) => println!("FAIL  {}: {e}", c.file),
                }
            }
            if checks.iter().any(|c| c.error.is_some()) {
                return Err("verification failed".into());
            }
        }
        Cmd::Restore { backup_dir, data_dir, with_keys } => {
            let (files, bytes) = restore::restore(&backup_dir, &data_dir, with_keys).map_err(|e| e.to_string())?;
            println!("restored {files} files, {bytes} bytes into {}", data_dir.display());
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(Cli::parse().cmd) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
