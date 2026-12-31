//! The embedded iroh relay: a plain-HTTP relay in the same process as the
//! directory API (design 7.8's single binary), paired with a stateless
//! same-port UDP fast-channel echo and 1380-byte MTU probe service
//! (`YQUDP01\0` -> `YQPONG1\0`). The relay never sees session content — it
//! forwards end-to-end encrypted QUIC bytes or assists hole punching. When
//! `--restrict-relay` (`RelayOpts::restrict_relay`) is enabled, relay
//! connection admission is restricted to registered devices in SQLite plus
//! active local Web Portal gateway session keys.

use std::collections::HashSet;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use iroh::RelayUrl;
use iroh_relay::protos::handshake::RelayUrls;
use iroh_relay::server::{Access, AccessControl, ClientRequest};
use tokio::net::UdpSocket;
use yq_core::doctor::{
    UDP_PONG_LEN, UDP_PONG_MAGIC, UDP_PROBE_MAGIC, UDP_PROBE_MIN_LEN, UDP_PROBE_MTU_LEN,
};

use crate::api::ServerError;
use crate::auth::SourceRateLimiter;
use crate::db::Db;

/// The relay's HTTP bind when [`RelayOpts::http_bind`] is `None`.
const DEFAULT_HTTP_BIND: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8711);

/// Read buffer oversized above [`UDP_PROBE_MTU_LEN`] (`1380`) so oversized
/// datagrams (`> 1380` B) are observed with their true length and rejected.
const UDP_PROBE_READ_BUF_LEN: usize = 2048;

/// Maximum stateless UDP probe replies allowed per normalized source
/// (IPv4 `/32`, IPv6 `/64`) within [`UDP_PROBE_RATE_WINDOW`].
const UDP_PROBE_MAX_PER_WINDOW: u32 = 30;

/// Fixed rate-limiting window for the stateless UDP fast-channel probe.
const UDP_PROBE_RATE_WINDOW: Duration = Duration::from_secs(10);

/// Dynamic allowlist of ephemeral local Web Portal gateway `EndpointId`s so
/// `--restrict-relay` admits in-process browser remote-control sessions.
#[derive(Clone, Debug, Default)]
pub struct RelayAdmission {
    ephemeral_keys: Arc<Mutex<HashSet<[u8; 32]>>>,
}

impl RelayAdmission {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a temporary Web gateway public key until the returned RAII
    /// guard is dropped.
    pub fn register_ephemeral(&self, public_key: [u8; 32]) -> EphemeralRelayKeyGuard {
        self.ephemeral_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(public_key);
        EphemeralRelayKeyGuard {
            ephemeral_keys: Arc::clone(&self.ephemeral_keys),
            public_key,
        }
    }

    pub fn contains_ephemeral(&self, public_key: &[u8; 32]) -> bool {
        self.ephemeral_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(public_key)
    }
}

/// RAII guard removing a temporary Web gateway public key when its session ends.
pub struct EphemeralRelayKeyGuard {
    ephemeral_keys: Arc<Mutex<HashSet<[u8; 32]>>>,
    public_key: [u8; 32],
}

impl Drop for EphemeralRelayKeyGuard {
    fn drop(&mut self) {
        self.ephemeral_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.public_key);
    }
}

struct RestrictedRelayAccess {
    db: Option<Arc<Db>>,
    admission: RelayAdmission,
}

impl std::fmt::Debug for RestrictedRelayAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RestrictedRelayAccess")
            .field("has_db", &self.db.is_some())
            .finish()
    }
}

impl AccessControl for RestrictedRelayAccess {
    async fn on_connect(&self, request: &ClientRequest) -> Access {
        let key_bytes = *request.endpoint_id().as_bytes();
        if self.admission.contains_ephemeral(&key_bytes) {
            return Access::Allow;
        }
        if let Some(db) = &self.db {
            let db = Arc::clone(db);
            let admitted = tokio::task::spawn_blocking(move || {
                db.device_by_key(&key_bytes).map(|r| r.is_some())
            })
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or(false);
            if admitted {
                return Access::Allow;
            }
        }
        Access::Deny {
            reason: Some("relay restricted to registered devices".to_owned()),
        }
    }
}

