//! Throughput scenario: the controller opens `streams` unidirectional
//! streams and hammers fixed-size chunks down each of them for `seconds`;
//! the host only drains them (sink mode). The rate is counted at the
//! controller as bytes accepted by the local QUIC writer, which on a sink
//! host with backpressure tracks the bytes the host actually read.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::task::JoinSet;

use iroh::EndpointAddr;
use spike_common::Samples;

use crate::endpoint::{ALPN, ProbeEndpoint};

/// Aggregate throughput of one run.
#[derive(Debug, Clone)]
pub struct ThroughputResult {
    pub mbps: f64,
    pub streams: u32,
    pub chunk_kb: u32,
    /// Dial-time snapshot: the selected path was a relay path right after
    /// the handshake.
    pub via_relay: bool,
    /// End-of-run re-sample of the selected path (`paths()` is a snapshot;
    /// iroh can upgrade or migrate the path while the run is going). With
    /// `--relay-only` both must be relay or the report is invalid.
    pub via_relay_end: bool,
}

/// Runs the throughput scenario, returning the aggregate rate plus the
/// cumulative-rate samples taken once per second (for report stages).
pub async fn run_throughput_report(
    ep: &ProbeEndpoint,
    addr: &EndpointAddr,
    streams: u32,
    chunk_kb: u32,
    seconds: u32,
) -> Result<(ThroughputResult, Samples, u64), String> {
    if streams == 0 {
        return Err("streams must be at least 1".to_string());
    }
    if chunk_kb == 0 {
        return Err("chunk_kb must be at least 1".to_string());
    }
    if seconds == 0 {
        return Err("seconds must be at least 1".to_string());
    }
    let chunk = vec![0xA5u8; chunk_kb as usize * 1024];

    let conn = ep
        .endpoint
        .connect(addr.clone(), ALPN)
        .await
        .map_err(|e| format!("throughput dial: {e}"))?;
    let via_relay = conn.paths().iter().any(|p| p.is_selected() && p.is_relay());

    let total = Arc::new(AtomicU64::new(0));
    let writer_errors = Arc::new(AtomicU64::new(0));
    let start = Instant::now();
    let deadline = start + Duration::from_secs(u64::from(seconds));

    let mut tasks = JoinSet::new();
    for _ in 0..streams {
        let conn = conn.clone();
        let chunk = chunk.clone();
        let total = total.clone();
        let writer_errors = writer_errors.clone();
        tasks.spawn(async move {
            let Ok(mut send) = conn.open_uni().await else {
                writer_errors.fetch_add(1, Ordering::Relaxed);
                return;
            };
            while Instant::now() < deadline {
                if send.write_all(&chunk).await.is_err() {
                    writer_errors.fetch_add(1, Ordering::Relaxed);
                    break;
                }
                total.fetch_add(chunk.len() as u64, Ordering::Relaxed);
            }
            send.finish().ok();
        });
    }

    // Cumulative-rate samples once per second until the deadline.
    let mut samples = Samples::new();
    let mut next_tick = start + Duration::from_secs(1);
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let until = next_tick.min(deadline);
        tokio::time::sleep_until(tokio::time::Instant::from_std(until)).await;
        if Instant::now() >= deadline {
            break;
        }
        let elapsed = start.elapsed().as_secs_f64();
        let bytes = total.load(Ordering::Relaxed);
        samples.push(bytes as f64 * 8.0 / elapsed / 1e6);
        next_tick += Duration::from_secs(1);
    }

    // Wait for the writers to notice the deadline and finish their streams.
    while tasks.join_next().await.is_some() {}
    let elapsed = start.elapsed().as_secs_f64();
    let bytes = total.load(Ordering::Relaxed);
    // End-of-run re-sample before closing: the selected path may have
    // changed since the dial.
    let via_relay_end = crate::endpoint::selected_path_is_relay(&conn).unwrap_or(false);
    conn.close(iroh::endpoint::VarInt::from(0u32), b"done");

    let mbps = bytes as f64 * 8.0 / elapsed / 1e6;
    samples.push(mbps);
    Ok((
        ThroughputResult {
            mbps,
            streams,
            chunk_kb,
            via_relay,
            via_relay_end,
        },
        samples,
        writer_errors.load(Ordering::Relaxed),
    ))
}

/// Runs the throughput scenario, per the plan interface.
pub async fn run_throughput(
    ep: &ProbeEndpoint,
    addr: &EndpointAddr,
    streams: u32,
    chunk_kb: u32,
    seconds: u32,
) -> Result<ThroughputResult, String> {
    run_throughput_report(ep, addr, streams, chunk_kb, seconds)
        .await
        .map(|(result, _, _)| result)
}
