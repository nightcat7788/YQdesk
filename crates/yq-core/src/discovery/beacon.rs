//! Ed25519-signed UDP LAN beacon responder and active broadcaster/prober.
//!
//! Complements mDNS (`_yqdesk._udp.local.`) for home/office routers, Windows
//! firewalls, or multi-NIC environments where UDP multicast 5353 is dropped:
//! - The controller broadcasts a lightweight JSON probe (carrying a fresh
//!   128-bit random `nonce`) to `255.255.255.255:48710` and every local
//!   IPv4 `/24` subnet broadcast (`a.b.c.255:48710`).
//! - The controlled side (only while `lan_discovery && allow_remote &&
//!   !service_delegated`) unicast-replies to the probe's source socket with
//!   its `id_b64`, QUIC port, device metadata, echoed `nonce`, timestamp, and
//!   an Ed25519 signature produced by its `iroh::SecretKey`.
//! - The controller verifies the Ed25519 signature and echoed `nonce` before
//!   accepting any peer, filters out its own `EndpointId`, and derives the
//!   real reachable address directly from `SocketAddr::new(src_addr.ip(), quic_port)`.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use iroh::{EndpointId, SecretKey, Signature};
use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;
use tokio::sync::watch;

use super::{
    DiscoveryError, LanDevice, SERVICE_PORT_FALLBACK, id_from_txt, is_benchmark_v4,
    merge_lan_device_in_place, sanitize_txt_value, txt_id,
};

/// Default UDP port for signed LAN discovery probes and responder binding.
pub const BEACON_PORT: u16 = 48710;

/// Maximum signed beacon replies sent per second to mitigate UDP amplification.
const MAX_BEACON_REPLIES_PER_SEC: u32 = 30;

/// Returns `true` only for RFC1918 private, link-local, IPv6 ULA (`fc00::/7`),
/// or loopback source addresses (never responding to public Internet probes).
pub(crate) fn is_allowed_beacon_source(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                mapped.is_loopback() || mapped.is_private() || mapped.is_link_local()
            } else {
                v6.is_loopback() || v6.is_unicast_link_local() || v6.is_unique_local()
            }
        }
    }
}

/// Protocol magic tag carried on probe and reply frames.
const BEACON_MAGIC: &str = "yq-lan-v1";

/// Domain separator prefixed to every beacon Ed25519 signature input.
const BEACON_SIGN_DOMAIN: &[u8] = b"yq-lan-beacon-v1\0";

/// Upper bound on an accepted UDP beacon datagram (bytes).
const MAX_PACKET_BYTES: usize = 2048;

/// Maximum accepted length of a probe/reply nonce string.
const MAX_NONCE_LEN: usize = 64;

/// Maximum UTF-8 byte lengths for beacon metadata fields.
const MAX_NAME_BYTES: usize = 64;
const MAX_PLATFORM_BYTES: usize = 16;
const MAX_SHORT_ID_BYTES: usize = 16;

/// Controlled-side identity published in signed UDP beacon replies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BeaconIdentity {
    pub quic_port: u16,
    pub name: String,
    pub platform: String,
    pub short_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ProbePacket {
    magic: String,
    kind: String,
    nonce: String,
    ts: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ReplyPacket {
    magic: String,
    kind: String,
    id_b64: String,
    quic_port: u16,
    #[serde(default)]
    name: String,
    #[serde(default)]
    platform: String,
    #[serde(default)]
    short_id: String,
    nonce: String,
    ts: u64,
    sig: String,
}

fn unix_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(1)
        .max(1)
}

