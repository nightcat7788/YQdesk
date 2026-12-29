//! Zero-relay (`RelayOpt::Disabled`) OpenGNB / LAN priority direct dialer with
//! `2.5s` timeout and automatic fallback to directory + `8711` relay for both
//! `ResolvedTarget::Directory` (`9`-digit short ID) and `ResolvedTarget::Lan`
//! (`lan:<id_b64>` cards in `DevicesScreen` carrying a directory `short_id`).

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use iroh::{EndpointAddr, EndpointId, SecretKey, TransportAddr};
use yq_core::discovery::{BEACON_PORT, LanDevice, probe_unicast_addrs_filtered, txt_id};
use yq_core::pin::PinStore;
use yq_core::protocol::{Capabilities, our_features};
use yq_core::transport::controller::{
    AUTHORIZE_WAIT, ConnectError, ControllerSession, PasswordInput, connect_controller_addr,
    connect_controller_addr_within, connect_controller_report,
};
use yq_core::transport::endpoint::{NodeEndpoint, RelayOpt, build_endpoint};

use crate::auth_store::DirectoryHandle;
use crate::controller_host::ResolvedTarget;
use crate::gnb_host::{active_gnb_peer_ips, allows_peer, configured_gnb_peer_ips, lease_ip};
use crate::presence_host::LanDiscoveryCache;
use crate::relay_resolver::ffi_endpoint_config;
use crate::state::{AppState, unix_ms_now};

/// Maximum wait (`2.5s`) for zero-relay GNB / LAN direct QUIC dial + Hello
/// handshake before seamlessly falling back to directory + `8711` relay.
pub const GNB_DIRECT_DIAL_TIMEOUT: Duration = Duration::from_millis(2_500);

const GNB_ON_DEMAND_PROBE_WINDOW: Duration = Duration::from_millis(350);

/// Decides whether GNB zero-relay direct dialing & relay->GNB hot-upgrade
/// should run for the given `network_route_mode` and local GNB runtime state.
/// `"standard"` strictly disables GNB direct dialing even if GNB is active.
pub(crate) fn should_attempt_gnb_direct(route_mode: &str, gnb_running: bool) -> bool {
    gnb_running && allows_gnb(route_mode)
}

pub(crate) fn allows_gnb(route_mode: &str) -> bool {
    yq_core::settings::normalize_network_route_mode(route_mode)
        != yq_core::settings::ROUTE_MODE_STANDARD
}

/// Recheck at dial time. A resolved target can outlive the routing setting
/// across pin confirmation, fallback lookup, or a session reconnect.
fn filter_dial_addrs(state: &AppState, addr: &mut EndpointAddr) {
    if !allows_gnb(&state.lock().network_route_mode) {
        let overlay = configured_gnb_peer_ips(state);
        addr.addrs.retain(|candidate| {
            !matches!(candidate, TransportAddr::Ip(sock)
                if matches!(sock.ip().to_canonical(), IpAddr::V4(ip) if overlay.contains(&ip)))
        });
    }
}

/// Extracts the bare host/IP from a configured `http://` or `https://` URL
/// for matching live `TransportAddr::Relay` hops against self-hosted relays.
pub(crate) fn extract_host_from_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    yq_core::doctor::parse_http_url_host_port(trimmed)
        .ok()
        .map(|(_, host, _)| host)
}

/// Computes `(use_zero_relay, custom_relay_host, target_short_id)` for a
/// controller session from `settings`, `state`, and `resolved`.
pub(crate) fn session_routing_context(
    settings: &yq_core::settings::SettingsFile,
    state: &AppState,
    resolved: &ResolvedTarget,
    lan_fallback_sid: Option<&str>,
) -> (bool, Option<String>, Option<String>) {
    let g = state.lock();
    let use_zero_relay = allows_gnb(&settings.network_route_mode)
        && (g.gnb.running || g.gnb.enabled || lan_fallback_sid.is_some());
    drop(g);
    let custom_relay_host = extract_host_from_url(&settings.server_url);
    let target_short_id = match resolved {
        ResolvedTarget::Directory { short_id, .. } => Some(short_id.clone()),
        ResolvedTarget::Lan { device, .. } if !device.short_id.trim().is_empty() => {
            Some(device.short_id.trim().to_owned())
        }
        _ => None,
    };
    (use_zero_relay, custom_relay_host, target_short_id)
}

/// Builds an ephemeral zero-relay (`RelayOpt::Disabled`) controller [`NodeEndpoint`]
/// when GNB is active or a `Lan` target has a directory relay fallback path.
pub(crate) async fn build_zero_relay_endpoint(
    enabled: bool,
    secret_key: &SecretKey,
) -> Option<NodeEndpoint> {
    if !enabled {
        return None;
    }
    let cfg = ffi_endpoint_config(RelayOpt::Disabled, false, secret_key.clone());
    build_endpoint(&cfg).await.ok()
}

