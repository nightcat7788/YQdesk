//! Connect-latency scenario: repeated fresh dials, each followed by a small
//! echo round trip so "first byte received" covers the full application path.

use std::time::Instant;

use iroh::EndpointAddr;
use iroh::endpoint::{
    ConnectOptions, Connection, OutgoingZeroRttConnection, VarInt, ZeroRttStatus,
};

use crate::endpoint::{ALPN, ProbeEndpoint};

/// Whether the connection's selected path is currently a relay path
/// (`paths()` snapshot; `None` = no selected path counts as not-relay).
fn selected_is_relay(conn: &Connection) -> bool {
    crate::endpoint::selected_path_is_relay(conn).unwrap_or(false)
}

/// One measured dial: `dial_ms` spans `Endpoint::connect` (QUIC handshake
/// included), `first_byte_ms` spans dial start until the host's echo of the
/// probe payload has been read back.
///
/// `via_relay` is the dial-time snapshot of the selected path;
/// `via_relay_end` is the same question re-sampled after the echo round
/// trip, right before the connection closes. The two can differ once iroh
/// upgrades or migrates the path after the handshake.
#[derive(Debug, Clone)]
pub struct ConnectResult {
    pub dial_ms: f64,
    pub first_byte_ms: f64,
    pub via_relay: bool,
    pub via_relay_end: bool,
}

/// Payload echoed by the host for the first-byte measurement.
const PROBE_PAYLOAD: &[u8] = b"yq-probe-connect-ping";

/// Length of [`PROBE_PAYLOAD`], exported so reports can describe the
/// measurement.
pub const PROBE_PAYLOAD_LEN: usize = PROBE_PAYLOAD.len();

/// Dials the host `n` times (sequentially, fresh connection each time) and
/// measures each dial plus one echo round trip.
pub async fn run_connect(
    ep: &ProbeEndpoint,
    addr: &EndpointAddr,
    n: u32,
) -> Result<Vec<ConnectResult>, String> {
    let mut results = Vec::with_capacity(n as usize);
    for i in 0..n {
        let t0 = Instant::now();
        let conn = ep
            .endpoint
            .connect(addr.clone(), ALPN)
            .await
            .map_err(|e| format!("dial {i}: {e}"))?;
        let dial_ms = t0.elapsed().as_secs_f64() * 1000.0;
        // Dial-time snapshot of the selected path.
        let via_relay = selected_is_relay(&conn);

        echo_round_trip(&conn).await?;
        let first_byte_ms = t0.elapsed().as_secs_f64() * 1000.0;

        // End-of-connection re-sample: paths() is a snapshot and the path
        // may have changed while the round trip ran.
        let via_relay_end = selected_is_relay(&conn);
        close_conn(&conn);

        results.push(ConnectResult {
            dial_ms,
            first_byte_ms,
            via_relay,
            via_relay_end,
        });
    }
    Ok(results)
}

/// One measured 0-RTT dial: `dial_0rtt_ms` spans dial start until the
/// handshake completes after `Connecting::into_0rtt`; `accepted` reports
/// whether the server accepted the 0-RTT data.
#[derive(Debug, Clone)]
pub struct ZeroRttResult {
    pub dial_0rtt_ms: f64,
    pub accepted: bool,
}

