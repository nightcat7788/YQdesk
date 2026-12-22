//! The CLI shell around the library: parse the bind address, the database
//! path and the registration code, run the API, and print a first-run
//! generated code exactly once. The relay's arguments arrive with Task 8.

use std::net::SocketAddr;
use std::path::PathBuf;

use clap::Parser;
use yq_server::{ServerOpts, run_api};

#[derive(Parser)]
struct Cli {
    /// HTTP bind address for the directory API.
    #[arg(long, default_value = "0.0.0.0:8710")]
    http: SocketAddr,
    /// Path to the SQLite database file (created on first run).
    #[arg(long)]
    db: PathBuf,
    /// The registration code devices must present. Falls back to the
    /// YQ_SERVER_REGISTRATION_CODE environment variable; when neither is
    /// set, the first run generates one and prints it exactly once.
    #[arg(long)]
    registration_code: Option<String>,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let registration_code = cli
        .registration_code
        .or_else(|| std::env::var("YQ_SERVER_REGISTRATION_CODE").ok());
    let (server, first_run_code) = match run_api(ServerOpts {
        http_bind: cli.http,
        db_path: cli.db,
        registration_code,
    })
    .await
    {
        Ok(running) => running,
        Err(error) => {
            eprintln!("yq-server: {error}");
            std::process::exit(1);
        }
    };
    // The one time the generated plaintext is ever shown.
    if let Some(code) = first_run_code {
        println!("注册码 {code}（仅显示这一次，之后不再显示）");
    }
    println!("directory api listening on {}", server.http_addr);
    // Run until the operator stops it; then close gracefully.
    tokio::signal::ctrl_c().await.ok();
    server.shutdown().await;
}
