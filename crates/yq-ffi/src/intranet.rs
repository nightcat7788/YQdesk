//! Session endpoints for the app and the unattended host. Directory lookups
//! provide candidates only. Each endpoint also checks the actual QUIC path.

use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;

use crate::controller_host::ResolvedTarget;
use iroh::{EndpointAddr, EndpointId, SecretKey, TransportAddr};
use yq_core::pin::PinStore;
use yq_core::protocol::{Capabilities, permission};
use yq_core::settings::{SettingsFile, SettingsStore};
use yq_core::ticket::Ticket;
use yq_core::transport::RouteKind;
use yq_core::transport::controller::{ConnectError, ControllerSession, PasswordInput};
use yq_core::transport::endpoint::{
    CongestionControl, EndpointConfig, NodeEndpoint, RelayOpt, TransportError,
    build_restricted_endpoint,
};
use yq_core::transport::is_lan_ip;

use crate::gnb_dial::{allows_gnb, is_selected_gnb_peer};
use crate::gnb_host::configured_gnb_peer_ips;
use crate::presence_host::LanDiscoveryCache;
use crate::state::AppState;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Scope {
    Lan,
    Gnb,
    Incoming,
}

pub(crate) fn is_physical_peer(state: &AppState, remote: SocketAddr) -> bool {
    let ip = remote.ip().to_canonical();
    if remote.port() == 0 || !is_lan_ip(ip) {
        return false;
    }
    if let IpAddr::V4(v4) = ip
        && configured_gnb_peer_ips(state).contains(&v4)
    {
        return false;
    }
    ip.is_loopback() || yq_core::net_iface::is_on_link_lan(ip)
}

pub(crate) fn accepts(
    state: &AppState,
    cache: &LanDiscoveryCache,
    scope: Scope,
    peer: EndpointId,
    addr: SocketAddr,
) -> bool {
    if addr.port() == 0 || !is_lan_ip(addr.ip()) {
        return false;
    }
    if scope != Scope::Gnb && is_physical_peer(state, addr) {
        return true;
    }
    scope != Scope::Lan && is_selected_gnb_peer(state, cache, &peer, addr.ip())
}

/// Local listener addresses (as opposed to remote candidates). Never publish
/// a public address or a relay in tickets or directory presence.
pub(crate) fn advertised(state: &AppState, mut addr: EndpointAddr) -> EndpointAddr {
    let s = state.lock();
    let local_overlay = s.gnb.virtual_ip.trim().parse::<IpAddr>().ok();
    let advertise_overlay = allows_gnb(&s.network_route_mode) && s.gnb.running;
    addr.addrs.retain(|entry| {
        matches!(entry, TransportAddr::Ip(sock)
        if sock.port() != 0 && is_lan_ip(sock.ip())
            && (advertise_overlay || Some(sock.ip().to_canonical()) != local_overlay))
    });
    addr
}

/// Resolves the effective UDP bind address for QUIC sockets, preventing
/// single-NIC physical binding from dropping `10.199.0.x` OpenGNB WinTun
/// packets whenever GNB is enabled and route mode is not `"standard"`.
pub(crate) fn effective_physical_bind_addr(
    settings: &SettingsFile,
    gnb_enabled: bool,
) -> Option<std::net::SocketAddr> {
    let mode = yq_core::settings::normalize_network_route_mode(&settings.network_route_mode);
    if gnb_enabled && mode != yq_core::settings::ROUTE_MODE_STANDARD {
        if settings.direct_physical_nic {
            tracing::info!(
                mode,
                "OpenGNB 虚拟专网已启用：自动保持 0.0.0.0:0 全网卡监听以确保物理网卡与 10.199.0.x 虚拟网段同时可达"
            );
        }
        return None;
    }
    yq_core::net_iface::resolve_physical_bind_addr(settings.direct_physical_nic)
}

pub(crate) async fn build(
    scope: Scope,
    state: Arc<AppState>,
    cache: Arc<LanDiscoveryCache>,
    key: &SecretKey,
    bind: Option<SocketAddr>,
) -> Result<NodeEndpoint, TransportError> {
    let mut cfg = EndpointConfig {
        relay: RelayOpt::Disabled,
        bind,
        accept: scope == Scope::Incoming,
        secret_key: Some(key.clone()),
        cc: CongestionControl::DESKTOP,
    };
    let guard: Arc<dyn Fn(EndpointId, SocketAddr) -> bool + Send + Sync> =
        Arc::new(move |id, addr| accepts(&state, &cache, scope, id, addr));
    match build_restricted_endpoint(&cfg, guard.clone()).await {
        Err(TransportError::Bind(_)) if bind.is_some() => {
            cfg.bind = None;
            build_restricted_endpoint(&cfg, guard).await
        }
        result => result,
    }
}

/// Ticket holders and authenticated directory lookups share the app's path
/// policy. The CLI does not own or launch a separate GNB process.
pub enum HeadlessTarget {
    Ticket(Ticket),
    Addr(EndpointAddr),
}

pub(crate) fn refresh_headless_network(state: &AppState) {
    let root = crate::service_host::program_data_root();
    let owner = crate::service_ipc::read_owner_control(&root);
    let sample = crate::service_host::read_service_gnb_status(&root);
    crate::service_host::update_agent_network(
        state,
        owner.as_ref(),
        sample.as_ref(),
        crate::state::unix_ms_now(),
    );
}

