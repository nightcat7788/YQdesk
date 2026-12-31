//! In-memory timeline of the latest outgoing session. Only enums and elapsed
//! times cross the bridge. No destination, exception text or wall clock.
use std::time::Instant;

use serde::Serialize;
use yq_core::protocol::RejectReason;
use yq_core::transport::controller::ConnectError;

use crate::state::{AppState, AppStateSnapshot};

const MAX_EVENTS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Stage {
    Started,
    Checking,
    Candidate,
    Unavailable,
    Authorizing,
    Authorized,
    Selected,
    #[cfg(any(windows, target_os = "macos", test))]
    FirstFrame,
    FirstInput,
    Disconnected,
    Retrying,
    Recovered,
    Failed,
    Cancelled,
    Ended,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Route {
    Lan,
    Gnb,
}

/// The same finite set of reason codes is used by the app, host and CLI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureReason {
    DirectoryUnavailable,
    PeerOffline,
    NoLanAddress,
    LanFailed,
    GnbDisabled,
    GnbNotRunning,
    GnbNotReady,
    GnbLeaseInvalid,
    GnbFailed,
    IdentityChanged,
    PermissionDenied,
    PasswordRequired,
    AuthorizationTimeout,
    Busy,
    InvalidTarget,
    TicketExpired,
    Timeout,
    Transport,
    DecodeFailed,
    InputFailed,
    RouteUnconfirmed,
    ConnectionLost,
    Cancelled,
}

impl FailureReason {
    pub fn rejection(reason: &RejectReason) -> Self {
        match reason {
            RejectReason::NoCommonCodec => Self::DecodeFailed,
            RejectReason::Unauthorized | RejectReason::BadToken => Self::PermissionDenied,
            RejectReason::Version | RejectReason::Internal => Self::Transport,
        }
    }

    pub fn connection(error: &ConnectError) -> Self {
        match error {
            ConnectError::Expired => Self::TicketExpired,
            ConnectError::Busy => Self::Busy,
            ConnectError::PasswordRequired => Self::PasswordRequired,
            ConnectError::AuthorizeTimeout => Self::AuthorizationTimeout,
            ConnectError::IdentityChanged { .. } | ConnectError::Pin(_) => Self::IdentityChanged,
            ConnectError::Rejected(reason) => Self::rejection(reason),
            ConnectError::Timeout => Self::Timeout,
            ConnectError::Ticket(_) => Self::InvalidTarget,
            ConnectError::Handshake(_) | ConnectError::Transport(_) => Self::Transport,
        }
    }

