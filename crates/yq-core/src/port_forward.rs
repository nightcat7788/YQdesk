//! Pure-Rust TCP-over-QUIC bidirectional port forwarding over post-handshake
//! QUIC bidirectional streams (`StreamKind::PortForward`).
//!
//! Zero OS, GPU, or UI dependencies: uses `tokio::net::TcpStream` /
//! `TcpListener` and `tokio::io::copy_bidirectional`.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::task::{Context, Poll};
use std::time::Duration;

use iroh::endpoint::{RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, watch};
use tracing::{debug, warn};

use crate::protocol::{FEATURE_PORT_FORWARD, StreamKind, permission};
use crate::transport::controlled::ControlledSession;
use crate::transport::controller::ControllerSession;

/// Maximum concurrent port-forwarded TCP tunnels accepted by a controlled session.
pub const MAX_PORT_FORWARD_CONNS: usize = 64;

/// Upper bound on reading a port-forward stream header before dropping it.
pub const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Upper bound on writing a port-forward handshake status/error reply.
pub const FORWARD_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// Upper bound on dialing the target TCP endpoint on the controlled host.
pub const TCP_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum UTF-8 byte length of the target `remote_host` string in the wire header.
pub const MAX_HOST_LEN: usize = 255;

/// Maximum UTF-8 byte length of an error message returned on stream rejection.
pub const MAX_ERROR_LEN: usize = 512;

/// User-configured TCP-over-QUIC port forwarding rule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortForwardRule {
    pub id: String,
    pub name: String,
    pub local_port: u16,
    pub remote_host: String,
    pub remote_port: u16,
    pub enabled: bool,
}

/// Live runtime status of a controller-side port-forwarding listener.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortForwardStatus {
    pub id: String,
    pub bound_port: u16,
    pub active_conns: u32,
    pub total_bytes_tx: u64,
    pub total_bytes_rx: u64,
    pub last_error: String,
}

/// Errors produced when opening or running a port-forward tunnel.
#[derive(Debug, thiserror::Error)]
pub enum PortForwardError {
    #[error("port forwarding requires CONTROL permission")]
    Unauthorized,
    #[error("the remote peer does not support port forwarding")]
    Unsupported,
    #[error("invalid port forward target: {0}")]
    InvalidTarget(String),
    #[error("local bind failed: {0}")]
    Bind(String),
    #[error("transport failed: {0}")]
    Transport(String),
    #[error("remote rejected tunnel: {0}")]
    RemoteRejected(String),
}

/// Bidirectional async stream wrapping a QUIC `RecvStream` and `SendStream`.
pub struct QuicBiStream {
    recv: RecvStream,
    send: SendStream,
}

impl QuicBiStream {
    pub fn new(recv: RecvStream, send: SendStream) -> Self {
        Self { recv, send }
    }
}

impl AsyncRead for QuicBiStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.recv).poll_read(cx, buf)
    }
}

impl AsyncWrite for QuicBiStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.send)
            .poll_write(cx, buf)
            .map_err(std::io::Error::other)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.send).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.send).poll_shutdown(cx)
    }
}

/// Truncates `s` to at most `max_bytes` bytes without splitting a UTF-8 code point.
pub fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

async fn write_error_reply(send: &mut SendStream, msg: &str) {
    let truncated = truncate_utf8(msg, MAX_ERROR_LEN);
    let bytes = truncated.as_bytes();
    let len = bytes.len() as u16;
    let mut frame = Vec::with_capacity(3 + bytes.len());
    frame.push(1u8);
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(bytes);
    let _ = tokio::time::timeout(FORWARD_HANDSHAKE_TIMEOUT, send.write_all(&frame)).await;
    let _ = send.finish();
}

/// Denial reason returned when a controlled host refuses a non-loopback target
/// under the default security policy.
pub const NON_LOOPBACK_DENIED_MSG: &str =
    "port forwarding denied: non-loopback target blocked by security policy";