/// The embedded relay's options.
#[derive(Default)]
pub struct RelayOpts {
    /// The relay's HTTP bind; `None` defaults to `0.0.0.0:8711`.
    pub http_bind: Option<SocketAddr>,
    /// The QUIC relay's bind. Default `None`.
    pub quic_bind: Option<SocketAddr>,
    /// The host name announced to devices. `None` = built from each request's
    /// Host header.
    pub public_host: Option<String>,
    /// When `true`, restricts relay admission so only registered devices in
    /// `Db` and active local Web Portal gateway endpoints may connect.
    /// Defaults to `false` for backward compatibility.
    pub restrict_relay: bool,
}

/// A running embedded relay (TCP HTTP relay + optional companion UDP probe).
pub struct RelayHandle {
    /// The relay address handed out to devices: `http://<host>:<port>`.
    pub relay_url: Option<String>,
    server: iroh_relay::server::Server,
    udp_port: Option<u16>,
    udp_shutdown: Option<tokio::sync::watch::Sender<bool>>,
    udp_task: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for RelayHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.udp_shutdown.take() {
            let _ = tx.send(true);
        }
        if let Some(task) = self.udp_task.take() {
            task.abort();
        }
    }
}

impl RelayHandle {
    /// The relay HTTP listener's real port.
    pub(crate) fn http_port(&self) -> Option<u16> {
        self.server.http_addr().map(|addr| addr.port())
    }

    /// The bound port of the companion stateless UDP fast-channel / MTU probe
    /// service, or `None` if binding the same-port UDP socket failed.
    pub fn udp_port(&self) -> Option<u16> {
        self.udp_port
    }
}

/// Validates one incoming UDP probe datagram and builds the 18-byte
/// `YQPONG1\0` reply (`8B magic + 8B echoed nonce + u16 be received_len`), or
/// returns `None` if malformed, out of `16..=1380` range, or rate-limited.
fn handle_udp_probe_packet(
    packet: &[u8],
    peer: SocketAddr,
    limiter: &SourceRateLimiter,
    now: Instant,
) -> Option<[u8; UDP_PONG_LEN]> {
    let len = packet.len();
    if !(UDP_PROBE_MIN_LEN..=UDP_PROBE_MTU_LEN).contains(&len) {
        return None;
    }
    if &packet[..8] != UDP_PROBE_MAGIC {
        return None;
    }
    if !limiter.check_and_record(peer.ip(), now) {
        return None;
    }
    let mut reply = [0u8; UDP_PONG_LEN];
    reply[..8].copy_from_slice(UDP_PONG_MAGIC);
    reply[8..16].copy_from_slice(&packet[8..16]);
    reply[16..18].copy_from_slice(&(len as u16).to_be_bytes());
    Some(reply)
}

