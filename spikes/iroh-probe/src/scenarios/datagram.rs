//! Datagram scenario: first checks whether the iroh 1.7 connection exposes
//! unreliable datagrams (`send_datagram`/`read_datagram` — it does, gated by
//! `Connection::max_datagram_size() != None`). If supported, the controller
//! pings (datagram out, host echoes verbatim) and measures round-trip
//! latency with `Instant` (single process timing). If not, it falls back to
//! one uni stream per message at the given rate, measuring round-trip
//! latency and the per-message byte overhead from the connection's sent-byte
//! statistics, and returns [`DatagramResult::StreamPerMessage`] with the
//! note that mouse trails would have to use streams.
//!
//! The host (被控端) echoes; the controller (控制端) measures.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use bytes::Bytes;

use iroh::EndpointAddr;
use iroh::endpoint::Connection;
use spike_common::Samples;

use crate::endpoint::{ALPN, ProbeEndpoint};

/// The controller-sent command line for one datagram round:
/// `datagram <msgs_per_sec> <seconds> <datagrams|streams>\n`.
#[derive(Debug, Clone, PartialEq)]
pub struct DatagramCommand {
    /// Messages (datagrams or per-message streams) per second.
    pub msgs_per_sec: u32,
    /// Duration of the round in seconds.
    pub seconds: u32,
    /// Which transport the host should echo with.
    pub mode: DatagramMode,
}

/// Which transport the scenario uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatagramMode {
    /// QUIC unreliable datagrams (`send_datagram`/`read_datagram`).
    Datagrams,
    /// One uni stream per message (fallback).
    Streams,
}

impl DatagramMode {
    /// Label used in the command line and reports.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Datagrams => "datagrams",
            Self::Streams => "streams",
        }
    }
}

/// Ping payload size — mouse-move-message sized.
pub const PING_BYTES: usize = 64;

/// Per-message payload size for the stream fallback (seq only; the timing
/// stays on the controller, so nothing else needs to travel).
pub const STREAM_MSG_BYTES: usize = 16;

/// Echo collection grace period after the send deadline.
const GRACE: Duration = Duration::from_millis(500);

/// Parses one `datagram` command line (with or without the trailing `\n`).
pub fn parse_datagram_command(line: &str) -> Result<DatagramCommand, String> {
    let line = line.trim_end_matches(['\n', '\r']);
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() != 4 || parts[0] != "datagram" {
        return Err(format!("bad datagram command: {line:?}"));
    }
    let msgs_per_sec: u32 = parts[1]
        .parse()
        .map_err(|_| format!("bad msgs_per_sec: {}", parts[1]))?;
    let seconds: u32 = parts[2]
        .parse()
        .map_err(|_| format!("bad seconds: {}", parts[2]))?;
    let mode = match parts[3] {
        "datagrams" => DatagramMode::Datagrams,
        "streams" => DatagramMode::Streams,
        other => return Err(format!("bad mode: {other}")),
    };
    if msgs_per_sec == 0 {
        return Err("msgs_per_sec must be at least 1".to_string());
    }
    if seconds == 0 {
        return Err("seconds must be at least 1".to_string());
    }
    Ok(DatagramCommand {
        msgs_per_sec,
        seconds,
        mode,
    })
}

/// Renders the command line (including the trailing `\n`).
pub fn datagram_command_line(cmd: &DatagramCommand) -> String {
    format!(
        "datagram {} {} {}\n",
        cmd.msgs_per_sec,
        cmd.seconds,
        cmd.mode.label()
    )
}

/// Encodes a ping payload: sequence number + padding.
pub fn encode_ping(buf: &mut [u8; PING_BYTES], seq: u64) {
    buf[..8].copy_from_slice(&seq.to_le_bytes());
    for (i, b) in buf[8..].iter_mut().enumerate() {
        *b = (seq as u8) ^ (i as u8);
    }
}

