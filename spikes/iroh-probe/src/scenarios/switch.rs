//! Switch scenario: the host (被控端) sends a timestamped 16-byte message
//! every 10 ms on one unidirectional stream while an external step
//! (`tools/switch-network.ps1`, run by the user) disables and re-enables the
//! wired network adapter. The controller (控制端) records the gaps between
//! consecutive message arrivals, so a network switch shows up as one large
//! gap instead of a connection loss (QUIC connections are not bound to an
//! IP, and iroh re-finds a path — direct or via relay — on its own).
//!
//! The measurement answers "how long can the picture stall during a switch"
//! (`max_gap_ms`) and "does the session survive at all" (`survived`).

use std::time::{Duration, Instant};

use iroh::EndpointAddr;
use iroh::endpoint::{Connection, ReadExactError, RecvStream, SendStream};
use spike_common::Samples;

use crate::endpoint::{ALPN, ProbeEndpoint};

/// The controller-sent command line for one switch round:
/// `switch <seconds>\n`. The message cadence is fixed at
/// [`SWITCH_INTERVAL_MS`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchCommand {
    /// Duration of the round in seconds.
    pub seconds: u32,
}

/// The host sends one message every this many milliseconds.
pub const SWITCH_INTERVAL_MS: u64 = 10;

/// One switch message: `[u64 seq][f64 host system_time_ms]`.
pub const SWITCH_MSG_BYTES: usize = 16;

/// A gap between consecutive received messages longer than this (ms) counts
/// in `SwitchResult::gaps_over_100ms`.
pub const GAP_OVER_MS: f64 = 100.0;

/// How far (ms) before the end of the run the last message must arrive for
/// `survived`. Generous enough to cover the dial RTT plus scheduling slop,
/// but far smaller than the design's 10 s recovery limit.
pub const END_GRACE_MS: f64 = 1000.0;

/// Outcome of one switch run, per the plan interface.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SwitchResult {
    /// True when messages kept arriving until the end of the run and the
    /// connection did not close early.
    pub survived: bool,
    /// Largest gap between consecutive received messages (ms). 0.0 when
    /// fewer than two messages arrived.
    pub max_gap_ms: f64,
    /// Number of gaps strictly longer than [`GAP_OVER_MS`].
    pub gaps_over_100ms: u32,
}

/// Pure gap accounting over one switch run, driven by synthetic sequences in
/// the unit tests and by real arrivals in [`run_switch_report`].
///
/// `arrivals_ms` are the message arrival times relative to the run start
/// (monotonically increasing). `run_ms` is the intended round duration.
/// `closed_before_end` records whether the connection died before the
/// controller's deadline. `survived` requires messages to keep arriving
/// until within [`END_GRACE_MS`] of the run's end *and* no early close; the
/// final (possibly unterminated) gap before a stall that never resumed adds
/// no sample, because there is no next message to close it.
pub fn account_switch_run(
    arrivals_ms: &[f64],
    run_ms: f64,
    closed_before_end: bool,
) -> SwitchResult {
    let mut max_gap_ms = 0.0f64;
    let mut gaps_over_100ms = 0u32;
    for pair in arrivals_ms.windows(2) {
        let gap = pair[1] - pair[0];
        if gap > max_gap_ms {
            max_gap_ms = gap;
        }
        if gap > GAP_OVER_MS {
            gaps_over_100ms += 1;
        }
    }
    let kept_to_end = match arrivals_ms.last() {
        Some(last) => *last >= run_ms - END_GRACE_MS,
        None => false,
    };
    SwitchResult {
        survived: kept_to_end && !closed_before_end,
        max_gap_ms,
        gaps_over_100ms,
    }
}

/// Parses one `switch` command line (with or without the trailing `\n`).
pub fn parse_switch_command(line: &str) -> Result<SwitchCommand, String> {
    let line = line.trim_end_matches(['\n', '\r']);
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() != 2 || parts[0] != "switch" {
        return Err(format!("bad switch command: {line:?}"));
    }
    let seconds: u32 = parts[1]
        .parse()
        .map_err(|_| format!("bad seconds: {}", parts[1]))?;
    if seconds == 0 {
        return Err("seconds must be at least 1".to_string());
    }
    Ok(SwitchCommand { seconds })
}

/// Renders the command line (including the trailing `\n`).
pub fn switch_command_line(cmd: &SwitchCommand) -> String {
    format!("switch {}\n", cmd.seconds)
}

/// Encodes one switch message: sequence number and host send time
/// (`system_time_ms`).
pub fn encode_switch_message(buf: &mut [u8; SWITCH_MSG_BYTES], seq: u64, host_ms: f64) {
    buf[..8].copy_from_slice(&seq.to_le_bytes());
    buf[8..16].copy_from_slice(&host_ms.to_le_bytes());
}