fn push_len_prefixed(out: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

/// Canonical length-prefixed signature input binding all reply metadata,
/// QUIC port, echoed probe nonce, and timestamp to the responder's key.
fn beacon_signature_input(
    id_b64: &str,
    quic_port: u16,
    name: &str,
    platform: &str,
    short_id: &str,
    nonce: &str,
    ts: u64,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(
        BEACON_SIGN_DOMAIN.len()
            + id_b64.len()
            + name.len()
            + platform.len()
            + short_id.len()
            + nonce.len()
            + 32,
    );
    out.extend_from_slice(BEACON_SIGN_DOMAIN);
    push_len_prefixed(&mut out, id_b64);
    out.extend_from_slice(&quic_port.to_be_bytes());
    push_len_prefixed(&mut out, name);
    push_len_prefixed(&mut out, platform);
    push_len_prefixed(&mut out, short_id);
    push_len_prefixed(&mut out, nonce);
    out.extend_from_slice(&ts.to_be_bytes());
    out
}

fn build_signed_reply(
    secret: &SecretKey,
    identity: &BeaconIdentity,
    nonce: &str,
    ts: u64,
) -> ReplyPacket {
    let id_b64 = txt_id(&secret.public());
    let name = sanitize_txt_value(&identity.name, MAX_NAME_BYTES);
    let platform = sanitize_txt_value(&identity.platform, MAX_PLATFORM_BYTES);
    let short_id = sanitize_txt_value(&identity.short_id, MAX_SHORT_ID_BYTES);
    let input = beacon_signature_input(
        &id_b64,
        identity.quic_port,
        &name,
        &platform,
        &short_id,
        nonce,
        ts,
    );
    let sig = secret.sign(&input);
    ReplyPacket {
        magic: BEACON_MAGIC.to_owned(),
        kind: "reply".to_owned(),
        id_b64,
        quic_port: identity.quic_port,
        name,
        platform,
        short_id,
        nonce: nonce.to_owned(),
        ts,
        sig: URL_SAFE_NO_PAD.encode(sig.to_bytes()),
    }
}

/// Verifies a raw UDP beacon reply datagram against `expected_nonce`,
/// checks its Ed25519 signature, filters out `local_id`, and returns a
/// [`LanDevice`] whose address is `SocketAddr::new(src_addr.ip(), quic_port)`.
pub(crate) fn verify_beacon_reply(
    raw: &[u8],
    src_addr: SocketAddr,
    expected_nonce: &str,
    local_id: Option<&EndpointId>,
) -> Option<LanDevice> {
    if raw.is_empty() || raw.len() > MAX_PACKET_BYTES {
        return None;
    }
    let reply: ReplyPacket = serde_json::from_slice(raw).ok()?;
    if reply.magic != BEACON_MAGIC
        || reply.kind != "reply"
        || reply.quic_port == SERVICE_PORT_FALLBACK
        || reply.ts == 0
        || reply.nonce != expected_nonce
    {
        return None;
    }
    let peer_id = id_from_txt(&reply.id_b64)?;
    if local_id.is_some_and(|local| *local == peer_id) {
        return None;
    }
    let sig_bytes = URL_SAFE_NO_PAD.decode(&reply.sig).ok()?;
    let signature = Signature::try_from(sig_bytes.as_slice()).ok()?;
    let input = beacon_signature_input(
        &reply.id_b64,
        reply.quic_port,
        &reply.name,
        &reply.platform,
        &reply.short_id,
        &reply.nonce,
        reply.ts,
    );
    peer_id.verify(&input, &signature).ok()?;

    let reachable = SocketAddr::new(src_addr.ip(), reply.quic_port);
    Some(LanDevice {
        id_b64: reply.id_b64,
        addr: reachable,
        addrs: vec![reachable],
        name: sanitize_txt_value(&reply.name, MAX_NAME_BYTES),
        platform: sanitize_txt_value(&reply.platform, MAX_PLATFORM_BYTES),
        short_id: sanitize_txt_value(&reply.short_id, MAX_SHORT_ID_BYTES),
    })
}

/// Builds broadcast probe destination addresses: always includes
/// `255.255.255.255:<port>` plus one `/24` directed broadcast
/// (`a.b.c.255:<port>`) for each usable local IPv4 address.
pub fn build_probe_targets(local_ips: &[IpAddr], port: u16) -> Vec<SocketAddr> {
    let mut targets = vec![SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::BROADCAST, port))];
    for ip in local_ips {
        let IpAddr::V4(v4) = *ip else {
            continue;
        };
        if v4.is_loopback()
            || v4.is_unspecified()
            || v4.is_link_local()
            || v4.is_multicast()
            || is_benchmark_v4(v4)
        {
            continue;
        }
        let [a, b, c, _] = v4.octets();
        let subnet_bcast = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(a, b, c, 255), port));
        if !targets.contains(&subnet_bcast) {
            targets.push(subnet_bcast);
        }
    }
    targets
}