/// Extracts the sequence number from a ping payload.
pub fn decode_ping_seq(buf: &[u8]) -> Result<u64, String> {
    if buf.len() != PING_BYTES {
        return Err(format!("ping payload must be {PING_BYTES} bytes"));
    }
    Ok(u64::from_le_bytes(buf[..8].try_into().unwrap()))
}

/// Encodes a stream-fallback message: sequence number + padding (RTT is
/// timed in one process, so nothing else needs to travel).
pub fn encode_stream_msg(buf: &mut [u8; STREAM_MSG_BYTES], seq: u64) {
    buf[..8].copy_from_slice(&seq.to_le_bytes());
    for (i, b) in buf[8..].iter_mut().enumerate() {
        *b = (seq as u8) ^ (i as u8);
    }
}

/// Extracts the sequence number from a stream-fallback message.
pub fn decode_stream_msg(buf: &[u8]) -> Result<u64, String> {
    if buf.len() != STREAM_MSG_BYTES {
        return Err(format!("stream message must be {STREAM_MSG_BYTES} bytes"));
    }
    Ok(u64::from_le_bytes(buf[..8].try_into().unwrap()))
}

/// Per-message overhead in bytes: (sent bytes delta - payload bytes) / messages.
pub fn overhead_per_message(
    sent_bytes_delta: u64,
    msgs: u64,
    msg_bytes: u64,
) -> Result<u32, String> {
    if msgs == 0 {
        return Err("no messages sent, overhead undefined".to_string());
    }
    let payload = msgs.saturating_mul(msg_bytes);
    if sent_bytes_delta < payload {
        return Err(format!(
            "sent bytes {sent_bytes_delta} smaller than payload {payload}"
        ));
    }
    Ok(((sent_bytes_delta - payload) / msgs) as u32)
}

/// Host-side (被控端) loop: echo datagrams verbatim, or echo one uni stream
/// per inbound message. Ends when the connection closes.
pub async fn serve_datagram(conn: Connection, cmd: DatagramCommand) -> Result<(), String> {
    match cmd.mode {
        DatagramMode::Datagrams => {
            loop {
                match conn.read_datagram().await {
                    Ok(data) => {
                        if conn.send_datagram(data).is_err() {
                            break;
                        }
                    }
                    Err(_) => break, // connection closed
                }
            }
        }
        DatagramMode::Streams => {
            while let Ok(mut recv) = conn.accept_uni().await {
                let echoed = conn.clone();
                tokio::task::spawn(async move {
                    let mut msg = [0u8; STREAM_MSG_BYTES];
                    if recv.read_exact(&mut msg).await.is_err() {
                        return;
                    }
                    if let Ok(mut send) = echoed.open_uni().await {
                        if send.write_all(&msg).await.is_ok() {
                            send.finish().ok();
                        }
                    }
                });
            }
        }
    }
    Ok(())
}

/// Full data of one datagram measurement, for report assembly.
#[derive(Debug, Clone)]
pub struct DatagramReportData {
    pub result: DatagramResult,
    /// Round-trip samples of whichever transport was used.
    pub rtt_samples: Samples,
    /// `Connection::max_datagram_size()` on the controller side at dial time.
    pub max_datagram_size: Option<usize>,
    pub sent: u64,
    pub echoed: u64,
    /// Local send failures (buffer full, disabled, stream open failed, ...).
    pub send_errors: u64,
    /// Only set for [`DatagramMode::Streams`].
    pub overhead_bytes_per_message: Option<u32>,
}

/// Per the plan interface.
#[derive(Debug, Clone)]
pub enum DatagramResult {
    Supported {
        rtt_p50_ms: f64,
        rtt_p95_ms: f64,
    },
    StreamPerMessage {
        overhead_bytes_per_message: u32,
        p50_ms: f64,
        p95_ms: f64,
        note: String,
    },
}

