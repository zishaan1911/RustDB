mod commands;
mod completion;
mod export;
mod formatting;
mod repl;

use clap::Parser;
use formatting::Format;
use repl::Session;
use rustdb_client::Client;
use std::fs::File;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "rustdb", version, about = "Interactive SQL shell for RustDB")]
struct Args {
    /// Server base URL
    #[arg(long, env = "RUSTDB_URL", default_value = "http://127.0.0.1:5433")]
    url: String,
    /// API key (key_id.secret)
    #[arg(long, env = "RUSTDB_TOKEN")]
    token: Option<String>,
    /// Run this SQL and exit
    #[arg(short = 'c', long = "command", conflicts_with = "file")]
    command: Option<String>,
    /// Run the SQL in this file and exit
    #[arg(short = 'f', long)]
    file: Option<PathBuf>,
    #[arg(long, value_enum, default_value_t = Format::Table)]
    format: Format,
    /// Write results to this file instead of stdout
    #[arg(short = 'o', long)]
    output: Option<PathBuf>,
}

fn main() -> ExitCode {
    let args = Args::parse();
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Args) -> Result<(), String> {
    let mut client = Client::new(&args.url);
    if let Some(t) = &args.token {
        client = client.with_token(t);
    }
    let out = match &args.output {
        Some(p) => Some(File::create(p).map_err(|e| format!("{}: {e}", p.display()))?),
        None => None,
    };
    let mut session = Session::new(&client, args.format, out);
    if let Some(sql) = args.command {
        return session.run_sql(&sql);
    }
    if let Some(path) = args.file {
        let sql = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        return session.run_sql(&sql);
    }
    repl::run(&mut session)
}