/// Cached addresses are candidates for the bounded first dial only.
pub(crate) async fn resolve_gnb_direct_endpoint_addr(
    state: &AppState,
    lan_cache: &LanDiscoveryCache,
    _short_id: &str,
    directory_addr: &EndpointAddr,
    local_id: Option<&EndpointId>,
) -> Option<EndpointAddr> {
    {
        let g = state.lock();
        if !should_attempt_gnb_direct(&g.network_route_mode, g.gnb.running) {
            return None;
        }
    }
    let epoch = lan_cache.gnb_epoch();
    let peer_ips: HashSet<Ipv4Addr> = active_gnb_peer_ips(state).into_iter().collect();
    if peer_ips.is_empty() {
        return None;
    }
    let target_id: EndpointId = directory_addr.id;
    let id_b64 = txt_id(&target_id);
    let mut gnb_socks: Vec<SocketAddr> = Vec::new();

    let lease = lease_ip(&state.lock().gnb, &target_id);
    let verified = lan_cache.verified_gnb_addrs(&id_b64);
    let cached = lan_cache.get_by_id_b64(&id_b64);
    let candidates = cached
        .iter()
        .flat_map(|d| d.addrs.iter())
        .chain(directory_addr.ip_addrs());
    for &sock in candidates {
        if let IpAddr::V4(v4) = sock.ip().to_canonical()
            && peer_ips.contains(&v4)
            && (lease == Some(v4) || verified.contains(&sock))
            && !gnb_socks.contains(&sock)
        {
            gnb_socks.push(sock);
        }
    }
    if gnb_socks.is_empty()
        && let Some(v4) = lease
        && peer_ips.contains(&v4)
    {
        let probed =
            probe_unicast_addrs_filtered(&[v4], BEACON_PORT, GNB_ON_DEMAND_PROBE_WINDOW, local_id)
                .await;
        if !active_gnb_peer_ips(state).contains(&v4) {
            return None;
        }
        let verified = verified_gnb_addr(target_id, &[v4], &probed);
        if !lan_cache.upsert_gnb_batch(epoch, probed, local_id, Instant::now(), unix_ms_now()) {
            return None;
        }
        return verified;
    }

    (!gnb_socks.is_empty() && epoch == lan_cache.gnb_epoch())
        .then(|| EndpointAddr::from_parts(target_id, gnb_socks.into_iter().map(TransportAddr::Ip)))
}

/// A live relay may only be replaced after a signed, nonce-bound beacon reply.
/// A cache hit or a lease alone supplies only an IP to probe, never a QUIC port.
pub(crate) async fn probe_gnb_upgrade(
    state: &AppState,
    lan_cache: &LanDiscoveryCache,
    _short_id: &str,
    peer: EndpointId,
    local_id: EndpointId,
) -> Option<EndpointAddr> {
    let epoch = lan_cache.gnb_epoch();
    let active = active_gnb_peer_ips(state);
    let lease = lease_ip(&state.lock().gnb, &peer);
    let cached = lan_cache.get_by_id_b64(&txt_id(&peer));
    let mut targets = Vec::new();
    for ip in cached
        .iter()
        .flat_map(|dev| {
            dev.addrs.iter().filter_map(|sock| match sock.ip() {
                IpAddr::V4(ip) => Some(ip),
                _ => None,
            })
        })
        .chain(lease)
    {
        if active.contains(&ip)
            && !targets.contains(&ip)
            && allows_peer(&state.lock().gnb, &peer.to_string(), ip)
        {
            targets.push(ip);
        }
    }
    if targets.is_empty() {
        return None;
    }
    let replies = probe_unicast_addrs_filtered(
        &targets,
        BEACON_PORT,
        GNB_ON_DEMAND_PROBE_WINDOW,
        Some(&local_id),
    )
    .await;
    let verified = verified_gnb_addr(peer, &targets, &replies)?;
    if !is_current_gnb_addr(state, &verified)
        || !lan_cache.upsert_gnb_batch(
            epoch,
            replies,
            Some(&local_id),
            Instant::now(),
            unix_ms_now(),
        )
    {
        return None;
    }
    Some(verified)
}

fn verified_gnb_addr(
    peer: EndpointId,
    targets: &[Ipv4Addr],
    replies: &[LanDevice],
) -> Option<EndpointAddr> {
    let id = txt_id(&peer);
    let reply = replies.iter().find(|dev| dev.id_b64 == id)?;
    let sock = reply
        .addrs
        .iter()
        .find(|sock| matches!(sock.ip(), IpAddr::V4(ip) if targets.contains(&ip)))?;
    Some(EndpointAddr::from_parts(peer, [TransportAddr::Ip(*sock)]))
}