/// Runs the controlled-side port-forwarding accept loop until `stop` becomes
/// `true` or the session closes, enforcing the default loopback-only target
/// policy.
///
/// Each accepted bi-stream immediately spawns its own Tokio task so a stalled
/// or unknown bi-stream never blocks `accept_bi()` for subsequent tunnels.
pub async fn run_controlled_port_forward(
    session: Arc<ControlledSession>,
    stop: watch::Receiver<bool>,
) {
    run_controlled_port_forward_with_policy(session, stop, false).await;
}

/// Policy-configurable variant of [`run_controlled_port_forward`].
///
/// When `allow_non_loopback` is `false` (the default), `host` is resolved via
/// `tokio::net::lookup_host` and **every** resolved `SocketAddr` must satisfy
/// `addr.ip().is_loopback()` (and the resolved list must be non-empty) before
/// connecting directly to those resolved addresses (preventing LAN scanning,
/// cloud-metadata `169.254.169.254` SSRF, and DNS-rebinding TOCTOU).
pub async fn run_controlled_port_forward_with_policy(
    session: Arc<ControlledSession>,
    stop: watch::Receiver<bool>,
    allow_non_loopback: bool,
) {
    run_controlled_port_forward_within_with_policy(
        session,
        stop,
        HEADER_READ_TIMEOUT,
        TCP_CONNECT_TIMEOUT,
        allow_non_loopback,
    )
    .await;
}

/// Injectable-timeout variant of [`run_controlled_port_forward`] for tests
/// (enforces the default loopback-only policy).
pub async fn run_controlled_port_forward_within(
    session: Arc<ControlledSession>,
    stop: watch::Receiver<bool>,
    header_timeout: Duration,
    connect_timeout: Duration,
) {
    run_controlled_port_forward_within_with_policy(
        session,
        stop,
        header_timeout,
        connect_timeout,
        false,
    )
    .await;
}