    pub fn code(self) -> String {
        serde_json::to_value(self)
            .expect("unit variant")
            .as_str()
            .expect("reason code")
            .to_owned()
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Event {
    stage: Stage,
    elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    route: Option<Route>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<FailureReason>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConnectionTrace {
    attempt_id: String,
    events: Vec<Event>,
    #[serde(skip)]
    started: Instant,
    #[serde(skip)]
    selected: Option<Route>,
    #[serde(skip)]
    media_epoch: u64,
    #[cfg(any(windows, target_os = "macos", test))]
    #[serde(skip)]
    first_frame: bool,
    #[serde(skip)]
    first_input: bool,
}

impl ConnectionTrace {
    pub(crate) fn start() -> Self {
        let mut bytes = [0; 4];
        // Correlation only. Never use this as an identity or a credential.
        if getrandom::getrandom(&mut bytes).is_err() {
            bytes = (yq_core::clock::monotonic_ns() as u32).to_ne_bytes();
        }
        let mut trace = Self {
            attempt_id: format!("{:08x}", u32::from_ne_bytes(bytes)),
            events: Vec::with_capacity(12),
            started: Instant::now(),
            selected: None,
            media_epoch: 0,
            #[cfg(any(windows, target_os = "macos", test))]
            first_frame: false,
            first_input: false,
        };
        trace.push(Stage::Started, None, None);
        trace
    }

    fn closed(&self) -> bool {
        matches!(
            self.events.last().map(|e| e.stage),
            Some(Stage::Failed | Stage::Cancelled | Stage::Ended)
        )
    }

    fn push(&mut self, stage: Stage, route: Option<Route>, reason: Option<FailureReason>) {
        if self.closed() {
            return;
        }
        match stage {
            #[cfg(any(windows, target_os = "macos", test))]
            Stage::FirstFrame if std::mem::replace(&mut self.first_frame, true) => return,
            Stage::FirstInput if std::mem::replace(&mut self.first_input, true) => return,
            Stage::Disconnected => {
                self.media_epoch += 1;
                #[cfg(any(windows, target_os = "macos", test))]
                {
                    self.first_frame = false;
                }
                self.first_input = false;
                self.selected = None;
            }
            Stage::Selected => self.selected = route,
            _ => {}
        }
        if self.events.len() == MAX_EVENTS {
            // Keep the original start even on indefinitely retrying sessions.
            self.events.remove(1);
        }
        let elapsed_ms = self.started.elapsed().as_millis() as u64;
        self.events.push(Event {
            stage,
            elapsed_ms,
            route,
            reason,
        });
    }
}

impl AppStateSnapshot {
    pub(crate) fn event(
        &mut self,
        stage: Stage,
        route: Option<Route>,
        reason: Option<FailureReason>,
    ) {
        if let Some(t) = self.connection_trace.as_mut() {
            t.push(stage, route, reason);
        }
    }

    pub(crate) fn finish_attempt(&mut self) {
        if self.session.phase == "connected" {
            self.event(Stage::Ended, None, None);
        } else {
            self.event(Stage::Cancelled, None, Some(FailureReason::Cancelled));
        }
    }

    pub(crate) fn failure_reason(&self, fallback: FailureReason) -> FailureReason {
        // A failed candidate carries a more precise cause than the final
        // transport error. Do not carry it past a new candidate or authorization.
        if fallback == FailureReason::Transport
            && let Some(trace) = &self.connection_trace
        {
            let mut unavailable = trace
                .events
                .iter()
                .rev()
                .take_while(|e| e.stage == Stage::Unavailable);
            let Some(last) = unavailable.next() else {
                return fallback;
            };
            // A disabled or unready fallback was never dialled. Report the
            // failed LAN attempt, keeping both route events for diagnostics.
            if last.route == Some(Route::Gnb)
                && last.reason != Some(FailureReason::GnbFailed)
                && unavailable.any(|e| {
                    e.route == Some(Route::Lan)
                        && matches!(
                            e.reason,
                            Some(FailureReason::LanFailed | FailureReason::Timeout)
                        )
                })
            {
                return FailureReason::LanFailed;
            }
            return last.reason.unwrap_or(fallback);
        }
        fallback
    }

    fn current_route(&self) -> Option<Route> {
        match self.session.hud_path_kind.as_str() {
            "lan" => Some(Route::Lan),
            "gnb" => Some(Route::Gnb),
            _ => None,
        }
    }

    pub(crate) fn record_selected(&mut self) {
        let route = self.current_route();
        self.event(
            Stage::Selected,
            route,
            route.is_none().then_some(FailureReason::RouteUnconfirmed),
        );
    }
}

impl AppState {
    pub(crate) fn trace_event(
        &self,
        stage: Stage,
        route: Option<Route>,
        reason: Option<FailureReason>,
    ) {
        let mut s = self.lock();
        if s.connection_trace.as_ref().is_some_and(|t| !t.closed()) {
            s.event(stage, route, reason);
        }
    }

    // Only a path change should cause a full snapshot on the HUD fast path.
    pub(crate) fn trace_route_change(&self) {
        let mut s = self.lock();
        if s.session.phase != "connected" {
            return;
        }
        let Some(t) = s.connection_trace.as_ref() else {
            return;
        };
        if s.current_route() != t.selected {
            s.record_selected();
        }
    }
}

/// An old decoder can finish after reconnect. Reject its callbacks even if
/// the new session selected the very same device and path.
#[cfg(any(windows, target_os = "macos", test))]
#[derive(Clone)]
pub(crate) struct MediaObserver {
    state: std::sync::Weak<AppState>,
    epoch: Option<(Instant, u64)>,
}

#[cfg(any(windows, target_os = "macos", test))]
impl MediaObserver {
    pub(crate) fn new(state: &std::sync::Arc<AppState>) -> Self {
        let epoch = state
            .lock()
            .connection_trace
            .as_ref()
            .map(|t| (t.started, t.media_epoch));
        Self {
            state: std::sync::Arc::downgrade(state),
            epoch,
        }
    }

    pub(crate) fn record(&self, stage: Stage, reason: Option<FailureReason>) {
        if let Some(state) = self.state.upgrade() {
            let mut s = state.lock();
            if let Some(t) = &s.connection_trace
                && !t.closed()
                && Some((t.started, t.media_epoch)) == self.epoch
            {
                s.event(stage, None, reason);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_are_bounded_monotone_and_never_include_raw_errors_or_credentials() {
        let state = AppState::default();
        assert!(
            serde_json::to_value(state.snapshot())
                .unwrap()
                .get("connectionTrace")
                .is_none()
        );
        state.update(|s| {
            s.device_id = "123456789".into();
            s.device_code = "secret-credential".into();
            s.connection_trace = Some(ConnectionTrace::start());
            for _ in 0..100 {
                s.event(Stage::Retrying, None, Some(FailureReason::Timeout));
            }
            let error = ConnectError::Transport("127.0.0.1:9876/secret".into());
            s.event(Stage::Failed, None, Some(FailureReason::connection(&error)));
            s.finish_attempt();
        });
        let json = serde_json::to_value(state.snapshot()).unwrap();
        let trace = &json["connectionTrace"];
        let id = trace["attemptId"].as_str().unwrap();
        assert_eq!(id.len(), 8);
        assert!(id.bytes().all(|ch| ch.is_ascii_hexdigit()));
        assert_eq!(trace.as_object().unwrap().len(), 2);
        for secret in ["127.0", "9876/secret", "123456789", "credential"] {
            assert!(!trace.to_string().contains(secret));
        }
        let list = trace["events"].as_array().unwrap();
        assert_eq!(list.len(), MAX_EVENTS);
        assert_eq!(list[0]["stage"], "started");
        assert_eq!(list[MAX_EVENTS - 1]["stage"], "failed");
        assert_eq!(list[MAX_EVENTS - 1]["reason"], "transport");
        assert!(
            list.windows(2)
                .all(|pair| pair[0]["elapsedMs"].as_u64().unwrap()
                    <= pair[1]["elapsedMs"].as_u64().unwrap())
        );
    }

    #[test]
    fn route_requires_confirmation_and_unchanged_hud_samples_stay_small() {
        let state = AppState::default();
        state.update(|s| {
            s.connection_trace = Some(ConnectionTrace::start());
            s.event(Stage::Candidate, Some(Route::Gnb), None);
            s.session.phase = "connected".into();
            s.session.hud_path_kind = "unknown".into();
            s.record_selected();
        });
        let revision = state.revision();
        state.update_hud(|s| s.session.rtt_ms = 7);
        state.trace_route_change();
        let (_, patch) = state.ui_json_since(revision);
        let patch = patch.unwrap();
        assert!(patch.len() < 512 && !patch.contains("connectionTrace"));
        state.update_hud(|s| s.session.hud_path_kind = "lan".into());
        state.trace_route_change();
        state.trace_route_change();
        let (_, json) = state.ui_json_since(revision);
        let json: serde_json::Value = serde_json::from_str(&json.unwrap()).unwrap();
        let list = json["connectionTrace"]["events"].as_array().unwrap();
        assert_eq!(list.len(), 4);
        assert!(list[2].get("route").is_none());
        assert_eq!(list[2]["reason"], "route_unconfirmed");
        assert_eq!(list[3]["route"], "lan");
    }

    #[cfg(any(windows, target_os = "macos", test))]
    #[test]
    fn delayed_media_cannot_confirm_a_new_epoch_and_each_milestone_is_unique() {
        let state = std::sync::Arc::new(AppState::default());
        state.update(|s| s.connection_trace = Some(ConnectionTrace::start()));
        let old = MediaObserver::new(&state);
        state.trace_event(
            Stage::Disconnected,
            None,
            Some(FailureReason::ConnectionLost),
        );
        state.trace_event(Stage::Recovered, None, None);
        old.record(Stage::FirstFrame, None);
        assert_eq!(
            state.lock().connection_trace.as_ref().unwrap().events.len(),
            3
        );
        let current = MediaObserver::new(&state);
        for _ in 0..2 {
            current.record(Stage::FirstFrame, None);
            state.trace_event(Stage::FirstInput, None, None);
        }
        state.trace_event(Stage::Ended, None, None);
        current.record(Stage::Unavailable, Some(FailureReason::DecodeFailed));
        let events = state.snapshot().connection_trace.unwrap().events;
        assert_eq!(
            events.iter().map(|e| e.stage).collect::<Vec<_>>(),
            [
                Stage::Started,
                Stage::Disconnected,
                Stage::Recovered,
                Stage::FirstFrame,
                Stage::FirstInput,
                Stage::Ended
            ]
        );
    }

    #[test]
    fn unavailable_backup_cannot_mask_a_lan_dial_or_a_later_rejection() {
        let state = AppState::default();
        state.update(|s| {
            s.connection_trace = Some(ConnectionTrace::start());
            s.event(Stage::Candidate, Some(Route::Lan), None);
            s.event(
                Stage::Unavailable,
                Some(Route::Lan),
                Some(FailureReason::Timeout),
            );
            s.event(
                Stage::Unavailable,
                None,
                Some(FailureReason::DirectoryUnavailable),
            );
            s.event(
                Stage::Unavailable,
                Some(Route::Gnb),
                Some(FailureReason::GnbNotRunning),
            );
            assert_eq!(
                s.failure_reason(FailureReason::Transport),
                FailureReason::LanFailed
            );
            assert_eq!(
                s.failure_reason(FailureReason::PermissionDenied),
                FailureReason::PermissionDenied
            );
            s.event(Stage::Candidate, Some(Route::Gnb), None);
            s.event(
                Stage::Unavailable,
                Some(Route::Gnb),
                Some(FailureReason::GnbFailed),
            );
            assert_eq!(
                s.failure_reason(FailureReason::Transport),
                FailureReason::GnbFailed
            );
            s.event(Stage::Retrying, None, None);
            s.event(
                Stage::Unavailable,
                Some(Route::Lan),
                Some(FailureReason::NoLanAddress),
            );
            s.event(
                Stage::Unavailable,
                Some(Route::Gnb),
                Some(FailureReason::GnbNotRunning),
            );
            assert_eq!(
                s.failure_reason(FailureReason::Transport),
                FailureReason::GnbNotRunning
            );
        });
    }

    #[test]
    fn host_and_controller_use_the_same_rejection_codes() {
        for (rejection, code) in [
            (RejectReason::Unauthorized, "permission_denied"),
            (RejectReason::NoCommonCodec, "decode_failed"),
        ] {
            assert_eq!(FailureReason::rejection(&rejection).code(), code);
            assert_eq!(
                FailureReason::connection(&ConnectError::Rejected(rejection)).code(),
                code
            );
        }
        assert_eq!(
            FailureReason::connection(&ConnectError::PasswordRequired).code(),
            "password_required"
        );
    }
}
