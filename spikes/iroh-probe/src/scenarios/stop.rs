//! Stop-sending scenario: the host (被控端) opens a new uni stream every
//! 5 ms carrying one frame (8-byte frame-number header + payload). The
//! controller (控制端) reads only the frame headers and calls `stop(0)` on
//! every stream older than the newest one, modelling the media layer's
//! "late frame is void" pattern (design doc 7.3).
//!
//! Measured:
//! - stop→`stopped()` latency: the controller stamps the moment it calls
//!   `stop(0)` (`system_time_ms`); the host reports when the send side's
//!   `stopped()` resolves, on the command bi stream. Both processes share
//!   one machine clock.
//! - bytes actually written as a percentage of a full send. A second
//!   control round runs without stops: there the controller must fully
//!   drain every frame (the price of not having stop-sending), which lets
//!   the host write ~100% of the bytes.
//!
//! In the stop round the controller deliberately does not read frame
//! bodies (headers only, per the plan): with the probe's 64 KiB per-stream
//! receive window, unstopped streams stay blocked mid-frame, so every stale
//! stop cuts off data that would otherwise be pushed once the receiver
//! starts reading. After the summary, the controller drains the one stream
//! that was never stopped (the last frame) to prove unstopped streams
//! still arrive intact.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio::task::JoinSet;

use iroh::EndpointAddr;
use iroh::endpoint::{Connection, ReadExactError, RecvStream, SendStream, VarInt, WriteError};
use spike_common::Samples;

use crate::endpoint::{ALPN, ProbeEndpoint};

/// The controller-sent command line for one stop round:
/// `stop <frame_bytes> <seconds> <stop|control>\n`.
#[derive(Debug, Clone, PartialEq)]
pub struct StopCommand {
    /// Total bytes per frame, including the 8-byte header.
    pub frame_bytes: u32,
    /// Duration of the round in seconds.
    pub seconds: u32,
    /// When true the controller stops stale streams (measured round);
    /// when false it drains everything and never stops (control round).
    pub stopping: bool,
}

/// The stop code the controller sends: `stop(0)` per the plan.
pub const STOP_CODE: u32 = 0;

/// A new frame stream is opened every 5 ms.
pub const FRAME_INTERVAL_MS: u64 = 5;

/// Frame-number header size in bytes.
pub const HEADER_BYTES: usize = 8;

/// Host event/summary records are fixed-size, sent on the command bi
/// stream: `[u64 frame][u64 code][f64 host system_time_ms]`.
pub const RECORD_BYTES: usize = 24;

/// `code` value in an event record meaning "stream finished cleanly"
/// (`stopped()` resolved with `Ok(None)`), not stopped.
pub const FINISHED_SENTINEL: u64 = u64::MAX;

/// Payload chunks are written (and accounted) at this granularity.
pub const CHUNK_BYTES: usize = 8 * 1024;

/// The frame number used by the final summary record (real frames start at 1).
const SUMMARY_FRAME: u64 = 0;

/// Parses one `stop` command line (with or without the trailing `\n`).
pub fn parse_stop_command(line: &str) -> Result<StopCommand, String> {
    let line = line.trim_end_matches(['\n', '\r']);
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() != 4 || parts[0] != "stop" {
        return Err(format!("bad stop command: {line:?}"));
    }
    let frame_bytes: u32 = parts[1]
        .parse()
        .map_err(|_| format!("bad frame_bytes: {}", parts[1]))?;
    let seconds: u32 = parts[2]
        .parse()
        .map_err(|_| format!("bad seconds: {}", parts[2]))?;
    let stopping = match parts[3] {
        "stop" => true,
        "control" => false,
        other => return Err(format!("bad mode: {other}")),
    };
    if frame_bytes <= HEADER_BYTES as u32 {
        return Err(format!(
            "frame_bytes must exceed the {HEADER_BYTES}-byte header"
        ));
    }
    if seconds == 0 {
        return Err("seconds must be at least 1".to_string());
    }
    Ok(StopCommand {
        frame_bytes,
        seconds,
        stopping,
    })
}

/// Renders the command line (including the trailing `\n`).
pub fn stop_command_line(cmd: &StopCommand) -> String {
    format!(
        "stop {} {} {}\n",
        cmd.frame_bytes,
        cmd.seconds,
        if cmd.stopping { "stop" } else { "control" }
    )
}

/// Writes the 8-byte big-frame header: the frame number, little-endian.
pub fn encode_frame_header(buf: &mut [u8; HEADER_BYTES], frame_no: u64) {
    buf.copy_from_slice(&frame_no.to_le_bytes());
}

