//! Priority scenario: 8 bulk streams saturate the connection while one
//! dedicated stream carries a 64-byte message every 10 ms. The controller
//! measures the one-way latency of each message. Two rounds are compared:
//! every stream at the default priority versus the latency stream raised
//! with `SendStream::set_priority(LATENCY_PRIORITY)`.
//!
//! The host (被控端) is the sender of both the bulk and the latency streams;
//! the controller (控制端) receives and measures. One-way latency needs the
//! send timestamp inside the message body: the host stamps
//! `spike_common::system_time_ms` right before handing the message to
//! `write_all`, and the controller subtracts it from its own
//! `system_time_ms` after the read. Both processes run on one machine, so
//! they share one clock.

use std::time::{Duration, Instant};

use tokio::task::JoinSet;

use iroh::EndpointAddr;
use iroh::endpoint::{Connection, ReadExactError, SendStream};
use spike_common::Samples;

use crate::endpoint::{ALPN, ProbeEndpoint};

/// The controller-sent command line for one priority round:
/// `priority <bulk_streams> <seconds> <default|priority>\n`.
#[derive(Debug, Clone, PartialEq)]
pub struct PriorityCommand {
    /// Number of bulk (saturating) uni streams the host opens.
    pub bulk_streams: u32,
    /// Duration of the round in seconds.
    pub seconds: u32,
    /// When true, the host raises the latency stream's priority.
    pub priority_latency: bool,
}

/// The priority the latency stream gets in the prioritized round.
pub const LATENCY_PRIORITY: i32 = 10;

/// One latency message: `[u64 seq][f64 host system_time_ms][48 bytes pad]`.
pub const LATENCY_MSG_BYTES: usize = 64;

/// Latency messages are sent at this interval on the latency stream.
pub const LATENCY_INTERVAL_MS: u64 = 10;

/// Bulk streams write chunks of this size while saturating.
pub const BULK_CHUNK_BYTES: usize = 64 * 1024;

/// Parses one `priority` command line (with or without the trailing `\n`).
pub fn parse_priority_command(line: &str) -> Result<PriorityCommand, String> {
    let line = line.trim_end_matches(['\n', '\r']);
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() != 4 || parts[0] != "priority" {
        return Err(format!("bad priority command: {line:?}"));
    }
    let bulk_streams: u32 = parts[1]
        .parse()
        .map_err(|_| format!("bad bulk_streams: {}", parts[1]))?;
    let seconds: u32 = parts[2]
        .parse()
        .map_err(|_| format!("bad seconds: {}", parts[2]))?;
    let priority_latency = match parts[3] {
        "default" => false,
        "priority" => true,
        other => return Err(format!("bad mode: {other}")),
    };
    if bulk_streams == 0 {
        return Err("bulk_streams must be at least 1".to_string());
    }
    if seconds == 0 {
        return Err("seconds must be at least 1".to_string());
    }
    Ok(PriorityCommand {
        bulk_streams,
        seconds,
        priority_latency,
    })
}

/// Renders the command line (including the trailing `\n`).
pub fn priority_command_line(cmd: &PriorityCommand) -> String {
    format!(
        "priority {} {} {}\n",
        cmd.bulk_streams,
        cmd.seconds,
        if cmd.priority_latency {
            "priority"
        } else {
            "default"
        }
    )
}

/// Encodes one latency message: sequence number, host send time
/// (`system_time_ms`), and padding up to [`LATENCY_MSG_BYTES`].
pub fn encode_latency_message(buf: &mut [u8; LATENCY_MSG_BYTES], seq: u64, host_ms: f64) {
    buf[..8].copy_from_slice(&seq.to_le_bytes());
    buf[8..16].copy_from_slice(&host_ms.to_le_bytes());
    for (i, b) in buf[16..].iter_mut().enumerate() {
        *b = (seq as u8) ^ (i as u8);
    }
}

/// Decodes one latency message into `(seq, host_ms)`.
pub fn decode_latency_message(buf: &[u8]) -> Result<(u64, f64), String> {
    if buf.len() != LATENCY_MSG_BYTES {
        return Err(format!("latency message must be {LATENCY_MSG_BYTES} bytes"));
    }
    let seq = u64::from_le_bytes(buf[..8].try_into().unwrap());
    let host_ms = f64::from_le_bytes(buf[8..16].try_into().unwrap());
    Ok((seq, host_ms))
}

/// One-way latency computed by the controller: its own `system_time_ms`
/// minus the host's send stamp. Both processes share one machine clock.
pub fn one_way_latency_ms(ctrl_ms: f64, host_ms: f64) -> f64 {
    ctrl_ms - host_ms
}

