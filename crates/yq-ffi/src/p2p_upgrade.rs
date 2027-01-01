//! Non-blocking background relay-to-P2P direct path upgrade scheduler.
//!
//! When an active session is carried over a relay (`PathKind::Relay`),
//! [`RelayP2pUpgrader`] periodically nudges `iroh::Endpoint::network_change`
//! along an `8 s -> 15 s -> 30 s` backoff schedule (up to 12 attempts per relay
//! episode) so the endpoint re-probes STUN/local interfaces and seamlessly
//! promotes the live session to a direct UDP path without tearing down media.
//! As soon as the path becomes direct, the episode counter resets so any future
//! fallback back to relay starts fresh at `8 s`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use iroh::{Endpoint, EndpointAddr, EndpointId};
use tokio::sync::{mpsc, oneshot};
use yq_core::transport::{RouteKind, SelectedRoute};

use crate::controller_host::ResolvedTarget;
use crate::presence_host::LanDiscoveryCache;
use crate::state::{AppState, AppStateSnapshot};

// Long enough for a 350 ms beacon and multiple stats ticks, shorter than any
// probe interval. Busy sessions must get a fresh reply after a long delay.
const PROBE_VALID_NS: u64 = 5_000_000_000;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum UpgradeDecision {
    Unavailable,
    Ready,
    Reconnect,
}

/// The supervisor may wait for backoff, directory lookup or a pin decision
/// after the old session closes. Keep the original proof lifetime across all
/// of those waits, including a second dial after a pin confirmation.
pub(crate) struct GnbRedial {
    addr: EndpointAddr,
    generation: u64,
    probed_at_ns: u64,
}

impl GnbRedial {
    pub(crate) fn current_addr(
        &self,
        state: &AppState,
        peer: EndpointId,
        now_ns: u64,
    ) -> Option<EndpointAddr> {
        if self.addr.id != peer
            || now_ns.saturating_sub(self.probed_at_ns) > PROBE_VALID_NS
            || !crate::gnb_dial::is_current_gnb_addr(state, &self.addr)
        {
            return None;
        }
        let g = state.lock();
        (self.generation == g.gnb.generation
            && crate::gnb_dial::should_attempt_gnb_direct(&g.network_route_mode, g.gnb.running))
        .then(|| self.addr.clone())
    }
}

fn session_busy(snapshot: &AppStateSnapshot, privacy_pending: bool) -> bool {
    let session = &snapshot.session;
    privacy_pending
        || session.privacy_mode
        || snapshot
            .port_forwards
            .iter()
            .any(|rule| rule.active_conns > 0)
        || matches!(session.terminal.phase.as_str(), "open" | "opening")
        || session
            .file_transfer
            .transfers
            .iter()
            .any(|t| matches!(t.state.as_str(), "transferring" | "waiting"))
}

/// Maximum background P2P upgrade probes per uninterrupted relay episode.
pub const MAX_P2P_UPGRADE_ATTEMPTS: u32 = 12;

/// Pure backoff schedule (`8 s -> 15 s -> 30 s` capped).
pub const fn next_p2p_probe_delay(attempt: u32) -> Duration {
    match attempt {
        0 => Duration::from_secs(8),
        1 => Duration::from_secs(15),
        _ => Duration::from_secs(30),
    }
}

/// Per-tick route and GNB address telemetry projected onto [`crate::state::SessionSnapshot`].
pub(crate) struct RouteTickInfo {
    pub(super) kind: RouteKind,
    gnb_upgrade_ready: bool,
    local_gnb_ip: String,
    peer_gnb_ip: String,
}

impl RouteTickInfo {
    /// Commit under the state lock. A concurrent mesh reset must not be
    /// undone by a telemetry sample taken in the previous room.
    pub(crate) fn apply_to(self, state: &mut AppStateSnapshot, sampled_generation: u64) {
        let current = state.gnb.generation == sampled_generation && state.gnb.running;
        let kind = if !current && self.kind == RouteKind::Gnb {
            RouteKind::Unknown
        } else {
            self.kind
        };
        let session = &mut state.session;
        session.hud_path_kind = kind.as_str().to_owned();
        session.hud_relay = kind.is_relay();
        session.hud_gnb_upgrade_ready = current && kind.is_relay() && self.gnb_upgrade_ready;
        if current {
            session.hud_peer_gnb_ip = self.peer_gnb_ip;
            session.hud_local_gnb_ip = self.local_gnb_ip;
        } else {
            session.hud_peer_gnb_ip.clear();
            session.hud_local_gnb_ip.clear();
        }
    }
}

