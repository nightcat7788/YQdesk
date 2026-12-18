//! Host (被控端) side of the probe: accepts connections and either echoes
//! every inbound unidirectional stream onto a new stream or sinks them
//! (Task 12 modes), or serves one of the Task 13 measurement scenarios,
//! each driven by a command bi stream the controller opens first.

use std::str::FromStr;

use iroh::endpoint::{Connection, RecvStream, WriteError};

use crate::endpoint::ProbeEndpoint;
use crate::scenarios::{datagram, priority, stop, switch};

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

/// The Task 13 measurement scenarios a host can serve, selectable with
/// `--scenario <name>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostScenario {
    /// Saturating bulk streams plus one prioritized latency stream.
    Priority,
    /// One frame per stream every 5 ms, stale frames stopped by the peer.
    Stop,
    /// Datagram ping-pong (or per-message stream fallback).
    Datagram,
    /// One 10 ms timestamped message stream for the network-switch test.
    Switch,
}

impl FromStr for HostScenario {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "priority" => Ok(Self::Priority),
            "stop" => Ok(Self::Stop),
            "datagram" => Ok(Self::Datagram),
            "switch" => Ok(Self::Switch),
            other => Err(format!(
                "unknown scenario {other:?} (expected priority|stop|datagram|switch)"
            )),
        }
    }
}

/// Runs the host loop for one measurement scenario: every inbound connection
/// must first open a bi stream carrying the scenario's ASCII command line
/// (see each scenario module). Returns only when the endpoint closes.
pub async fn run_scenario_host(ep: ProbeEndpoint, scenario: HostScenario) -> Result<(), String> {
    eprintln!("iroh-probe host: scenario {}", scenario_name(scenario));
    loop {
        let Some(incoming) = ep.endpoint.accept().await else {
            return Ok(()); // endpoint closed
        };
        let conn = match incoming.await {
            Ok(conn) => conn,
            Err(e) => {
                eprintln!("iroh-probe host: inbound handshake failed: {e}");
                continue;
            }
        };
        tokio::task::spawn(async move {
            if let Err(e) = serve_scenario_connection(conn, scenario).await {
                eprintln!("iroh-probe host: scenario connection failed: {e}");
            }
        });
    }
}

/// Stable name for logs.
fn scenario_name(scenario: HostScenario) -> &'static str {
    match scenario {
        HostScenario::Priority => "priority",
        HostScenario::Stop => "stop",
        HostScenario::Datagram => "datagram",
        HostScenario::Switch => "switch",
    }
}

/// Serves one scenario connection: reads the command line off the first bi
/// stream and dispatches into the scenario's host loop.
async fn serve_scenario_connection(conn: Connection, scenario: HostScenario) -> Result<(), String> {
    let (bi_send, mut bi_recv) = conn
        .accept_bi()
        .await
        .map_err(|e| format!("accept command bi: {e}"))?;
    let line = read_command_line(&mut bi_recv).await?;
    match scenario {
        HostScenario::Priority => {
            let cmd = priority::parse_priority_command(&line)?;
            priority::serve_priority(conn, bi_send, cmd).await
        }
        HostScenario::Stop => {
            let cmd = stop::parse_stop_command(&line)?;
            stop::serve_stop(conn, bi_send, cmd).await
        }
        HostScenario::Datagram => {
            let cmd = datagram::parse_datagram_command(&line)?;
            drop(bi_send); // datagram echoes don't use the command stream
            datagram::serve_datagram(conn, cmd).await
        }
        HostScenario::Switch => {
            let cmd = switch::parse_switch_command(&line)?;
            switch::serve_switch(conn, bi_send, cmd).await
        }
    }
}

/// Reads one `\n`-terminated ASCII command line (max 128 bytes).
async fn read_command_line(recv: &mut RecvStream) -> Result<String, String> {
    let mut buf: Vec<u8> = Vec::with_capacity(64);
    let mut chunk = [0u8; 64];
    loop {
        match recv.read(&mut chunk).await {
            Ok(Some(n)) => {
                if let Some(pos) = chunk[..n].iter().position(|&b| b == b'\n') {
                    buf.extend_from_slice(&chunk[..pos]);
                    return String::from_utf8(buf)
                        .map_err(|e| format!("command line not UTF-8: {e}"));
                }
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > 128 {
                    return Err("command line longer than 128 bytes".to_string());
                }
            }
            Ok(None) => return Err("command line ended without a newline".to_string()),
            Err(e) => return Err(format!("read command line: {e}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_scenario_parses_names() {
        assert_eq!(
            "priority".parse::<HostScenario>().unwrap(),
            HostScenario::Priority
        );
        assert_eq!("stop".parse::<HostScenario>().unwrap(), HostScenario::Stop);
        assert_eq!(
            "datagram".parse::<HostScenario>().unwrap(),
            HostScenario::Datagram
        );
        assert_eq!(
            "switch".parse::<HostScenario>().unwrap(),
            HostScenario::Switch
        );
        assert!("echo".parse::<HostScenario>().is_err());
        assert!("".parse::<HostScenario>().is_err());
    }
}