/// Host-side (被控端) loop for one priority round. `bi_send` is the send
/// half of the controller's command bi stream and carries the latency
/// messages back; bulk streams are separate uni streams.
pub async fn serve_priority(
    conn: Connection,
    mut bi_send: SendStream,
    cmd: PriorityCommand,
) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(u64::from(cmd.seconds));

    // Bulk saturators first, so the connection is already loaded when the
    // latency stream starts (as in the real media scenario).
    let mut tasks = JoinSet::new();
    for _ in 0..cmd.bulk_streams {
        tasks.spawn(bulk_writer(conn.clone(), deadline));
    }

    if cmd.priority_latency {
        // Must be set before any data is queued, so it applies to every byte
        // the latency stream ever sends.
        bi_send
            .set_priority(LATENCY_PRIORITY)
            .map_err(|e| format!("set_priority: {e}"))?;
    }

    let mut ticker = tokio::time::interval(Duration::from_millis(LATENCY_INTERVAL_MS));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut buf = [0u8; LATENCY_MSG_BYTES];
    let mut seq = 0u64;
    loop {
        ticker.tick().await;
        if Instant::now() >= deadline {
            break;
        }
        seq += 1;
        encode_latency_message(&mut buf, seq, spike_common::system_time_ms());
        if bi_send.write_all(&buf).await.is_err() {
            break; // connection going away; stop measuring
        }
    }
    bi_send
        .finish()
        .map_err(|e| format!("finish latency stream: {e}"))?;

    // Wait for the bulk writers to notice the deadline and finish, so the
    // controller sees clean EOFs on all bulk streams. Then hold the
    // connection until the peer closes it (or a watchdog fires): dropping
    // the last handle here would abort it ungracefully while the controller
    // is still draining.
    while tasks.join_next().await.is_some() {}
    let _ = tokio::time::timeout(Duration::from_secs(10), conn.closed()).await;
    Ok(())
}

/// One bulk stream: writes fixed chunks as fast as QUIC accepts them until
/// the deadline, then finishes cleanly.
async fn bulk_writer(conn: Connection, deadline: Instant) {
    let Ok(mut send) = conn.open_uni().await else {
        return;
    };
    let chunk = vec![0u8; BULK_CHUNK_BYTES];
    while Instant::now() < deadline {
        if send.write_all(&chunk).await.is_err() {
            break; // connection going away
        }
    }
    send.finish().ok();
}

/// Controller-side (控制端) measurement of one priority round: dials a fresh
/// connection, sends the command, drains the bulk streams in the background
/// and times every latency message until the host finishes the stream.
async fn priority_round(
    ep: &ProbeEndpoint,
    addr: &EndpointAddr,
    bulk_streams: u32,
    seconds: u32,
    priority_latency: bool,
) -> Result<Samples, String> {
    let cmd = PriorityCommand {
        bulk_streams,
        seconds,
        priority_latency,
    };
    let conn = ep
        .endpoint
        .connect(addr.clone(), ALPN)
        .await
        .map_err(|e| format!("priority dial: {e}"))?;
    let (mut cmd_send, mut cmd_recv) = conn
        .open_bi()
        .await
        .map_err(|e| format!("priority command bi: {e}"))?;
    cmd_send
        .write_all(priority_command_line(&cmd).as_bytes())
        .await
        .map_err(|e| format!("send priority command: {e}"))?;

    // Drain every bulk stream in the background so flow control keeps
    // moving and the host's writers really saturate the connection. The
    // host opens exactly `bulk_streams` uni streams (the latency stream is
    // the bi stream's other half), so the drainer ends when all of them hit
    // EOF; then the connection can be closed cleanly.
    let drainer = tokio::task::spawn({
        let conn = conn.clone();
        async move {
            let mut drains = tokio::task::JoinSet::new();
            for _ in 0..bulk_streams {
                let Ok(mut recv) = conn.accept_uni().await else {
                    break; // connection going away
                };
                drains.spawn(async move {
                    while let Ok(Some(_)) = recv.read_chunk(256 * 1024).await {}
                });
            }
            while drains.join_next().await.is_some() {}
        }
    });

    let mut samples = Samples::new();
    let mut buf = [0u8; LATENCY_MSG_BYTES];
    loop {
        match cmd_recv.read_exact(&mut buf).await {
            Ok(()) => {
                let (_, host_ms) = decode_latency_message(&buf)?;
                let lat = one_way_latency_ms(spike_common::system_time_ms(), host_ms);
                samples.push(lat);
            }
            // Host finished the latency stream: round over.
            Err(ReadExactError::FinishedEarly(_)) => break,
            Err(e) => return Err(format!("read latency message: {e}")),
        }
    }
    drainer.await.map_err(|e| format!("bulk drainer: {e}"))?;
    conn.close(iroh::endpoint::VarInt::from(0u32), b"done");
    Ok(samples)
}