/// Reads the frame number from an 8-byte header.
pub fn decode_frame_header(buf: &[u8]) -> Result<u64, String> {
    if buf.len() != HEADER_BYTES {
        return Err(format!("frame header must be {HEADER_BYTES} bytes"));
    }
    Ok(u64::from_le_bytes(buf.try_into().unwrap()))
}

/// The deterministic payload byte at `offset` of `frame_no`'s payload.
pub fn pattern_byte(frame_no: u64, offset: usize) -> u8 {
    (frame_no as u8) ^ ((offset as u8).wrapping_mul(31).wrapping_add(0x5A))
}

/// Fills `buf` with `frame_no`'s payload pattern, `buf` starting at payload
/// offset `offset`.
pub fn fill_pattern(buf: &mut [u8], frame_no: u64, offset: usize) {
    for (i, b) in buf.iter_mut().enumerate() {
        *b = pattern_byte(frame_no, offset + i);
    }
}

/// Verifies `buf` against `frame_no`'s payload pattern starting at payload
/// offset `offset`.
pub fn verify_pattern(buf: &[u8], frame_no: u64, offset: usize) -> bool {
    buf.iter()
        .enumerate()
        .all(|(i, &b)| b == pattern_byte(frame_no, offset + i))
}

/// Encodes one event record. `code` is the value `stopped()` resolved with
/// (`None` = finished cleanly, encoded as [`FINISHED_SENTINEL`]).
pub fn encode_stop_event(
    buf: &mut [u8; RECORD_BYTES],
    frame_no: u64,
    code: Option<u64>,
    observed_ms: f64,
) {
    buf[..8].copy_from_slice(&frame_no.to_le_bytes());
    buf[8..16].copy_from_slice(&code.unwrap_or(FINISHED_SENTINEL).to_le_bytes());
    buf[16..].copy_from_slice(&observed_ms.to_le_bytes());
}

/// Decodes an event record into `(frame_no, code, observed_ms)`.
pub fn decode_stop_event(buf: &[u8]) -> Result<(u64, u64, f64), String> {
    if buf.len() != RECORD_BYTES {
        return Err(format!("stop record must be {RECORD_BYTES} bytes"));
    }
    let frame = u64::from_le_bytes(buf[..8].try_into().unwrap());
    let code = u64::from_le_bytes(buf[8..16].try_into().unwrap());
    let observed = f64::from_le_bytes(buf[16..].try_into().unwrap());
    Ok((frame, code, observed))
}

/// Encodes the final summary record (frame number 0 marks it):
/// total bytes actually written by the host and the number of frames opened.
pub fn encode_stop_summary(buf: &mut [u8; RECORD_BYTES], total_written: u64, frames_opened: u64) {
    encode_stop_event(buf, SUMMARY_FRAME, None, 0.0);
    buf[8..16].copy_from_slice(&total_written.to_le_bytes());
    buf[16..].copy_from_slice(&frames_opened.to_le_bytes());
}

/// Decodes the summary record into `(total_written, frames_opened)`.
pub fn decode_stop_summary(buf: &[u8]) -> Result<(u64, u64), String> {
    if buf.len() != RECORD_BYTES {
        return Err(format!("stop record must be {RECORD_BYTES} bytes"));
    }
    let frame = u64::from_le_bytes(buf[..8].try_into().unwrap());
    if frame != SUMMARY_FRAME {
        return Err(format!("not a summary record (frame={frame})"));
    }
    let total = u64::from_le_bytes(buf[8..16].try_into().unwrap());
    let frames = u64::from_le_bytes(buf[16..].try_into().unwrap());
    Ok((total, frames))
}