/// Use the same peer-bound check for an interactive switch and for HUD ticks.
pub(crate) fn session_route(
    selected: SelectedRoute,
    state: &AppState,
    lan_cache: &LanDiscoveryCache,
    peer: &EndpointId,
) -> RouteKind {
    use crate::gnb_dial::{GnbSelection, gnb_selection};
    if matches!(selected.kind, RouteKind::Lan | RouteKind::P2p)
        && let Some(ip) = selected.remote_ip
    {
        match gnb_selection(state, lan_cache, peer, ip) {
            GnbSelection::Verified => RouteKind::Gnb,
            GnbSelection::Unverified => RouteKind::Unknown,
            GnbSelection::OutsideMesh => selected.kind,
        }
    } else {
        selected.kind
    }
}

/// Stateful non-blocking scheduler driven by the controller session stats tick.
///
/// Supports two-stage Relay -> P2P / GNB hot-upgrade:
/// 1. Stage 1 (zero-disruption): nudges `endpoint.network_change()` along
///    `8 s -> 15 s -> 30 s` and, when GNB is permitted, runs a non-blocking
///    `350 ms` UDP `48710` unicast probe against the peer's virtual IP.
/// 2. Stage 2 (verified one-shot hot-swap): if still on Relay after at least
///    one Stage-1 cycle, the GNB probe verified the peer address reachable,
///    there is no protected activity, and no outstanding automatic switch,
///    authorizes a single prompt-free reconnect inside `RESUME_GRACE`.
#[derive(Default)]
pub(crate) struct RelayP2pUpgrader {
    relay_since_ns: Option<u64>,
    last_probe_ns: u64,
    attempts: u32,
    in_flight: Arc<AtomicBool>,
    route: RouteKind,
    probe_generation: Option<u64>,
    probe: Option<oneshot::Receiver<Option<EndpointAddr>>>,
    verified: Option<EndpointAddr>,
    redial: Option<mpsc::Sender<GnbRedial>>,
    route_generation: Option<u64>,
    swapped_in: Option<u64>,
}

impl RelayP2pUpgrader {
    pub fn new(
        target: &ResolvedTarget,
        has_direct_node: bool,
        lan_fallback_sid: Option<&str>,
        redial: mpsc::Sender<GnbRedial>,
    ) -> Self {
        // Only close a working relay when a bounded direct attempt can fall
        // back to the same peer through the directory.
        let supports_upgrade = has_direct_node
            && match target {
                ResolvedTarget::Directory { .. } => true,
                ResolvedTarget::Lan { .. } => lan_fallback_sid.is_some_and(|sid| !sid.is_empty()),
                ResolvedTarget::Ticket(_) => false,
            };
        Self {
            redial: supports_upgrade.then_some(redial),
            ..Self::default()
        }
    }

    fn invalidate_probe(&mut self) {
        // A late reply can only reach the receiver of the original attempt.
        self.probe_generation = None;
        self.probe = None;
        self.verified = None;
    }

    fn begin_probe(&mut self, generation: u64) -> oneshot::Sender<Option<EndpointAddr>> {
        self.invalidate_probe();
        let (tx, rx) = oneshot::channel();
        self.probe_generation = Some(generation);
        self.probe = Some(rx);
        tx
    }

    pub fn reset_path(&mut self) {
        self.route = RouteKind::Unknown;
        self.relay_since_ns = None;
        self.last_probe_ns = 0;
        self.attempts = 0;
        self.invalidate_probe();
    }

    fn observe_route(&mut self, route: RouteKind, generation: u64) {
        if self.route != route || self.route_generation != Some(generation) {
            self.reset_path();
            self.route = route;
            self.route_generation = Some(generation);
        }
        // A failed switch may land on the same relay. Keep it manual-only
        // until GNB actually carries a session or a different mesh starts.
        if route == RouteKind::Gnb {
            self.swapped_in = None;
        }
    }