/// Runs the datagram scenario, assembling the full report data.
pub async fn run_datagram_report(
    ep: &ProbeEndpoint,
    addr: &EndpointAddr,
    msgs_per_sec: u32,
    seconds: u32,
) -> Result<DatagramReportData, String> {
    if msgs_per_sec == 0 {
        return Err("msgs_per_sec must be at least 1".to_string());
    }
    if seconds == 0 {
        return Err("seconds must be at least 1".to_string());
    }
    let conn = ep
        .endpoint
        .connect(addr.clone(), ALPN)
        .await
        .map_err(|e| format!("datagram dial: {e}"))?;
    let max_datagram_size = conn.max_datagram_size();
    let mode = if max_datagram_size.is_some() {
        DatagramMode::Datagrams
    } else {
        DatagramMode::Streams
    };

    let (mut cmd_send, _cmd_recv) = conn
        .open_bi()
        .await
        .map_err(|e| format!("datagram command bi: {e}"))?;
    let cmd = DatagramCommand {
        msgs_per_sec,
        seconds,
        mode,
    };
    cmd_send
        .write_all(datagram_command_line(&cmd).as_bytes())
        .await
        .map_err(|e| format!("send datagram command: {e}"))?;
    drop(cmd_send);

    let (rtt_samples, sent, echoed, send_errors, overhead) = match mode {
        DatagramMode::Datagrams => {
            let (rtt, sent, echoed, errors) = ping_round(&conn, msgs_per_sec, seconds).await?;
            (rtt, sent, echoed, errors, None)
        }
        DatagramMode::Streams => {
            let sent0 = conn.stats().sent_bytes;
            let (rtt, sent, echoed, errors) = stream_round(&conn, msgs_per_sec, seconds).await?;
            let sent1 = conn.stats().sent_bytes;
            let overhead =
                overhead_per_message(sent1.saturating_sub(sent0), sent, STREAM_MSG_BYTES as u64)?;
            (rtt, sent, echoed, errors, Some(overhead))
        }
    };

    if echoed == 0 {
        return Err(format!(
            "no echoes came back in {} mode; datagrams unusable or peer silent",
            mode.label()
        ));
    }
    let p50 = rtt_samples
        .percentile(50.0)
        .ok_or_else(|| "no rtt samples".to_string())?;
    let p95 = rtt_samples
        .percentile(95.0)
        .ok_or_else(|| "no rtt samples".to_string())?;
    let result = match mode {
        DatagramMode::Datagrams => DatagramResult::Supported {
            rtt_p50_ms: p50,
            rtt_p95_ms: p95,
        },
        DatagramMode::Streams => DatagramResult::StreamPerMessage {
            overhead_bytes_per_message: overhead.unwrap_or(0),
            p50_ms: p50,
            p95_ms: p95,
            note: "数据报不可用，鼠标轨迹要走流 (datagrams unavailable; mouse trails must use streams)"
                .to_string(),
        },
    };
    Ok(DatagramReportData {
        result,
        rtt_samples,
        max_datagram_size,
        sent,
        echoed,
        send_errors,
        overhead_bytes_per_message: overhead,
    })
}

/// Runs the datagram scenario, per the plan interface.
pub async fn run_datagram(
    ep: &ProbeEndpoint,
    addr: &EndpointAddr,
    msgs_per_sec: u32,
    seconds: u32,
) -> Result<DatagramResult, String> {
    run_datagram_report(ep, addr, msgs_per_sec, seconds)
        .await
        .map(|data| data.result)
}

/// Shared per-round state between the sender and the concurrent echo reader.
type PendingMap = std::sync::Arc<std::sync::Mutex<HashMap<u64, Instant>>>;