/// The adapter or mesh membership can change while the beacon is in flight.
pub(crate) fn is_current_gnb_addr(state: &AppState, addr: &EndpointAddr) -> bool {
    let active = active_gnb_peer_ips(state);
    let pk = addr.id.to_string();
    let s = state.lock();
    addr.ip_addrs().next().is_some()
        && addr.ip_addrs().all(|sock| {
            matches!(sock.ip().to_canonical(),
            IpAddr::V4(ip) if active.contains(&ip) && allows_peer(&s.gnb, &pk, ip))
        })
}

/// Attempts a `2.5s`-bounded zero-relay GNB direct connection first; if the
/// GNB path times out or fails with a transient transport error, invokes
/// `fallback` (directory + `8711` relay) seamlessly.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dial_gnb_first_or_fallback<F, Fut>(
    gnb_node: Option<&NodeEndpoint>,
    gnb_addr: Option<&EndpointAddr>,
    caps: Capabilities,
    requested_perm: u8,
    pins: Option<(&PinStore, &str)>,
    password: Option<&PasswordInput>,
    on_authorizing: impl FnOnce() + Send + Clone,
    fallback: F,
) -> Result<ControllerSession, ConnectError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<ControllerSession, ConnectError>>,
{
    if let (Some(gn), Some(g_addr)) = (gnb_node, gnb_addr) {
        match connect_controller_addr_within(
            gn,
            g_addr,
            caps,
            requested_perm,
            pins,
            password,
            on_authorizing,
            GNB_DIRECT_DIAL_TIMEOUT,
            AUTHORIZE_WAIT,
            our_features(),
        )
        .await
        {
            Ok(session) => {
                tracing::info!(peer = %g_addr.id, "已通过 OpenGNB 虚拟专网建立零中继 P2P 直连");
                return Ok(session);
            }
            Err(err) if !err.is_transient() => return Err(err),
            Err(err) => {
                tracing::info!(
                    peer = %g_addr.id,
                    error = %err,
                    "OpenGNB 2.5s 零中继直拨未通，自动无缝回退目录+中继建连"
                );
            }
        }
    }
    fallback().await
}

/// A short ID can locate a new route to the selected peer. A different peer
/// must fail even on first use, before any pin prompt or authorization exchange.
fn checked_lan_fallback_addr(
    expected: EndpointId,
    addr: EndpointAddr,
) -> Result<EndpointAddr, ConnectError> {
    if addr.id != expected {
        return Err(ConnectError::Handshake(
            "目录返回的设备与所选局域网设备身份不一致，已停止回退连接".into(),
        ));
    }
    Ok(addr)
}

/// Dials a `Lan` target (`lan:<id_b64>` from `DevicesScreen` or typed LAN IP):
/// - When `fallback_short_id` + `directory` are available (e.g. a directory/account
///   device upgraded to `lan:<id_b64>` via GNB unicast or LAN probe), first dials
///   the direct LAN/GNB address on `gnb_node` (`RelayOpt::Disabled`) with a `2.5s`
///   timeout; on transient timeout or transport failure, immediately looks up
///   `fallback_short_id` on `directory` and connects via `relay_node` (`8711` relay).
/// - Pure LAN devices without directory `short_id` use standard `connect_controller_addr`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dial_lan_with_directory_fallback(
    state: &AppState,
    relay_node: &NodeEndpoint,
    zero_relay_node: Option<&NodeEndpoint>,
    mut lan_addr: EndpointAddr,
    fallback_short_id: Option<&str>,
    directory: Option<&DirectoryHandle>,
    caps: Capabilities,
    requested_perm: u8,
    pins: Option<(&PinStore, &str)>,
    password: Option<&PasswordInput>,
    on_authorizing: impl FnOnce() + Send + Clone,
) -> Result<ControllerSession, ConnectError> {
    filter_dial_addrs(state, &mut lan_addr);
    let unavailable = || ConnectError::Transport("当前路由模式下没有可用的局域网地址".into());
    let Some((sid, dir)) = fallback_short_id.filter(|s| !s.is_empty()).zip(directory) else {
        if lan_addr.addrs.is_empty() {
            return Err(unavailable());
        }
        return connect_controller_addr(
            relay_node,
            &lan_addr,
            caps,
            requested_perm,
            pins,
            password,
            on_authorizing,
            our_features(),
        )
        .await;
    };

    let direct_node = zero_relay_node
        .filter(|_| allows_gnb(&state.lock().network_route_mode))
        .unwrap_or(relay_node);
    let direct = if lan_addr.addrs.is_empty() {
        Err(unavailable())
    } else {
        connect_controller_addr_within(
            direct_node,
            &lan_addr,
            caps.clone(),
            requested_perm,
            pins,
            password,
            on_authorizing.clone(),
            GNB_DIRECT_DIAL_TIMEOUT,
            AUTHORIZE_WAIT,
            our_features(),
        )
        .await
    };
    match direct {
        Ok(session) => {
            tracing::info!(peer = %lan_addr.id, short_id = %sid, "已通过 LAN/GNB 零中继直连建连");
            Ok(session)
        }
        Err(err) if !err.is_transient() => Err(err),
        Err(direct_err) => {
            tracing::info!(
                peer = %lan_addr.id,
                short_id = %sid,
                error = %direct_err,
                "LAN/GNB 2.5s 直拨未通，自动通过目录+中继回退建连"
            );
            let reply = dir
                .dir
                .lookup(&dir.secret, sid)
                .await
                .map_err(|e| ConnectError::Transport(e.to_string()))?;
            let Some(dir_addr) = reply.endpoint_addr.filter(|_| reply.online) else {
                return Err(direct_err);
            };
            let mut dir_addr = checked_lan_fallback_addr(lan_addr.id, dir_addr)?;
            filter_dial_addrs(state, &mut dir_addr);
            connect_controller_addr(
                relay_node,
                &dir_addr,
                caps,
                requested_perm,
                pins,
                password,
                on_authorizing,
                our_features(),
            )
            .await
        }
    }
}

