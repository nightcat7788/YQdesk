//! Zero-relay (`RelayOpt::Disabled`) OpenGNB / LAN priority direct dialer with
//! `2.5s` timeout and automatic fallback to directory + `8711` relay for both
//! `ResolvedTarget::Directory` (`9`-digit short ID) and `ResolvedTarget::Lan`
//! (`lan:<id_b64>` cards in `DevicesScreen` carrying a directory `short_id`).

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use iroh::{EndpointAddr, EndpointId, SecretKey, TransportAddr};
use yq_core::discovery::{BEACON_PORT, probe_unicast_addrs_filtered};
use yq_core::pin::PinStore;
use yq_core::protocol::{Capabilities, our_features};
use yq_core::transport::controller::{
    AUTHORIZE_WAIT, ConnectError, ControllerSession, PasswordInput, connect_controller_addr,
    connect_controller_addr_within, connect_controller_report,
};
use yq_core::transport::endpoint::{NodeEndpoint, RelayOpt, build_endpoint};

use crate::auth_store::DirectoryHandle;
use crate::controller_host::ResolvedTarget;
use crate::gnb_host::{active_gnb_peer_ips, lookup_lease_peer_virtual_ip};
use crate::presence_host::LanDiscoveryCache;
use crate::relay_resolver::ffi_endpoint_config;
use crate::state::{AppState, unix_ms_now};

/// Maximum wait (`2.5s`) for zero-relay GNB / LAN direct QUIC dial + Hello
/// handshake before seamlessly falling back to directory + `8711` relay.
pub const GNB_DIRECT_DIAL_TIMEOUT: Duration = Duration::from_millis(2_500);

const GNB_ON_DEMAND_PROBE_WINDOW: Duration = Duration::from_millis(350);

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

