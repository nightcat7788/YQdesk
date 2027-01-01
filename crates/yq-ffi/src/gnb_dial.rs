//! LAN first, then a verified GNB peer. No public or relay session fallback.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[cfg(test)]
use iroh::SecretKey;
use iroh::{EndpointAddr, EndpointId, TransportAddr};
use yq_core::discovery::{BEACON_PORT, LanDevice, beacon::probe_unicast_addrs_guarded, txt_id};
use yq_core::pin::PinStore;
use yq_core::protocol::Capabilities;
#[cfg(test)]
use yq_core::protocol::our_features;
use yq_core::transport::controller::{
    AUTHORIZE_WAIT, ConnectError, ControllerSession, DialTarget, PasswordInput,
    connect_controller_observed_within,
};
use yq_core::transport::endpoint::NodeEndpoint;

use crate::auth_store::DirectoryHandle;
use crate::connection_trace::{FailureReason, Route, Stage};
use crate::controller_host::ResolvedTarget;
use crate::gnb_host::{active_gnb_peer_ips, allows_peer, configured_gnb_peer_ips, lease_ip};
use crate::presence_host::LanDiscoveryCache;
use crate::state::{AppState, unix_ms_now};

/// Per-route QUIC and Hello deadline, separate from user authorization.
pub const GNB_DIRECT_DIAL_TIMEOUT: Duration = Duration::from_millis(2_500);

const GNB_ON_DEMAND_PROBE_WINDOW: Duration = Duration::from_millis(350);
// A silent LAN should not consume a full second route budget when the
// alternative socket is already verified. No password or user prompt is cut short.
const LAN_WITH_BACKUP_TIMEOUT: Duration = Duration::from_millis(900);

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
    addr.addrs.retain(|a| matches!(a, TransportAddr::Ip(sock) if sock.port() != 0 && yq_core::transport::is_lan_ip(sock.ip())));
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

/// Cached addresses are candidates for the bounded first dial only.
#[cfg(test)]
pub(crate) async fn resolve_gnb_direct_endpoint_addr(
    state: &AppState,
    lan_cache: &LanDiscoveryCache,
    _short_id: &str,
    directory_addr: &EndpointAddr,
    local_id: Option<&EndpointId>,
) -> Option<EndpointAddr> {
    resolve_overlay(state, lan_cache, directory_addr, local_id)
        .await
        .map(|(addr, _)| addr)
}

#[derive(Clone, Copy)]
struct CachedLease {
    epoch: u64,
    generation: u64,
    ip: Ipv4Addr,
    resolving: Instant,
}

async fn resolve_overlay(
    state: &AppState,
    lan_cache: &LanDiscoveryCache,
    directory_addr: &EndpointAddr,
    local_id: Option<&EndpointId>,
) -> Option<(EndpointAddr, Option<CachedLease>)> {
    let epoch = lan_cache.gnb_epoch();
    let peer_ips = active_gnb_peer_ips(state);
    if peer_ips.is_empty() {
        return None;
    }
    let target_id: EndpointId = directory_addr.id;
    let id_b64 = txt_id(&target_id);
    let resolving = Instant::now();
    let mut gnb_socks = lan_cache.verified_gnb_addrs(&id_b64);
    let (lease, generation) = {
        let s = state.lock();
        let key = target_id.to_string();
        gnb_socks.retain(|sock| {
            matches!(sock.ip().to_canonical(), IpAddr::V4(ip)
            if peer_ips.binary_search(&ip).is_ok() && allows_peer(&s.gnb, &key, ip))
        });
        (lease_ip(&s.gnb, &target_id), s.gnb.generation)
    };
    let lease = lease.filter(|ip| peer_ips.binary_search(ip).is_ok());
    // mDNS may keep advertising the socket from before a restart. Retain
    // explicit directory/ticket candidates, which can be newer than a scan.
    if let Some(ip) = lease {
        let fallback = if gnb_socks.is_empty() {
            lan_cache.get_by_id_b64(&id_b64)
        } else {
            None
        };
        for &sock in directory_addr
            .ip_addrs()
            .chain(fallback.iter().flat_map(|d| &d.addrs))
        {
            if sock.ip().to_canonical() == IpAddr::V4(ip)
                && sock.port() != 0
                && !gnb_socks.contains(&sock)
            {
                gnb_socks.push(sock);
            }
        }
    }
    // Keep the epoch of a cached selection. Explicit candidates are
    // distinguished from fresh, on-demand probes at the point of dial.
    let cached = lease
        .filter(|ip| {
            !gnb_socks.is_empty()
                && !directory_addr
                    .ip_addrs()
                    .any(|a| a.ip().to_canonical() == IpAddr::V4(*ip) && a.port() != 0)
        })
        .map(|ip| CachedLease {
            epoch,
            generation,
            ip,
            resolving,
        });
    if gnb_socks.is_empty()
        && let Some(v4) = lease
    {
        if epoch != lan_cache.gnb_epoch() || !crate::gnb_budget::allow_dial(v4) {
            return None;
        }
        let targets = [v4];
        let binding = CachedLease {
            epoch,
            generation,
            ip: v4,
            resolving,
        };
        gnb_socks = binding
            .discover_ports(
                state,
                lan_cache,
                target_id,
                local_id,
                probe_unicast_addrs_guarded(
                    &targets,
                    BEACON_PORT,
                    GNB_ON_DEMAND_PROBE_WINDOW,
                    local_id,
                    || binding.current(state, lan_cache, &target_id),
                ),
            )
            .await?;
    }

    (!gnb_socks.is_empty() && epoch == lan_cache.gnb_epoch()).then(|| {
        (
            EndpointAddr::from_parts(target_id, gnb_socks.into_iter().map(TransportAddr::Ip)),
            cached,
        )
    })
}

/// A lease binds the peer to an IP. Even an explicit directory or ticket
/// port can be obsolete after a restart. Allow a single signed refresh
/// for those seeds too, but never repeat a just-completed on-demand probe.
#[derive(Clone, Copy)]
struct PortRecovery {
    lease: CachedLease,
    probe: bool,
}

impl PortRecovery {
    fn plan(
        state: &AppState,
        cache: &LanDiscoveryCache,
        seed: &EndpointAddr,
        overlay: &EndpointAddr,
        cached: Option<CachedLease>,
        resolving: Instant,
    ) -> Option<Self> {
        if seed.id != overlay.id || overlay.ip_addrs().next().is_none() {
            return None;
        }
        if let Some(lease) = cached {
            return Some(Self { lease, probe: true });
        }
        let s = state.lock();
        if !should_attempt_gnb_direct(&s.network_route_mode, s.gnb.running) {
            return None;
        }
        let ip = lease_ip(&s.gnb, &overlay.id)?;
        if !overlay
            .ip_addrs()
            .all(|a| a.ip().to_canonical() == IpAddr::V4(ip))
        {
            return None;
        }
        let probe = seed
            .ip_addrs()
            .any(|addr| addr.port() != 0 && overlay.addrs.contains(&TransportAddr::Ip(*addr)));
        Some(Self {
            lease: CachedLease {
                epoch: cache.gnb_epoch(),
                generation: s.gnb.generation,
                ip,
                resolving,
            },
            probe,
        })
    }
}