/// Unified single-attempt dialer for [`ResolvedTarget`] (`Ticket`, `Directory`, `Lan`).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dial_resolved_target(
    state: &AppState,
    relay_node: &NodeEndpoint,
    zero_relay_node: Option<&NodeEndpoint>,
    resolved: &ResolvedTarget,
    target_addr: Option<EndpointAddr>,
    gnb_direct_addr: Option<EndpointAddr>,
    lan_fallback_sid: Option<String>,
    directory: Option<&DirectoryHandle>,
    caps: Capabilities,
    requested_perm: u8,
    pins: Option<(&PinStore, &str)>,
    password: Option<&PasswordInput>,
    on_authorizing: impl FnOnce() + Send + Clone,
) -> Result<ControllerSession, ConnectError> {
    match (resolved, target_addr) {
        (ResolvedTarget::Ticket(ticket), _) => {
            let mut ticket = ticket.clone();
            filter_dial_addrs(state, &mut ticket.addr);
            connect_controller_report(
                relay_node,
                &ticket,
                caps,
                requested_perm,
                pins,
                on_authorizing,
            )
            .await
        }
        (ResolvedTarget::Lan { .. }, Some(addr)) => {
            dial_lan_with_directory_fallback(
                state,
                relay_node,
                zero_relay_node,
                addr,
                lan_fallback_sid.as_deref(),
                directory,
                caps,
                requested_perm,
                pins,
                password,
                on_authorizing,
            )
            .await
        }
        (ResolvedTarget::Directory { peer, .. }, Some(mut addr)) => {
            // A fresh lookup or an upgrade probe can outlive the original
            // selection. Neither may change who receives the authorization.
            if addr.id != *peer || gnb_direct_addr.as_ref().is_some_and(|g| g.id != *peer) {
                return Err(ConnectError::Handshake(
                    "目录或专网返回的设备与所选设备身份不一致，已停止连接".into(),
                ));
            }
            dial_gnb_first_or_fallback(
                zero_relay_node,
                gnb_direct_addr
                    .as_ref()
                    .filter(|a| is_current_gnb_addr(state, a)),
                caps.clone(),
                requested_perm,
                pins,
                password,
                on_authorizing.clone(),
                || async move {
                    filter_dial_addrs(state, &mut addr);
                    connect_controller_addr(
                        relay_node,
                        &addr,
                        caps,
                        requested_perm,
                        pins,
                        password,
                        on_authorizing,
                        our_features(),
                    )
                    .await
                },
            )
            .await
        }
        _ => Err(ConnectError::Transport("连接目标地址缺失".into())),
    }
}

/// The caller must supply the IP of the selected QUIC path, not a candidate.
/// The selected endpoint must own this address in the current mesh. Custom
/// configurations without keys need a recent signed overlay observation.
pub(crate) fn is_selected_gnb_peer(
    state: &AppState,
    lan_cache: &LanDiscoveryCache,
    remote_id: &EndpointId,
    selected_remote_ip: IpAddr,
) -> bool {
    let IpAddr::V4(ip) = selected_remote_ip.to_canonical() else {
        return false;
    };
    let s = state.lock();
    let gnb = &s.gnb;
    if !gnb.running || ip.is_unspecified() || gnb.virtual_ip.trim().parse().ok() == Some(ip) {
        return false;
    }
    if lease_ip(gnb, remote_id) == Some(ip) {
        return true;
    }
    let configured = if gnb.lease_peers.is_empty() {
        gnb.peers
            .iter()
            .any(|p| p.virtual_ip.trim().parse::<Ipv4Addr>() == Ok(ip))
    } else {
        gnb.lease_peers.iter().any(|p| {
            p.public_key.trim().is_empty() && p.virtual_ip.trim().parse::<Ipv4Addr>() == Ok(ip)
        })
    };
    configured
        && allows_peer(gnb, &remote_id.to_string(), ip)
        && lan_cache
            .verified_gnb_addrs(&txt_id(remote_id))
            .iter()
            .any(|sock| sock.ip().to_canonical() == selected_remote_ip.to_canonical())
}