/// Decodes one switch message into `(seq, host_ms)`.
pub fn decode_switch_message(buf: &[u8]) -> Result<(u64, f64), String> {
    if buf.len() != SWITCH_MSG_BYTES {
        return Err(format!("switch message must be {SWITCH_MSG_BYTES} bytes"));
    }
    let seq = u64::from_le_bytes(buf[..8].try_into().unwrap());
    let host_ms = f64::from_le_bytes(buf[8..16].try_into().unwrap());
    Ok((seq, host_ms))
}

/// Counts how often the host's stamped clock went backwards between
/// consecutive messages. Pure helper so the cross-process timestamp rule
/// (stamps must be surfaced, not silently dropped) is unit-testable:
/// equal stamps are fine (sub-ms cadence, millisecond clock), only a
/// strictly smaller following stamp counts.
pub fn count_backward_jumps(host_stamps_ms: &[f64]) -> u32 {
    let mut jumps = 0;
    for pair in host_stamps_ms.windows(2) {
        if pair[1] < pair[0] {
            jumps += 1;
        }
    }
    jumps
}

/// Host-side (被控端) loop for one switch round: sends a timestamped message
/// every [`SWITCH_INTERVAL_MS`] on one outbound uni stream until the round's
/// deadline, then finishes the stream. `bi_send` (the controller's command
/// stream) is not used for messages and is dropped.
pub async fn serve_switch(
    conn: Connection,
    _bi_send: SendStream,
    cmd: SwitchCommand,
) -> Result<(), String> {
    let mut send = conn
        .open_uni()
        .await
        .map_err(|e| format!("open switch stream: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(u64::from(cmd.seconds));
    let mut ticker = tokio::time::interval(Duration::from_millis(SWITCH_INTERVAL_MS));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut buf = [0u8; SWITCH_MSG_BYTES];
    let mut seq = 0u64;
    loop {
        ticker.tick().await;
        if Instant::now() >= deadline {
            break;
        }
        seq += 1;
        encode_switch_message(&mut buf, seq, spike_common::system_time_ms());
        // While the path is down the writes just back up in the send buffer
        // (16 bytes every 10 ms is ~1.6 KB/s); they flush once iroh finds a
        // new path. An error here means the connection is really gone.
        if send.write_all(&buf).await.is_err() {
            break;
        }
    }
    send.finish().ok();
    // Hold the connection until the peer closes it (or a watchdog fires):
    // dropping the last handle here would abort it ungracefully while the
    // controller is still draining.
    let _ = tokio::time::timeout(Duration::from_secs(10), conn.closed()).await;
    Ok(())
}

/// Full data of one switch measurement, for report assembly.
#[derive(Debug, Clone)]
pub struct SwitchReportData {
    pub result: SwitchResult,
    /// Dial-time snapshot: the selected path was a relay path right after
    /// the handshake.
    pub via_relay: bool,
    /// End-of-run re-sample of the selected path (`paths()` is a snapshot;
    /// after a network switch iroh may have migrated or upgraded the path).
    /// This is the quantity the switch test is about: where did the session
    /// actually end up.
    pub path_end: &'static str,
    /// Number of messages received.
    pub received: u32,
    /// Last message sequence number seen (1-based; a jump means lost data).
    pub last_seq: u64,
    /// Number of received messages that carried the host's
    /// `system_time_ms` stamp (== `received` when every message decoded).
    pub host_stamps: u32,
    /// Number of times the host's stamped clock went backwards between
    /// consecutive messages (cross-process clock sanity; see the plan's
    /// timestamp rule).
    pub host_stamp_backward_jumps: u32,
    /// Per-message inter-arrival gaps (ms), one sample per received message
    /// after the first.
    pub gap_samples: Samples,
}

/// Runs the switch scenario (controller side), per the plan interface.
pub async fn run_switch(
    ep: &ProbeEndpoint,
    addr: &EndpointAddr,
    seconds: u32,
) -> Result<SwitchResult, String> {
    run_switch_report(ep, addr, seconds)
        .await
        .map(|data| data.result)
}

/// Runs the switch scenario and returns the full report data.
///
/// The controller dials, sends the `switch` command, then reads the host's
/// message stream until the host finishes it or the deadline (round duration
/// plus a 500 ms read tail for in-flight messages) passes.
pub async fn run_switch_report(
    ep: &ProbeEndpoint,
    addr: &EndpointAddr,
    seconds: u32,
) -> Result<SwitchReportData, String> {
    if seconds == 0 {
        return Err("seconds must be at least 1".to_string());
    }
    let t0 = Instant::now();
    let conn = ep
        .endpoint
        .connect(addr.clone(), ALPN)
        .await
        .map_err(|e| format!("switch dial: {e}"))?;
    let via_relay = crate::endpoint::selected_path_is_relay(&conn).unwrap_or(false);
    let (mut cmd_send, _cmd_recv) = conn
        .open_bi()
        .await
        .map_err(|e| format!("switch command bi: {e}"))?;
    cmd_send
        .write_all(switch_command_line(&SwitchCommand { seconds }).as_bytes())
        .await
        .map_err(|e| format!("send switch command: {e}"))?;
    cmd_send.finish().ok();

    let mut msg_recv = accept_switch_stream(&conn).await?;
    let run = Duration::from_secs(u64::from(seconds));
    // Read tail: keep draining slightly past the deadline so the last
    // messages still in flight are counted.
    let end = t0 + run + Duration::from_millis(500);

    let mut arrivals_ms: Vec<f64> = Vec::new();
    let mut host_stamps_ms: Vec<f64> = Vec::new();
    let mut last_seq = 0u64;
    let mut closed_before_end = false;
    let mut buf = [0u8; SWITCH_MSG_BYTES];
    loop {
        let now = Instant::now();
        if now >= end {
            break;
        }
        match tokio::time::timeout(end - now, msg_recv.read_exact(&mut buf)).await {
            Ok(Ok(())) => {
                let (seq, host_ms) = decode_switch_message(&buf)?;
                last_seq = seq;
                host_stamps_ms.push(host_ms);
                arrivals_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
            }
            // Host finished its stream: round over (normal path when the
            // host's deadline is reached).
            Ok(Err(ReadExactError::FinishedEarly(_))) => break,
            // Connection closed or reset before our deadline.
            Ok(Err(e)) => {
                closed_before_end = true;
                if arrivals_ms.is_empty() {
                    return Err(format!("switch stream closed before any message: {e}"));
                }
                break;
            }
            // Deadline reached mid-read.
            Err(_) => break,
        }
    }
    // End-of-run re-sample BEFORE closing: after a network switch this says
    // where the session actually ended up (relay or direct).
    let path_end =
        crate::endpoint::path_relay_label(crate::endpoint::selected_path_is_relay(&conn));
    conn.close(iroh::endpoint::VarInt::from(0u32), b"done");

    let result = account_switch_run(&arrivals_ms, seconds as f64 * 1000.0, closed_before_end);
    let mut gap_samples = Samples::new();
    for pair in arrivals_ms.windows(2) {
        gap_samples.push(pair[1] - pair[0]);
    }
    Ok(SwitchReportData {
        result,
        via_relay,
        path_end,
        received: arrivals_ms.len() as u32,
        last_seq,
        host_stamps: host_stamps_ms.len() as u32,
        host_stamp_backward_jumps: count_backward_jumps(&host_stamps_ms),
        gap_samples,
    })
}

/// Accepts the host's switch message uni stream.
async fn accept_switch_stream(conn: &Connection) -> Result<RecvStream, String> {
    conn.accept_uni()
        .await
        .map_err(|e| format!("accept switch stream: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_command_round_trips() {
        let cmd = SwitchCommand { seconds: 60 };
        let line = switch_command_line(&cmd);
        assert_eq!(line, "switch 60\n");
        assert_eq!(parse_switch_command(&line).unwrap(), cmd);
    }

    #[test]
    fn switch_command_rejects_garbage() {
        assert!(parse_switch_command("switch").is_err());
        assert!(parse_switch_command("switch 60 extra").is_err());
        assert!(parse_switch_command("priority 8 10 default").is_err());
        assert!(parse_switch_command("switch 0").is_err());
        assert!(parse_switch_command("switch x").is_err());
    }

    #[test]
    fn switch_message_round_trips() {
        let mut buf = [0u8; SWITCH_MSG_BYTES];
        encode_switch_message(&mut buf, 42, 1234.5675);
        assert_eq!(buf.len(), SWITCH_MSG_BYTES);
        let (seq, host_ms) = decode_switch_message(&buf).unwrap();
        assert_eq!(seq, 42);
        assert_eq!(host_ms, 1234.5675);
    }

    #[test]
    fn switch_message_rejects_wrong_size() {
        assert!(decode_switch_message(&[0u8; 15]).is_err());
        assert!(decode_switch_message(&[0u8; 17]).is_err());
    }

    /// Equal or increasing host stamps (the normal case: a 10 ms cadence on
    /// a 1 ms-resolution millisecond clock) produce no backward jumps.
    #[test]
    fn backward_jumps_count_only_decreasing_stamps() {
        assert_eq!(count_backward_jumps(&[]), 0);
        assert_eq!(count_backward_jumps(&[1000.0]), 0);
        assert_eq!(count_backward_jumps(&[1000.0, 1010.0, 1020.0]), 0);
        // Equal stamps are fine (10 ms cadence, 1 ms clock granularity).
        assert_eq!(count_backward_jumps(&[1000.0, 1000.0, 1001.0]), 0);
        assert_eq!(count_backward_jumps(&[1000.0, 990.0]), 1);
        assert_eq!(count_backward_jumps(&[1000.0, 990.0, 995.0, 994.0]), 2);
    }

    /// A 60 s run with a perfect 10 ms cadence: survived, no gap over 100 ms.
    #[test]
    fn steady_10ms_cadence_survives() {
        let arrivals: Vec<f64> = (0..6000).map(|i| i as f64 * 10.0).collect();
        let r = account_switch_run(&arrivals, 60_000.0, false);
        assert!(r.survived);
        assert!((r.max_gap_ms - 10.0).abs() < 1e-9);
        assert_eq!(r.gaps_over_100ms, 0);
    }

    /// A 400 ms outage in the middle: the session survives (messages resume
    /// and keep coming until the end), but the gap is recorded.
    #[test]
    fn mid_run_outage_is_recorded_but_session_survives() {
        // 0 .. 19.99 s at 10 ms, then a 410 ms hole, then 20.4 .. 59.99 s.
        let mut arrivals: Vec<f64> = (0..2000).map(|i| i as f64 * 10.0).collect();
        let resumed: Vec<f64> = (0..3960).map(|i| 20_400.0 + i as f64 * 10.0).collect();
        arrivals.extend(resumed);
        let r = account_switch_run(&arrivals, 60_000.0, false);
        assert!(r.survived, "a recovered outage must not kill the session");
        assert!((r.max_gap_ms - 410.0).abs() < 1e-9);
        assert_eq!(r.gaps_over_100ms, 1);
    }

    /// Two separate outages: both count in gaps_over_100ms.
    #[test]
    fn two_outages_count_twice() {
        // 0 .. 9.99 s at 10 ms.
        let mut arrivals: Vec<f64> = (0..1000).map(|i| i as f64 * 10.0).collect();
        // hole 1: 150 ms, resumes at 10_140, runs to 15.99 s.
        arrivals.extend((0..586).map(|i| 10_140.0 + i as f64 * 10.0));
        // hole 2: 2.01 s (15_990 -> 18_000), resumes and runs to 59.99 s.
        arrivals.extend((0..4200).map(|i| 18_000.0 + i as f64 * 10.0));
        let r = account_switch_run(&arrivals, 60_000.0, false);
        assert!(r.survived);
        assert!((r.max_gap_ms - 2010.0).abs() < 1e-9);
        assert_eq!(r.gaps_over_100ms, 2);
    }

    /// Messages stop arriving before the end of the run: not survived, and
    /// the unterminated final gap is not counted (there is no next message).
    #[test]
    fn messages_stopping_before_the_end_is_not_survived() {
        let arrivals: Vec<f64> = (0..3000).map(|i| i as f64 * 10.0).collect(); // to ~30 s
        let r = account_switch_run(&arrivals, 60_000.0, false);
        assert!(!r.survived);
        assert!((r.max_gap_ms - 10.0).abs() < 1e-9);
        assert_eq!(r.gaps_over_100ms, 0);
    }

    /// No messages at all: not survived, no gaps.
    #[test]
    fn no_messages_at_all_is_not_survived() {
        let r = account_switch_run(&[], 60_000.0, false);
        assert!(!r.survived);
        assert_eq!(r.max_gap_ms, 0.0);
        assert_eq!(r.gaps_over_100ms, 0);
    }

    /// One message has no gap pair: not survived (nothing "kept coming"),
    /// max gap 0.0.
    #[test]
    fn single_message_has_no_gaps_and_is_not_survived() {
        let r = account_switch_run(&[5000.0], 60_000.0, false);
        assert!(!r.survived);
        assert_eq!(r.max_gap_ms, 0.0);
        assert_eq!(r.gaps_over_100ms, 0);
    }

    /// The connection closing before the end of the run kills the session
    /// even if messages arrived up to that point.
    #[test]
    fn connection_closing_before_the_end_is_not_survived() {
        let arrivals: Vec<f64> = (0..6000).map(|i| i as f64 * 10.0).collect();
        let r = account_switch_run(&arrivals, 60_000.0, true);
        assert!(!r.survived);
        // Gap accounting still reflects the messages that did arrive.
        assert!((r.max_gap_ms - 10.0).abs() < 1e-9);
    }

    /// The 100 ms threshold is strict: exactly 100.0 ms does not count,
    /// anything above does.
    #[test]
    fn exactly_100ms_is_not_over_the_threshold() {
        let arrivals = vec![0.0, 100.0, 200.5, 210.5];
        let r = account_switch_run(&arrivals, 60_000.0, false);
        assert_eq!(r.gaps_over_100ms, 1, "only the strictly-greater gap counts");
        assert!((r.max_gap_ms - 100.5).abs() < 1e-9);
    }
}