impl CachedLease {
    /// A lease-only dial has no QUIC socket to try yet. A concurrent signed
    /// scan can supply it even when this dial's own UDP reply is lost.
    async fn discover_ports(
        self,
        state: &AppState,
        cache: &LanDiscoveryCache,
        peer: EndpointId,
        local: Option<&EndpointId>,
        probe: impl Future<Output = Vec<LanDevice>>,
    ) -> Option<Vec<SocketAddr>> {
        if local == Some(&peer) || !self.current(state, cache, &peer) {
            return None;
        }
        let empty = EndpointAddr::new(peer);
        let started = Instant::now();
        tokio::select! {
            biased;
            socket = cache.changed_gnb_socket(self.epoch, self.resolving, self.ip, &empty) => {
                socket?;
            }
            replies = probe => {
                // An unrelated responder can win this poll just as the
                // scanner publishes the selected peer. Treat such a reply
                // like a missed probe and still check the signed cache.
                if let Some(verified) = verified_gnb_addr(peer, &[self.ip], &replies)
                    && (!self.current(state, cache, &peer)
                        || !is_current_gnb_addr(state, &verified)
                        || !cache.upsert_gnb_batch(self.epoch, replies, local, started, unix_ms_now()))
                {
                    return None;
                }
            }
        }
        // Read the newest signed observation even on a probe timeout. A scan
        // started before the dial can have finished while it was in flight.
        let mut sockets = cache.verified_gnb_addrs(&txt_id(&peer));
        sockets.retain(|sock| sock.port() != 0 && sock.ip().to_canonical() == IpAddr::V4(self.ip));
        (!sockets.is_empty()
            && self.current(state, cache, &peer)
            && active_gnb_peer_ips(state).contains(&self.ip))
        .then_some(sockets)
    }

    fn current(&self, state: &AppState, cache: &LanDiscoveryCache, peer: &EndpointId) -> bool {
        let s = state.lock();
        should_attempt_gnb_direct(&s.network_route_mode, s.gnb.running)
            && s.gnb.generation == self.generation
            && lease_ip(&s.gnb, peer) == Some(self.ip)
            && cache.gnb_epoch() == self.epoch
    }

    /// A delayed signed scan can still prove a restarted peer's new port.
    /// This passive observer sends nothing and dies with the original dial.
    async fn follow_scan<T>(
        self,
        state: &AppState,
        cache: &LanDiscoveryCache,
        old: &EndpointAddr,
        connected: &AtomicBool,
        deadline: tokio::time::Instant,
        attempt: impl Future<Output = PortDecision<T>>,
    ) -> PortDecision<T> {
        // A scan may have already replaced the port between reading the
        // cache and polling QUIC. Observe from resolution, not first poll.
        let changed = cache.changed_gnb_socket(self.epoch, self.resolving, self.ip, old);
        tokio::pin!(attempt, changed);
        let (socket, failure) = tokio::select! {
            biased;
            result = &mut attempt => match result {
                // A signed update and the old socket's transport failure
                // may wake the same poll. Check once without waiting. QUIC
                // contact, refusal and success still take precedence.
                PortDecision::Finish(Err(e)) if Self::may_retry(&e, connected.load(Ordering::Relaxed)) => {
                    let socket = tokio::select! {
                        biased;
                        socket = &mut changed => socket,
                        () = std::future::ready(()) => None,
                    };
                    (socket, Some(e))
                }
                other => return other,
            },
            socket = &mut changed => (socket, None),
        };
        if let Some(socket) = socket
            && !connected.load(Ordering::Relaxed)
            && tokio::time::Instant::now() < deadline
            && self.current(state, cache, &old.id)
            && cache.verified_gnb_addrs(&txt_id(&old.id)).contains(&socket)
            && crate::intranet::accepts(state, cache, crate::intranet::Scope::Gnb, old.id, socket)
        {
            return PortDecision::Replace(EndpointAddr::from_parts(
                old.id,
                [TransportAddr::Ip(socket)],
            ));
        }
        match failure {
            Some(e) => PortDecision::Finish(Err(e)),
            None => attempt.await,
        }
    }

    fn may_retry(error: &ConnectError, connected: bool) -> bool {
        !connected && error.is_transient()
    }