/// Attempts `n` 0-RTT dials. The first connection is a plain dial so the
/// endpoint's TLS session cache holds a resumption ticket for the host;
/// without it, 0-RTT cannot even be attempted.
///
/// Returns `Ok(None)` when `into_0rtt` could not be attempted on any dial
/// (no resumption ticket), so the caller can record "not done". Otherwise it
/// returns the per-dial results plus the number of dials where `into_0rtt`
/// was actually attempted (a dial whose `into_0rtt` handed back the plain
/// `Connecting` was not attempted and is not in the results).
pub async fn run_connect_0rtt(
    ep: &ProbeEndpoint,
    addr: &EndpointAddr,
    n: u32,
) -> Result<Option<(Vec<ZeroRttResult>, u32)>, String> {
    // Warm-up: seed the session ticket with one normal dial.
    {
        let conn = ep
            .endpoint
            .connect(addr.clone(), ALPN)
            .await
            .map_err(|e| format!("0rtt warm-up dial: {e}"))?;
        echo_round_trip(&conn).await?;
        close_conn(&conn);
    }

    let mut results = Vec::new();
    let mut attempted = 0u32;
    for i in 0..n {
        let t0 = Instant::now();
        let connecting = ep
            .endpoint
            .connect_with_opts(addr.clone(), ALPN, ConnectOptions::new())
            .await
            .map_err(|e| format!("0rtt dial {i}: {e}"))?;
        // into_0rtt consumes the Connecting: it yields a 0-RTT-capable
        // connection, or hands back the plain Connecting when 0-RTT cannot
        // even be attempted (e.g. no resumption ticket yet).
        let zconn = match connecting.into_0rtt() {
            Ok(zconn) => {
                attempted += 1;
                zconn
            }
            Err(connecting) => {
                // Finish this dial normally; later dials may still attempt.
                let conn = connecting
                    .await
                    .map_err(|e| format!("0rtt dial {i} (fallback): {e}"))?;
                echo_round_trip(&conn).await?;
                close_conn(&conn);
                continue;
            }
        };

        // Open and write the probe stream immediately: with accepted 0-RTT it
        // travels inside the early data; otherwise it is discarded locally.
        let early_probe = send_probe(&zconn).await;
        let status = zconn
            .handshake_completed()
            .await
            .map_err(|e| format!("0rtt handshake {i}: {e}"))?;
        let dial_0rtt_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let (conn, accepted) = match status {
            ZeroRttStatus::Accepted(conn) => {
                match early_probe {
                    Ok(()) => read_echo(&conn).await?,
                    Err(_) => echo_round_trip(&conn).await?,
                }
                (conn, true)
            }
            ZeroRttStatus::Rejected(conn) => {
                // Early data was discarded: round-trip on the live connection.
                echo_round_trip(&conn).await?;
                (conn, false)
            }
        };
        close_conn(&conn);

        results.push(ZeroRttResult {
            dial_0rtt_ms,
            accepted,
        });
    }

    if results.is_empty() {
        return Ok(None);
    }
    Ok(Some((results, attempted)))
}

/// Sends the probe payload on a fresh uni stream and reads the host's echo.
async fn echo_round_trip(conn: &Connection) -> Result<(), String> {
    let mut send = conn
        .open_uni()
        .await
        .map_err(|e| format!("open uni: {e}"))?;
    send.write_all(PROBE_PAYLOAD)
        .await
        .map_err(|e| format!("write probe: {e}"))?;
    send.finish().map_err(|e| format!("finish probe: {e}"))?;

    read_echo(conn).await
}

/// Reads the host's echo of [`PROBE_PAYLOAD`].
async fn read_echo(conn: &Connection) -> Result<(), String> {
    let mut recv = conn
        .accept_uni()
        .await
        .map_err(|e| format!("accept echo: {e}"))?;
    let mut echoed = [0u8; PROBE_PAYLOAD.len()];
    recv.read_exact(&mut echoed)
        .await
        .map_err(|e| format!("read echo: {e}"))?;
    Ok(())
}

/// Opens a uni stream and writes the probe payload on a 0-RTT-capable
/// connection, before the handshake completes. Fails when the 0-RTT data is
/// rejected underneath us.
async fn send_probe(zconn: &OutgoingZeroRttConnection) -> Result<(), String> {
    let mut send = zconn
        .open_uni()
        .await
        .map_err(|e| format!("open 0rtt stream: {e}"))?;
    send.write_all(PROBE_PAYLOAD)
        .await
        .map_err(|e| format!("write 0rtt probe: {e}"))?;
    send.finish().ok();
    Ok(())
}

/// Closes a connection gracefully (application error code 0). The close
/// flushes in the background; the next dial is independent of it.
fn close_conn(conn: &Connection) {
    conn.close(VarInt::from(0u32), b"done");
}