    /// Pure decision helper returning `true` when a background P2P upgrade
    /// probe should be fired at `now_ns`.
    pub fn poll_should_probe(&mut self, is_relay: bool, now_ns: u64) -> bool {
        if !is_relay {
            self.reset_path();
            return false;
        }
        if self.attempts >= MAX_P2P_UPGRADE_ATTEMPTS {
            return false;
        }
        let anchor = match self.relay_since_ns {
            Some(_) if self.attempts > 0 => self.last_probe_ns,
            Some(since) => since,
            None => {
                self.relay_since_ns = Some(now_ns);
                return false;
            }
        };
        let delay_ns = next_p2p_probe_delay(self.attempts).as_nanos() as u64;
        if now_ns.saturating_sub(anchor) < delay_ns {
            return false;
        }
        self.attempts += 1;
        self.last_probe_ns = now_ns;
        self.invalidate_probe();
        true
    }

    /// Both HUD clicks and automatic reconnects must hand a fresh address
    /// to the supervisor before the live relay can be closed.
    pub(crate) fn evaluate_gnb_hot_swap(
        &mut self,
        peer: EndpointId,
        route: RouteKind,
        state: &AppState,
        privacy_pending: bool,
        manual: bool,
        now_ns: u64,
    ) -> UpgradeDecision {
        let allowed = {
            let g = state.lock();
            self.probe_generation == Some(g.gnb.generation)
                && crate::gnb_dial::should_attempt_gnb_direct(&g.network_route_mode, g.gnb.running)
        };
        if !allowed
            || !route.is_relay()
            || route != self.route
            || now_ns.saturating_sub(self.last_probe_ns) > PROBE_VALID_NS
        {
            self.invalidate_probe();
            return UpgradeDecision::Unavailable;
        }

        if let Some(probe) = self.probe.as_mut() {
            match probe.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => return UpgradeDecision::Unavailable,
                result => {
                    self.probe = None;
                    self.verified = result.ok().flatten();
                }
            }
        }
        let (Some(addr), Some(redial)) = (&self.verified, &self.redial) else {
            return UpgradeDecision::Unavailable;
        };
        if addr.id != peer
            || !crate::gnb_dial::is_current_gnb_addr(state, addr)
            || redial.is_closed()
        {
            self.invalidate_probe();
            return UpgradeDecision::Unavailable;
        }
        // A room change can reuse the same IP while the probe is completing.
        // Keep the final generation check and the nonblocking handoff together.
        let g = state.lock();
        if self.probe_generation != Some(g.gnb.generation) {
            self.invalidate_probe();
            return UpgradeDecision::Unavailable;
        }
        if session_busy(&g, privacy_pending) {
            return UpgradeDecision::Unavailable;
        }
        if !manual && (self.attempts < 2 || self.swapped_in == Some(g.gnb.generation)) {
            return UpgradeDecision::Ready;
        }
        let request = GnbRedial {
            addr: addr.clone(),
            generation: g.gnb.generation,
            probed_at_ns: self.last_probe_ns,
        };
        if redial.try_send(request).is_err() {
            return UpgradeDecision::Unavailable;
        }
        self.swapped_in = Some(g.gnb.generation);
        self.invalidate_probe();
        UpgradeDecision::Reconnect
    }

    /// Convenience driver for `controller_host`'s stats ticker: evaluates live
    /// `RouteKind`, drives Stage-1/Stage-2 upgrade, resolves HUD GNB IPs, and
    /// triggers one-shot silent `close_for_upgrade()` when authorized.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn tick_controller_route(
        &mut self,
        endpoint: &Endpoint,
        session: &yq_core::transport::controller::ControllerSession,
        selected: SelectedRoute,
        target_short_id: Option<&str>,
        lan_cache: &Arc<LanDiscoveryCache>,
        state: &Arc<crate::state::AppState>,
        privacy_pending: bool,
        now_ns: u64,
    ) -> RouteTickInfo {
        let peer = session.remote_id();
        let route_kind = session_route(selected, state, lan_cache, &peer);
        let is_relay = route_kind.is_relay();
        self.observe_route(route_kind, state.lock().gnb.generation);
        if self.poll_should_probe(is_relay, now_ns) {
            self.spawn_network_change(endpoint);
            let generation = {
                let g = state.lock();
                crate::gnb_dial::should_attempt_gnb_direct(&g.network_route_mode, g.gnb.running)
                    .then_some(g.gnb.generation)
            };
            if let Some(generation) = generation
                && self.redial.is_some()
            {
                let tx = self.begin_probe(generation);
                let state = Arc::clone(state);
                let cache = Arc::clone(lan_cache);
                let sid = target_short_id.unwrap_or_default().to_owned();
                let local = endpoint.id();
                tokio::spawn(async move {
                    let result =
                        crate::gnb_dial::probe_gnb_upgrade(&state, &cache, &sid, peer, local).await;
                    let _ = tx.send(result);
                });
            }
        }
        let decision =
            self.evaluate_gnb_hot_swap(peer, route_kind, state, privacy_pending, false, now_ns);
        if decision == UpgradeDecision::Reconnect {
            tracing::info!("中继会话已验证对端 GNB 地址，尝试切换至 GNB 内网");
            state.update(|s| {
                s.session.notice = "正在切换至 GNB 内网…".to_owned();
            });
            session.close_for_upgrade();
        }
        let (local_gnb_ip, peer_gnb_ip) = crate::gnb_dial::resolve_session_gnb_ips(
            state,
            lan_cache,
            &peer,
            target_short_id.unwrap_or(""),
            selected.remote_ip,
        );
        RouteTickInfo {
            kind: route_kind,
            gnb_upgrade_ready: decision == UpgradeDecision::Ready,
            local_gnb_ip,
            peer_gnb_ip,
        }
    }

    fn spawn_network_change(&self, endpoint: &Endpoint) {
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let ep = endpoint.clone();
        let in_flight = Arc::clone(&self.in_flight);
        let attempt = self.attempts;
        tokio::spawn(async move {
            tracing::debug!(
                attempt,
                "中继会话后台触发 P2P 直连路径重探 (endpoint.network_change)"
            );
            ep.network_change().await;
            in_flight.store(false, Ordering::Release);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEC: u64 = 1_000_000_000;

    #[test]
    fn reassigned_overlay_is_neither_verified_gnb_nor_physical_lan() {
        let peer = iroh::SecretKey::from_bytes(&[17; 32]).public();
        let other = iroh::SecretKey::from_bytes(&[18; 32]).public();
        let (state, _) = crate::gnb_dial::loopback::mesh(peer, "123456789");
        let cache = LanDiscoveryCache::new();
        let route = |ip: &str, id| {
            session_route(
                SelectedRoute {
                    kind: RouteKind::Lan,
                    remote_ip: Some(ip.parse().unwrap()),
                },
                &state,
                &cache,
                id,
            )
        };
        assert_eq!(route("127.0.0.1", &peer), RouteKind::Gnb);
        assert_eq!(route("::ffff:127.0.0.1", &other), RouteKind::Unknown);
        assert_eq!(route("192.168.1.2", &other), RouteKind::Lan);
        state.update(|s| s.network_route_mode = "standard".to_owned());
        assert_eq!(route("127.0.0.1", &peer), RouteKind::Unknown);
        assert_eq!(route("192.168.1.2", &peer), RouteKind::Lan);
    }

    #[test]
    fn stale_tick_cannot_republish_an_old_mesh_after_a_room_reset() {
        let state = AppState::default();
        state.update(|s| {
            s.gnb.running = true;
            s.gnb.generation = 2;
            for kind in [RouteKind::Gnb, RouteKind::SelfRelay] {
                RouteTickInfo {
                    kind,
                    gnb_upgrade_ready: kind.is_relay(),
                    local_gnb_ip: "10.199.1.7".into(),
                    peer_gnb_ip: "10.199.1.8".into(),
                }
                .apply_to(s, 1);
                let expected = if kind.is_relay() {
                    "self_relay"
                } else {
                    "unknown"
                };
                assert_eq!(s.session.hud_path_kind, expected);
                assert_eq!(s.session.hud_relay, kind.is_relay());
                assert!(!s.session.hud_gnb_upgrade_ready);
                assert!(s.session.hud_peer_gnb_ip.is_empty());
                assert!(s.session.hud_local_gnb_ip.is_empty());
            }
        });
    }

    #[test]
    fn schedules_8s_15s_30s_backoff_caps_at_max_and_resets_on_direct() {
        let mut up = RelayP2pUpgrader::default();

        // Direct path: never probes.
        assert!(!up.poll_should_probe(false, 0));
        assert!(!up.poll_should_probe(false, 100 * SEC));

        // Relay starts at t=10s.
        assert!(!up.poll_should_probe(true, 10 * SEC));
        assert!(!up.poll_should_probe(true, 17 * SEC));
        // Attempt 1 fires at +8s (t=18s).
        assert!(up.poll_should_probe(true, 18 * SEC));
        // Attempt 2 waits +15s (t=33s).
        assert!(!up.poll_should_probe(true, 32 * SEC));
        assert!(up.poll_should_probe(true, 33 * SEC));
        // Attempt 3 waits +30s (t=63s).
        assert!(!up.poll_should_probe(true, 62 * SEC));
        assert!(up.poll_should_probe(true, 63 * SEC));

        // Exhaust remaining attempts up to MAX_P2P_UPGRADE_ATTEMPTS.
        let mut t = 63 * SEC;
        let mut fired = 3;
        for _ in 0..20 {
            t += 30 * SEC;
            if up.poll_should_probe(true, t) {
                fired += 1;
            }
        }
        assert_eq!(fired, MAX_P2P_UPGRADE_ATTEMPTS);

        // Switching to Direct resets the episode so a later relay starts at 8s again.
        assert!(!up.poll_should_probe(false, t + SEC));
        assert!(!up.poll_should_probe(true, t + 2 * SEC));
        assert!(up.poll_should_probe(true, t + 10 * SEC));
    }

    fn fixture() -> (
        RelayP2pUpgrader,
        mpsc::Receiver<GnbRedial>,
        AppState,
        EndpointAddr,
    ) {
        let peer = iroh::SecretKey::from_bytes(&[53; 32]).public();
        let addr = EndpointAddr::from_parts(
            peer,
            [iroh::TransportAddr::Ip("10.199.1.8:9999".parse().unwrap())],
        );
        let state = AppState::default();
        state.update(|s| {
            s.gnb.running = true;
            s.gnb.peers.push(crate::state::GnbPeerSnapshot {
                virtual_ip: "10.199.1.8".into(),
                ..Default::default()
            });
        });
        let (tx, rx) = mpsc::channel(1);
        let mut up = RelayP2pUpgrader::new(
            &ResolvedTarget::Directory {
                peer,
                short_id: "123456789".into(),
                code: None,
            },
            true,
            None,
            tx,
        );
        up.route = RouteKind::SelfRelay;
        assert!(!up.poll_should_probe(true, 0));
        assert!(up.poll_should_probe(true, 8 * SEC));
        (up, rx, state, addr)
    }

    fn complete_probe(up: &mut RelayP2pUpgrader, addr: &EndpointAddr) {
        up.begin_probe(0).send(Some(addr.clone())).unwrap();
    }

    #[test]
    fn queued_redial_cannot_outlive_the_probe_room_peer_or_route_policy() {
        let (mut up, mut rx, state, addr) = fixture();
        complete_probe(&mut up, &addr);
        assert_eq!(
            up.evaluate_gnb_hot_swap(addr.id, up.route, &state, false, true, 12 * SEC),
            UpgradeDecision::Reconnect
        );
        let request = rx.try_recv().unwrap();
        let cutoff = 8 * SEC + PROBE_VALID_NS;
        assert_eq!(
            request.current_addr(&state, addr.id, cutoff),
            Some(addr.clone())
        );
        assert!(request.current_addr(&state, addr.id, cutoff + 1).is_none());
        let other = iroh::SecretKey::from([91; 32]).public();
        assert!(request.current_addr(&state, other, cutoff).is_none());
        state.update(|s| s.network_route_mode = "standard".into());
        assert!(request.current_addr(&state, addr.id, cutoff).is_none());
        state.update(|s| {
            s.network_route_mode = "auto".into();
            s.gnb.generation += 1;
        });
        assert!(request.current_addr(&state, addr.id, cutoff).is_none());
    }

    #[test]
    fn failed_upgrade_stays_on_relay_but_a_later_gnb_loss_can_recover_again() {
        use UpgradeDecision::*;
        let (mut up, mut rx, state, addr) = fixture();
        let probe_again = |up: &mut RelayP2pUpgrader, at| {
            assert!(up.poll_should_probe(true, at));
            complete_probe(up, &addr);
            up.evaluate_gnb_hot_swap(addr.id, up.route, &state, false, false, at + SEC)
        };
        assert_eq!(probe_again(&mut up, 23 * SEC), Reconnect);
        assert_eq!(rx.try_recv().unwrap().addr, addr);

        // Failed QUIC dial: the fallback relay must not be closed in a loop.
        up.reset_path();
        up.observe_route(RouteKind::SelfRelay, 0);
        assert!(!up.poll_should_probe(true, 25 * SEC));
        assert_eq!(probe_again(&mut up, 33 * SEC), Ready);
        assert_eq!(probe_again(&mut up, 48 * SEC), Ready);
        assert!(rx.try_recv().is_err());

        // Only a confirmed GNB session re-arms the next relay episode.
        up.observe_route(RouteKind::Gnb, 0);
        up.reset_path();
        up.observe_route(RouteKind::PublicRelay, 0);
        assert!(!up.poll_should_probe(true, 50 * SEC));
        assert!(!up.poll_should_probe(true, 58 * SEC - 1));
        assert_eq!(probe_again(&mut up, 58 * SEC), Ready);
        assert!(!up.poll_should_probe(true, 73 * SEC - 1));
        assert_eq!(probe_again(&mut up, 73 * SEC), Reconnect);
        assert_eq!(rx.try_recv().unwrap().addr, addr);
    }

    #[test]
    fn changing_mesh_restarts_an_exhausted_relay_schedule_with_the_full_delay() {
        let (mut up, _, _, _) = fixture();
        up.observe_route(RouteKind::SelfRelay, 0);
        up.attempts = MAX_P2P_UPGRADE_ATTEMPTS;
        assert!(!up.poll_should_probe(true, 100 * SEC));
        up.observe_route(RouteKind::SelfRelay, 1);
        assert!(!up.poll_should_probe(true, 101 * SEC));
        assert!(!up.poll_should_probe(true, 109 * SEC - 1));
        assert!(up.poll_should_probe(true, 109 * SEC));
        assert_eq!(up.attempts, 1);
    }

    #[test]
    fn changing_rooms_invalidates_both_pending_and_ready_probes_even_with_the_same_ip() {
        use UpgradeDecision::*;
        for pending in [true, false] {
            let (mut up, mut rx, state, addr) = fixture();
            let reply = up.begin_probe(state.lock().gnb.generation);
            if pending {
                state.update(|s| s.gnb.generation += 1);
            }
            reply.send(Some(addr.clone())).unwrap();
            if !pending {
                assert_eq!(
                    up.evaluate_gnb_hot_swap(addr.id, up.route, &state, false, false, 9 * SEC),
                    Ready
                );
                state.update(|s| s.gnb.generation += 1);
            }
            assert_eq!(
                up.evaluate_gnb_hot_swap(addr.id, up.route, &state, false, true, 10 * SEC),
                Unavailable
            );
            assert!(up.verified.is_none());
            assert!(up.probe.is_none());
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn privacy_transitions_and_forwarded_connections_defer_verified_reconnect() {
        use UpgradeDecision::*;
        let (mut up, mut rx, state, addr) = fixture();
        assert!(up.poll_should_probe(true, 23 * SEC));
        complete_probe(&mut up, &addr);
        let mut poll = |pending| {
            up.evaluate_gnb_hot_swap(
                addr.id,
                RouteKind::SelfRelay,
                &state,
                pending,
                false,
                24 * SEC,
            )
        };
        assert_eq!(poll(true), Unavailable);
        state.update(|s| s.session.privacy_mode = true);
        assert_eq!(poll(false), Unavailable);
        state.update(|s| {
            s.session.privacy_mode = false;
            s.port_forwards.push(crate::state::PortForwardRuleSnapshot {
                active_conns: 1,
                ..Default::default()
            });
        });
        assert_eq!(poll(false), Unavailable);
        state.update(|s| {
            s.port_forwards[0].active_conns = 0;
            s.session.terminal.phase = "opening".into();
        });
        assert_eq!(poll(false), Unavailable);
        assert!(rx.try_recv().is_err());
        state.update(|s| s.session.terminal.phase.clear());
        assert_eq!(poll(false), Reconnect);
        assert_eq!(rx.try_recv().unwrap().addr, addr);
        assert!(up.poll_should_probe(true, 53 * SEC));
        complete_probe(&mut up, &addr);
        assert_eq!(
            up.evaluate_gnb_hot_swap(addr.id, up.route, &state, false, false, 54 * SEC),
            Ready
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn later_probe_must_succeed_before_a_reconnect() {
        use UpgradeDecision::*;
        let (mut up, mut rx, state, addr) = fixture();
        complete_probe(&mut up, &addr);
        assert_eq!(
            up.evaluate_gnb_hot_swap(addr.id, up.route, &state, false, false, 9 * SEC),
            Ready
        );
        assert!(up.poll_should_probe(true, 23 * SEC));
        let tx = up.begin_probe(0);
        assert_eq!(
            up.evaluate_gnb_hot_swap(addr.id, up.route, &state, false, false, 23 * SEC),
            Unavailable
        );
        tx.send(None).unwrap();
        assert_eq!(
            up.evaluate_gnb_hot_swap(addr.id, up.route, &state, false, true, 24 * SEC),
            Unavailable
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn expired_or_obsolete_probe_never_authorizes_a_manual_reconnect() {
        use UpgradeDecision::*;
        let (mut up, mut rx, state, addr) = fixture();
        let other = iroh::SecretKey::from_bytes(&[99; 32]).public();
        for (peer, route, time) in [
            (addr.id, up.route, 14),
            (other, up.route, 9),
            (addr.id, RouteKind::PublicRelay, 9),
            (addr.id, RouteKind::P2p, 9),
            (addr.id, RouteKind::Unknown, 9),
            (addr.id, RouteKind::Lan, 9),
            (addr.id, RouteKind::Gnb, 9),
        ] {
            complete_probe(&mut up, &addr);
            assert_eq!(
                up.evaluate_gnb_hot_swap(peer, route, &state, false, true, time * SEC),
                Unavailable
            );
            assert!(up.verified.is_none());
        }
        complete_probe(&mut up, &addr);
        state.update(|s| s.network_route_mode = "standard".into());
        assert_eq!(
            up.evaluate_gnb_hot_swap(addr.id, up.route, &state, false, true, 9 * SEC),
            Unavailable
        );
        let late = up.begin_probe(0);
        up.reset_path();
        assert!(late.send(Some(addr)).is_err());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn upgrade_requires_a_direct_node_and_directory_fallback_to_the_same_peer() {
        let (_, _, state, addr) = fixture();
        let sock = *addr.ip_addrs().next().unwrap();
        let ticket =
            yq_core::ticket::new_ticket(addr.clone(), [0; 32], Duration::from_secs(60)).unwrap();
        let lan = ResolvedTarget::Lan {
            device: yq_core::discovery::LanDevice {
                id_b64: yq_core::discovery::txt_id(&addr.id),
                addr: sock,
                addrs: vec![sock],
                name: String::new(),
                platform: String::new(),
                short_id: "123456789".into(),
            },
            code: None,
        };
        let (tx, mut rx) = mpsc::channel(1);
        let mut supported = RelayP2pUpgrader::new(&lan, true, Some("123456789"), tx);
        supported.observe_route(RouteKind::SelfRelay, 0);
        assert!(!supported.poll_should_probe(true, 0));
        assert!(supported.poll_should_probe(true, 8 * SEC));
        complete_probe(&mut supported, &addr);
        assert_eq!(
            supported.evaluate_gnb_hot_swap(
                addr.id,
                RouteKind::SelfRelay,
                &state,
                false,
                true,
                9 * SEC
            ),
            UpgradeDecision::Reconnect
        );
        assert_eq!(rx.try_recv().unwrap().addr, addr);
        for (target, direct, fallback) in [
            (ResolvedTarget::Ticket(ticket), true, None),
            (lan.clone(), false, Some("123456789")),
            (lan, true, None),
            (
                ResolvedTarget::Directory {
                    peer: addr.id,
                    short_id: "123456789".into(),
                    code: None,
                },
                false,
                None,
            ),
        ] {
            let (tx, mut rx) = mpsc::channel(1);
            let mut up = RelayP2pUpgrader::new(&target, direct, fallback, tx);
            up.route = RouteKind::SelfRelay;
            complete_probe(&mut up, &addr);
            assert_eq!(
                up.evaluate_gnb_hot_swap(addr.id, up.route, &state, false, true, SEC),
                UpgradeDecision::Unavailable
            );
            assert!(rx.try_recv().is_err());
        }
    }
}