/// Resolves a zero-relay [`EndpointAddr`] carrying only reachable GNB virtual
/// `SocketAddr`s for a directory target `(short_id, directory_addr)`.
pub(crate) async fn resolve_gnb_direct_endpoint_addr(
    state: &AppState,
    lan_cache: &LanDiscoveryCache,
    short_id: &str,
    directory_addr: &EndpointAddr,
    local_id: Option<&EndpointId>,
) -> Option<EndpointAddr> {
    let peer_ips: HashSet<Ipv4Addr> = active_gnb_peer_ips(state).into_iter().collect();
    if peer_ips.is_empty() {
        return None;
    }
    let target_id: EndpointId = directory_addr.id;
    let id_b64 = yq_core::discovery::txt_id(&target_id);
    let mut gnb_socks: Vec<SocketAddr> = Vec::new();

    if let Some(cached) = lan_cache.get_by_id_b64(&id_b64) {
        for sock in cached.addrs {
            if let IpAddr::V4(v4) = sock.ip()
                && peer_ips.contains(&v4)
                && !gnb_socks.contains(&sock)
            {
                gnb_socks.push(sock);
            }
        }
    }
    for sock in directory_addr.ip_addrs().copied() {
        if let IpAddr::V4(v4) = sock.ip()
            && peer_ips.contains(&v4)
            && !gnb_socks.contains(&sock)
        {
            gnb_socks.push(sock);
        }
    }
    if gnb_socks.is_empty()
        && let Some(v4) = lookup_lease_peer_virtual_ip(&target_id, short_id)
        && peer_ips.contains(&v4)
    {
        let probed =
            probe_unicast_addrs_filtered(&[v4], BEACON_PORT, GNB_ON_DEMAND_PROBE_WINDOW, local_id)
                .await;
        for dev in &probed {
            if dev.id_b64 == id_b64 {
                for &sock in &dev.addrs {
                    if !gnb_socks.contains(&sock) {
                        gnb_socks.push(sock);
                    }
                }
            }
        }
        if !probed.is_empty() {
            lan_cache.upsert_batch(probed, local_id, Instant::now(), unix_ms_now());
        }
    }

    (!gnb_socks.is_empty())
        .then(|| EndpointAddr::from_parts(target_id, gnb_socks.into_iter().map(TransportAddr::Ip)))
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

/// Dials a `Lan` target (`lan:<id_b64>` from `DevicesScreen` or typed LAN IP):
/// - When `fallback_short_id` + `directory` are available (e.g. a directory/account
///   device upgraded to `lan:<id_b64>` via GNB unicast or LAN probe), first dials
///   the direct LAN/GNB address on `gnb_node` (`RelayOpt::Disabled`) with a `2.5s`
///   timeout; on transient timeout or transport failure, immediately looks up
///   `fallback_short_id` on `directory` and connects via `relay_node` (`8711` relay).
/// - Pure LAN devices without directory `short_id` use standard `connect_controller_addr`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn dial_lan_with_directory_fallback(
    relay_node: &NodeEndpoint,
    zero_relay_node: Option<&NodeEndpoint>,
    lan_addr: &EndpointAddr,
    fallback_short_id: Option<&str>,
    directory: Option<&DirectoryHandle>,
    caps: Capabilities,
    requested_perm: u8,
    pins: Option<(&PinStore, &str)>,
    password: Option<&PasswordInput>,
    on_authorizing: impl FnOnce() + Send + Clone,
) -> Result<ControllerSession, ConnectError> {
    let Some((sid, dir)) = fallback_short_id.filter(|s| !s.is_empty()).zip(directory) else {
        return connect_controller_addr(
            relay_node,
            lan_addr,
            caps,
            requested_perm,
            pins,
            password,
            on_authorizing,
            our_features(),
        )
        .await;
    };

    let direct_node = zero_relay_node.unwrap_or(relay_node);
    match connect_controller_addr_within(
        direct_node,
        lan_addr,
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
    {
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
            connect_controller_report(
                relay_node,
                ticket,
                caps,
                requested_perm,
                pins,
                on_authorizing,
            )
            .await
        }
        (ResolvedTarget::Lan { .. }, Some(addr)) => {
            dial_lan_with_directory_fallback(
                relay_node,
                zero_relay_node,
                &addr,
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
        (_, Some(addr)) => {
            dial_gnb_first_or_fallback(
                zero_relay_node,
                gnb_direct_addr.as_ref(),
                caps.clone(),
                requested_perm,
                pins,
                password,
                on_authorizing.clone(),
                || {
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
                },
            )
            .await
        }
        _ => Err(ConnectError::Transport("连接目标地址缺失".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use yq_core::directory::{Directory, HttpDirectory};
    use yq_core::discovery::txt_id;
    use yq_core::protocol::{Codec, permission};

    #[tokio::test]
    async fn dial_gnb_first_or_fallback_falls_back_within_2_5s_when_gnb_unreachable() {
        let secret_ctrl = SecretKey::from_bytes(&[41u8; 32]);
        let dead_peer = SecretKey::from_bytes(&[42u8; 32]).public();
        let blackhole = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let blackhole_addr = blackhole.local_addr().unwrap();

        let cfg = ffi_endpoint_config(RelayOpt::Disabled, false, secret_ctrl);
        let gnb_node = build_endpoint(&cfg).await.unwrap();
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

    #[tokio::test]
    async fn dial_lan_with_directory_fallback_recovers_via_directory_after_2_5s_blackhole() {
        use yq_core::discovery::{LanDevice, lan_endpoint_addr};
        use yq_core::protocol::DisplayInfo;
        use yq_core::transport::controlled::{VideoOffer, ZERO_TOKEN, accept_controller};

        // 1. Start in-process directory + embedded 8711-style relay server.
        let srv_dir = tempfile::tempdir().unwrap();
        let (srv, _) = yq_server::run_api(yq_server::ServerOpts {
            http_bind: "127.0.0.1:0".parse().unwrap(),
            db_path: srv_dir.path().join("fallback.sqlite"),
            registration_code: Some("reg-fb".to_owned()),
            relay: Some(yq_server::RelayOpts {
                http_bind: Some("127.0.0.1:0".parse().unwrap()),
                quic_bind: None,
                public_host: Some("127.0.0.1".to_owned()),
                restrict_relay: false,
            }),
            trust_proxy: false,
        })
        .await
        .unwrap();
        let base_url = format!("http://{}", srv.http_addr);
        let relay_url = srv.relay.as_ref().unwrap().relay_url.clone().unwrap();

        // 2. Build controlled endpoint bound to the local test relay and publish to directory.
        let controlled_secret = SecretKey::from_bytes(&[61u8; 32]);
        let controlled_node = build_endpoint(&ffi_endpoint_config(
            RelayOpt::Custom(relay_url.clone()),
            true,
            controlled_secret.clone(),
        ))
        .await
        .unwrap();
        let dir_controlled = Arc::new(HttpDirectory::new(&base_url, "reg-fb").unwrap());
        let short_id = dir_controlled
            .register(&controlled_secret, "Controlled-PC", "windows", "reg-fb")
            .await
            .unwrap();
        let published_addr = controlled_node.endpoint.addr();
        dir_controlled
            .publish(&controlled_secret, &published_addr)
            .await
            .unwrap();

        // Spawn controlled handshake responder (`busy = true` immediately answers `Busy`).
        let accept_ep = controlled_node.clone();
        let accept_task = tokio::spawn(async move {
            let _ = accept_controller(
                &accept_ep,
                ZERO_TOKEN,
                VideoOffer {
                    display: DisplayInfo {
                        display_id: 0,
                        width: 1920,
                        height: 1080,
                    },
                    codec: Codec::H264,
                    width: 1920,
                    height: 1080,
                },
                true,
            )
            .await;
        });

        // 3. Build controller relay endpoint + zero-relay endpoint, and register controller key for lookup.
        let ctrl_secret = SecretKey::from_bytes(&[62u8; 32]);
        let dir_ctrl: Arc<dyn Directory> =
            Arc::new(HttpDirectory::new(&base_url, "reg-fb").unwrap());
        let _ = dir_ctrl
            .register(&ctrl_secret, "Controller-PC", "windows", "reg-fb")
            .await
            .unwrap();
        let dir_handle = DirectoryHandle {
            dir: dir_ctrl,
            secret: ctrl_secret.clone(),
        };

        let relay_node = build_endpoint(&ffi_endpoint_config(
            RelayOpt::Custom(relay_url),
            false,
            ctrl_secret.clone(),
        ))
        .await
        .unwrap();
        let zero_node =
            build_endpoint(&ffi_endpoint_config(RelayOpt::Disabled, false, ctrl_secret))
                .await
                .unwrap();

        // 4. Simulate a stale/broken GNB `lan:<id_b64>` entry pointing at a UDP blackhole socket!
        let blackhole = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let dead_sock = blackhole.local_addr().unwrap();
        let stale_lan_device = LanDevice {
            id_b64: txt_id(&controlled_secret.public()),
            addr: dead_sock,
            addrs: vec![dead_sock],
            name: "Controlled-PC".to_owned(),
            platform: "windows".to_owned(),
            short_id: short_id.clone(),
        };
        let stale_lan_addr = lan_endpoint_addr(&stale_lan_device).unwrap();

        let t0 = Instant::now();
        let outcome = dial_lan_with_directory_fallback(
            &relay_node,
            Some(&zero_node),
            &stale_lan_addr,
            Some(&short_id),
            Some(&dir_handle),
            Capabilities {
                codecs: vec![Codec::H264.as_u8()],
                max_width: 1920,
                max_height: 1080,
            },
            permission::VIEW,
            None,
            None,
            || {},
        )
        .await;
        let elapsed = t0.elapsed();

        let _ = accept_task.await;
        let _ = zero_node.endpoint.close().await;
        let _ = relay_node.endpoint.close().await;
        let _ = controlled_node.endpoint.close().await;
        srv.shutdown().await;

        // `ConnectError::Busy` came directly from `controlled_node` over the fallback directory+relay path!
        assert!(
            matches!(outcome, Err(ConnectError::Busy)),
            "expected directory+relay fallback to reach controlled host and receive Busy, got: {outcome:?}"
        );
        assert!(
            elapsed >= Duration::from_millis(2_300) && elapsed < Duration::from_secs(6),
            "fallback must trigger after ~2.5s direct timeout instead of hanging 10s (elapsed={elapsed:?})"
        );
    }
}