/// Injectable-timeout and policy variant of [`run_controlled_port_forward`].
pub async fn run_controlled_port_forward_within_with_policy(
    session: Arc<ControlledSession>,
    mut stop: watch::Receiver<bool>,
    header_timeout: Duration,
    connect_timeout: Duration,
    allow_non_loopback: bool,
) {
    let slots = Arc::new(Semaphore::new(MAX_PORT_FORWARD_CONNS));
    loop {
        if *stop.borrow() {
            return;
        }
        let accepted = tokio::select! {
            res = session.accept_bi() => res,
            _ = stop.changed() => return,
        };
        let Ok((send, recv)) = accepted else {
            return;
        };
        let session = Arc::clone(&session);
        let slots = Arc::clone(&slots);
        let conn_stop = stop.clone();
        tokio::spawn(async move {
            handle_controlled_bi_stream(
                session,
                slots,
                send,
                recv,
                conn_stop,
                header_timeout,
                connect_timeout,
                allow_non_loopback,
            )
            .await;
        });
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_controlled_bi_stream(
    session: Arc<ControlledSession>,
    slots: Arc<Semaphore>,
    mut send: SendStream,
    mut recv: RecvStream,
    mut stop_rx: watch::Receiver<bool>,
    header_timeout: Duration,
    connect_timeout: Duration,
    allow_non_loopback: bool,
) {
    let mut prefix = [0u8; 5];
    match tokio::time::timeout(header_timeout, recv.read_exact(&mut prefix)).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => {
            let _ = send.finish();
            return;
        }
        Err(_) => {
            warn!("port-forward stream stalled before 5-byte header; closing");
            let _ = recv.stop(0u32.into());
            let _ = send.reset(0u32.into());
            return;
        }
    }

    let kind = prefix[0];
    let remote_port = u16::from_le_bytes([prefix[1], prefix[2]]);
    let host_len = u16::from_le_bytes([prefix[3], prefix[4]]) as usize;

    if kind != StreamKind::PortForward as u8 {
        session.record_refused();
        write_error_reply(&mut send, "unsupported bi-stream kind").await;
        return;
    }
    if host_len == 0 || host_len > MAX_HOST_LEN {
        write_error_reply(&mut send, "invalid remote host length").await;
        return;
    }

    let mut host_bytes = vec![0u8; host_len];
    match tokio::time::timeout(header_timeout, recv.read_exact(&mut host_bytes)).await {
        Ok(Ok(())) => {}
        Ok(Err(_)) => {
            let _ = send.finish();
            return;
        }
        Err(_) => {
            warn!("port-forward stream stalled reading host; closing");
            let _ = recv.stop(0u32.into());
            let _ = send.reset(0u32.into());
            return;
        }
    }

    let Ok(host) = std::str::from_utf8(&host_bytes) else {
        write_error_reply(&mut send, "remote host must be valid UTF-8").await;
        return;
    };
    if host.trim().is_empty() || remote_port == 0 {
        write_error_reply(&mut send, "invalid remote host or port").await;
        return;
    }

    if session.granted() != permission::CONTROL
        || !session.peer_features().has(FEATURE_PORT_FORWARD)
    {
        session.record_refused();
        write_error_reply(
            &mut send,
            "port forwarding denied: requires CONTROL permission",
        )
        .await;
        return;
    }

    let Ok(_permit) = slots.try_acquire_owned() else {
        write_error_reply(
            &mut send,
            "too many active port-forward connections (limit 64)",
        )
        .await;
        return;
    };

    let deadline = tokio::time::Instant::now() + connect_timeout;
    let resolved: Vec<std::net::SocketAddr> =
        match tokio::time::timeout_at(deadline, tokio::net::lookup_host((host, remote_port))).await
        {
            Ok(Ok(iter)) => iter.collect(),
            Ok(Err(err)) => {
                write_error_reply(&mut send, &format!("tcp connect failed: {err}")).await;
                return;
            }
            Err(_) => {
                write_error_reply(&mut send, "tcp connect timed out").await;
                return;
            }
        };

    if !allow_non_loopback
        && (resolved.is_empty() || !resolved.iter().all(|a| a.ip().is_loopback()))
    {
        session.record_refused();
        write_error_reply(&mut send, NON_LOOPBACK_DENIED_MSG).await;
        return;
    }
    if resolved.is_empty() {
        write_error_reply(&mut send, "tcp connect failed: no target address resolved").await;
        return;
    }
    if *stop_rx.borrow() {
        let _ = send.finish();
        return;
    }

    // Connect directly to the already-validated SocketAddrs so DNS rebinding
    // cannot swap in a non-loopback address between validation and connect.
    let mut tcp =
        match tokio::time::timeout_at(deadline, TcpStream::connect(resolved.as_slice())).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(err)) => {
                write_error_reply(&mut send, &format!("tcp connect failed: {err}")).await;
                return;
            }
            Err(_) => {
                write_error_reply(&mut send, "tcp connect timed out").await;
                return;
            }
        };

    if !matches!(
        tokio::time::timeout(FORWARD_HANDSHAKE_TIMEOUT, send.write_all(&[0u8])).await,
        Ok(Ok(()))
    ) {
        return;
    }

    let mut quic_bi = QuicBiStream::new(recv, send);
    tokio::select! {
        _ = stop_rx.changed() => {
            debug!(host, remote_port, "port-forward tunnel terminated on stop signal");
        }
        _ = session.wait_closed() => {
            debug!(host, remote_port, "port-forward tunnel terminated on session close");
        }
        res = tokio::io::copy_bidirectional(&mut tcp, &mut quic_bi) => {
            if let Err(err) = res {
                debug!(error = %err, host, remote_port, "port-forward tunnel ended");
            }
        }
    }
}

