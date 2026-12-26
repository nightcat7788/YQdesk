//! The CLI shell around the library: parse the bind addresses, the database
//! path, the registration code and the relay settings, run the API with its
//! embedded relay, and print a first-run generated code exactly once.

use std::net::SocketAddr;
use std::path::PathBuf;

use clap::Parser;
use yq_server::{RelayOpts, ServerOpts, run_api};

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
    /// given (a blank value counts as not given), the first run generates
    /// one and prints it exactly once.
    #[arg(long)]
    registration_code: Option<String>,
    /// Whether the embedded relay starts with the server (`on`/`off`).
    #[arg(long, value_parser = ["on", "off"], default_value = "on")]
    relay: String,
    /// HTTP bind address for the embedded relay. Default: 0.0.0.0:8711.
    #[arg(long)]
    relay_http: Option<SocketAddr>,
    /// QUIC relay bind address. A QUIC relay must carry a TLS certificate —
    /// without one the server refuses to start — so this stays off by
    /// default; TLS belongs to the operator's reverse proxy.
    #[arg(long)]
    relay_quic: Option<SocketAddr>,
    /// The host name announced to devices in relay addresses. Unset or
    /// blank: each relay address is built from the request's Host header
    /// (loopback and testing only).
    #[arg(long, num_args = 0..=1, default_missing_value = "")]
    public_host: Option<String>,
    /// Trust `X-Forwarded-For` / `X-Real-IP` for per-source wrong-code rate
    /// limiting when running behind a reverse proxy.
    #[arg(long)]
    trust_proxy: bool,
    /// Restrict the embedded relay so only registered devices and active local
    /// Web Portal gateway endpoints may connect.
    #[arg(long)]
    restrict_relay: bool,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let registration_code = cli
        .registration_code
        .or_else(|| std::env::var("YQ_SERVER_REGISTRATION_CODE").ok());
    let relay = if cli.relay == "off" {
        None
    } else {
        Some(RelayOpts {
            http_bind: cli.relay_http,
            quic_bind: cli.relay_quic,
            public_host: cli.public_host,
            restrict_relay: cli.restrict_relay,
        })
    };
    let (server, first_run_code) = match run_api(ServerOpts {
        http_bind: cli.http,
        db_path: cli.db,
        registration_code,
        relay,
        trust_proxy: cli.trust_proxy,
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
    match server
        .relay
        .as_ref()
        .and_then(|relay| relay.relay_url.as_deref())
    {
        Some(url) => println!("relay handing out {url}"),
        None if server.relay.is_some() => {
            println!("relay on; relay addresses follow each request's host");
        }
        None => {}
    }
    // Run until the operator (or Docker/systemd SIGTERM) stops it.
    shutdown_signal().await;
    server.shutdown().await;
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    {
        let terminate = async {
            if let Ok(mut sig) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            {
                sig.recv().await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            () = ctrl_c => {}
            () = terminate => {}
        }
    }
    #[cfg(not(unix))]
    {
        ctrl_c.await;
    }
}