/// Host-side (被控端) loop for one stop round. `bi_send` is the send half of
/// the controller's command bi stream and carries the event/summary records.
pub async fn serve_stop(
    conn: Connection,
    mut bi_send: SendStream,
    cmd: StopCommand,
) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(u64::from(cmd.seconds));
    let total = Arc::new(AtomicU64::new(0));
    let (tx, mut rx) = mpsc::unbounded_channel::<[u8; RECORD_BYTES]>();

    let mut frame_no = 0u64;
    let mut tasks = JoinSet::new();
    let mut ticker = tokio::time::interval(Duration::from_millis(FRAME_INTERVAL_MS));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        if Instant::now() >= deadline {
            break;
        }
        frame_no += 1;
        let send = conn
            .open_uni()
            .await
            .map_err(|e| format!("open frame stream: {e}"))?;
        tasks.spawn(frame_task(
            send,
            frame_no,
            cmd.frame_bytes as usize,
            total.clone(),
            tx.clone(),
        ));
    }
    drop(tx);

    if cmd.stopping {
        // Stop round: give the in-flight stops of the last frames a moment
        // to land, forward what arrived, then report the summary. The final
        // (never-stopped) frame stays blocked on flow control; the
        // controller drains it after the summary, so waiting for it here
        // would deadlock. Its bytes are counted after the snapshot, which
        // is fine: totals are a lower bound, noted in the report.
        let grace = Instant::now() + Duration::from_millis(150);
        while Instant::now() < grace {
            tokio::time::sleep(Duration::from_millis(5)).await;
            while let Ok(rec) = rx.try_recv() {
                bi_send
                    .write_all(&rec)
                    .await
                    .map_err(|e| format!("send event record: {e}"))?;
            }
        }
        while let Ok(rec) = rx.try_recv() {
            let _ = bi_send.write_all(&rec).await;
        }
    } else {
        // Control round: every frame completes (the controller drains all of
        // them), so wait for exact totals and forward every event.
        while tasks.join_next().await.is_some() {}
        while let Some(rec) = rx.recv().await {
            bi_send
                .write_all(&rec)
                .await
                .map_err(|e| format!("send event record: {e}"))?;
        }
    }

    let mut summary = [0u8; RECORD_BYTES];
    encode_stop_summary(&mut summary, total.load(Ordering::Relaxed), frame_no);
    bi_send
        .write_all(&summary)
        .await
        .map_err(|e| format!("send summary record: {e}"))?;
    bi_send
        .finish()
        .map_err(|e| format!("finish records stream: {e}"))?;

    // Hold the connection until the peer closes it (or a watchdog fires).
    // Dropping the last Connection handle here would abort the connection
    // ungracefully: in the stop round the controller still has to drain the
    // never-stopped final frame after the summary, and in the control round
    // it is still draining frame bodies.
    let _ = tokio::time::timeout(Duration::from_secs(10), conn.closed()).await;
    Ok(())
}

/// One frame stream: writes the header, then the payload in
/// [`CHUNK_BYTES`]-granular chunks, counting every byte handed to QUIC in
/// `total`. Ends when the write completes (clean finish), when a stop
/// arrives (`WriteError::Stopped`), or when the connection dies. In every
/// non-fatal case the send side's `stopped()` resolution is reported as an
/// event record.
async fn frame_task(
    mut send: SendStream,
    frame_no: u64,
    frame_bytes: usize,
    total: Arc<AtomicU64>,
    tx: mpsc::UnboundedSender<[u8; RECORD_BYTES]>,
) {
    let payload_len = frame_bytes - HEADER_BYTES;
    let mut hdr = [0u8; HEADER_BYTES];
    encode_frame_header(&mut hdr, frame_no);
    if send.write_all(&hdr).await.is_err() {
        return; // connection going away
    }
    total.fetch_add(HEADER_BYTES as u64, Ordering::Relaxed);

    let mut chunk = vec![0u8; CHUNK_BYTES];
    let mut offset = 0usize;
    while offset < payload_len {
        let len = CHUNK_BYTES.min(payload_len - offset);
        fill_pattern(&mut chunk[..len], frame_no, offset);
        match send.write_all(&chunk[..len]).await {
            Ok(()) => {
                offset += len;
                total.fetch_add(len as u64, Ordering::Relaxed);
            }
            Err(WriteError::Stopped(_)) => break,
            Err(_) => return, // connection gone
        }
    }
    if offset >= payload_len {
        send.finish().ok();
    }
    match send.stopped().await {
        Ok(code) => {
            let mut rec = [0u8; RECORD_BYTES];
            encode_stop_event(
                &mut rec,
                frame_no,
                code.map(u64::from),
                spike_common::system_time_ms(),
            );
            tx.send(rec).ok();
        }
        Err(_) => {} // connection gone: no observation to report
    }
}

/// Result of verifying one drained frame stream.
#[derive(Debug, Clone, Copy)]
struct VerifyOutcome {
    intact: bool,
}