/// Opens a controller-side TCP-over-QUIC tunnel to `(remote_host, remote_port)`
/// on the controlled host.
pub async fn open_port_forward_tunnel(
    session: &ControllerSession,
    remote_host: &str,
    remote_port: u16,
) -> Result<QuicBiStream, PortForwardError> {
    if session.permission() != permission::CONTROL {
        return Err(PortForwardError::Unauthorized);
    }
    if !session.peer_features().has(FEATURE_PORT_FORWARD) {
        return Err(PortForwardError::Unsupported);
    }
    let host = remote_host.trim();
    if host.is_empty() || host.len() > MAX_HOST_LEN || remote_port == 0 {
        return Err(PortForwardError::InvalidTarget(format!(
            "{remote_host}:{remote_port}"
        )));
    }

    let (mut send, mut recv) = session
        .open_bi()
        .await
        .map_err(|e| PortForwardError::Transport(e.to_string()))?;

    let host_bytes = host.as_bytes();
    let mut header = Vec::with_capacity(5 + host_bytes.len());
    header.push(StreamKind::PortForward as u8);
    header.extend_from_slice(&remote_port.to_le_bytes());
    header.extend_from_slice(&(host_bytes.len() as u16).to_le_bytes());
    header.extend_from_slice(host_bytes);

    send.write_all(&header)
        .await
        .map_err(|e| PortForwardError::Transport(e.to_string()))?;

    let mut status = [0u8; 1];
    let ack_timeout = TCP_CONNECT_TIMEOUT + HEADER_READ_TIMEOUT;
    match tokio::time::timeout(ack_timeout, recv.read_exact(&mut status)).await {
        Ok(Ok(())) => {}
        Ok(Err(err)) => return Err(PortForwardError::Transport(err.to_string())),
        Err(_) => {
            return Err(PortForwardError::Transport(
                "timed out waiting for tunnel ack".into(),
            ));
        }
    }

    if status[0] == 0 {
        return Ok(QuicBiStream::new(recv, send));
    }

    let mut err_len_bytes = [0u8; 2];
    let msg = match tokio::time::timeout(HEADER_READ_TIMEOUT, recv.read_exact(&mut err_len_bytes))
        .await
    {
        Ok(Ok(())) => {
            let err_len = (u16::from_le_bytes(err_len_bytes) as usize).min(MAX_ERROR_LEN);
            let mut buf = vec![0u8; err_len];
            match tokio::time::timeout(HEADER_READ_TIMEOUT, recv.read_exact(&mut buf)).await {
                Ok(Ok(())) => String::from_utf8_lossy(&buf).into_owned(),
                _ => "remote rejected tunnel".into(),
            }
        }
        _ => "remote rejected tunnel".into(),
    };
    Err(PortForwardError::RemoteRejected(msg))
}

/// Shared live counters for one active controller-side listener.
#[derive(Debug)]
struct SharedForwardStats {
    id: String,
    bound_port: u16,
    active_conns: AtomicU32,
    total_bytes_tx: AtomicU64,
    total_bytes_rx: AtomicU64,
    last_error: Mutex<String>,
}

impl SharedForwardStats {
    fn snapshot(&self) -> PortForwardStatus {
        PortForwardStatus {
            id: self.id.clone(),
            bound_port: self.bound_port,
            active_conns: self.active_conns.load(Ordering::Relaxed),
            total_bytes_tx: self.total_bytes_tx.load(Ordering::Relaxed),
            total_bytes_rx: self.total_bytes_rx.load(Ordering::Relaxed),
            last_error: lock_err(&self.last_error).clone(),
        }
    }

    fn set_error(&self, err: String) {
        *lock_err(&self.last_error) = err;
    }
}