/// Binds a controlled-side UDP beacon responder on `bind_addr` (production uses
/// `0.0.0.0:48710`; tests inject `127.0.0.1:0`).
///
/// Replies are only sent when `identity_rx` currently contains `Some(id)` with
/// `id.quic_port != 0`. Setting `shutdown_rx` to `true` or aborting the task
/// drops the socket immediately.
pub async fn bind_beacon_responder(
    bind_addr: SocketAddr,
    secret: SecretKey,
    identity_rx: watch::Receiver<Option<BeaconIdentity>>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(SocketAddr, tokio::task::JoinHandle<()>), DiscoveryError> {
    let socket = UdpSocket::bind(bind_addr)
        .await
        .map_err(|e| DiscoveryError::Beacon(format!("bind {bind_addr}: {e}")))?;
    let local_addr = socket
        .local_addr()
        .map_err(|e| DiscoveryError::Beacon(format!("local_addr: {e}")))?;

    let handle = tokio::spawn(async move {
        let mut buf = [0u8; MAX_PACKET_BYTES];
        let mut window_start = Instant::now();
        let mut replies_in_window = 0u32;
        loop {
            if *shutdown_rx.borrow_and_update() {
                break;
            }
            let recv = tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                    continue;
                }
                res = socket.recv_from(&mut buf) => res,
            };
            let Ok((len, src)) = recv else {
                continue;
            };
            // Drop reflection loops (source port == BEACON_PORT or our own
            // listener port) and non-LAN/non-private source IPs.
            if src.port() == BEACON_PORT
                || src.port() == local_addr.port()
                || !is_allowed_beacon_source(src.ip())
            {
                continue;
            }
            if len == 0 || len > MAX_PACKET_BYTES {
                continue;
            }
            let Ok(probe) = serde_json::from_slice::<ProbePacket>(&buf[..len]) else {
                continue;
            };
            if probe.magic != BEACON_MAGIC
                || probe.kind != "probe"
                || probe.nonce.is_empty()
                || probe.nonce.len() > MAX_NONCE_LEN
            {
                continue;
            }
            let Some(identity) = identity_rx.borrow().clone() else {
                continue;
            };
            if identity.quic_port == SERVICE_PORT_FALLBACK {
                continue;
            }
            let now = Instant::now();
            if now.duration_since(window_start) >= Duration::from_secs(1) {
                window_start = now;
                replies_in_window = 0;
            }
            if replies_in_window >= MAX_BEACON_REPLIES_PER_SEC {
                continue;
            }
            replies_in_window += 1;
            let reply = build_signed_reply(&secret, &identity, &probe.nonce, unix_ms_now());
            if let Ok(payload) = serde_json::to_vec(&reply) {
                let _ = socket.send_to(&payload, src).await;
            }
        }
    });

    Ok((local_addr, handle))
}