/// Datagram ping-pong round: one ping every period, echo timed with
/// `Instant` per sequence number. The echo reader runs concurrently with the
/// sender, so RTT measures the network path, not our own queueing.
async fn ping_round(
    conn: &Connection,
    msgs_per_sec: u32,
    seconds: u32,
) -> Result<(Samples, u64, u64, u64), String> {
    let grace_end = Instant::now() + Duration::from_secs(u64::from(seconds)) + GRACE;
    let pending: PendingMap = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
    let rtt = std::sync::Arc::new(std::sync::Mutex::new(Samples::new()));
    let echoed = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));

    // Echo reader: drains datagrams as they arrive, until the grace period
    // ends (or the connection closes).
    let reader = {
        let conn = conn.clone();
        let pending = pending.clone();
        let rtt = rtt.clone();
        let echoed = echoed.clone();
        tokio::task::spawn(async move {
            loop {
                let Some(wait) = grace_end.checked_duration_since(Instant::now()) else {
                    break;
                };
                match tokio::time::timeout(wait, conn.read_datagram()).await {
                    Ok(Ok(data)) => {
                        if let Ok(seq) = decode_ping_seq(&data) {
                            echoed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let t0 = pending.lock().expect("pending lock").remove(&seq);
                            if let Some(t0) = t0 {
                                let ms = (Instant::now() - t0).as_secs_f64() * 1000.0;
                                rtt.lock().expect("rtt lock").push(ms);
                            }
                        }
                    }
                    _ => break, // timeout or connection closed
                }
            }
        })
    };

    let (sent, errors) = send_until_shared(
        pending.clone(),
        conn,
        msgs_per_sec,
        seconds,
        DatagramMode::Datagrams,
    )
    .await?;

    let _ = reader.await;
    let rtt = std::sync::Arc::try_unwrap(rtt)
        .expect("rtt samples still shared")
        .into_inner()
        .expect("rtt lock");
    let echoed = echoed.load(std::sync::atomic::Ordering::Relaxed);
    Ok((rtt, sent, echoed, errors))
}

/// Stream-fallback round: one uni stream per message, echoed by the host on
/// a new stream; RTT timed per sequence number with `Instant`. The echo
/// reader runs concurrently with the sender.
async fn stream_round(
    conn: &Connection,
    msgs_per_sec: u32,
    seconds: u32,
) -> Result<(Samples, u64, u64, u64), String> {
    let grace_end = Instant::now() + Duration::from_secs(u64::from(seconds)) + GRACE;
    let pending: PendingMap = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
    let rtt = std::sync::Arc::new(std::sync::Mutex::new(Samples::new()));
    let echoed = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));

    let reader = {
        let conn = conn.clone();
        let pending = pending.clone();
        let rtt = rtt.clone();
        let echoed = echoed.clone();
        tokio::task::spawn(async move {
            loop {
                let Some(wait) = grace_end.checked_duration_since(Instant::now()) else {
                    break;
                };
                let next = tokio::time::timeout(wait, conn.accept_uni()).await;
                let Ok(Ok(mut recv)) = next else { break };
                let mut msg = [0u8; STREAM_MSG_BYTES];
                if recv.read_exact(&mut msg).await.is_err() {
                    break;
                }
                if let Ok(seq) = decode_stream_msg(&msg) {
                    echoed.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let t0 = pending.lock().expect("pending lock").remove(&seq);
                    if let Some(t0) = t0 {
                        let ms = (Instant::now() - t0).as_secs_f64() * 1000.0;
                        rtt.lock().expect("rtt lock").push(ms);
                    }
                }
            }
        })
    };

    let (sent, errors) = send_until_shared(
        pending.clone(),
        conn,
        msgs_per_sec,
        seconds,
        DatagramMode::Streams,
    )
    .await?;

    let _ = reader.await;
    let rtt = std::sync::Arc::try_unwrap(rtt)
        .expect("rtt samples still shared")
        .into_inner()
        .expect("rtt lock");
    let echoed = echoed.load(std::sync::atomic::Ordering::Relaxed);
    Ok((rtt, sent, echoed, errors))
}