/// Reads one frame stream to EOF (the 8-byte header already consumed) and
/// checks length and payload pattern.
async fn verify_stream(
    mut recv: RecvStream,
    frame_no: u64,
    payload_len: usize,
) -> Result<VerifyOutcome, String> {
    let mut offset = 0usize;
    let mut intact = true;
    loop {
        match recv.read_chunk(64 * 1024).await {
            Ok(Some(chunk)) => {
                if intact && !verify_pattern(&chunk, frame_no, offset) {
                    intact = false;
                }
                offset += chunk.len();
            }
            Ok(None) => break,
            Err(e) => return Err(format!("verify frame {frame_no}: {e}")),
        }
    }
    Ok(VerifyOutcome {
        intact: intact && offset == payload_len,
    })
}

/// Reads event records until the summary record arrives.
async fn read_records_until_summary(
    recv: &mut RecvStream,
) -> Result<(Vec<(u64, u64, f64)>, (u64, u64)), String> {
    let mut events: Vec<(u64, u64, f64)> = Vec::new();
    let mut rec = [0u8; RECORD_BYTES];
    loop {
        match recv.read_exact(&mut rec).await {
            Ok(()) => {
                let (frame, a, b) = decode_stop_event(&rec)?;
                if frame == SUMMARY_FRAME {
                    let summary = decode_stop_summary(&rec)?;
                    return Ok((events, summary));
                }
                events.push((frame, a, b));
            }
            Err(ReadExactError::FinishedEarly(_)) => {
                return Err("host ended the records stream without a summary".to_string());
            }
            Err(e) => return Err(format!("read stop record: {e}")),
        }
    }
}

/// One measured round on the controller side.
#[derive(Debug, Clone)]
pub struct StopRoundData {
    /// stop→`stopped()` latencies (stop round only; empty in control).
    pub latency_samples: Samples,
    /// Host-reported bytes written / (frames opened × frame_bytes), in %.
    pub written_percent: f64,
    pub frames_opened: u64,
    /// Host events reporting `stopped()` with the controller's stop code.
    pub stopped_events: u64,
    /// Host events reporting a clean finish (stop arrived too late or the
    /// frame was never stopped).
    pub finished_events: u64,
    /// Frames verified complete and pattern-correct on the controller side.
    pub verified_intact: u64,
    /// Frames the controller verified at all (control round: all of them;
    /// stop round: just the last, never-stopped frame).
    pub verified_total: u64,
}

