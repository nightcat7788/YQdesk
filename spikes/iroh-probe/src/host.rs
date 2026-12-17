//! Host (被控端) side of the probe: accepts connections and either echoes
//! every inbound unidirectional stream onto a new stream or sinks them.

use iroh::endpoint::{Connection, RecvStream, WriteError};

use crate::endpoint::ProbeEndpoint;

/// Per-connection host behavior.
#[derive(Debug, Clone)]
pub struct HostConfig {
    /// When true, every inbound uni stream is echoed verbatim onto a new
    /// outbound uni stream (used by the connect scenario). When false,
    /// inbound streams are only drained (used by the throughput scenario).
    pub echo_streams: bool,
    /// In sink mode, the expected number of inbound uni streams, for
    /// bookkeeping in the startup log. 0 means unbounded.
    pub sink_streams: u32,
}

/// Runs the host loop forever: accept connections, serve each one in the
/// background. Returns only when the endpoint is closed.
pub async fn run_host(ep: ProbeEndpoint, cfg: HostConfig) -> Result<(), String> {
    eprintln!(
        "iroh-probe host: mode {}",
        if cfg.echo_streams { "echo" } else { "sink" }
    );
    if !cfg.echo_streams {
        eprintln!(
            "iroh-probe host: expecting {} inbound uni streams per connection",
            if cfg.sink_streams == 0 {
                "unbounded".to_string()
            } else {
                cfg.sink_streams.to_string()
            }
        );
    }
    loop {
        let Some(incoming) = ep.endpoint.accept().await else {
            return Ok(()); // endpoint closed
        };
        // A failed inbound handshake (bad ALPN, peer reset, ...) must not end
        // the host: log it and keep accepting.
        let conn = match incoming.await {
            Ok(conn) => conn,
            Err(e) => {
                eprintln!("iroh-probe host: inbound handshake failed: {e}");
                continue;
            }
        };
        let cfg = cfg.clone();
        tokio::task::spawn(async move {
            serve_connection(conn, cfg).await;
        });
    }
}

/// Serves one connection until it closes: accepts inbound uni streams and
/// dispatches each to an echo or sink task.
async fn serve_connection(conn: Connection, cfg: HostConfig) {
    loop {
        match conn.accept_uni().await {
            Ok(recv) => {
                if cfg.echo_streams {
                    tokio::task::spawn(echo_stream(conn.clone(), recv));
                } else {
                    tokio::task::spawn(sink_stream(recv));
                }
            }
            Err(_) => break, // connection closed or errored
        }
    }
}

/// Echoes one inbound uni stream onto a new outbound uni stream, exactly the
/// bytes that were received, and closes the echo the same way the inbound
/// stream closed. If the echo receiver stops the echo stream, the stop is
/// propagated onto the inbound stream with the same error code.
async fn echo_stream(conn: Connection, mut recv: RecvStream) {
    let Ok(mut send) = conn.open_uni().await else {
        return;
    };
    loop {
        match recv.read_chunk(64 * 1024).await {
            Ok(Some(chunk)) => {
                if let Err(e) = send.write_chunk(chunk).await {
                    if let WriteError::Stopped(code) = e {
                        recv.stop(code).ok();
                    }
                    break;
                }
            }
            Ok(None) => {
                send.finish().ok(); // inbound finished cleanly: echo finishes too
                break;
            }
            Err(_) => break, // inbound errored: connection is going away
        }
    }
}

/// Drains one inbound uni stream without replying (throughput sink mode).
async fn sink_stream(mut recv: RecvStream) {
    loop {
        match recv.read_chunk(256 * 1024).await {
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => break,
        }
    }
}