/// Sends a signed-challenge UDP probe to `targets` from `bind_addr`, collects
/// unicast replies for `window`, verifies Ed25519 signatures and echoed nonces,
/// filters `local_id`, and returns deduplicated [`LanDevice`] entries.
pub async fn probe_targets(
    bind_addr: SocketAddr,
    targets: &[SocketAddr],
    window: Duration,
    local_id: Option<&EndpointId>,
) -> Result<Vec<LanDevice>, DiscoveryError> {
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    let socket = UdpSocket::bind(bind_addr)
        .await
        .map_err(|e| DiscoveryError::Beacon(format!("bind prober {bind_addr}: {e}")))?;
    let _ = socket.set_broadcast(true);

    let mut nonce_bytes = [0u8; 16];
    getrandom::getrandom(&mut nonce_bytes)
        .map_err(|e| DiscoveryError::Beacon(format!("nonce rng: {e}")))?;
    let nonce = URL_SAFE_NO_PAD.encode(nonce_bytes);
    let probe = ProbePacket {
        magic: BEACON_MAGIC.to_owned(),
        kind: "probe".to_owned(),
        nonce: nonce.clone(),
        ts: unix_ms_now(),
    };
    let wire = serde_json::to_vec(&probe)
        .map_err(|e| DiscoveryError::Beacon(format!("serialize probe: {e}")))?;

    for &target in targets {
        let _ = socket.send_to(&wire, target).await;
    }

    let deadline = Instant::now() + window;
    let mut devices: Vec<LanDevice> = Vec::new();
    let mut buf = [0u8; MAX_PACKET_BYTES];

    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        match tokio::time::timeout(remaining, socket.recv_from(&mut buf)).await {
            Ok(Ok((len, src))) => {
                if let Some(device) = verify_beacon_reply(&buf[..len], src, &nonce, local_id) {
                    if let Some(existing) = devices.iter_mut().find(|d| d.id_b64 == device.id_b64) {
                        merge_lan_device_in_place(existing, device);
                    } else {
                        devices.push(device);
                    }
                }
            }
            Ok(Err(err)) if is_transient_udp_recv_err(&err) => continue,
            Ok(Err(_)) | Err(_) => break,
        }
    }

    Ok(devices)
}

/// Windows UDP sockets report ICMP Port Unreachable (`WSAECONNRESET = 10054`)
/// and oversize datagrams (`WSAEMSGSIZE = 10040`) on `recv_from`; ignore those
/// per-peer errors so replies from other live LAN/OpenGNB hosts are not dropped.
fn is_transient_udp_recv_err(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::Interrupted
            | std::io::ErrorKind::WouldBlock
    ) || matches!(err.raw_os_error(), Some(10054 | 10040))
}

/// Active unicast UDP probe helper for Layer-3 point-to-point virtual adapters
/// (such as OpenGNB `WinTun` interfaces that do not forward L2 broadcast):
/// sends signed-challenge `UDP 48710` probes directly to each peer `tun_ipv4`,
/// verifies Ed25519 signatures and echoed nonces, and returns discovered [`LanDevice`]s.
pub async fn probe_unicast_addrs(
    addrs: &[Ipv4Addr],
    port: u16,
    timeout: Duration,
) -> Vec<LanDevice> {
    probe_unicast_addrs_filtered(addrs, port, timeout, None).await
}

fn verify_unicast_reply(
    raw: &[u8],
    src: SocketAddr,
    targets: &[SocketAddr],
    nonce: &str,
    local_id: Option<&EndpointId>,
) -> Option<LanDevice> {
    // A multi-homed responder may reply over a different interface.
    // Only the probed socket proves that a unicast route worked.
    if !targets.contains(&src) {
        return None;
    }
    verify_beacon_reply(raw, src, nonce, local_id)
}

/// Like [`probe_unicast_addrs`], additionally filtering out `local_id` when known.
pub async fn probe_unicast_addrs_filtered(
    addrs: &[Ipv4Addr],
    port: u16,
    timeout: Duration,
    local_id: Option<&EndpointId>,
) -> Vec<LanDevice> {
    probe_unicast_addrs_guarded(addrs, port, timeout, local_id, || true).await
}