/// Controller-side (控制端) measurement of one stop round.
async fn stop_round(
    ep: &ProbeEndpoint,
    addr: &EndpointAddr,
    cmd: StopCommand,
) -> Result<StopRoundData, String> {
    let payload_len = cmd.frame_bytes as usize - HEADER_BYTES;
    let conn = ep
        .endpoint
        .connect(addr.clone(), ALPN)
        .await
        .map_err(|e| format!("stop dial: {e}"))?;
    let (mut cmd_send, mut cmd_recv) = conn
        .open_bi()
        .await
        .map_err(|e| format!("stop command bi: {e}"))?;
    cmd_send
        .write_all(stop_command_line(&cmd).as_bytes())
        .await
        .map_err(|e| format!("send stop command: {e}"))?;
    drop(cmd_send); // the controller's half is done after the command

    // Frame-stream accept loop: headers only, stop stale streams. Accept
    // runs until the round deadline plus a grace period; after that the
    // host opens no more frames, so the loop can wind down instead of
    // blocking on `accept_uni` forever.
    let round_end =
        Instant::now() + Duration::from_secs(u64::from(cmd.seconds)) + Duration::from_millis(500);
    let (issued_tx, mut issued_rx) = mpsc::unbounded_channel::<(u64, f64)>();
    let accept_task = tokio::task::spawn({
        let conn = conn.clone();
        let stopping = cmd.stopping;
        async move {
            let mut newest_no = 0u64;
            let mut newest_recv: Option<RecvStream> = None;
            let mut verifiers = JoinSet::new();
            let mut verified_total = 0u64;
            loop {
                let Some(wait) = round_end.checked_duration_since(Instant::now()) else {
                    break;
                };
                let next = tokio::time::timeout(wait, conn.accept_uni()).await;
                let Ok(Ok(mut recv)) = next else { break };
                let mut hdr = [0u8; HEADER_BYTES];
                if recv.read_exact(&mut hdr).await.is_err() {
                    break;
                }
                let frame_no = decode_frame_header(&hdr).unwrap_or(0);
                if stopping {
                    if frame_no > newest_no {
                        if let Some(mut prev) = newest_recv.take() {
                            let t_issue = spike_common::system_time_ms();
                            prev.stop(VarInt::from(STOP_CODE)).ok();
                            issued_tx.send((newest_no, t_issue)).ok();
                        }
                        newest_no = frame_no;
                        newest_recv = Some(recv);
                    } else {
                        let t_issue = spike_common::system_time_ms();
                        recv.stop(VarInt::from(STOP_CODE)).ok();
                        issued_tx.send((frame_no, t_issue)).ok();
                    }
                } else {
                    // Control round: never stop; fully drain and verify
                    // every frame (the price of not having stop-sending).
                    verified_total += 1;
                    verifiers.spawn(verify_stream(recv, frame_no, payload_len));
                }
            }
            let mut verified_intact = 0u64;
            while let Some(out) = verifiers.join_next().await {
                match out.map_err(|e| e.to_string()).and_then(|r| r) {
                    Ok(v) => {
                        if v.intact {
                            verified_intact += 1;
                        }
                    }
                    Err(e) => eprintln!("iroh-probe ctrl verify: {e}"),
                }
            }
            (newest_no, newest_recv, verified_intact, verified_total)
        }
    });

    // Event/summary records from the host.
    let (events, (total_written, frames_opened)) =
        read_records_until_summary(&mut cmd_recv).await?;

    let (last_frame_no, last_recv, control_intact, control_total) =
        accept_task.await.map_err(|e| format!("accept task: {e}"))?;

    // Match host stop observations with the controller's stop timestamps.
    let mut issued: HashMap<u64, f64> = HashMap::new();
    while let Ok((frame, t)) = issued_rx.try_recv() {
        issued.insert(frame, t);
    }
    let mut latency_samples = Samples::new();
    let mut stopped_events = 0u64;
    let mut finished_events = 0u64;
    for (frame, code, observed) in events {
        if code == FINISHED_SENTINEL {
            finished_events += 1;
            continue;
        }
        stopped_events += 1;
        if let Some(t0) = issued.get(&frame) {
            latency_samples.push(observed - t0);
        }
    }

    // Stop round: drain the one stream that was never stopped and verify it.
    let mut verified_intact = control_intact;
    let mut verified_total = control_total;
    if let Some(recv) = last_recv {
        let out = verify_stream(recv, last_frame_no, payload_len).await?;
        verified_total += 1;
        if out.intact {
            verified_intact += 1;
        }
    }

    conn.close(VarInt::from(0u32), b"done");

    let expected = u64::from(cmd.frame_bytes) * frames_opened;
    let written_percent = if expected == 0 {
        f64::NAN
    } else {
        total_written as f64 / expected as f64 * 100.0
    };
    Ok(StopRoundData {
        latency_samples,
        written_percent,
        frames_opened,
        stopped_events,
        finished_events,
        verified_intact,
        verified_total,
    })
}

/// Full data of one stop measurement (stop round + control round), for
/// report assembly.
#[derive(Debug, Clone)]
pub struct StopReportData {
    pub result: StopResult,
    pub stop_round: StopRoundData,
    pub control_round: StopRoundData,
}

/// Per the plan interface.
#[derive(Debug, Clone)]
pub struct StopResult {
    pub stopped_observed_ms: Samples,
    pub bytes_saved_percent: f64,
    pub other_streams_intact: bool,
}

/// Runs both rounds (stop first, then the no-stop control) and assembles the
/// full report data.
pub async fn run_stop_report(
    ep: &ProbeEndpoint,
    addr: &EndpointAddr,
    frame_bytes: u32,
    seconds: u32,
) -> Result<StopReportData, String> {
    if frame_bytes <= HEADER_BYTES as u32 {
        return Err(format!(
            "frame_bytes must exceed the {HEADER_BYTES}-byte header"
        ));
    }
    if seconds == 0 {
        return Err("seconds must be at least 1".to_string());
    }
    let round_stop = stop_round(
        ep,
        addr,
        StopCommand {
            frame_bytes,
            seconds,
            stopping: true,
        },
    )
    .await?;
    let round_control = stop_round(
        ep,
        addr,
        StopCommand {
            frame_bytes,
            seconds,
            stopping: false,
        },
    )
    .await?;

    if round_stop.latency_samples.is_empty() {
        return Err("stop round produced no stopped() observations".to_string());
    }
    let saved = (100.0 - round_stop.written_percent).clamp(0.0, 100.0);
    let other_streams_intact = round_control.verified_total > 0
        && round_control.verified_intact == round_control.verified_total
        && round_stop.verified_total > 0
        && round_stop.verified_intact == round_stop.verified_total;
    Ok(StopReportData {
        result: StopResult {
            stopped_observed_ms: round_stop.latency_samples.clone(),
            bytes_saved_percent: saved,
            other_streams_intact,
        },
        stop_round: round_stop,
        control_round: round_control,
    })
}