fn lock_err(m: &Mutex<String>) -> MutexGuard<'_, String> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Handle controlling one local TCP listener forwarding connections over a
/// [`ControllerSession`].
pub struct PortForwardHandle {
    stop_tx: watch::Sender<bool>,
    stats: Arc<SharedForwardStats>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl PortForwardHandle {
    /// Returns the actual bound local TCP port on `127.0.0.1`.
    pub fn bound_port(&self) -> u16 {
        self.stats.bound_port
    }

    /// Reads the current status snapshot for this rule.
    pub fn status(&self) -> PortForwardStatus {
        self.stats.snapshot()
    }

    /// Signals the listener and its active forward tasks to stop.
    pub fn stop(&self) {
        let _ = self.stop_tx.send(true);
    }

    /// Stops and awaits the listener task.
    pub async fn shutdown(mut self) {
        self.stop();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for PortForwardHandle {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(true);
    }
}

struct ActiveConnGuard(Arc<SharedForwardStats>);
impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        self.0.active_conns.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Binds `127.0.0.1:rule.local_port` and forwards every accepted local TCP
/// connection over `session` to `(rule.remote_host, rule.remote_port)`.
pub async fn start_port_forward_listener(
    session: Arc<ControllerSession>,
    rule: PortForwardRule,
) -> Result<PortForwardHandle, PortForwardError> {
    if session.permission() != permission::CONTROL {
        return Err(PortForwardError::Unauthorized);
    }
    if !session.peer_features().has(FEATURE_PORT_FORWARD) {
        return Err(PortForwardError::Unsupported);
    }
    let host = rule.remote_host.trim().to_owned();
    if host.is_empty() || host.len() > MAX_HOST_LEN || rule.remote_port == 0 {
        return Err(PortForwardError::InvalidTarget(format!(
            "{}:{}",
            rule.remote_host, rule.remote_port
        )));
    }

    let listener = TcpListener::bind(("127.0.0.1", rule.local_port))
        .await
        .map_err(|e| PortForwardError::Bind(e.to_string()))?;
    let bound_port = listener
        .local_addr()
        .map_err(|e| PortForwardError::Bind(e.to_string()))?
        .port();

    let (stop_tx, mut stop_rx) = watch::channel(false);
    let stats = Arc::new(SharedForwardStats {
        id: rule.id.clone(),
        bound_port,
        active_conns: AtomicU32::new(0),
        total_bytes_tx: AtomicU64::new(0),
        total_bytes_rx: AtomicU64::new(0),
        last_error: Mutex::new(String::new()),
    });

    let task_stats = Arc::clone(&stats);
    let remote_port = rule.remote_port;
    let task = tokio::spawn(async move {
        loop {
            if *stop_rx.borrow() {
                break;
            }
            let accepted = tokio::select! {
                res = listener.accept() => res,
                _ = stop_rx.changed() => break,
                _ = session.wait_closed() => break,
            };
            let mut tcp = match accepted {
                Ok((stream, _)) => stream,
                Err(err) => {
                    task_stats.set_error(err.to_string());
                    break;
                }
            };
            let session = Arc::clone(&session);
            let host = host.clone();
            let conn_stats = Arc::clone(&task_stats);
            let mut conn_stop = stop_rx.clone();
            tokio::spawn(async move {
                conn_stats.active_conns.fetch_add(1, Ordering::Relaxed);
                let _guard = ActiveConnGuard(Arc::clone(&conn_stats));
                match open_port_forward_tunnel(&session, &host, remote_port).await {
                    Ok(mut tunnel) => {
                        tokio::select! {
                            res = tokio::io::copy_bidirectional(&mut tcp, &mut tunnel) => {
                                match res {
                                    Ok((tx, rx)) => {
                                        conn_stats.total_bytes_tx.fetch_add(tx, Ordering::Relaxed);
                                        conn_stats.total_bytes_rx.fetch_add(rx, Ordering::Relaxed);
                                    }
                                    Err(err) => {
                                        conn_stats.set_error(err.to_string());
                                    }
                                }
                            }
                            _ = conn_stop.changed() => {}
                        }
                    }
                    Err(err) => {
                        conn_stats.set_error(err.to_string());
                    }
                }
            });
        }
    });

    Ok(PortForwardHandle {
        stop_tx,
        stats,
        task: Some(task),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_utf8_respects_multibyte_char_boundaries() {
        let s = "端口转发失败😀";
        assert_eq!(truncate_utf8(s, 100), s);
        for max in 0..=s.len() {
            let t = truncate_utf8(s, max);
            assert!(t.len() <= max);
            assert!(s.starts_with(t));
        }
        assert_eq!(truncate_utf8(s, 2), "");
        assert_eq!(truncate_utf8(s, 3), "端");
        assert_eq!(truncate_utf8(s, 5), "端");
        assert_eq!(truncate_utf8(s, 6), "端口");
    }
}