/// Like [`send_until`], but inserting the send stamps into a pending map
/// shared with a concurrent echo reader.
async fn send_until_shared(
    pending: PendingMap,
    conn: &Connection,
    msgs_per_sec: u32,
    seconds: u32,
    mode: DatagramMode,
) -> Result<(u64, u64), String> {
    let (msg_bytes, is_datagram) = match mode {
        DatagramMode::Datagrams => (PING_BYTES, true),
        DatagramMode::Streams => (STREAM_MSG_BYTES, false),
    };
    let period = Duration::from_secs_f64(1.0 / f64::from(msgs_per_sec));
    let deadline = Instant::now() + Duration::from_secs(u64::from(seconds));
    let mut sent = 0u64;
    let mut errors = 0u64;
    let mut seq = 0u64;
    let mut ticker = tokio::time::interval(period);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut buf = vec![0u8; msg_bytes];
    loop {
        ticker.tick().await;
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        if is_datagram {
            let buf: &mut [u8; PING_BYTES] = (&mut buf[..PING_BYTES]).try_into().expect("size");
            encode_ping(buf, seq);
        } else {
            encode_stream_msg(
                (&mut buf[..STREAM_MSG_BYTES]).try_into().expect("size"),
                seq,
            );
        }
        // Register the send stamp BEFORE handing the message to the
        // transport: the echo can race back within microseconds, and a
        // stamp registered after the send would miss exactly the fastest
        // round trips. On a failed send the entry is dropped again.
        pending.lock().expect("pending lock").insert(seq, now);
        let handed = if is_datagram {
            conn.send_datagram(Bytes::copy_from_slice(&buf)).is_ok()
        } else {
            match conn.open_uni().await {
                Ok(mut send) => {
                    let ok = send.write_all(&buf).await.is_ok();
                    if ok {
                        send.finish().ok();
                    }
                    ok
                }
                Err(_) => false,
            }
        };
        if handed {
            sent += 1;
            seq += 1;
        } else {
            pending.lock().expect("pending lock").remove(&seq);
            errors += 1;
        }
    }
    Ok((sent, errors))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn datagram_command_round_trips() {
        let cmd = DatagramCommand {
            msgs_per_sec: 500,
            seconds: 10,
            mode: DatagramMode::Datagrams,
        };
        let line = datagram_command_line(&cmd);
        assert_eq!(line, "datagram 500 10 datagrams\n");
        assert_eq!(parse_datagram_command(&line).unwrap(), cmd);

        let streams = DatagramCommand {
            msgs_per_sec: 100,
            seconds: 2,
            mode: DatagramMode::Streams,
        };
        assert_eq!(
            parse_datagram_command(&datagram_command_line(&streams)).unwrap(),
            streams
        );
    }

    #[test]
    fn datagram_command_rejects_garbage() {
        assert!(parse_datagram_command("stop 8 10 stop").is_err());
        assert!(parse_datagram_command("datagram 0 10 datagrams").is_err());
        assert!(parse_datagram_command("datagram 500 0 datagrams").is_err());
        assert!(parse_datagram_command("datagram 500 10 udp").is_err());
        assert!(parse_datagram_command("datagram 500 10").is_err());
        assert!(parse_datagram_command("datagram x 10 datagrams").is_err());
    }

    #[test]
    fn ping_round_trips() {
        let mut buf = [0u8; PING_BYTES];
        encode_ping(&mut buf, 99);
        assert_eq!(buf.len(), 64);
        assert_eq!(decode_ping_seq(&buf).unwrap(), 99);
        assert!(decode_ping_seq(&[0u8; 63]).is_err());
        let mut other = [0u8; PING_BYTES];
        encode_ping(&mut other, 100);
        assert_ne!(buf, other);
    }

    #[test]
    fn stream_msg_round_trips() {
        let mut buf = [0u8; STREAM_MSG_BYTES];
        encode_stream_msg(&mut buf, 7);
        assert_eq!(buf.len(), 16);
        assert_eq!(decode_stream_msg(&buf).unwrap(), 7);
        assert!(decode_stream_msg(&[0u8; 15]).is_err());
    }

    #[test]
    fn overhead_math() {
        // 1000 messages of 16 bytes; 46000 wire bytes -> 30 overhead per msg.
        assert_eq!(
            overhead_per_message(46000, 1000, 16).unwrap(),
            (46000 - 16000) / 1000
        );
        assert!(overhead_per_message(100, 0, 16).is_err());
        assert!(overhead_per_message(10, 100, 16).is_err());
    }
}