async fn spawn_companion_udp_probe(
    udp_bind: SocketAddr,
) -> Option<(
    u16,
    tokio::sync::watch::Sender<bool>,
    tokio::task::JoinHandle<()>,
)> {
    let socket = match UdpSocket::bind(udp_bind).await {
        Ok(s) => s,
        Err(error) => {
            tracing::warn!(
                %udp_bind,
                %error,
                "failed to bind companion relay UDP fast-channel probe; continuing with TCP relay only"
            );
            return None;
        }
    };
    let bound_port = match socket.local_addr() {
        Ok(addr) => addr.port(),
        Err(error) => {
            tracing::warn!(%udp_bind, %error, "failed to query relay UDP probe local_addr");
            return None;
        }
    };
    let limiter = SourceRateLimiter::new(UDP_PROBE_MAX_PER_WINDOW, UDP_PROBE_RATE_WINDOW);
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(async move {
        let mut buf = [0u8; UDP_PROBE_READ_BUF_LEN];
        loop {
            if *shutdown_rx.borrow_and_update() {
                break;
            }
            let recv_res = tokio::select! {
                _ = shutdown_rx.changed() => break,
                res = socket.recv_from(&mut buf) => res,
            };
            match recv_res {
                Ok((len, peer)) => {
                    if let Some(reply) =
                        handle_udp_probe_packet(&buf[..len], peer, &limiter, Instant::now())
                    {
                        let _ = socket.send_to(&reply, peer).await;
                    }
                }
                Err(err) => {
                    // On Windows, UDP `recv_from` surfaces `WSAECONNRESET` (10054)
                    // after ICMP Port Unreachable and `WSAEMSGSIZE` (10040) when
                    // a peer sends a datagram larger than `UDP_PROBE_READ_BUF_LEN`.
                    // Neither must terminate the server loop.
                    let raw = err.raw_os_error();
                    if matches!(raw, Some(10040 | 10054))
                        || matches!(
                            err.kind(),
                            std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::Interrupted
                                | std::io::ErrorKind::WouldBlock
                        )
                    {
                        continue;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }
    });
    Some((bound_port, shutdown_tx, task))
}

/// Spawns the embedded relay with the given options.
pub async fn spawn_relay(opts: RelayOpts) -> Result<RelayHandle, ServerError> {
    spawn_relay_with_context(opts, None, RelayAdmission::new()).await
}

pub(crate) async fn spawn_relay_with_context(
    opts: RelayOpts,
    db: Option<Arc<Db>>,
    admission: RelayAdmission,
) -> Result<RelayHandle, ServerError> {
    let http_bind = opts.http_bind.unwrap_or(DEFAULT_HTTP_BIND);
    let listener = std::net::TcpListener::bind(http_bind).map_err(|error| {
        ServerError::Relay(format!("bind relay http listener on {http_bind}: {error}"))
    })?;
    start_bound_relay(listener, opts, db, admission).await
}

async fn start_bound_relay(
    listener: std::net::TcpListener,
    opts: RelayOpts,
    db: Option<Arc<Db>>,
    admission: RelayAdmission,
) -> Result<RelayHandle, ServerError> {
    let bind_addr = listener
        .local_addr()
        .map_err(|error| ServerError::Relay(format!("relay listener address: {error}")))?;
    let udp_target = SocketAddr::new(bind_addr.ip(), bind_addr.port());
    let mut relay_config = iroh_relay::server::RelayConfig::from_http_listener(listener)
        .map_err(|error| ServerError::Relay(format!("relay config: {error}")))?;
    if opts.restrict_relay {
        relay_config.access = Arc::new(RestrictedRelayAccess { db, admission });
    }
    let public_host = opts
        .public_host
        .as_deref()
        .map(str::trim)
        .filter(|host| !host.is_empty());
    if let Some(host) = public_host {
        let url: RelayUrl = format!("http://{host}:{}", bind_addr.port())
            .parse()
            .map_err(|error| ServerError::Relay(format!("relay url: {error}")))?;
        relay_config.relay_urls = Some(
            RelayUrls::new([url])
                .map_err(|error| ServerError::Relay(format!("relay urls: {error}")))?,
        );
    }
    let mut config = iroh_relay::server::ServerConfig::default();
    config.relay = Some(relay_config);
    config.quic = opts.quic_bind.map(iroh_relay::server::QuicConfig::new);
    let server = iroh_relay::server::Server::spawn(config)
        .await
        .map_err(|error| ServerError::Relay(format!("spawn relay: {error}")))?;
    let (udp_port, udp_shutdown, udp_task) = match spawn_companion_udp_probe(udp_target).await {
        Some((port, tx, task)) => (Some(port), Some(tx), Some(task)),
        None => (None, None, None),
    };
    let relay_url = public_host.map(|host| format!("http://{host}:{}", bind_addr.port()));
    Ok(RelayHandle {
        relay_url,
        server,
        udp_port,
        udp_shutdown,
        udp_task,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{ServerOpts, run_api};
    use iroh::SecretKey;
    use yq_core::doctor::{DoctorConfig, decode_udp_pong, encode_udp_probe, run_network_doctor};

    #[tokio::test]
    async fn companion_udp_probe_echoes_16b_and_1380b_and_rejects_invalid_lengths() {
        let relay = spawn_relay(RelayOpts {
            http_bind: Some("127.0.0.1:0".parse().unwrap()),
            quic_bind: None,
            public_host: Some("127.0.0.1".to_owned()),
            restrict_relay: false,
        })
        .await
        .expect("spawn_relay");
        let http_port = relay.http_port().expect("http_port");
        assert_eq!(
            relay.udp_port(),
            Some(http_port),
            "UDP fast-channel must bind the exact same port as HTTP relay"
        );

        let target: SocketAddr = format!("127.0.0.1:{http_port}").parse().unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client.connect(target).await.unwrap();

        // 1. Minimum 16B probe -> 18B YQPONG1 with received_len == 16.
        let nonce_min = *b"NONCE_16";
        let pkt_min = encode_udp_probe(nonce_min, 16).unwrap();
        client.send(&pkt_min).await.unwrap();
        let mut resp = [0u8; 64];
        let n = tokio::time::timeout(Duration::from_secs(1), client.recv(&mut resp))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(decode_udp_pong(&resp[..n]), Some((nonce_min, 16)));

        // 2. Full 1380B MTU probe -> 18B YQPONG1 with received_len == 1380.
        let nonce_mtu = *b"MTU_1380";
        let pkt_mtu = encode_udp_probe(nonce_mtu, 1380).unwrap();
        client.send(&pkt_mtu).await.unwrap();
        let n2 = tokio::time::timeout(Duration::from_secs(1), client.recv(&mut resp))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(decode_udp_pong(&resp[..n2]), Some((nonce_mtu, 1380)));

        // 3. Invalid packets (< 16B, > 1380B, wrong magic) are dropped without breaking the server.
        client.send(&[0u8; 15]).await.unwrap();
        let mut oversized = vec![0xAAu8; 1381];
        oversized[..8].copy_from_slice(UDP_PROBE_MAGIC);
        client.send(&oversized).await.unwrap();
        client.send(b"WRONG01\0abcdefgh").await.unwrap();

        // Immediately send a valid 64B probe to confirm the server dropped all three and stayed healthy.
        let nonce_ok = *b"STILL_OK";
        client
            .send(&encode_udp_probe(nonce_ok, 64).unwrap())
            .await
            .unwrap();
        let n3 = tokio::time::timeout(Duration::from_secs(1), client.recv(&mut resp))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(decode_udp_pong(&resp[..n3]), Some((nonce_ok, 64)));
    }

    #[test]
    fn udp_probe_rate_limiter_throttles_per_ipv4_32_and_ipv6_64_prefix() {
        let limiter = SourceRateLimiter::new(3, Duration::from_secs(10));
        let now = Instant::now();
        let pkt = encode_udp_probe(*b"RATETEST", 32).unwrap();

        // IPv4 /32: 3 allowed, 4th dropped.
        let v4: SocketAddr = "203.0.113.9:50000".parse().unwrap();
        for _ in 0..3 {
            assert!(handle_udp_probe_packet(&pkt, v4, &limiter, now).is_some());
        }
        assert!(handle_udp_probe_packet(&pkt, v4, &limiter, now).is_none());

        // IPv6 /64: rotating host bits inside the same /64 shares the bucket.
        let v6_a: SocketAddr = "[2001:db8:abcd:0012::1]:50001".parse().unwrap();
        let v6_b: SocketAddr = "[2001:db8:abcd:0012::9999]:50002".parse().unwrap();
        assert!(handle_udp_probe_packet(&pkt, v6_a, &limiter, now).is_some());
        assert!(handle_udp_probe_packet(&pkt, v6_b, &limiter, now).is_some());
        assert!(handle_udp_probe_packet(&pkt, v6_a, &limiter, now).is_some());
        assert!(
            handle_udp_probe_packet(&pkt, v6_b, &limiter, now).is_none(),
            "same IPv6 /64 subnet must share UDP probe rate-limit bucket"
        );
    }

    #[tokio::test]
    async fn occupied_udp_port_warns_without_blocking_tcp_relay() {
        // UDP's ephemeral port allocator knows nothing about TCP. Keep the
        // TCP reservation alive all the way into the real relay startup.
        let (listener, occupied_udp) = (0..16)
            .find_map(|_| {
                let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                match std::net::UdpSocket::bind(tcp.local_addr().unwrap()) {
                    Ok(udp) => Some((tcp, udp)),
                    Err(err) if err.kind() == std::io::ErrorKind::AddrInUse => None,
                    Err(err) => panic!("cannot reserve UDP port: {err}"),
                }
            })
            .expect("reserve a loopback port for both transports");
        let bind_addr = occupied_udp.local_addr().unwrap();
        let port = bind_addr.port();
        let relay = start_bound_relay(
            listener,
            RelayOpts {
                http_bind: Some(bind_addr),
                quic_bind: None,
                public_host: Some("127.0.0.1".to_owned()),
                restrict_relay: false,
            },
            None,
            RelayAdmission::new(),
        )
        .await
        .expect("TCP relay must still start when companion UDP bind fails");
        assert_eq!(relay.http_port(), Some(port));
        assert_eq!(relay.udp_port(), None);
        drop(occupied_udp);
    }

    #[tokio::test]
    async fn doctor_runs_all_five_checks_end_to_end_against_live_server() {
        let tmp = tempfile::tempdir().unwrap();
        let reg_code = "yq-doctor-test-reg-code-1234";
        let (server, _) = run_api(ServerOpts {
            http_bind: "127.0.0.1:0".parse().unwrap(),
            db_path: tmp.path().join("doctor.sqlite"),
            registration_code: Some(reg_code.to_owned()),
            relay: Some(RelayOpts {
                http_bind: Some("127.0.0.1:0".parse().unwrap()),
                quic_bind: None,
                public_host: Some("127.0.0.1".to_owned()),
                restrict_relay: false,
            }),
            trust_proxy: false,
        })
        .await
        .expect("run_api");

        // Pick a guaranteed-free ephemeral UDP port for deterministic lan_beacon check.
        let probe_port = {
            let tmp_sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            tmp_sock.local_addr().unwrap().port()
        };

        let started = Instant::now();
        let report = run_network_doctor(DoctorConfig {
            server_url: format!("http://{}", server.http_addr),
            registration_code: reg_code.to_owned(),
            account_token: None,
            secret_key: Some(SecretKey::from([77u8; 32])),
            device_name: "Doctor-Node".to_owned(),
            platform: "windows".to_owned(),
            lan_discovery_enabled: true,
            lan_beacon_port: probe_port,
            direct_physical_nic: false,
            overall_timeout: Duration::from_millis(3_300),
        })
        .await;
        assert!(
            started.elapsed() <= Duration::from_millis(3_500),
            "doctor took {:?}, exceeding 3.5s bound",
            started.elapsed()
        );
        assert_eq!(report.items.len(), 6);
        let ids: Vec<&str> = report.items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "dual_stack",
                "directory",
                "relay_tcp",
                "relay_udp",
                "lan_beacon",
                "proxy_tun"
            ]
        );
        for id in ["directory", "relay_tcp", "relay_udp", "lan_beacon"] {
            let item = report.items.iter().find(|i| i.id == id).unwrap();
            assert_eq!(item.status, "ok", "item {id} failed: {item:?}");
        }
        let udp_item = report.items.iter().find(|i| i.id == "relay_udp").unwrap();
        assert!(udp_item.latency_ms >= 1);
        assert!(udp_item.detail.contains("1380"));
        if report.items[0].status == "ok" {
            assert_eq!(report.grade, "good", "unexpected report: {report:?}");
        }

        server.shutdown().await;
    }
}