/// The peer address can also be shown as an available destination on a relay.
/// Never infer one from a subnet, short ID, or unverified discovery cache.
pub(crate) fn resolve_session_gnb_ips(
    state: &AppState,
    lan_cache: &LanDiscoveryCache,
    remote_id: &EndpointId,
    _short_id: &str,
    selected_remote_ip: Option<IpAddr>,
) -> (String, String) {
    let selected =
        selected_remote_ip.filter(|ip| is_selected_gnb_peer(state, lan_cache, remote_id, *ip));
    let s = state.lock();
    if !s.gnb.running {
        return Default::default();
    }
    let peer = selected
        .map(|ip| ip.to_canonical())
        .or_else(|| lease_ip(&s.gnb, remote_id).map(IpAddr::V4));
    (
        s.gnb.virtual_ip.trim().to_owned(),
        peer.map(|ip| ip.to_string()).unwrap_or_default(),
    )
}

#[cfg(test)]
#[path = "gnb_dial_loopback.rs"]
pub(crate) mod loopback;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use yq_core::protocol::{Codec, permission};

    #[tokio::test]
    async fn cached_socket_is_a_dial_candidate_but_never_a_verified_upgrade() {
        let peer = SecretKey::from_bytes(&[83; 32]).public();
        let local = SecretKey::from_bytes(&[84; 32]).public();
        let state = AppState::default();
        // Use a loopback test mesh. No responder holds the peer's signing key.
        state.update(|s| {
            s.gnb.running = true;
            s.gnb.peers.push(crate::state::GnbPeerSnapshot {
                virtual_ip: "127.0.0.1".into(),
                ..Default::default()
            });
        });
        let cache = LanDiscoveryCache::new();
        let sock = "127.0.0.1:48199".parse().unwrap();
        let dev = LanDevice {
            id_b64: txt_id(&peer),
            addr: sock,
            addrs: vec![sock],
            name: String::new(),
            platform: String::new(),
            short_id: String::new(),
        };
        // The first dial may reuse a signed, unexpired overlay observation.
        assert!(cache.upsert_gnb_batch(
            cache.gnb_epoch(),
            vec![dev.clone()],
            Some(&local),
            Instant::now(),
            unix_ms_now(),
        ));
        assert!(
            resolve_gnb_direct_endpoint_addr(
                &state,
                &cache,
                "",
                &EndpointAddr::new(peer),
                Some(&local)
            )
            .await
            .is_some()
        );
        assert!(
            probe_gnb_upgrade(&state, &cache, "", peer, local)
                .await
                .is_none()
        );
        assert!(
            verified_gnb_addr(local, &[Ipv4Addr::LOCALHOST], std::slice::from_ref(&dev)).is_none()
        );
        assert!(verified_gnb_addr(peer, &[Ipv4Addr::new(127, 0, 0, 2)], &[dev]).is_none());
    }

    #[test]
    fn enrich_gnb_ips_populates_self_direct_and_punching_and_clears_when_disabled() {
        let state = Arc::new(AppState::default());
        let lan_cache = LanDiscoveryCache::new();
        let self_pk = SecretKey::from_bytes(&[41u8; 32]).public();
        let direct_pk = SecretKey::from_bytes(&[42u8; 32]).public();
        let punch_pk = SecretKey::from_bytes(&[43u8; 32]).public();

        let lease_peers = vec![
            yq_core::gnb::GnbMeshPeer {
                node_id: 1002,
                public_key: direct_pk.to_string(),
                short_id: "730534867".to_owned(),
                name: "YQ-AMD".to_owned(),
                virtual_ip: "10.199.0.2".to_owned(),
            },
            yq_core::gnb::GnbMeshPeer {
                node_id: 1003,
                public_key: punch_pk.to_string(),
                short_id: "475960368".to_owned(),
                name: "Mac-Pro".to_owned(),
                virtual_ip: "10.199.0.3".to_owned(),
            },
        ];
        let peer_snaps = vec![
            crate::state::GnbPeerSnapshot {
                node_id: 1002,
                label: "YQ-AMD".to_owned(),
                virtual_ip: "10.199.0.2".to_owned(),
                direct: true,
                latency_ms: 8,
                rx_bytes: 1024,
                tx_bytes: 2048,
            },
            crate::state::GnbPeerSnapshot {
                node_id: 1003,
                label: "Mac-Pro".to_owned(),
                virtual_ip: "10.199.0.3".to_owned(),
                direct: false,
                latency_ms: 0,
                rx_bytes: 0,
                tx_bytes: 0,
            },
        ];
        state.update(|s| {
            s.gnb.enabled = true;
            s.gnb.running = true;
            s.gnb.virtual_ip = "10.199.0.1".to_owned();
            s.gnb.peers = peer_snaps.clone();
            s.gnb.lease_peers = lease_peers.into();
        });

        let mk_dev = |id: &str, name: &str, is_self: bool| crate::state::DeviceSnapshot {
            id: id.to_owned(),
            name: name.to_owned(),
            alias: String::new(),
            hostname: name.to_owned(),
            platform: "windows".to_owned(),
            online: true,
            controlled: false,
            is_self,
            account_bound: true,
            last_seen_unix_ms: 1000,
            mac: String::new(),
            broadcast: String::new(),
            is_lan: false,
            lan_addr: String::new(),
            lan_target: String::new(),
            tags: Vec::new(),
            health_summary: String::new(),
            gnb_ip: String::new(),
            gnb_direct: false,
        };

        let mut devices = vec![
            mk_dev("310031137", "YQ-NB", true),
            mk_dev("730534867", "YQ-AMD", false),
            mk_dev("475960368", "Mac-Pro", false),
        ];
        let dir_base = vec![
            (devices[0].clone(), self_pk.to_string()),
            (devices[1].clone(), direct_pk.to_string()),
            (devices[2].clone(), punch_pk.to_string()),
        ];
        let mut lan_snaps = Vec::new();

        crate::gnb_host::enrich_gnb_ips_on_snapshots(
            &state,
            &lan_cache,
            &dir_base,
            &mut lan_snaps,
            &mut devices,
        );
        assert_eq!(devices[0].gnb_ip, "10.199.0.1");
        assert!(devices[0].gnb_direct);
        assert_eq!(devices[1].gnb_ip, "10.199.0.2");
        assert!(devices[1].gnb_direct);
        assert_eq!(devices[2].gnb_ip, "10.199.0.3");
        assert!(!devices[2].gnb_direct);

        let (loc, peer) =
            resolve_session_gnb_ips(&state, &lan_cache, &direct_pk, "730534867", None);
        assert_eq!(loc, "10.199.0.1");
        assert_eq!(peer, "10.199.0.2");

        state.update(|s| {
            s.gnb.enabled = false;
            s.gnb.running = false;
            s.gnb.virtual_ip.clear();
            s.gnb.peers.clear();
        });
        crate::gnb_host::enrich_gnb_ips_on_snapshots(
            &state,
            &lan_cache,
            &dir_base,
            &mut lan_snaps,
            &mut devices,
        );
        assert!(devices.iter().all(|d| d.gnb_ip.is_empty() && !d.gnb_direct));
    }

    #[tokio::test]
    async fn dial_gnb_first_or_fallback_falls_back_within_2_5s_when_gnb_unreachable() {
        let secret_ctrl = SecretKey::from_bytes(&[41u8; 32]);
        let dead_peer = SecretKey::from_bytes(&[42u8; 32]).public();
        let blackhole = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let blackhole_addr = blackhole.local_addr().unwrap();

        let gnb_node = loopback::node(secret_ctrl, false, None).await;
        let gnb_addr = EndpointAddr::from_parts(dead_peer, [TransportAddr::Ip(blackhole_addr)]);
        let caps = Capabilities {
            codecs: vec![Codec::H264.as_u8()],
            max_width: 1920,
            max_height: 1080,
        };

        let fallback_called = Arc::new(AtomicBool::new(false));
        let fb_flag = Arc::clone(&fallback_called);
        let t0 = Instant::now();
        let res = dial_gnb_first_or_fallback(
            Some(&gnb_node),
            Some(&gnb_addr),
            caps,
            permission::VIEW,
            None,
            None,
            || {},
            move || async move {
                fb_flag.store(true, Ordering::Release);
                Err(ConnectError::Busy)
            },
        )
        .await;
        let elapsed = t0.elapsed();
        let _ = gnb_node.endpoint.close().await;

        assert!(fallback_called.load(Ordering::Acquire));
        assert!(matches!(res, Err(ConnectError::Busy)));
        assert!(
            elapsed >= Duration::from_millis(2_300) && elapsed < Duration::from_millis(3_500),
            "GNB direct dial timeout must fire around 2.5s (got {elapsed:?})"
        );
    }

    #[test]
    fn lan_fallback_rejects_a_different_peer_without_retry_or_pin_prompt() {
        let selected = SecretKey::from_bytes(&[71; 32]).public();
        let other = SecretKey::from_bytes(&[72; 32]).public();
        let err = checked_lan_fallback_addr(selected, EndpointAddr::new(other)).unwrap_err();
        assert!(!err.is_transient());
        assert!(matches!(err, ConnectError::Handshake(_)));
    }

    #[test]
    fn lan_fallback_preserves_the_new_route_for_the_same_peer() {
        let selected = SecretKey::from_bytes(&[71; 32]).public();
        let sock = "127.0.0.1:48199".parse().unwrap();
        let alternate = EndpointAddr::from_parts(selected, [TransportAddr::Ip(sock)]);
        let checked = checked_lan_fallback_addr(selected, alternate).unwrap();
        assert_eq!(checked.id, selected);
        assert_eq!(checked.ip_addrs().next(), Some(&sock));
    }

    #[tokio::test]
    async fn dial_lan_with_directory_fallback_recovers_via_directory_after_2_5s_blackhole() {
        use yq_core::discovery::lan_endpoint_addr;
        use yq_core::transport::controlled::{AcceptOutcome, ZERO_TOKEN, accept_controller};

        let net = loopback::LocalDirectory::start().await;
        let host = net.controlled.clone();
        let accept_task = tokio::spawn(async move {
            accept_controller(&host, ZERO_TOKEN, loopback::offer(), true).await
        });

        // A stale LAN entry must fall back via a real directory lookup.
        let blackhole = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let dead_sock = blackhole.local_addr().unwrap();
        let stale_lan_device = LanDevice {
            id_b64: txt_id(&net.controlled.addr.id),
            addr: dead_sock,
            addrs: vec![dead_sock],
            name: "Controlled-PC".to_owned(),
            platform: "windows".to_owned(),
            short_id: net.short_id.clone(),
        };
        let stale_lan_addr = lan_endpoint_addr(&stale_lan_device).unwrap();

        let t0 = Instant::now();
        let outcome = dial_lan_with_directory_fallback(
            &AppState::default(),
            &net.relay,
            Some(&net.direct),
            stale_lan_addr,
            Some(&net.short_id),
            Some(&net.handle),
            loopback::caps(),
            permission::VIEW,
            None,
            None,
            || {},
        )
        .await;
        let elapsed = t0.elapsed();

        let accepted = accept_task.await.unwrap().unwrap();
        assert!(matches!(accepted, AcceptOutcome::Busy));
        net.close().await;

        // Both peers observed the busy verdict over the relay-only fallback.
        assert!(
            matches!(outcome, Err(ConnectError::Busy)),
            "expected directory+relay fallback to reach controlled host and receive Busy, got: {outcome:?}"
        );
        assert!(
            elapsed >= Duration::from_millis(2_300) && elapsed < Duration::from_secs(6),
            "fallback must trigger after ~2.5s direct timeout instead of hanging 10s (elapsed={elapsed:?})"
        );
    }

    #[test]
    fn selected_overlay_requires_current_endpoint_binding_not_subnet_or_short_id() {
        let state = AppState::default();
        let other_state = AppState::default();
        let cache = LanDiscoveryCache::new();
        let peer = SecretKey::from_bytes(&[44; 32]).public();
        let impostor = SecretKey::from_bytes(&[46; 32]).public();
        let ip = "172.24.4.9".parse().unwrap();
        state.update(|s| {
            s.gnb.running = true;
            s.gnb.virtual_ip = "172.24.4.1".into();
            s.gnb.lease_peers = vec![yq_core::gnb::GnbMeshPeer {
                public_key: peer.to_string(),
                short_id: "123456789".into(),
                virtual_ip: "172.24.4.9".into(),
                ..Default::default()
            }]
            .into();
        });
        other_state.update(|s| s.gnb.running = true);
        assert!(is_selected_gnb_peer(&state, &cache, &peer, ip));
        assert!(is_selected_gnb_peer(
            &state,
            &cache,
            &peer,
            "::ffff:172.24.4.9".parse().unwrap()
        ));
        assert!(!is_selected_gnb_peer(
            &state,
            &cache,
            &peer,
            "10.199.2.8".parse().unwrap()
        ));
        assert!(!is_selected_gnb_peer(&other_state, &cache, &peer, ip));
        assert!(!is_selected_gnb_peer(&state, &cache, &impostor, ip));
        assert!(
            resolve_session_gnb_ips(&state, &cache, &impostor, "123456789", Some(ip))
                .1
                .is_empty()
        );
        state.update(|s| s.gnb.running = false);
        assert!(!is_selected_gnb_peer(&state, &cache, &peer, ip));
    }

    #[test]
    fn custom_overlay_requires_a_fresh_signed_observation_of_the_selected_peer() {
        let state = AppState::default();
        let cache = LanDiscoveryCache::new();
        let peer = SecretKey::from_bytes(&[47; 32]).public();
        let sock: SocketAddr = "172.24.1.5:41000".parse().unwrap();
        let device = LanDevice {
            id_b64: txt_id(&peer),
            addr: sock,
            addrs: vec![sock],
            name: String::new(),
            platform: String::new(),
            short_id: String::new(),
        };
        state.update(|s| {
            s.gnb.running = true;
            s.gnb.mode = "custom_conf".into();
            s.gnb.virtual_ip = "172.24.1.1".into();
            s.gnb.lease_peers = vec![yq_core::gnb::GnbMeshPeer {
                virtual_ip: "172.24.1.5".into(),
                ..Default::default()
            }]
            .into();
        });
        cache.upsert_batch(vec![device.clone()], None, Instant::now(), unix_ms_now());
        assert!(!is_selected_gnb_peer(&state, &cache, &peer, sock.ip()));
        assert!(cache.upsert_gnb_batch(
            cache.gnb_epoch(),
            vec![device],
            None,
            Instant::now(),
            unix_ms_now()
        ));
        assert!(is_selected_gnb_peer(&state, &cache, &peer, sock.ip()));
        cache.invalidate_gnb();
        assert!(!is_selected_gnb_peer(&state, &cache, &peer, sock.ip()));
    }

    #[test]
    fn standard_mode_preserves_unrelated_physical_lan_and_filters_custom_overlay() {
        let state = AppState::default();
        state.update(|s| {
            s.network_route_mode = "standard".into();
            s.gnb.running = true;
            s.gnb.peers.push(crate::state::GnbPeerSnapshot {
                virtual_ip: "172.24.1.5".into(),
                ..Default::default()
            });
        });
        let physical = "10.199.1.2:1234".parse().unwrap();
        let mut addr = EndpointAddr::from_parts(
            SecretKey::from_bytes(&[35; 32]).public(),
            [
                TransportAddr::Ip(physical),
                TransportAddr::Ip("172.24.1.5:1234".parse().unwrap()),
            ],
        );
        filter_dial_addrs(&state, &mut addr);
        assert_eq!(addr.ip_addrs().copied().collect::<Vec<_>>(), vec![physical]);
    }

    #[test]
    fn standard_mode_filters_targets_resolved_before_a_mode_change() {
        let state = AppState::default();
        let peer = SecretKey::from_bytes(&[80; 32]).public();
        let overlay = "10.199.2.3:48701".parse().unwrap();
        let physical = "192.168.2.3:48702".parse().unwrap();
        let mut addr = EndpointAddr::from_parts(
            peer,
            [
                TransportAddr::Ip(overlay),
                TransportAddr::Ip("[::ffff:10.199.2.3]:48701".parse().unwrap()),
                TransportAddr::Ip(physical),
                TransportAddr::Relay("https://example.com".parse().unwrap()),
            ],
        );
        state.update(|s| {
            s.gnb.running = true;
            s.gnb.peers.push(crate::state::GnbPeerSnapshot {
                virtual_ip: "10.199.2.3".into(),
                ..Default::default()
            });
        });
        filter_dial_addrs(&state, &mut addr);
        assert_eq!(addr.ip_addrs().count(), 3);
        state.update(|s| s.network_route_mode = "standard".into());
        filter_dial_addrs(&state, &mut addr);
        assert_eq!(addr.ip_addrs().copied().collect::<Vec<_>>(), vec![physical]);
        assert_eq!(addr.relay_urls().count(), 1);
        let settings = yq_core::settings::SettingsFile {
            network_route_mode: "standard".into(),
            ..Default::default()
        };
        let target = ResolvedTarget::Lan {
            device: LanDevice {
                id_b64: txt_id(&peer),
                addr: overlay,
                addrs: vec![overlay],
                name: String::new(),
                platform: String::new(),
                short_id: "123456789".into(),
            },
            code: None,
        };
        assert!(!session_routing_context(&settings, &state, &target, Some("123456789")).0);
    }

    #[test]
    fn route_mode_gates_gnb_direct_dial_and_extracts_relay_host() {
        assert!(should_attempt_gnb_direct("auto", true));
        assert!(!should_attempt_gnb_direct("auto", false));
        assert!(should_attempt_gnb_direct("gnb_first", true));
        assert!(!should_attempt_gnb_direct("gnb_first", false));
        assert!(!should_attempt_gnb_direct("standard", true));
        assert!(!should_attempt_gnb_direct("STANDARD", true));

        assert_eq!(
            extract_host_from_url("https://desktop.homedns.net"),
            Some("desktop.homedns.net".to_owned())
        );
        assert_eq!(
            extract_host_from_url("http://107.172.127.175:8711"),
            Some("107.172.127.175".to_owned())
        );
        assert_eq!(extract_host_from_url(""), None);
    }
}