/// Full data of one priority measurement (both rounds), for report assembly.
#[derive(Debug, Clone)]
pub struct PriorityReportData {
    pub result: PriorityResult,
    pub default_samples: Samples,
    pub prioritized_samples: Samples,
}

/// Per the plan interface: one-way latency p50/p95 for both rounds.
#[derive(Debug, Clone)]
pub struct PriorityResult {
    pub default_p50_ms: f64,
    pub default_p95_ms: f64,
    pub prioritized_p50_ms: f64,
    pub prioritized_p95_ms: f64,
}

/// Runs both rounds (default priority first, then prioritized) and assembles
/// the full report data.
pub async fn run_priority_report(
    ep: &ProbeEndpoint,
    addr: &EndpointAddr,
    bulk_streams: u32,
    seconds: u32,
) -> Result<PriorityReportData, String> {
    if bulk_streams == 0 {
        return Err("bulk_streams must be at least 1".to_string());
    }
    if seconds == 0 {
        return Err("seconds must be at least 1".to_string());
    }
    let default_samples = priority_round(ep, addr, bulk_streams, seconds, false).await?;
    let prioritized_samples = priority_round(ep, addr, bulk_streams, seconds, true).await?;

    let pct = |s: &Samples, p: f64| -> Result<f64, String> {
        s.percentile(p)
            .ok_or_else(|| "round produced no latency samples".to_string())
    };
    let result = PriorityResult {
        default_p50_ms: pct(&default_samples, 50.0)?,
        default_p95_ms: pct(&default_samples, 95.0)?,
        prioritized_p50_ms: pct(&prioritized_samples, 50.0)?,
        prioritized_p95_ms: pct(&prioritized_samples, 95.0)?,
    };
    Ok(PriorityReportData {
        result,
        default_samples,
        prioritized_samples,
    })
}

/// Runs the priority scenario, per the plan interface.
pub async fn run_priority(
    ep: &ProbeEndpoint,
    addr: &EndpointAddr,
    bulk_streams: u32,
    seconds: u32,
) -> Result<PriorityResult, String> {
    run_priority_report(ep, addr, bulk_streams, seconds)
        .await
        .map(|data| data.result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_command_round_trips() {
        let cmd = PriorityCommand {
            bulk_streams: 8,
            seconds: 10,
            priority_latency: true,
        };
        let line = priority_command_line(&cmd);
        assert_eq!(line, "priority 8 10 priority\n");
        assert_eq!(parse_priority_command(&line).unwrap(), cmd);

        let default_cmd = PriorityCommand {
            bulk_streams: 1,
            seconds: 3,
            priority_latency: false,
        };
        assert_eq!(
            parse_priority_command(&priority_command_line(&default_cmd)).unwrap(),
            default_cmd
        );
    }

    #[test]
    fn priority_command_rejects_garbage() {
        assert!(parse_priority_command("stop 1 2 stop").is_err());
        assert!(parse_priority_command("priority 0 10 default").is_err());
        assert!(parse_priority_command("priority 8 0 default").is_err());
        assert!(parse_priority_command("priority 8 10 sideways").is_err());
        assert!(parse_priority_command("priority 8 10").is_err());
        assert!(parse_priority_command("priority x 10 default").is_err());
    }

    #[test]
    fn latency_message_round_trips() {
        let mut buf = [0u8; LATENCY_MSG_BYTES];
        encode_latency_message(&mut buf, 7, 1234.5675);
        assert_eq!(buf.len(), 64);
        let (seq, host_ms) = decode_latency_message(&buf).unwrap();
        assert_eq!(seq, 7);
        assert_eq!(host_ms, 1234.5675);
    }

    #[test]
    fn latency_message_rejects_wrong_size() {
        assert!(decode_latency_message(&[0u8; 63]).is_err());
        assert!(decode_latency_message(&[0u8; 65]).is_err());
    }

    #[test]
    fn latency_message_messages_differ_by_seq() {
        let mut a = [0u8; LATENCY_MSG_BYTES];
        let mut b = [0u8; LATENCY_MSG_BYTES];
        encode_latency_message(&mut a, 1, 100.0);
        encode_latency_message(&mut b, 2, 100.0);
        assert_ne!(a, b);
    }

    #[test]
    fn one_way_latency_subtracts_stamps() {
        assert!((one_way_latency_ms(200.5, 198.25) - 2.25).abs() < 1e-9);
    }
}