/// Stop a reserved batch if its route, lease or shutdown state changes while
/// binding the socket or waiting for write readiness. No retry on another port.
pub async fn probe_unicast_addrs_guarded(
    addrs: &[Ipv4Addr],
    port: u16,
    timeout: Duration,
    local_id: Option<&EndpointId>,
    current: impl Fn() -> bool,
) -> Vec<LanDevice> {
    if port == 0 || addrs.is_empty() {
        return Vec::new();
    }
    let mut targets: Vec<SocketAddr> = Vec::with_capacity(addrs.len());
    for &ip in addrs {
        if ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() {
            continue;
        }
        let target = SocketAddr::V4(SocketAddrV4::new(ip, port));
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    if targets.is_empty() {
        return Vec::new();
    }

    let bind_ip = if targets.iter().all(|t| t.ip().is_loopback()) {
        Ipv4Addr::LOCALHOST
    } else {
        Ipv4Addr::UNSPECIFIED
    };
    let Ok(socket) = UdpSocket::bind(SocketAddr::V4(SocketAddrV4::new(bind_ip, 0))).await else {
        return Vec::new();
    };

    let mut nonce_bytes = [0u8; 16];
    if getrandom::getrandom(&mut nonce_bytes).is_err() {
        return Vec::new();
    }
    let nonce = URL_SAFE_NO_PAD.encode(nonce_bytes);
    let probe = ProbePacket {
        magic: BEACON_MAGIC.to_owned(),
        kind: "probe".to_owned(),
        nonce: nonce.clone(),
        ts: unix_ms_now(),
    };
    let Ok(wire) = serde_json::to_vec(&probe) else {
        return Vec::new();
    };

    for &target in &targets {
        loop {
            if socket.writable().await.is_err() || !current() {
                return Vec::new();
            }
            // No await between the route check and the actual send. A false
            // readiness event must go through the guard again.
            match socket.try_send_to(&wire, target) {
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => continue,
                _ => break,
            }
        }
    }

    let deadline = Instant::now() + timeout;
    let mut devices: Vec<LanDevice> = Vec::new();
    let mut replied_targets: Vec<SocketAddr> = Vec::with_capacity(targets.len());
    let mut buf = [0u8; MAX_PACKET_BYTES];

    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        match tokio::time::timeout(remaining, socket.recv_from(&mut buf)).await {
            Ok(Ok((len, src))) => {
                if let Some(device) =
                    verify_unicast_reply(&buf[..len], src, &targets, &nonce, local_id)
                {
                    if let Some(existing) = devices.iter_mut().find(|d| d.id_b64 == device.id_b64) {
                        merge_lan_device_in_place(existing, device);
                    } else {
                        devices.push(device);
                    }
                    if !replied_targets.contains(&src) {
                        replied_targets.push(src);
                        if replied_targets.len() >= targets.len() {
                            break;
                        }
                    }
                }
            }
            Ok(Err(err)) if is_transient_udp_recv_err(&err) => continue,
            Ok(Err(_)) | Err(_) => break,
        }
    }

    if !devices.is_empty() && !current() {
        return Vec::new();
    }
    devices
}