/// Runs the stop scenario, per the plan interface.
pub async fn run_stop(
    ep: &ProbeEndpoint,
    addr: &EndpointAddr,
    frame_bytes: u32,
    seconds: u32,
) -> Result<StopResult, String> {
    run_stop_report(ep, addr, frame_bytes, seconds)
        .await
        .map(|data| data.result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_command_round_trips() {
        let cmd = StopCommand {
            frame_bytes: 262144,
            seconds: 10,
            stopping: true,
        };
        let line = stop_command_line(&cmd);
        assert_eq!(line, "stop 262144 10 stop\n");
        assert_eq!(parse_stop_command(&line).unwrap(), cmd);

        let control = StopCommand {
            frame_bytes: 1024,
            seconds: 1,
            stopping: false,
        };
        assert_eq!(
            parse_stop_command(&stop_command_line(&control)).unwrap(),
            control
        );
    }

    #[test]
    fn stop_command_rejects_garbage() {
        assert!(parse_stop_command("priority 8 10 default").is_err());
        assert!(parse_stop_command("stop 8 10 stop").is_err()); // <= header
        assert!(parse_stop_command("stop 0 10 stop").is_err());
        assert!(parse_stop_command("stop 262144 0 stop").is_err());
        assert!(parse_stop_command("stop 262144 10 maybe").is_err());
        assert!(parse_stop_command("stop 262144 10").is_err());
        assert!(parse_stop_command("stop abc 10 stop").is_err());
    }

    #[test]
    fn frame_header_round_trips() {
        let mut hdr = [0u8; HEADER_BYTES];
        encode_frame_header(&mut hdr, 4242);
        assert_eq!(decode_frame_header(&hdr).unwrap(), 4242);
        assert!(decode_frame_header(&[0u8; 7]).is_err());
    }

    #[test]
    fn pattern_round_trips_and_detects_corruption() {
        // Exact values pin the formula, so a changed pattern byte (not just a
        // fill/verify mismatch) fails this test.
        assert_eq!(pattern_byte(0, 0), 0x5A);
        assert_eq!(pattern_byte(1, 0), 0x5B);
        assert_eq!(pattern_byte(0, 1), (31u16 + 0x5A) as u8);
        assert_eq!(
            pattern_byte(3, 5),
            (3u8) ^ ((5u8).wrapping_mul(31).wrapping_add(0x5A))
        );
        let mut buf = vec![0u8; 1000];
        fill_pattern(&mut buf, 7, 0);
        assert!(verify_pattern(&buf, 7, 0));
        assert!(!verify_pattern(&buf, 8, 0));
        buf[500] ^= 0xFF;
        assert!(!verify_pattern(&buf, 7, 0));
        // Chunked round trip: second chunk verifies at its own offset.
        let mut chunk = vec![0u8; CHUNK_BYTES];
        fill_pattern(&mut chunk, 7, CHUNK_BYTES);
        assert!(verify_pattern(&chunk, 7, CHUNK_BYTES));
    }

    #[test]
    fn stop_event_record_round_trips() {
        let mut rec = [0u8; RECORD_BYTES];
        encode_stop_event(&mut rec, 42, Some(0), 1234.5);
        let (frame, code, observed) = decode_stop_event(&rec).unwrap();
        assert_eq!(frame, 42);
        assert_eq!(code, 0);
        assert_eq!(observed, 1234.5);

        encode_stop_event(&mut rec, 43, None, 5.0);
        let (frame, code, _) = decode_stop_event(&rec).unwrap();
        assert_eq!(frame, 43);
        assert_eq!(code, FINISHED_SENTINEL);
        assert!(decode_stop_event(&[0u8; 23]).is_err());
    }

    #[test]
    fn stop_summary_record_round_trips() {
        let mut rec = [0u8; RECORD_BYTES];
        encode_stop_summary(&mut rec, 123456789, 2000);
        let (total, frames) = decode_stop_summary(&rec).unwrap();
        assert_eq!(total, 123456789);
        assert_eq!(frames, 2000);
        // A summary is an event record with frame number 0.
        assert_eq!(decode_stop_event(&rec).unwrap().0, SUMMARY_FRAME);
        // An event with a real frame number is not a summary.
        encode_stop_event(&mut rec, 1, Some(0), 0.0);
        assert!(decode_stop_summary(&rec).is_err());
    }
}