    async fn refresh_port(
        self,
        state: &AppState,
        cache: &LanDiscoveryCache,
        old: &EndpointAddr,
        local: EndpointId,
        beacon_port: u16,
    ) -> Option<EndpointAddr> {
        let current = || self.current(state, cache, &old.id);
        if !current() || !is_current_gnb_addr(state, old) || !crate::gnb_budget::allow_dial(self.ip)
        {
            return None;
        }
        let started = Instant::now();
        let replies = probe_unicast_addrs_guarded(
            &[self.ip],
            beacon_port,
            GNB_ON_DEMAND_PROBE_WINDOW,
            Some(&local),
            current,
        )
        .await;
        let fresh = verified_gnb_addr(old.id, &[self.ip], &replies)?;
        let socket = *fresh.ip_addrs().next()?;
        if socket.port() == 0
            || !current()
            || !is_current_gnb_addr(state, &fresh)
            || !cache.upsert_gnb_batch(self.epoch, replies, Some(&local), started, unix_ms_now())
        {
            return None;
        }
        // A peer can return on the same port after a long outage. Its signed
        // reply renews the cache and clears pending misses, but must never
        // trigger a second dial of the same socket.
        (!old.ip_addrs().any(|a| a.port() == socket.port())
            && cache.verified_gnb_addrs(&txt_id(&old.id)).contains(&socket)
            && current())
        .then_some(fresh)
    }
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
    if epoch != lan_cache.gnb_epoch() {
        return None;
    }
    targets.retain(|ip| crate::gnb_budget::allow_dial(*ip));
    if targets.is_empty() {
        return None;
    }
    let started = Instant::now();
    let replies = probe_unicast_addrs_guarded(
        &targets,
        BEACON_PORT,
        GNB_ON_DEMAND_PROBE_WINDOW,
        Some(&local_id),
        || lan_cache.gnb_probe_current(state, epoch),
    )
    .await;
    let verified = verified_gnb_addr(peer, &targets, &replies)?;
    if !is_current_gnb_addr(state, &verified)
        || !lan_cache.upsert_gnb_batch(epoch, replies, Some(&local_id), started, unix_ms_now())
    {
        return None;
    }
    // The cache rejects an older batch if a later probe finished first.
    // That also invalidates this candidate, even when its IP still matches.
    let current = lan_cache.verified_gnb_addrs(&txt_id(&peer));
    if !verified.ip_addrs().all(|sock| current.contains(sock))
        || lan_cache.gnb_epoch() != epoch
        || !is_current_gnb_addr(state, &verified)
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

/// A short ID can locate a new route to the selected peer. A different peer
/// must fail even on first use, before any pin prompt or authorization exchange.
fn checked_lan_fallback_addr(
    expected: EndpointId,
    addr: EndpointAddr,
) -> Result<EndpointAddr, ConnectError> {
    if addr.id != expected {
        return Err(ConnectError::Handshake(
            "目录返回的设备与所选局域网设备身份不一致，已停止连接".into(),
        ));
    }
    Ok(addr)
}

/// Dial a single, already filtered route. A ticket keeps its original token,
/// expiry and permissions on both paths. Interactive authorization has its own
/// timeout and is never retried on another path.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn dial_path(
    node: &NodeEndpoint,
    addr: &EndpointAddr,
    ticket: Option<&yq_core::ticket::Ticket>,
    caps: Capabilities,
    requested_perm: u8,
    pins: Option<(&PinStore, &str)>,
    password: Option<&PasswordInput>,
    features: u64,
    on_authorizing: impl FnOnce() + Send,
) -> Result<ControllerSession, ConnectError> {
    dial_path_within(
        node,
        addr,
        ticket,
        caps,
        requested_perm,
        pins,
        password,
        features,
        GNB_DIRECT_DIAL_TIMEOUT,
        &AtomicBool::new(false),
        on_authorizing,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn dial_path_within(
    node: &NodeEndpoint,
    addr: &EndpointAddr,
    ticket: Option<&yq_core::ticket::Ticket>,
    caps: Capabilities,
    requested_perm: u8,
    pins: Option<(&PinStore, &str)>,
    password: Option<&PasswordInput>,
    features: u64,
    timeout: Duration,
    connected: &AtomicBool,
    on_authorizing: impl FnOnce() + Send,
) -> Result<ControllerSession, ConnectError> {
    let mut ticket = ticket.cloned();
    let target = if let Some(ticket) = &mut ticket {
        ticket.addr = addr.clone();
        DialTarget::Ticket(ticket)
    } else {
        DialTarget::Addr(addr)
    };
    connect_controller_observed_within(
        node,
        target,
        caps,
        requested_perm,
        pins,
        password,
        timeout,
        AUTHORIZE_WAIT,
        || connected.store(true, Ordering::Relaxed),
        on_authorizing,
        features,
    )
    .await
}

enum PortDecision<T> {
    Finish(Result<T, ConnectError>),
    Replace(EndpointAddr),
}

/// Race a *probe* against QUIC, never two authenticated sessions. The
/// original dial retains its whole deadline when no new port is proven.
/// Both futures are polled by this task, so the synchronous QUIC marker
/// always wins over a simultaneous reply, even before Authorizing arrives.
async fn choose_port<T>(
    first: impl Future<Output = Result<T, ConnectError>>,
    connected: &AtomicBool,
    probe: impl Future<Output = Option<EndpointAddr>>,
    deadline: tokio::time::Instant,
) -> PortDecision<T> {
    let contacted = || connected.load(Ordering::Relaxed);
    tokio::pin!(first);
    let mut failure = None;
    tokio::select! {
        biased;
        result = &mut first => match result {
            Err(e) if CachedLease::may_retry(&e, contacted()) => failure = Some(e),
            other => return PortDecision::Finish(other),
        },
        _ = tokio::time::sleep(GNB_ON_DEMAND_PROBE_WINDOW) => {
            if contacted() {
                return PortDecision::Finish(first.await);
            }
        }
    }
    let probe = tokio::time::timeout_at(deadline, probe);
    tokio::pin!(probe);
    let candidate = tokio::select! {
        biased;
        result = &mut first, if failure.is_none() => match result {
            Err(e) if CachedLease::may_retry(&e, contacted()) => {
                failure = Some(e);
                probe.await
            }
            other => return PortDecision::Finish(other),
        },
        reply = &mut probe => reply,
    };
    if let Ok(Some(fresh)) = candidate
        && !contacted()
        && tokio::time::Instant::now() < deadline
    {
        return PortDecision::Replace(fresh);
    }
    PortDecision::Finish(match failure {
        Some(e) => Err(e),
        None => first.await,
    })
}

/// A fresh physical socket, a verified overlay socket, or a current
/// key-bound lease can be tried without waiting for the directory.
pub(crate) fn has_local_route(
    state: &AppState,
    cache: &LanDiscoveryCache,
    peer: EndpointId,
    has_gnb_node: bool,
) -> bool {
    if cache.get_by_id_b64(&txt_id(&peer)).is_some_and(|device| {
        device.addrs.into_iter().any(|sock| {
            crate::intranet::is_physical_peer(state, sock)
                || (has_gnb_node
                    && crate::intranet::accepts(
                        state,
                        cache,
                        crate::intranet::Scope::Gnb,
                        peer,
                        sock,
                    ))
        })
    }) {
        return true;
    }
    let s = state.lock();
    has_gnb_node
        && should_attempt_gnb_direct(&s.network_route_mode, s.gnb.running)
        && lease_ip(&s.gnb, &peer).is_some()
}

pub fn checked_reply(
    short_id: &str,
    reply: yq_core::directory::LookupReply,
) -> Result<Option<EndpointAddr>, ConnectError> {
    let peer = reply
        .public_key
        .trim()
        .parse::<EndpointId>()
        .map_err(|_| ConnectError::Handshake("目录设备公钥无效".into()))?;
    if reply.short_id.trim() != short_id
        || reply
            .endpoint_addr
            .as_ref()
            .is_some_and(|addr| addr.id != peer)
    {
        return Err(ConnectError::Handshake(
            "目录设备 ID、注册公钥与连接身份不一致".into(),
        ));
    }
    Ok(reply.endpoint_addr.filter(|_| reply.online))
}

pub(crate) async fn lookup_peer(
    directory: &DirectoryHandle,
    short_id: &str,
) -> Result<Option<EndpointAddr>, ConnectError> {
    let reply = directory
        .dir
        .lookup(&directory.secret, short_id)
        .await
        .map_err(|e| ConnectError::Transport(e.to_string()))?;
    checked_reply(short_id, reply)
}

/// Refresh addresses for the same identity only. The response is untrusted
/// input to the route filter, never a transport fallback on its own.
async fn refresh_peer(
    peer: EndpointId,
    directory: &DirectoryHandle,
    short_id: &str,
) -> Result<Option<EndpointAddr>, ConnectError> {
    lookup_peer(directory, short_id)
        .await?
        .map(|addr| checked_lan_fallback_addr(peer, addr))
        .transpose()
}

fn unavailable(
    state: &AppState,
    attempted_lan: bool,
    overlay: &str,
    cause: FailureReason,
) -> ConnectError {
    let lan = if attempted_lan {
        "局域网直连失败，请检查对方是否允许远程协助，以及防火墙是否允许 YQdesk 的局域网 UDP 通信"
    } else {
        "未发现同一局域网内的可用地址"
    };
    let s = state.lock();
    let reason = if !allows_gnb(&s.network_route_mode) {
        "当前仅允许局域网直连，跨网请在网络设置中选择 GNB"
    } else if !s.gnb.running && !s.gnb.supported {
        "GNB 未运行，当前平台暂不支持内置 GNB 组网"
    } else if cfg!(target_os = "macos") && !s.gnb.running && !s.gnb.binary_found {
        "缺少 Mac 版 OpenGNB 组件，请使用包含 GNB 的 YQdesk 版本"
    } else if !s.gnb.running && attempted_lan {
        "GNB 未运行，局域网直连无需开启 GNB"
    } else if !s.gnb.running {
        "GNB 未运行，请在两台设备上开启 GNB 并加入同一专网"
    } else {
        overlay
    };
    let cause = if !allows_gnb(&s.network_route_mode) {
        FailureReason::GnbDisabled
    } else if !s.gnb.running {
        FailureReason::GnbNotRunning
    } else {
        cause
    };
    drop(s);
    state.trace_event(Stage::Unavailable, Some(Route::Gnb), Some(cause));
    ConnectError::Transport(format!("{lan}。{reason}"))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn dial_resolved_target(
    state: &AppState,
    cache: &LanDiscoveryCache,
    lan_node: &NodeEndpoint,
    gnb_node: Option<&NodeEndpoint>,
    resolved: &ResolvedTarget,
    target_addr: Option<EndpointAddr>,
    upgrade_addr: Option<EndpointAddr>,
    lan_fallback_sid: Option<String>,
    directory: Option<&DirectoryHandle>,
    caps: Capabilities,
    requested_perm: u8,
    pins: Option<(&PinStore, &str)>,
    password: Option<&PasswordInput>,
    features: u64,
    on_authorizing: impl FnOnce() + Send + Clone,
) -> Result<ControllerSession, ConnectError> {
    let (peer, ticket) = match resolved {
        ResolvedTarget::Directory { peer, .. } => (*peer, None),
        ResolvedTarget::Ticket(t) => (t.addr.id, Some(t)),
        ResolvedTarget::Lan { device, .. } => (
            yq_core::discovery::id_from_txt(&device.id_b64)
                .ok_or_else(|| ConnectError::Handshake("局域网设备身份无效".into()))?,
            None,
        ),
    };
    let mut candidates = ticket
        .map(|t| t.addr.clone())
        .or(target_addr)
        .ok_or_else(|| ConnectError::Transport("连接目标地址缺失".into()))?;
    if candidates.id != peer || upgrade_addr.as_ref().is_some_and(|a| a.id != peer) {
        state.trace_event(
            Stage::Unavailable,
            None,
            Some(FailureReason::IdentityChanged),
        );
        return Err(ConnectError::Handshake(
            "目录或专网返回的设备与所选设备身份不一致，已停止连接".into(),
        ));
    }
    if let Some(probe) = upgrade_addr {
        candidates.addrs.extend(probe.addrs);
    }
    let mut attempted = EndpointAddr::new(peer);
    let mut refresh = lan_fallback_sid
        .as_deref()
        .filter(|s| !s.is_empty())
        .zip(directory);
    let mut probed = false;
    let mut lan_checked = false;
    let mut replaced_lan_port = false;
    let overlay = loop {
        let resolving_lan = Instant::now();
        filter_dial_addrs(state, &mut candidates);
        let mut lan = candidates.clone();
        // Never promote a discovery observation into the persistent seed.
        // The overlay resolver will read it again after the LAN wait.
        if let Some(cached) = cache.get_by_id_b64(&txt_id(&peer)) {
            lan.addrs
                .extend(cached.addrs.into_iter().map(TransportAddr::Ip));
        }
        let ready_overlay = gnb_node.is_some()
            && lan.ip_addrs().any(|a| {
                crate::intranet::accepts(state, cache, crate::intranet::Scope::Gnb, peer, *a)
            });
        lan.addrs.retain(|candidate| matches!(candidate, TransportAddr::Ip(sock)
            if !attempted.addrs.contains(candidate) && crate::intranet::is_physical_peer(state, *sock)));
        if !lan_checked && lan.addrs.is_empty() {
            state.trace_event(
                Stage::Unavailable,
                Some(Route::Lan),
                Some(FailureReason::NoLanAddress),
            );
        }
        lan_checked = true;
        if !lan.addrs.is_empty() {
            state.trace_event(Stage::Candidate, Some(Route::Lan), None);
            let timeout = if ready_overlay && password.is_none() {
                LAN_WITH_BACKUP_TIMEOUT
            } else {
                GNB_DIRECT_DIAL_TIMEOUT
            };
            let connected = AtomicBool::new(false);
            let deadline = tokio::time::Instant::now() + timeout;
            let dial = async |addr: &EndpointAddr| {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    return Err(ConnectError::Timeout);
                }
                dial_path_within(
                    lan_node,
                    addr,
                    ticket,
                    caps.clone(),
                    requested_perm,
                    pins,
                    password,
                    features,
                    remaining,
                    &connected,
                    on_authorizing.clone(),
                )
                .await
            };
            // A service restart can change the port during a dial. Abandon
            // the old socket at most once, before QUIC contact, within the
            // original deadline. Dropping the old future precedes redial.
            let decision = {
                let first = dial(&lan);
                tokio::pin!(first);
                tokio::select! {
                    biased;
                    result = &mut first => PortDecision::Finish(result),
                    socket = cache.changed_lan_socket(resolving_lan, &lan), if !replaced_lan_port => {
                        if !connected.load(Ordering::Relaxed)
                            && !attempted.addrs.contains(&TransportAddr::Ip(socket))
                            && crate::intranet::is_physical_peer(state, socket)
                        {
                            PortDecision::Replace(EndpointAddr::from_parts(peer, [TransportAddr::Ip(socket)]))
                        } else {
                            PortDecision::Finish(first.await)
                        }
                    }
                }
            };
            let result = match decision {
                PortDecision::Finish(result) => result,
                PortDecision::Replace(fresh) => {
                    replaced_lan_port = true;
                    attempted.addrs.extend(fresh.addrs.iter().cloned());
                    dial(&fresh).await
                }
            };
            match result {
                Err(e) if CachedLease::may_retry(&e, connected.load(Ordering::Relaxed)) => {
                    let reason = if matches!(e, ConnectError::Timeout)
                        && timeout == GNB_DIRECT_DIAL_TIMEOUT
                    {
                        FailureReason::Timeout
                    } else {
                        FailureReason::LanFailed
                    };
                    state.trace_event(Stage::Unavailable, Some(Route::Lan), Some(reason));
                    attempted.addrs.extend(lan.addrs);
                }
                result => return result,
            }
        }
        // A lease proves the target IP, not the QUIC port. Probe once
        // before consulting a potentially disconnected directory. The
        // authenticated session is always opened serially, LAN first.
        if let Some(node) = gnb_node
            && (!probed || ready_overlay)
        {
            probed = true;
            let resolving = Instant::now();
            if let Some((mut addr, cached)) =
                resolve_overlay(state, cache, &candidates, Some(&node.endpoint.id())).await
            {
                addr.addrs.retain(|a| matches!(a, TransportAddr::Ip(sock)
                    if crate::intranet::accepts(state, cache, crate::intranet::Scope::Gnb, peer, *sock)));
                if !addr.addrs.is_empty() {
                    let recovery =
                        PortRecovery::plan(state, cache, &candidates, &addr, cached, resolving);
                    break Some((addr, recovery));
                }
            }
        }
        let Some((sid, dir)) = refresh.take() else {
            break None;
        };
        match refresh_peer(peer, dir, sid).await {
            Ok(Some(fresh)) => candidates.addrs.extend(fresh.addrs),
            Err(e) if !e.is_transient() => {
                state.trace_event(
                    Stage::Unavailable,
                    None,
                    Some(FailureReason::IdentityChanged),
                );
                return Err(e);
            }
            Err(_) => {
                state.trace_event(
                    Stage::Unavailable,
                    None,
                    Some(FailureReason::DirectoryUnavailable),
                );
                break None;
            }
            Ok(None) => {
                state.trace_event(Stage::Unavailable, None, Some(FailureReason::PeerOffline));
                break None;
            }
        }
    };
    let attempted_lan = !attempted.addrs.is_empty();
    let Some(gnb_node) = gnb_node else {
        return Err(unavailable(
            state,
            attempted_lan,
            "GNB 连接端点未就绪，请重新连接",
            FailureReason::GnbNotReady,
        ));
    };
    let Some((overlay, recovery)) = overlay else {
        let missing_binding = {
            let s = state.lock();
            s.gnb.mode != "custom_conf" && lease_ip(&s.gnb, &peer).is_none()
        };
        return Err(unavailable(
            state,
            attempted_lan,
            "未找到此设备的有效 GNB 地址，请确认双方已加入同一专网",
            if missing_binding {
                FailureReason::GnbLeaseInvalid
            } else {
                FailureReason::GnbNotReady
            },
        ));
    };
    state.trace_event(Stage::Candidate, Some(Route::Gnb), None);
    let deadline = tokio::time::Instant::now() + GNB_DIRECT_DIAL_TIMEOUT;
    let connected = AtomicBool::new(false);
    let first = dial_path_within(
        gnb_node,
        &overlay,
        ticket,
        caps.clone(),
        requested_perm,
        pins,
        password,
        features,
        GNB_DIRECT_DIAL_TIMEOUT,
        &connected,
        on_authorizing.clone(),
    );
    let attempt = async {
        if let Some(PortRecovery { lease, probe: true }) = recovery {
            choose_port(
                first,
                &connected,
                lease.refresh_port(state, cache, &overlay, gnb_node.endpoint.id(), BEACON_PORT),
                deadline,
            )
            .await
        } else {
            PortDecision::Finish(first.await)
        }
    };
    let decision = if let Some(plan) = recovery {
        plan.lease
            .follow_scan(state, cache, &overlay, &connected, deadline, attempt)
            .await
    } else {
        attempt.await
    };
    let result = match decision {
        PortDecision::Finish(result) => result,
        PortDecision::Replace(fresh) => {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                Err(ConnectError::Timeout)
            } else {
                dial_path_within(
                    gnb_node,
                    &fresh,
                    ticket,
                    caps,
                    requested_perm,
                    pins,
                    password,
                    features,
                    remaining,
                    &connected,
                    on_authorizing,
                )
                .await
            }
        }
    };
    match result {
        Err(e) if e.is_transient() => Err(unavailable(
            state,
            attempted_lan,
            "GNB 连接失败，请检查对端是否在线及专网是否可达",
            FailureReason::GnbFailed,
        )),
        result => result,
    }
}

pub(crate) enum GnbSelection {
    OutsideMesh,
    Unverified,
    Verified,
}

pub(crate) fn is_selected_gnb_peer(
    state: &AppState,
    lan_cache: &LanDiscoveryCache,
    remote_id: &EndpointId,
    selected_remote_ip: IpAddr,
) -> bool {
    matches!(
        gnb_selection(state, lan_cache, remote_id, selected_remote_ip),
        GnbSelection::Verified
    )
}

/// A configured virtual address with an expired or contradictory identity
/// cannot turn into a physical LAN route just because its IP is private.
pub(crate) fn gnb_selection(
    state: &AppState,
    lan_cache: &LanDiscoveryCache,
    remote_id: &EndpointId,
    selected_remote_ip: IpAddr,
) -> GnbSelection {
    let IpAddr::V4(ip) = selected_remote_ip.to_canonical() else {
        return GnbSelection::OutsideMesh;
    };
    let s = state.lock();
    let gnb = &s.gnb;
    if (!gnb.running && !gnb.enabled) || ip.is_unspecified() {
        return GnbSelection::OutsideMesh;
    }
    if gnb.virtual_ip.trim().parse().ok() == Some(ip) {
        return GnbSelection::Unverified;
    }
    let configured = if gnb.lease_peers.is_empty() {
        gnb.peers
            .iter()
            .any(|p| p.virtual_ip.trim().parse::<Ipv4Addr>() == Ok(ip))
    } else {
        gnb.lease_peers
            .iter()
            .any(|p| p.virtual_ip.trim().parse::<Ipv4Addr>() == Ok(ip))
    };
    if !configured {
        return GnbSelection::OutsideMesh;
    }
    if !should_attempt_gnb_direct(&s.network_route_mode, gnb.running) {
        return GnbSelection::Unverified;
    }
    if lease_ip(gnb, remote_id) == Some(ip)
        || (allows_peer(gnb, &remote_id.to_string(), ip)
            && lan_cache
                .verified_gnb_addrs(&txt_id(remote_id))
                .iter()
                .any(|sock| sock.ip().to_canonical() == IpAddr::V4(ip)))
    {
        GnbSelection::Verified
    } else {
        GnbSelection::Unverified
    }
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
    if !should_attempt_gnb_direct(&s.network_route_mode, s.gnb.running) {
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

    #[test]
    fn directory_must_bind_the_requested_id_to_the_same_key_and_endpoint() {
        let peer = SecretKey::generate().public();
        let sid = "123456789";
        let valid = yq_core::directory::LookupReply {
            public_key: peer.to_string(),
            short_id: sid.into(),
            name: "Host".into(),
            endpoint_addr: Some(EndpointAddr::new(peer)),
            online: true,
            last_seen_unix_ms: None,
        };
        assert_eq!(checked_reply(sid, valid.clone()).unwrap().unwrap().id, peer);
        let mut other = valid.clone();
        other.short_id = "987654321".into();
        let mut changed = valid.clone();
        changed.public_key = SecretKey::generate().public().to_string();
        let mut missing = valid;
        missing.public_key.clear();
        for reply in [other, changed, missing] {
            assert!(matches!(
                checked_reply(sid, reply),
                Err(ConnectError::Handshake(_))
            ));
        }
    }

    #[test]
    fn only_the_current_key_bound_lease_defers_a_directory_lookup_on_cache_miss() {
        let peer = SecretKey::generate().public();
        let (state, _) = loopback::mesh(peer, "123456789");
        let cache = LanDiscoveryCache::new();
        assert!(has_local_route(&state, &cache, peer, true));
        assert!(!has_local_route(
            &state,
            &cache,
            SecretKey::generate().public(),
            true
        ));
        assert!(!has_local_route(&state, &cache, peer, false));
        state.update(|s| s.network_route_mode = "standard".into());
        assert!(!has_local_route(&state, &cache, peer, true));
    }

    #[tokio::test]
    async fn signed_restart_supersedes_old_discovery_port_but_keeps_explicit_candidates() {
        let peer = SecretKey::from_bytes(&[85; 32]).public();
        let (state, _) = loopback::mesh(peer, "123456789");
        let cache = LanDiscoveryCache::new();
        let device = |port| {
            let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
            LanDevice {
                id_b64: txt_id(&peer),
                addr,
                addrs: vec![addr],
                name: String::new(),
                platform: String::new(),
                short_id: String::new(),
            }
        };
        let now = Instant::now();
        cache.upsert_batch(vec![device(49001)], None, now, 0);
        assert!(cache.upsert_gnb_batch(cache.gnb_epoch(), vec![device(49002)], None, now, 0));
        let explicit = EndpointAddr::from_parts(peer, [TransportAddr::Ip(device(49003).addr)]);
        let result = resolve_gnb_direct_endpoint_addr(&state, &cache, "", &explicit, None)
            .await
            .unwrap();
        assert_eq!(result.ip_addrs().count(), 2);
        assert!(result.ip_addrs().any(|a| *a == device(49002).addr));
        assert!(result.ip_addrs().any(|a| *a == device(49003).addr));
    }

    #[test]
    fn cached_port_recovery_never_replays_authorization_or_refusals() {
        use yq_core::protocol::RejectReason;
        assert!(CachedLease::may_retry(&ConnectError::Timeout, false));
        assert!(!CachedLease::may_retry(
            &ConnectError::Transport("closed".into()),
            true
        ));
        for error in [
            ConnectError::AuthorizeTimeout,
            ConnectError::Rejected(RejectReason::BadToken),
            ConnectError::PasswordRequired,
            ConnectError::Busy,
            ConnectError::Expired,
            ConnectError::Handshake("cancelled".into()),
        ] {
            assert!(!CachedLease::may_retry(&error, false));
        }
    }

    #[tokio::test]
    async fn lease_only_resolution_uses_a_concurrent_signed_scan_when_its_probe_is_lost() {
        let peer = SecretKey::generate().public();
        let local = SecretKey::generate().public();
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 49002));
        for case in [
            "early",
            "timeout",
            "lan",
            "other_peer",
            "other_ip",
            "new_room",
            "disabled",
            "generation",
        ] {
            let (state, _) = loopback::mesh(peer, "123456789");
            let cache = LanDiscoveryCache::new();
            let lease = CachedLease {
                epoch: cache.gnb_epoch(),
                generation: state.lock().gnb.generation,
                ip: Ipv4Addr::LOCALHOST,
                resolving: Instant::now(),
            };
            let probe = async {
                let mut device = LanDevice {
                    id_b64: txt_id(&peer),
                    addr,
                    addrs: vec![addr],
                    name: String::new(),
                    platform: String::new(),
                    short_id: "123456789".into(),
                };
                match case {
                    "other_peer" => device.id_b64 = txt_id(&SecretKey::generate().public()),
                    "other_ip" => {
                        device.addr = "127.0.0.3:49002".parse().unwrap();
                        device.addrs = vec![device.addr];
                    }
                    "new_room" => cache.invalidate_gnb(),
                    "disabled" => state.update(|s| s.network_route_mode = "standard".into()),
                    "generation" => state.update(|s| s.gnb.generation += 1),
                    _ => {}
                }
                if case == "lan" {
                    cache.upsert_batch(vec![device], Some(&local), Instant::now(), 0);
                } else {
                    assert!(cache.upsert_gnb_batch(
                        cache.gnb_epoch(),
                        vec![device],
                        Some(&local),
                        Instant::now(),
                        0
                    ));
                }
                if case == "early" {
                    // The observer must wake without waiting for the UDP timeout.
                    std::future::pending::<()>().await;
                }
                Vec::new()
            };
            let found = tokio::time::timeout(
                GNB_ON_DEMAND_PROBE_WINDOW,
                lease.discover_ports(&state, &cache, peer, Some(&local), probe),
            )
            .await
            .expect("a signed scan must wake the pending dial");
            assert_eq!(
                found,
                matches!(case, "early" | "timeout").then_some(vec![addr]),
                "{case}"
            );
        }
    }

    #[tokio::test]
    async fn unrelated_probe_reply_cannot_hide_or_replace_a_concurrent_signed_scan() {
        let peer = SecretKey::generate().public();
        let other = SecretKey::generate().public();
        let (state, _) = loopback::mesh(peer, "123456789");
        let cache = LanDiscoveryCache::new();
        let lease = CachedLease {
            epoch: cache.gnb_epoch(),
            generation: state.lock().gnb.generation,
            ip: Ipv4Addr::LOCALHOST,
            resolving: Instant::now(),
        };
        let device = |id, port| {
            let addr = SocketAddr::from((lease.ip, port));
            LanDevice {
                id_b64: txt_id(&id),
                addr,
                addrs: vec![addr],
                name: String::new(),
                platform: String::new(),
                short_id: "123456789".into(),
            }
        };
        for scanned in [false, true] {
            let probe = async {
                if scanned {
                    assert!(cache.upsert_gnb_batch(
                        lease.epoch,
                        vec![device(peer, 49002)],
                        None,
                        Instant::now(),
                        0
                    ));
                }
                vec![device(other, 49003)]
            };
            let found = lease
                .discover_ports(&state, &cache, peer, None, probe)
                .await;
            assert_eq!(found, scanned.then_some(vec![device(peer, 49002).addr]));
            assert!(cache.verified_gnb_addrs(&txt_id(&other)).is_empty());
        }
    }

    #[tokio::test]
    async fn signed_port_change_between_resolution_and_first_poll_is_not_missed() {
        let peer = SecretKey::generate().public();
        let local = SecretKey::generate().public();
        let (state, _) = loopback::mesh(peer, "123456789");
        for explicit in [false, true] {
            let cache = LanDiscoveryCache::new();
            let record = |port| {
                let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
                let device = LanDevice {
                    id_b64: txt_id(&peer),
                    addr,
                    addrs: vec![addr],
                    name: String::new(),
                    platform: String::new(),
                    short_id: "123456789".into(),
                };
                assert!(cache.upsert_gnb_batch(
                    cache.gnb_epoch(),
                    vec![device],
                    Some(&local),
                    Instant::now(),
                    0,
                ));
                addr
            };
            let old = record(49001);
            let seed = if explicit {
                EndpointAddr::from_parts(peer, [TransportAddr::Ip(old)])
            } else {
                EndpointAddr::new(peer)
            };
            let resolving = Instant::now();
            let (overlay, cached) = resolve_overlay(&state, &cache, &seed, Some(&local))
                .await
                .unwrap();
            assert_eq!(overlay.ip_addrs().copied().collect::<Vec<_>>(), [old]);
            let new = record(49002);
            let plan =
                PortRecovery::plan(&state, &cache, &seed, &overlay, cached, resolving).unwrap();
            let decision = plan
                .lease
                .follow_scan(
                    &state,
                    &cache,
                    &overlay,
                    &AtomicBool::new(false),
                    tokio::time::Instant::now() + GNB_DIRECT_DIAL_TIMEOUT,
                    async {
                        tokio::task::yield_now().await;
                        PortDecision::Finish(Err::<(), _>(ConnectError::Timeout))
                    },
                )
                .await;
            assert!(matches!(decision, PortDecision::Replace(fresh)
                if fresh.id == peer && fresh.ip_addrs().copied().eq([new])));
        }
    }

    #[tokio::test]
    async fn simultaneous_signed_scan_only_recovers_an_unanswered_transport_failure() {
        let peer = SecretKey::generate().public();
        let (state, _) = loopback::mesh(peer, "123456789");
        let cache = LanDiscoveryCache::new();
        let lease = CachedLease {
            epoch: cache.gnb_epoch(),
            generation: state.lock().gnb.generation,
            ip: Ipv4Addr::LOCALHOST,
            resolving: Instant::now(),
        };
        let addr = SocketAddr::from((lease.ip, 49002));
        let old = EndpointAddr::from_parts(
            peer,
            [TransportAddr::Ip(SocketAddr::from((lease.ip, 49001)))],
        );
        let deadline = tokio::time::Instant::now() + GNB_DIRECT_DIAL_TIMEOUT;
        let failure = || Err::<(), _>(ConnectError::Transport("unreachable".into()));
        let check = async |connected, deadline, result| {
            lease
                .follow_scan(
                    &state,
                    &cache,
                    &old,
                    &AtomicBool::new(connected),
                    deadline,
                    std::future::ready(PortDecision::Finish(result)),
                )
                .await
        };
        // No queued update must cost no extra wait, even with spare budget.
        let absent = tokio::time::timeout(
            GNB_ON_DEMAND_PROBE_WINDOW,
            check(false, deadline, failure()),
        )
        .await
        .unwrap();
        assert!(matches!(
            absent,
            PortDecision::Finish(Err(ConnectError::Transport(_)))
        ));
        let device = LanDevice {
            id_b64: txt_id(&peer),
            addr,
            addrs: vec![addr],
            name: String::new(),
            platform: String::new(),
            short_id: "123456789".into(),
        };
        assert!(cache.upsert_gnb_batch(lease.epoch, vec![device], None, Instant::now(), 0));
        assert!(matches!(check(false, deadline, failure()).await,
            PortDecision::Replace(fresh) if fresh.id == peer && fresh.ip_addrs().copied().eq([addr])));
        assert!(matches!(
            check(true, deadline, failure()).await,
            PortDecision::Finish(Err(ConnectError::Transport(_)))
        ));
        assert!(matches!(
            check(false, tokio::time::Instant::now(), failure()).await,
            PortDecision::Finish(Err(ConnectError::Transport(_)))
        ));
        assert!(matches!(
            check(false, deadline, Err(ConnectError::Busy)).await,
            PortDecision::Finish(Err(ConnectError::Busy))
        ));
        assert!(matches!(
            check(false, deadline, Ok(())).await,
            PortDecision::Finish(Ok(()))
        ));
    }

    #[tokio::test]
    async fn a_late_scan_must_be_signed_current_and_precede_quic() {
        let peer = SecretKey::generate().public();
        let old = EndpointAddr::from_parts(
            peer,
            [TransportAddr::Ip(SocketAddr::from((
                Ipv4Addr::LOCALHOST,
                49001,
            )))],
        );
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 49002));
        for case in ["lan", "old", "reset", "generation", "connected", "current"] {
            let (state, _) = loopback::mesh(peer, "123456789");
            let cache = LanDiscoveryCache::new();
            let observed = CachedLease {
                epoch: cache.gnb_epoch(),
                generation: state.lock().gnb.generation,
                ip: Ipv4Addr::LOCALHOST,
                resolving: Instant::now(),
            };
            let connected = AtomicBool::new(false);
            let deadline = tokio::time::Instant::now() + GNB_DIRECT_DIAL_TIMEOUT;
            let attempt = async {
                let devices = vec![LanDevice {
                    id_b64: txt_id(&peer),
                    addr,
                    addrs: vec![addr],
                    name: String::new(),
                    platform: String::new(),
                    short_id: String::new(),
                }];
                if case == "reset" {
                    cache.invalidate_gnb();
                }
                if case == "generation" {
                    state.update(|s| s.gnb.generation += 1);
                }
                if case == "connected" {
                    connected.store(true, Ordering::Relaxed);
                }
                let now = Instant::now();
                if case == "lan" {
                    cache.upsert_batch(devices, None, now, 0);
                } else {
                    let seen = if case == "old" {
                        now - Duration::from_secs(1)
                    } else {
                        now
                    };
                    assert!(cache.upsert_gnb_batch(cache.gnb_epoch(), devices, None, seen, 0));
                }
                tokio::task::yield_now().await;
                PortDecision::Finish(Ok(()))
            };
            let decision = observed
                .follow_scan(&state, &cache, &old, &connected, deadline, attempt)
                .await;
            if case == "current" {
                assert!(
                    matches!(decision, PortDecision::Replace(fresh) if fresh.ip_addrs().next() == Some(&addr))
                );
            } else {
                assert!(matches!(decision, PortDecision::Finish(Ok(()))), "{case}");
            }
        }
    }

    #[tokio::test]
    async fn a_silent_port_probe_does_not_cancel_a_slow_cached_handshake() {
        let connected = AtomicBool::new(false);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let first = async {
            rx.await.unwrap();
            Ok(42)
        };
        let probe = async {
            tx.send(()).unwrap();
            None
        };
        let deadline = tokio::time::Instant::now() + GNB_DIRECT_DIAL_TIMEOUT;
        let result = choose_port(first, &connected, probe, deadline).await;
        assert!(matches!(result, PortDecision::Finish(Ok(42))));
    }

    #[tokio::test]
    async fn a_changed_port_during_hello_cannot_repeat_the_authorization() {
        let connected = AtomicBool::new(false);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let first = async {
            rx.await.unwrap();
            connected.store(true, Ordering::Relaxed);
            tokio::task::yield_now().await;
            Err::<(), _>(ConnectError::Transport(
                "lost during a password challenge".into(),
            ))
        };
        let probe = async {
            tx.send(()).unwrap();
            while !connected.load(Ordering::Relaxed) {
                tokio::task::yield_now().await;
            }
            Some(EndpointAddr::new(SecretKey::generate().public()))
        };
        let deadline = tokio::time::Instant::now() + GNB_DIRECT_DIAL_TIMEOUT;
        let result = choose_port(first, &connected, probe, deadline).await;
        assert!(matches!(
            result,
            PortDecision::Finish(Err(ConnectError::Transport(_)))
        ));
    }

    #[tokio::test]
    async fn only_an_unanswered_dial_can_yield_to_a_verified_port() {
        let connected = AtomicBool::new(false);
        let fresh = EndpointAddr::new(SecretKey::generate().public());
        let deadline = tokio::time::Instant::now() + GNB_DIRECT_DIAL_TIMEOUT;
        let result = choose_port::<()>(
            std::future::pending(),
            &connected,
            std::future::ready(Some(fresh.clone())),
            deadline,
        )
        .await;
        assert!(matches!(result, PortDecision::Replace(addr) if addr == fresh));

        let result = choose_port::<()>(
            std::future::ready(Err(ConnectError::Transport("lost".into()))),
            &connected,
            std::future::ready(Some(fresh.clone())),
            deadline,
        )
        .await;
        assert!(matches!(result, PortDecision::Replace(addr) if addr == fresh));

        let result = choose_port::<()>(
            std::future::ready(Err(ConnectError::Busy)),
            &connected,
            async { panic!("a refusal must not start a new probe") },
            deadline,
        )
        .await;
        assert!(matches!(
            result,
            PortDecision::Finish(Err(ConnectError::Busy))
        ));
    }

    #[tokio::test]
    async fn explicit_stale_port_can_recover_with_one_signed_probe_and_no_scanner() {
        use tokio::sync::watch;
        use yq_core::discovery::{BeaconIdentity, bind_beacon_responder};

        let key = SecretKey::generate();
        let peer = key.public();
        let local = SecretKey::generate().public();
        let (state, _) = loopback::mesh(peer, "123456789");
        let cache = LanDiscoveryCache::new();
        let address = |port| SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let seed = EndpointAddr::from_parts(peer, [TransportAddr::Ip(address(49001))]);
        let (old, cached) = resolve_overlay(&state, &cache, &seed, Some(&local))
            .await
            .unwrap();
        assert!(cached.is_none());
        let plan = PortRecovery::plan(&state, &cache, &seed, &old, cached, Instant::now()).unwrap();
        assert!(plan.probe);
        let (_identity, rx) = watch::channel(Some(BeaconIdentity {
            quic_port: 49002,
            name: "Restarted".into(),
            platform: "macos".into(),
            short_id: "123456789".into(),
        }));
        let (stop, shutdown) = watch::channel(false);
        let (beacon, task) =
            bind_beacon_responder("127.0.0.1:0".parse().unwrap(), key, rx, shutdown)
                .await
                .unwrap();
        let connected = AtomicBool::new(false);
        let deadline = tokio::time::Instant::now() + GNB_DIRECT_DIAL_TIMEOUT;
        let decision = tokio::time::timeout_at(
            deadline,
            choose_port::<()>(
                std::future::pending(),
                &connected,
                plan.lease
                    .refresh_port(&state, &cache, &old, local, beacon.port()),
                deadline,
            ),
        )
        .await
        .expect("the new port must be verified within the original dial budget");
        stop.send(true).unwrap();
        task.await.unwrap();
        let PortDecision::Replace(replacement) = decision else {
            panic!("the signed port change must supersede the silent explicit socket");
        };
        assert_eq!(replacement.id, peer);
        assert_eq!(
            replacement.ip_addrs().copied().collect::<Vec<_>>(),
            vec![address(49002)]
        );
        assert_eq!(
            cache.verified_gnb_addrs(&txt_id(&peer)),
            vec![address(49002)]
        );
    }

    #[test]
    fn freshly_probed_or_unbound_sockets_do_not_trigger_another_probe() {
        let peer = SecretKey::generate().public();
        let (state, _) = loopback::mesh(peer, "123456789");
        let cache = LanDiscoveryCache::new();
        let socket = SocketAddr::from((Ipv4Addr::LOCALHOST, 49001));
        let overlay = EndpointAddr::from_parts(peer, [TransportAddr::Ip(socket)]);
        let empty = EndpointAddr::new(peer);
        let plan = |seed: &EndpointAddr| {
            PortRecovery::plan(&state, &cache, seed, &overlay, None, Instant::now())
        };
        assert!(!plan(&empty).unwrap().probe);
        assert!(plan(&EndpointAddr::new(SecretKey::generate().public())).is_none());
        state.update(|s| s.network_route_mode = "standard".into());
        assert!(plan(&overlay).is_none());
        state.update(|s| {
            s.network_route_mode = "gnb_first".into();
            s.gnb.lease_peers = Default::default();
        });
        assert!(plan(&overlay).is_none());
    }

    #[tokio::test]
    async fn cached_lease_refresh_requires_a_signed_new_port_in_the_same_room() {
        use tokio::sync::watch;
        use yq_core::discovery::{BeaconIdentity, bind_beacon_responder};

        let key = SecretKey::generate();
        let peer = key.public();
        let local = SecretKey::generate().public();
        let (state, _) = loopback::mesh(peer, "123456789");
        let cache = LanDiscoveryCache::new();
        let stale = SocketAddr::from((Ipv4Addr::LOCALHOST, 49001));
        cache.upsert_batch(
            vec![LanDevice {
                id_b64: txt_id(&peer),
                addr: stale,
                addrs: vec![stale],
                name: String::new(),
                platform: String::new(),
                short_id: String::new(),
            }],
            Some(&local),
            Instant::now(),
            0,
        );
        let seed = EndpointAddr::new(peer);
        let (old, lease) = resolve_overlay(&state, &cache, &seed, Some(&local))
            .await
            .unwrap();
        assert!(
            resolve_overlay(&state, &cache, &old, Some(&local))
                .await
                .unwrap()
                .1
                .is_none()
        );
        let (_identity, rx) = watch::channel(Some(BeaconIdentity {
            quic_port: 49002,
            name: "Restarted".into(),
            platform: "windows".into(),
            short_id: "123456789".into(),
        }));
        let (stop, shutdown) = watch::channel(false);
        let (beacon, task) =
            bind_beacon_responder("127.0.0.1:0".parse().unwrap(), key, rx, shutdown)
                .await
                .unwrap();
        let fresh = lease
            .unwrap()
            .refresh_port(&state, &cache, &old, local, beacon.port())
            .await
            .unwrap();
        assert_eq!(fresh.id, peer);
        assert_eq!(
            fresh.ip_addrs().copied().collect::<Vec<_>>(),
            vec![SocketAddr::from((Ipv4Addr::LOCALHOST, 49002))]
        );
        let current = || CachedLease {
            epoch: cache.gnb_epoch(),
            generation: state.lock().gnb.generation,
            ip: Ipv4Addr::LOCALHOST,
            resolving: Instant::now(),
        };
        let expected = vec![SocketAddr::from((Ipv4Addr::LOCALHOST, 49002))];
        assert_eq!(cache.verified_gnb_addrs(&txt_id(&peer)), expected);
        // The candidate is known, but its previous proof has expired.
        cache.invalidate_gnb();
        assert!(cache.verified_gnb_addrs(&txt_id(&peer)).is_empty());
        assert!(
            current()
                .refresh_port(&state, &cache, &fresh, local, beacon.port())
                .await
                .is_none()
        );
        assert_eq!(cache.verified_gnb_addrs(&txt_id(&peer)), expected);
        let previous = current();
        cache.invalidate_gnb();
        assert!(
            previous
                .refresh_port(&state, &cache, &old, local, beacon.port())
                .await
                .is_none()
        );
        state.update(|s| s.gnb.lease_peers = Default::default());
        assert!(
            current()
                .refresh_port(&state, &cache, &old, local, beacon.port())
                .await
                .is_none()
        );
        stop.send(true).unwrap();
        task.await.unwrap();
    }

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
        let res = match dial_path(
            &gnb_node,
            &gnb_addr,
            None,
            caps,
            permission::VIEW,
            None,
            None,
            our_features(),
            || {},
        )
        .await
        {
            Err(err) if err.is_transient() => {
                fb_flag.store(true, Ordering::Release);
                Err(ConnectError::Busy)
            }
            result => result,
        };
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
        // Exercise legacy relay transport independently of application policy.
        let outcome = match dial_path(
            &net.direct,
            &stale_lan_addr,
            None,
            loopback::caps(),
            permission::VIEW,
            None,
            None,
            our_features(),
            || {},
        )
        .await
        {
            Err(err) if err.is_transient() => {
                let fresh = refresh_peer(stale_lan_addr.id, &net.handle, &net.short_id)
                    .await
                    .unwrap()
                    .unwrap();
                dial_path(
                    &net.relay,
                    &fresh,
                    None,
                    loopback::caps(),
                    permission::VIEW,
                    None,
                    None,
                    our_features(),
                    || {},
                )
                .await
            }
            result => result,
        };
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
        assert_eq!(addr.relay_urls().count(), 0);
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