/// Active LAN UDP probe helper: broadcasts to `255.255.255.255:<port>` and
/// every usable local IPv4 `/24` broadcast derived from `local_ips`.
pub async fn probe_lan(
    local_ips: &[IpAddr],
    port: u16,
    window: Duration,
    local_id: Option<&EndpointId>,
) -> Result<Vec<LanDevice>, DiscoveryError> {
    let targets = build_probe_targets(local_ips, port);
    probe_targets(
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)),
        &targets,
        window,
        local_id,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn signed_beacon_round_trip_verifies_and_uses_src_ip() {
        let controlled_secret = SecretKey::from([11u8; 32]);
        let controlled_id = controlled_secret.public();
        let controller_id = SecretKey::from([22u8; 32]).public();

        let (id_tx, id_rx) = watch::channel(Some(BeaconIdentity {
            quic_port: 65057,
            name: "Studio-PC".to_owned(),
            platform: "windows".to_owned(),
            short_id: "123456789".to_owned(),
        }));
        let (shut_tx, shut_rx) = watch::channel(false);

        let (resp_addr, handle) = bind_beacon_responder(
            "127.0.0.1:0".parse().unwrap(),
            controlled_secret,
            id_rx,
            shut_rx,
        )
        .await
        .expect("responder bind");

        let found = probe_targets(
            "127.0.0.1:0".parse().unwrap(),
            &[resp_addr],
            Duration::from_millis(250),
            Some(&controller_id),
        )
        .await
        .expect("probe succeeds");

        assert_eq!(found.len(), 1);
        let dev = &found[0];
        assert_eq!(dev.id_b64, txt_id(&controlled_id));
        assert_eq!(dev.addr, "127.0.0.1:65057".parse::<SocketAddr>().unwrap());
        assert_eq!(dev.addrs, vec![dev.addr]);
        assert_eq!(dev.name, "Studio-PC");
        assert_eq!(dev.platform, "windows");
        assert_eq!(dev.short_id, "123456789");

        // Self-filtering: when controller passes responder's own EndpointId,
        // the reply must be filtered out.
        let filtered = probe_targets(
            "127.0.0.1:0".parse().unwrap(),
            &[resp_addr],
            Duration::from_millis(120),
            Some(&controlled_id),
        )
        .await
        .expect("self-filter probe succeeds");
        assert!(filtered.is_empty(), "own EndpointId must be filtered out");

        // Disabled identity (e.g. allow_remote == false): responder stays silent.
        let _ = id_tx.send(None);
        let silent = probe_targets(
            "127.0.0.1:0".parse().unwrap(),
            &[resp_addr],
            Duration::from_millis(120),
            Some(&controller_id),
        )
        .await
        .expect("silent probe succeeds");
        assert!(silent.is_empty(), "disabled responder must stay silent");

        let _ = shut_tx.send(true);
        let _ = handle.await;
    }

    #[test]
    fn unicast_requires_the_probed_socket_even_when_the_beacon_is_valid() {
        let secret = SecretKey::from([55u8; 32]);
        let identity = BeaconIdentity {
            quic_port: 65057,
            name: "OfficePC".to_owned(),
            platform: "windows".to_owned(),
            short_id: "987654321".to_owned(),
        };
        let wire = serde_json::to_vec(&build_signed_reply(
            &secret,
            &identity,
            "challenge",
            unix_ms_now(),
        ))
        .unwrap();
        let target = "10.88.1.3:48710".parse().unwrap();
        let physical = "192.168.31.93:48710".parse().unwrap();
        assert!(verify_unicast_reply(&wire, target, &[target], "challenge", None).is_some());
        assert!(verify_unicast_reply(&wire, physical, &[target], "challenge", None).is_none());
        assert!(verify_beacon_reply(&wire, physical, "challenge", None).is_some());
    }

    #[test]
    fn tampered_signature_payload_or_nonce_is_dropped() {
        let secret = SecretKey::from([33u8; 32]);
        let other_id = SecretKey::from([44u8; 32]).public();
        let src: SocketAddr = "192.168.31.93:48710".parse().unwrap();
        let identity = BeaconIdentity {
            quic_port: 65057,
            name: "OfficePC".to_owned(),
            platform: "macos".to_owned(),
            short_id: "987654321".to_owned(),
        };

        let valid = build_signed_reply(&secret, &identity, "nonce-abc", 1_735_156_000_000);
        let valid_wire = serde_json::to_vec(&valid).unwrap();
        let parsed = verify_beacon_reply(&valid_wire, src, "nonce-abc", Some(&other_id))
            .expect("valid signed reply must verify");
        assert_eq!(
            parsed.addr,
            "192.168.31.93:65057".parse::<SocketAddr>().unwrap()
        );

        // 1. Tampered signature byte.
        let mut bad_sig = valid.clone();
        let mut raw_sig = URL_SAFE_NO_PAD.decode(&bad_sig.sig).unwrap();
        raw_sig[0] ^= 0xFF;
        bad_sig.sig = URL_SAFE_NO_PAD.encode(raw_sig);
        let bad_sig_wire = serde_json::to_vec(&bad_sig).unwrap();
        assert!(
            verify_beacon_reply(&bad_sig_wire, src, "nonce-abc", Some(&other_id)).is_none(),
            "tampered signature must be rejected"
        );

        // 2. Tampered QUIC port (MITM port hijack attempt).
        let mut bad_port = valid.clone();
        bad_port.quic_port = 12345;
        let bad_port_wire = serde_json::to_vec(&bad_port).unwrap();
        assert!(
            verify_beacon_reply(&bad_port_wire, src, "nonce-abc", Some(&other_id)).is_none(),
            "tampered quic_port must fail signature check"
        );

        // 3. Tampered device name.
        let mut bad_name = valid.clone();
        bad_name.name = "EvilPC".to_owned();
        let bad_name_wire = serde_json::to_vec(&bad_name).unwrap();
        assert!(
            verify_beacon_reply(&bad_name_wire, src, "nonce-abc", Some(&other_id)).is_none(),
            "tampered name must fail signature check"
        );

        // 4. Mismatched nonce (replayed/unsolicited reply).
        assert!(
            verify_beacon_reply(&valid_wire, src, "different-nonce", Some(&other_id)).is_none(),
            "replayed nonce must be rejected"
        );

        // 5. Own EndpointId is filtered out.
        let self_id = secret.public();
        assert!(
            verify_beacon_reply(&valid_wire, src, "nonce-abc", Some(&self_id)).is_none(),
            "local EndpointId must be filtered out"
        );
    }

    #[test]
    fn build_probe_targets_includes_global_and_physical_slash24_only() {
        let ips: Vec<IpAddr> = vec![
            "127.0.0.1".parse().unwrap(),
            "169.254.10.20".parse().unwrap(),
            "198.18.0.1".parse().unwrap(),
            "192.168.31.93".parse().unwrap(),
            "192.168.31.94".parse().unwrap(), // same /24 -> deduped
            "10.0.5.12".parse().unwrap(),
            "fe80::1".parse().unwrap(),
        ];
        let targets = build_probe_targets(&ips, BEACON_PORT);
        assert_eq!(
            targets,
            vec![
                "255.255.255.255:48710".parse::<SocketAddr>().unwrap(),
                "192.168.31.255:48710".parse::<SocketAddr>().unwrap(),
                "10.0.5.255:48710".parse::<SocketAddr>().unwrap(),
            ]
        );
    }

    #[tokio::test]
    async fn probe_unicast_addrs_verifies_ed25519_signature_over_loopback() {
        let peer_secret = SecretKey::from([55u8; 32]);
        let peer_id = peer_secret.public();
        let (_id_tx, id_rx) = watch::channel(Some(BeaconIdentity {
            quic_port: 61234,
            name: "GNB-Peer-PC".to_owned(),
            platform: "windows".to_owned(),
            short_id: "555666777".to_owned(),
        }));
        let (shut_tx, shut_rx) = watch::channel(false);

        let (resp_addr, handle) =
            bind_beacon_responder("127.0.0.1:0".parse().unwrap(), peer_secret, id_rx, shut_rx)
                .await
                .expect("responder bind");

        let found = probe_unicast_addrs(
            &[
                Ipv4Addr::LOCALHOST,
                Ipv4Addr::UNSPECIFIED,
                Ipv4Addr::BROADCAST,
            ],
            resp_addr.port(),
            Duration::from_millis(400),
        )
        .await;

        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id_b64, txt_id(&peer_id));
        assert_eq!(
            found[0].addr,
            "127.0.0.1:61234".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(found[0].name, "GNB-Peer-PC");
        assert_eq!(found[0].short_id, "555666777");

        // Self-filtering variant filters own EndpointId.
        let self_filtered = probe_unicast_addrs_filtered(
            &[Ipv4Addr::LOCALHOST],
            resp_addr.port(),
            Duration::from_millis(120),
            Some(&peer_id),
        )
        .await;
        assert!(self_filtered.is_empty());

        let _ = shut_tx.send(true);
        let _ = handle.await;
    }
}