/// Returns only the endpoint used by the authenticated session. stdout is
/// reserved for machine-readable CLI responses.
pub async fn connect_headless_intranet(
    data_dir: &Path,
    key: &SecretKey,
    target: HeadlessTarget,
    caps: Capabilities,
    pins: Option<(&PinStore, &str)>,
    password: Option<&PasswordInput>,
    features: u64,
) -> Result<(NodeEndpoint, ControllerSession, &'static str), ConnectError> {
    connect_headless_diagnosed(data_dir, key, target, caps, pins, password, features)
        .await
        .map_err(|(_, error)| error)
}

/// Preserve the exact failure code, including the cause of a rejected GNB
/// candidate. Older Rust callers still receive the original ConnectError.
pub async fn connect_headless_diagnosed(
    data_dir: &Path,
    key: &SecretKey,
    target: HeadlessTarget,
    caps: Capabilities,
    pins: Option<(&PinStore, &str)>,
    password: Option<&PasswordInput>,
    features: u64,
) -> Result<(NodeEndpoint, ControllerSession, &'static str), (crate::FailureReason, ConnectError)> {
    use crate::connection_trace::{ConnectionTrace, FailureReason, Stage};

    let settings = SettingsStore::open(data_dir)
        .and_then(|s| s.load())
        .map_err(|e| {
            (
                FailureReason::Transport,
                ConnectError::Transport(format!("读取网络设置失败：{e}")),
            )
        })?;
    let state = Arc::new(AppState::default());
    state.update(|s| {
        s.connection_trace = Some(ConnectionTrace::start());
        s.event(Stage::Checking, None, None);
        s.network_route_mode
            .clone_from(&settings.network_route_mode)
    });
    if allows_gnb(&settings.network_route_mode) {
        refresh_headless_network(&state);
    }
    let cache = Arc::new(LanDiscoveryCache::new());
    let allow_overlay = {
        let s = state.lock();
        s.gnb.running && allows_gnb(&s.network_route_mode)
    };
    let lan = build(
        Scope::Lan,
        state.clone(),
        cache.clone(),
        key,
        effective_physical_bind_addr(&settings, allow_overlay),
    )
    .await
    .map_err(|e| {
        (
            FailureReason::Transport,
            ConnectError::Transport(e.to_string()),
        )
    })?;
    let gnb = if allow_overlay {
        // Keep the binding current for long-running shell and file sessions.
        let weak = Arc::downgrade(&state);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                let Some(state) = weak.upgrade() else { break };
                if tokio::task::spawn_blocking(move || refresh_headless_network(&state))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        build(Scope::Gnb, state.clone(), cache.clone(), key, None)
            .await
            .ok()
    } else {
        None
    };
    let (target, addr) = match target {
        HeadlessTarget::Ticket(t) => (ResolvedTarget::Ticket(t), None),
        HeadlessTarget::Addr(addr) => (
            ResolvedTarget::Directory {
                peer: addr.id,
                short_id: String::new(),
                code: None,
            },
            Some(addr),
        ),
    };
    let session = crate::gnb_dial::dial_resolved_target(
        &state,
        &cache,
        &lan,
        gnb.as_ref(),
        &target,
        addr,
        None,
        None,
        None,
        caps,
        permission::CONTROL,
        pins,
        password,
        features,
        || {
            state.trace_event(Stage::Authorizing, None, None);
            eprintln!("等待远端设备人工确认授权…");
        },
    )
    .await
    .map_err(|err| {
        let mut s = state.lock();
        let code = s.failure_reason(FailureReason::connection(&err));
        s.event(Stage::Failed, None, Some(code));
        (code, err)
    })?;
    let (_, selected) = session.connection_snapshot(None);
    let route = crate::p2p_upgrade::session_route(selected, &state, &cache, &session.remote_id());
    state.update(|s| {
        s.event(Stage::Authorized, None, None);
        s.session.hud_path_kind = route.as_str().to_owned();
        s.record_selected();
    });
    match (route, gnb) {
        (RouteKind::Lan, _) => Ok((lan, session, "局域网直连")),
        (RouteKind::Gnb, Some(node)) => Ok((node, session, "GNB 跨网")),
        _ => Err((
            FailureReason::RouteUnconfirmed,
            ConnectError::Transport("无法确认实际连接线路，已停止连接".into()),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gnb_dial::loopback::{caps, node, offer};
    use yq_core::transport::controlled::{AcceptOutcome, accept_controller};

    #[tokio::test]
    async fn command_line_checks_ticket_and_reports_only_the_confirmed_route() {
        let dir = tempfile::tempdir().unwrap();
        let settings = SettingsFile {
            network_route_mode: "standard".into(),
            ..SettingsFile::default()
        };
        SettingsStore::open(dir.path())
            .unwrap()
            .save(&settings)
            .unwrap();
        let secret = SecretKey::generate();
        let token = [19; 32];
        let host = node(SecretKey::generate(), true, None).await;
        let mut advertised = host.addr.clone();
        advertised
            .addrs
            .insert(TransportAddr::Relay("https://127.0.0.1:9".parse().unwrap()));
        let ticket =
            yq_core::ticket::new_ticket(advertised, token, yq_core::ticket::TICKET_TTL).unwrap();
        let (dial, accepted) = tokio::join!(
            connect_headless_intranet(
                dir.path(),
                &secret,
                HeadlessTarget::Ticket(ticket),
                caps(),
                None,
                None,
                yq_core::protocol::our_features()
            ),
            accept_controller(&host, token, offer(), false),
        );
        let (node, session, label) = dial.unwrap();
        assert!(matches!(accepted.unwrap(), AcceptOutcome::Session(_)));
        assert_eq!(label, "局域网直连");
        assert_eq!(session.remote_id(), host.addr.id);
        assert_eq!(node.endpoint.addr().relay_urls().count(), 0);
        tokio::join!(node.endpoint.close(), host.endpoint.close());
    }
}
