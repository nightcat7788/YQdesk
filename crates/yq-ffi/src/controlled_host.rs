//! Controlled-side standby host: endpoint, ticket rotation, authorization ladder
//! (`accept_controller_auth`), directory presence heartbeat, LAN mDNS announcer,
//! and Windows capture/encode/input/audio/clipboard/overlay/sleep session loop.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use iroh::SecretKey;
use tokio::sync::{mpsc, watch};
use yq_core::auth::GraceTrust;
use yq_core::port_forward::run_controlled_port_forward;
use yq_core::protocol::{
    ColorMode, ControlMessage, DisplayInfo, FEATURE_CURSOR_SHAPE, FEATURE_GAMEPAD,
    FEATURE_HIGH_FPS, FEATURE_MULTI_DISPLAY, FEATURE_TRUE_COLOR_444, QualityTier, RejectReason,
    permission,
};
use yq_core::settings::{PasswordStoreFile, SettingsStore, TrustedDevices};
use yq_core::ticket::{TICKET_TTL, Ticket, generate_token, new_ticket};
use yq_core::transport::controlled::{
    AcceptError, AcceptOutcome, AccountCheck, AuthHooks, AuthorizerBoxed, ConnectRequest,
    ControlledSession, Decision, TicketTokens, VideoOffer,
    accept_controller_auth_codecs_with_account, clamp_grant,
};
use yq_core::transport::controller::RESUME_GRACE;
use yq_core::transport::endpoint::NodeEndpoint;

use crate::auth_store::{
    FfiAuthState, list_trusted_devices, load_security, password_verifier, rotate_temp_code,
    save_overlay_pos, trust_current, trusted_closure_with_local,
};
#[cfg(test)]
pub(crate) use crate::presence_host::apply_directory_devices;
use crate::presence_host::{
    LanDiscoveryCache, run_lan_announcer, run_lan_scanner, run_presence_supervisor,
};
use crate::state::{AppState, PromptSnapshot, short_id, unix_ms_now};
use crate::terminal_host::ControlledTerminalHost;
use crate::wol_host;

#[cfg(windows)]
#[path = "power_host.rs"]
mod power_host;

#[cfg(windows)]
use crate::gamepad_host::ControlledGamepadBridge;
#[cfg(windows)]
use crate::vdisplay_host::{
    BoxedEncoder, compute_desktop_bounds, enumerate_display_entries, find_display_rect,
    rebuild_sender_pipeline,
};
#[cfg(windows)]
use yq_core::audio::opus::OpusCodec;
#[cfg(windows)]
use yq_core::audio::sender::{AudioSenderHandle, run_audio_sender};
#[cfg(windows)]
use yq_core::clipboard::read_clipboard_stream;
#[cfg(windows)]
use yq_core::input::run_input_with_gamepad;
#[cfg(windows)]
use yq_core::media::refine::StaticRefineConfig;
#[cfg(windows)]
use yq_core::media::send::{SenderConfig, SenderHandle, SenderSnapshot, run_sender_with_refine};
#[cfg(windows)]
use yq_core::platform::{InputInjector, PlatformError};
#[cfg(windows)]
use yq_core::protocol::{AUDIO_CODEC_OPUS, AudioFormat, InputKind};
use yq_core::transport::Incoming;
#[cfg(windows)]
use yq_platform_windows::audio_capture::LoopbackCapture;
#[cfg(windows)]
use yq_platform_windows::audio_mute::{MuteReason, SpeakerMuteCoordinator};
#[cfg(windows)]
use yq_platform_windows::cursor::{CURSOR_POLL_INTERVAL, WinCursorMonitor};
#[cfg(windows)]
use yq_platform_windows::gpu::pick_render_gpu;
#[cfg(windows)]
use yq_platform_windows::input::{DisplayMap, SendInputInjector, virtual_desktop_bounds};
#[cfg(windows)]
use yq_platform_windows::media::{controlled_capture_for, controlled_encoder_for};
#[cfg(windows)]
use yq_platform_windows::overlay::{OverlayEvent, OverlayHandle};
#[cfg(windows)]
use yq_platform_windows::power::SleepInhibitor;
#[cfg(windows)]
use yq_platform_windows::privacy_curtain::{PrivacyCurtainEvent, PrivacyCurtainHandle};

const RENEW_AHEAD: Duration = Duration::from_secs(120);
const PIPELINE_JOIN_BOUND: Duration = Duration::from_secs(3);
const DEFAULT_WIDTH: u16 = 1920;
const DEFAULT_HEIGHT: u16 = 1080;
const SMOOTH_BITRATE_KBPS: u32 = 4_000;
const DEFAULT_BITRATE_KBPS: u32 = 8_000;
const ORIGINAL_BITRATE_KBPS: u32 = 24_000;
const RELAY_BITRATE_CAP_KBPS: u32 = 20_000;
const FILE_STREAM_HANDOFF_CAP: usize = 16;

/// Initial capture/encode dimensions matching `Welcome` and the first
/// `controlled_media` construction (updated only when `SelectDisplay` switches).
#[cfg(any(windows, test))]
pub(crate) fn initial_stream_dims() -> (u16, u16) {
    (DEFAULT_WIDTH, DEFAULT_HEIGHT)
}

/// Maps a [`QualityTier`] + transport [`yq_core::transport::PathKind`] to
/// `(target_bitrate_kbps, adapt_mode, max_fps)`.
#[cfg(any(windows, test))]
pub(crate) fn quality_tier_params(
    tier: QualityTier,
    path_kind: yq_core::transport::PathKind,
) -> (u32, yq_core::media::send::AdaptMode, u32) {
    let raw_kbps = match tier {
        QualityTier::Smooth => SMOOTH_BITRATE_KBPS,
        QualityTier::Hd => DEFAULT_BITRATE_KBPS,
        QualityTier::Original => ORIGINAL_BITRATE_KBPS,
    };
    let bitrate_kbps = match path_kind {
        yq_core::transport::PathKind::Relay => raw_kbps.min(RELAY_BITRATE_CAP_KBPS),
        _ => raw_kbps,
    };
    let adapt = match tier {
        QualityTier::Smooth => yq_core::media::send::AdaptMode::V2,
        QualityTier::Hd | QualityTier::Original => yq_core::media::send::AdaptMode::Off,
    };
    (bitrate_kbps, adapt, 0)
}

/// Computes effective sender parameters `(codec, bitrate_kbps, adapt, max_fps, rebuild_shrinks)`
/// preserving `Codec::Yuv444` and `AdaptMode::Off` when `ColorMode::Yuv444` is active.
#[cfg(test)]
pub(crate) fn effective_sender_params(
    color_mode: ColorMode,
    tier: QualityTier,
    path_kind: yq_core::transport::PathKind,
    target_fps: u16,
) -> (
    yq_core::protocol::Codec,
    u32,
    yq_core::media::send::AdaptMode,
    u32,
    bool,
) {
    effective_sender_params_with_codec(
        color_mode,
        tier,
        path_kind,
        target_fps,
        yq_core::protocol::Codec::H264,
    )
}

#[cfg(any(windows, test))]
pub(crate) fn effective_sender_params_with_codec(
    color_mode: ColorMode,
    tier: QualityTier,
    path_kind: yq_core::transport::PathKind,
    target_fps: u16,
    base_codec: yq_core::protocol::Codec,
) -> (
    yq_core::protocol::Codec,
    u32,
    yq_core::media::send::AdaptMode,
    u32,
    bool,
) {
    let (bitrate_kbps, tier_adapt, _) = quality_tier_params(tier, path_kind);
    let max_fps = u32::from(target_fps);
    match color_mode {
        ColorMode::Yuv444 => (
            yq_core::protocol::Codec::Yuv444,
            bitrate_kbps,
            yq_core::media::send::AdaptMode::Off,
            max_fps,
            false,
        ),
        ColorMode::Yuv420 => (base_codec, bitrate_kbps, tier_adapt, max_fps, true),
    }
}

#[cfg(any(windows, test))]
pub(crate) fn is_supported_target_fps(fps: u16) -> bool {
    matches!(fps, 0 | 60 | 120 | 144)
}

#[derive(Debug)]
pub enum ControlledCommand {
    NewTicket,
    Disconnect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PromptAnswer {
    Control,
    View,
    Reject,
}

impl PromptAnswer {
    fn to_decision(self) -> Decision {
        match self {
            Self::Control => Decision::Allow(permission::CONTROL),
            Self::View => Decision::Allow(permission::VIEW),
            Self::Reject => Decision::Reject(RejectReason::Unauthorized),
        }
    }
}

pub struct PendingPrompt {
    pub request_id: String,
    pub reply: tokio::sync::oneshot::Sender<(PromptAnswer, bool)>,
}

type PromptSlot = Arc<Mutex<Option<PendingPrompt>>>;

// Dropping the authorization future on timeout or cancellation also withdraws the UI.
struct ActivePrompt {
    request_id: String,
    slot: PromptSlot,
    state: Arc<AppState>,
}

impl Drop for ActivePrompt {
    fn drop(&mut self) {
        let mut pending = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if pending
            .as_ref()
            .is_some_and(|p| p.request_id == self.request_id)
        {
            *pending = None;
        }
        drop(pending);
        self.state.update(|s| {
            if s.prompt
                .as_ref()
                .is_some_and(|p| p.request_id == self.request_id)
            {
                s.prompt = None;
            }
        });
    }
}

type TrustedFn = Arc<dyn Fn(&iroh::EndpointId) -> Option<u8> + Send + Sync>;

/// Only an accepted session needs a Win32 overlay window and message pump.
/// Serialize its lifetime with preference changes and shutdown. Input retains
/// the actual handle for the lock-free remote-input guard.
#[cfg(windows)]
pub(crate) struct ControlledOverlay {
    events: mpsc::UnboundedSender<OverlayEvent>,
    slot: Mutex<OverlaySlot>,
}

#[cfg(windows)]
#[derive(Default)]
struct OverlaySlot {
    active: Option<Arc<OverlayHandle>>,
    show: Option<bool>,
    closed: bool,
}

#[cfg(windows)]
impl ControlledOverlay {
    fn new(events: mpsc::UnboundedSender<OverlayEvent>) -> Self {
        Self {
            events,
            slot: Mutex::default(),
        }
    }

    fn start_session(&self, peer_label: String, data_dir: &Path) -> Option<Arc<OverlayHandle>> {
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.closed {
            return None;
        }
        let settings = SettingsStore::open(data_dir)
            .and_then(|s| s.load())
            .unwrap_or_default();
        let handle = match OverlayHandle::spawn(
            slot.show.unwrap_or(settings.overlay_show),
            settings.overlay_pos,
            false,
            self.events.clone(),
        ) {
            Ok(handle) => Arc::new(handle),
            Err(error) => {
                tracing::warn!(error = %error, "被控端提示条启动失败，继续无提示条运行");
                return None;
            }
        };
        // Queue the mandatory intro before input or capture can start.
        handle.start_session(peer_label);
        slot.active = Some(Arc::clone(&handle));
        Some(handle)
    }

    fn set_overlay_show(&self, show: bool) -> Result<(), String> {
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(handle) = &slot.active {
            handle.set_overlay_show(show)?;
        }
        slot.show = Some(show);
        Ok(())
    }

    fn stop(&self, shutdown: bool) {
        let active = {
            let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
            slot.closed |= shutdown;
            slot.active.take()
        };
        if let Some(handle) = active {
            handle.end_session();
            handle.shutdown();
        }
    }

    #[cfg(test)]
    pub(crate) fn is_active(&self) -> bool {
        self.slot.lock().unwrap().active.is_some()
    }
}

#[cfg(all(test, windows))]
#[test]
fn controlled_overlay_lives_only_during_a_session_and_honors_shutdown() {
    let profile = tempfile::tempdir().unwrap();
    let (events, _rx) = mpsc::unbounded_channel();
    let overlay = ControlledOverlay::new(events);
    overlay.set_overlay_show(false).unwrap();
    assert!(!overlay.is_active());

    // Even with the preference off, the intro and remote-input guard must run.
    for _ in 0..2 {
        let handle = overlay
            .start_session("本地提示条测试".into(), profile.path())
            .expect("受控会话必须创建提示条");
        assert!(overlay.is_active());
        handle.note_remote_input();
        assert!(overlay.set_overlay_show(false).is_err());
        let weak = Arc::downgrade(&handle);
        drop(handle);
        overlay.stop(false);
        assert!(!overlay.is_active());
        assert!(weak.upgrade().is_none());
        overlay.set_overlay_show(false).unwrap();
    }
    overlay.stop(true);
    overlay.stop(true);
    assert!(
        overlay
            .start_session("late".into(), profile.path())
            .is_none()
    );
}

/// Control handles for driving the controlled standby host from the FFI layer.
pub struct ControlledBridge {
    pub allow_tx: watch::Sender<bool>,
    pub cmd_tx: mpsc::UnboundedSender<ControlledCommand>,
    pub pending_prompt: PromptSlot,
    pub presence_reload_tx: watch::Sender<u64>,
    pub shutdown_tx: watch::Sender<bool>,
    pub host_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    #[cfg(windows)]
    pub(crate) overlay: Option<Arc<ControlledOverlay>>,
}

impl ControlledBridge {
    pub fn set_allow_remote(&self, allow: bool) {
        let _ = self.allow_tx.send(allow);
    }

    pub fn request_new_ticket(&self) {
        let _ = self.cmd_tx.send(ControlledCommand::NewTicket);
    }

    pub fn request_disconnect(&self) {
        let _ = self.cmd_tx.send(ControlledCommand::Disconnect);
    }

    pub fn answer_prompt(
        &self,
        request_id: &str,
        answer: PromptAnswer,
        trust: bool,
    ) -> Result<(), String> {
        let mut slot = self
            .pending_prompt
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        slot.take_if(|p| !request_id.is_empty() && p.request_id == request_id)
            .and_then(|p| p.reply.send((answer, trust)).ok())
            .ok_or_else(|| "连接请求已结束，请等待新的连接请求".to_owned())
    }

    pub fn reload_presence(&self) {
        self.presence_reload_tx
            .send_modify(|n| *n = n.wrapping_add(1));
    }

    pub fn set_overlay_show(&self, show: bool) -> Result<(), String> {
        #[cfg(windows)]
        {
            if let Some(ov) = &self.overlay {
                ov.set_overlay_show(show)?;
            }
        }
        #[cfg(not(windows))]
        {
            let _ = show;
        }
        Ok(())
    }

    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        #[cfg(windows)]
        if let Some(ov) = &self.overlay {
            ov.stop(true);
        }
    }

    pub fn take_host_task(&self) -> Option<tokio::task::JoinHandle<()>> {
        self.host_task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

/// Options customizing controlled host startup (GUI portable mode vs headless
/// `LocalSystem` service agent mode).
pub struct ControlledHostOptions {
    pub initial_allow_remote: bool,
    pub spawn_overlay: bool,
    pub service_delegated_rx: watch::Receiver<bool>,
    pub is_service_agent: bool,
    pub console_session_id: u32,
}

pub fn spawn_controlled_host_with_options(
    runtime: &tokio::runtime::Handle,
    data_dir: PathBuf,
    secret_key: SecretKey,
    auth_state: Arc<FfiAuthState>,
    state: Arc<AppState>,
    controlling_short_id: Arc<Mutex<Option<String>>>,
    options: ControlledHostOptions,
) -> ControlledBridge {
    spawn_controlled_host_full(
        runtime,
        data_dir,
        secret_key,
        auth_state,
        state,
        controlling_short_id,
        options,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_controlled_host_full(
    runtime: &tokio::runtime::Handle,
    data_dir: PathBuf,
    secret_key: SecretKey,
    auth_state: Arc<FfiAuthState>,
    state: Arc<AppState>,
    controlling_short_id: Arc<Mutex<Option<String>>>,
    options: ControlledHostOptions,
    lan_cache: Option<Arc<LanDiscoveryCache>>,
) -> ControlledBridge {
    let (allow_tx, allow_rx) = watch::channel(options.initial_allow_remote);
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let pending_prompt = PromptSlot::default();
    let (presence_reload_tx, presence_reload_rx) = watch::channel(0u64);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    #[cfg(windows)]
    let overlay = if options.spawn_overlay {
        let (ov_tx, mut ov_rx) = mpsc::unbounded_channel::<OverlayEvent>();
        let cmd_tx_ov = cmd_tx.clone();
        let dir_ov = data_dir.clone();
        let mut shut_ov = shutdown_rx.clone();
        runtime.spawn(async move {
            loop {
                tokio::select! {
                    _ = shut_ov.changed() => break,
                    ev = ov_rx.recv() => match ev {
                        Some(OverlayEvent::Disconnect) => {
                            let _ = cmd_tx_ov.send(ControlledCommand::Disconnect);
                        }
                        Some(OverlayEvent::AnchorChanged(pos)) => {
                            let _ = save_overlay_pos(&dir_ov, pos);
                        }
                        Some(OverlayEvent::HiddenByUser) => {}
                        None => break,
                    }
                }
            }
        });
        Some(Arc::new(ControlledOverlay::new(ov_tx)))
    } else {
        None
    };

    let service_ctx = options.is_service_agent.then(|| {
        crate::service_ipc::ServiceAgentContext::new(options.console_session_id, data_dir.clone())
    });

    let host_task = runtime.spawn(run_controlled_host(
        data_dir,
        secret_key,
        auth_state,
        state,
        controlling_short_id,
        lan_cache,
        allow_rx,
        cmd_rx,
        Arc::clone(&pending_prompt),
        presence_reload_rx,
        options.service_delegated_rx,
        shutdown_rx,
        service_ctx,
        #[cfg(windows)]
        overlay.clone(),
    ));

    ControlledBridge {
        allow_tx,
        cmd_tx,
        pending_prompt,
        presence_reload_tx,
        shutdown_tx,
        host_task: Mutex::new(Some(host_task)),
        #[cfg(windows)]
        overlay,
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_controlled_host(
    data_dir: PathBuf,
    secret_key: SecretKey,
    auth: Arc<FfiAuthState>,
    state: Arc<AppState>,
    controlling_short_id: Arc<Mutex<Option<String>>>,
    lan_cache: Option<Arc<LanDiscoveryCache>>,
    mut allow_rx: watch::Receiver<bool>,
    mut cmd_rx: mpsc::UnboundedReceiver<ControlledCommand>,
    pending_prompt: PromptSlot,
    mut presence_reload_rx: watch::Receiver<u64>,
    service_delegated_rx: watch::Receiver<bool>,
    mut shutdown_rx: watch::Receiver<bool>,
    service_ctx: Option<crate::service_ipc::ServiceAgentContext>,
    #[cfg(windows)] overlay: Option<Arc<ControlledOverlay>>,
) {
    let mut service_delegated_rx = service_delegated_rx;
    let trusted_devices = match TrustedDevices::open(&data_dir) {
        Ok(td) => Arc::new(td),
        Err(err) => {
            tracing::error!(error = %err, "无法打开可信设备名单");
            return;
        }
    };
    let grace = Arc::new(GraceTrust::new());
    let local_pub_id = secret_key.public();

    loop {
        if *shutdown_rx.borrow_and_update() {
            return;
        }

        // While YQdeskService is active (`delegated == true`), NEVER bind a
        // duplicate controlled `iroh::Endpoint` with the same `secret_key`!
        // Only the active owner may publish and accept incoming sessions.
        if *service_delegated_rx.borrow_and_update() {
            tracing::info!("系统服务已托管被控端，桌面端释放重复的监听端点");
            state.update(|s| {
                s.discovery_status = "局域网发现已交由系统服务托管".to_owned();
                s.ticket.clear();
            });
            let (epoch_shut_tx, epoch_shut_rx) = watch::channel(false);
            let presence_task = tokio::spawn(run_presence_supervisor(
                data_dir.clone(),
                secret_key.clone(),
                None,
                Arc::clone(&state),
                Arc::clone(&controlling_short_id),
                lan_cache.clone(),
                epoch_shut_rx.clone(),
                presence_reload_rx.clone(),
                service_delegated_rx.clone(),
            ));
            let lan_scanner_task = lan_cache.clone().map(|cache| {
                tokio::spawn(run_lan_scanner(
                    None,
                    local_pub_id,
                    data_dir.clone(),
                    Arc::clone(&state),
                    Arc::clone(&controlling_short_id),
                    cache,
                    epoch_shut_rx.clone(),
                ))
            });

            loop {
                if *shutdown_rx.borrow_and_update() || !*service_delegated_rx.borrow_and_update() {
                    break;
                }
                tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    res = service_delegated_rx.changed() => {
                        if res.is_err() || !*service_delegated_rx.borrow() {
                            break;
                        }
                    }
                    cmd = cmd_rx.recv() => {
                        if cmd.is_none() {
                            let _ = epoch_shut_tx.send(true);
                            presence_task.abort();
                            if let Some(t) = lan_scanner_task {
                                t.abort();
                            }
                            return;
                        }
                    }
                }
            }

            let _ = epoch_shut_tx.send(true);
            presence_task.abort();
            if let Some(task) = lan_scanner_task {
                task.abort();
            }
            continue;
        }

        // Wait before binding the endpoint or creating the directory presence
        // task. A network edit can reload this loop while setup is still open.
        if state.lock().needs_access_setup {
            tokio::select! {
                _ = shutdown_rx.changed() => return,
                res = service_delegated_rx.changed() => if res.is_err() { return; },
                res = presence_reload_rx.changed() => if res.is_err() { return; },
            }
            continue;
        }

        // Only the resolved address belongs in the long-lived listener future.
        // Release presets, macros and device history before the first await.
        let bind = {
            let mut settings = SettingsStore::open(&data_dir)
                .and_then(|s| s.load())
                .unwrap_or_default();
            settings.network_route_mode = state.lock().network_route_mode.clone();
            crate::intranet::effective_physical_bind_addr(
                &settings,
                crate::gnb_host::load_gnb_settings(&data_dir).enabled || state.lock().gnb.running,
            )
        };
        let route_cache = lan_cache.clone().unwrap_or_default();
        let node = match tokio::select! {
            _ = shutdown_rx.changed() => return,
            built = crate::intranet::build(
                crate::intranet::Scope::Incoming,
                Arc::clone(&state),
                Arc::clone(&route_cache),
                &secret_key,
                bind,
            ) => built,
        } {
            Ok(node) => node,
            Err(err) => {
                tracing::error!(error = %err, "无法建立被控端端点");
                state.update(|s| {
                    s.footer_status = format!("网络端点启动失败：{err}");
                    s.footer_online = false;
                });
                return;
            }
        };
        if *shutdown_rx.borrow_and_update() || *service_delegated_rx.borrow_and_update() {
            let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, node.endpoint.close()).await;
            continue;
        }

        let trusted_fn = trusted_closure_with_local(
            data_dir.clone(),
            Some(node.addr.id),
            Arc::clone(&trusted_devices),
            Arc::clone(&grace),
        );
        let tokens = TicketTokens::default();
        let (epoch_shut_tx, epoch_shut_rx) = watch::channel(false);

        // Presence supervisor task.
        let presence_task = tokio::spawn(run_presence_supervisor(
            data_dir.clone(),
            secret_key.clone(),
            Some(node.endpoint.clone()),
            Arc::clone(&state),
            Arc::clone(&controlling_short_id),
            lan_cache.clone(),
            epoch_shut_rx.clone(),
            presence_reload_rx.clone(),
            service_delegated_rx.clone(),
        ));

        // Controlled-side dual-stack LAN announcer (mDNS TXT + Ed25519 UDP 48710 responder).
        let lan_task = tokio::spawn(run_lan_announcer(
            node.endpoint.clone(),
            secret_key.clone(),
            data_dir.clone(),
            Arc::clone(&state),
            epoch_shut_rx.clone(),
            service_delegated_rx.clone(),
            allow_rx.clone(),
            presence_reload_rx.clone(),
        ));

        // Controller-side active LAN scanner (runs whenever lan_discovery == true,
        // independent of service_delegated or directory server configuration).
        let lan_scanner_task = if service_ctx.is_some() {
            Some(tokio::spawn(
                crate::presence_host::run_agent_overlay_scanner(
                    node.endpoint.clone(),
                    Arc::clone(&state),
                    route_cache,
                    epoch_shut_rx.clone(),
                    presence_reload_rx.clone(),
                ),
            ))
        } else {
            lan_cache.clone().map(|cache| {
                tokio::spawn(run_lan_scanner(
                    Some(node.endpoint.clone()),
                    node.addr.id,
                    data_dir.clone(),
                    Arc::clone(&state),
                    Arc::clone(&controlling_short_id),
                    cache,
                    epoch_shut_rx.clone(),
                ))
            })
        };

        let offer = VideoOffer {
            display: DisplayInfo {
                display_id: 0,
                width: DEFAULT_WIDTH,
                height: DEFAULT_HEIGHT,
            },
            codec: yq_core::protocol::Codec::H264,
            width: DEFAULT_WIDTH,
            height: DEFAULT_HEIGHT,
        };

        #[cfg(windows)]
        let sleep_inhibitor = SleepInhibitor::new();

        let mut current_ticket: Option<Ticket> = None;

        loop {
            if *shutdown_rx.borrow_and_update() || *service_delegated_rx.borrow_and_update() {
                break;
            }

            // Rotate ticket if missing, expiring soon, or the advertised listener addresses changed.
            let must_renew = match current_ticket.as_ref() {
                None => true,
                Some(t) => {
                    ticket_remaining(t) < RENEW_AHEAD
                        || t.addr != crate::intranet::advertised(&state, node.endpoint.addr())
                }
            };
            if must_renew && let Ok(t) = issue_fresh_ticket(&node, &tokens, &state) {
                current_ticket = Some(t);
            }

            let allow = *allow_rx.borrow_and_update();
            if !allow {
                grace.clear();
                if !*service_delegated_rx.borrow() {
                    state.update(|s| s.clear_controlled());
                }
                tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    _ = service_delegated_rx.changed() => {
                        if *service_delegated_rx.borrow() {
                            break;
                        }
                        continue;
                    }
                    _ = allow_rx.changed() => continue,
                    cmd = cmd_rx.recv() => match cmd {
                        Some(ControlledCommand::NewTicket) => {
                            current_ticket = None;
                            continue;
                        }
                        Some(ControlledCommand::Disconnect) => {
                            grace.clear();
                            continue;
                        }
                        None => break,
                    },
                    res = accept_round(
                        &node,
                        offer.clone(),
                        true,
                        &tokens,
                        &trusted_fn,
                        &auth,
                        &data_dir,
                        &state,
                        &pending_prompt,
                    ) => {
                        if let Err(err) = res {
                            tracing::debug!(error = %err, "关门期间接受回合结束");
                        }
                    }
                }
                continue;
            }

            let accept_fut = accept_round(
                &node,
                offer.clone(),
                false,
                &tokens,
                &trusted_fn,
                &auth,
                &data_dir,
                &state,
                &pending_prompt,
            );

            let accepted = tokio::select! {
                _ = shutdown_rx.changed() => break,
                _ = service_delegated_rx.changed() => {
                    if *service_delegated_rx.borrow() {
                        break;
                    }
                    continue;
                }
                _ = allow_rx.changed() => continue,
                cmd = cmd_rx.recv() => match cmd {
                    Some(ControlledCommand::NewTicket) => {
                        grace.clear();
                        current_ticket = None;
                        continue;
                    }
                    Some(ControlledCommand::Disconnect) => {
                        grace.clear();
                        state.update(|s| s.clear_controlled());
                        continue;
                    }
                    None => break,
                },
                res = accept_fut => res,
            };

            match accepted {
                Ok((AcceptOutcome::Session(session), verified_account)) => {
                    let session = Arc::new(session);
                    grace.remember(&session.remote_id(), session.granted(), RESUME_GRACE);
                    let remote = session.remote_id();
                    let same_account = verified_account || cached_bound_peer(&data_dir, &remote);
                    let info = controlled_peer(&state, &remote, session.granted(), same_account);
                    #[cfg(windows)]
                    let peer_label = info.peer_label.clone();
                    state.update(|s| {
                        s.being_controlled = true;
                        s.controlled_session = Some(info);
                        s.controlled_transfers.clear();
                        s.prompt = None;
                    });

                    #[cfg(windows)]
                    let session_overlay = {
                        let _ = sleep_inhibitor.acquire();
                        overlay
                            .as_ref()
                            .and_then(|ov| ov.start_session(peer_label.clone(), &data_dir))
                    };

                    let running = run_controlled_session(
                        Arc::clone(&session),
                        data_dir.clone(),
                        Arc::clone(&state),
                        &grace,
                        &mut cmd_rx,
                        &mut shutdown_rx,
                        service_ctx.clone(),
                        #[cfg(windows)]
                        session_overlay,
                    );
                    observe_controlled_session(&session, &state, &grace, running, || {
                        #[cfg(windows)]
                        if let Some(ov) = &overlay {
                            ov.stop(false);
                        }
                    })
                    .await;
                    #[cfg(windows)]
                    sleep_inhibitor.release();

                    // Rotate temporary code according to user policy after session ends.
                    let sec = load_security(&data_dir);
                    if rotate_temp_code(&auth, sec.refresh, unix_ms_now()).is_ok() {
                        let code = auth.current_code();
                        state.update(|s| s.device_code = code);
                    }
                    current_ticket = None;
                }
                Ok((outcome @ (AcceptOutcome::Busy | AcceptOutcome::Rejected(_)), _)) => {
                    let reason = match outcome {
                        AcceptOutcome::Rejected(reason) => crate::FailureReason::rejection(&reason),
                        _ => crate::FailureReason::Busy,
                    };
                    tracing::info!(reason = %reason.code(), "入站连接未获授权");
                    state.update(|s| s.prompt = None);
                }
                Err(AcceptError::Timeout) => {
                    state.update(|s| {
                        s.prompt = None;
                        s.clear_controlled();
                    });
                }
                Err(err) => {
                    tracing::debug!(error = %err, "接受回合出错，继续等待");
                    state.update(|s| s.prompt = None);
                }
            }
        }

        let _ = epoch_shut_tx.send(true);
        presence_task.abort();
        lan_task.abort();
        if let Some(task) = lan_scanner_task {
            task.abort();
        }
        let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, node.endpoint.close()).await;
        if *shutdown_rx.borrow_and_update() {
            return;
        }
    }
}

fn issue_fresh_ticket(
    node: &NodeEndpoint,
    tokens: &TicketTokens,
    state: &Arc<AppState>,
) -> Result<Ticket, String> {
    let token = generate_token().map_err(|e| format!("生成票据令牌失败：{e}"))?;
    let addr = crate::intranet::advertised(state, node.endpoint.addr());
    let ticket = new_ticket(addr, token, TICKET_TTL).map_err(|e| format!("创建票据失败：{e}"))?;
    tokens.insert(token, ticket.expires_unix_ms);
    let encoded = ticket.encode_to_string();
    state.update(|s| s.ticket = encoded);
    Ok(ticket)
}

fn ticket_remaining(ticket: &Ticket) -> Duration {
    let now = unix_ms_now();
    Duration::from_millis(ticket.expires_unix_ms.saturating_sub(now))
}

#[allow(clippy::too_many_arguments)]
async fn accept_round(
    node: &NodeEndpoint,
    offer: VideoOffer,
    busy: bool,
    tokens: &TicketTokens,
    trusted: &TrustedFn,
    auth: &Arc<FfiAuthState>,
    data_dir: &Path,
    state: &Arc<AppState>,
    pending_prompt: &PromptSlot,
) -> Result<(AcceptOutcome, bool), AcceptError> {
    let verified_account = Arc::new(AtomicBool::new(false));
    let build_hooks = || {
        let security = load_security(data_dir);
        let fixed = PasswordStoreFile::open(data_dir)
            .and_then(|s| s.load())
            .ok()
            .and_then(|f| f.fixed);

        let verifier = if security.code || security.dual {
            Some(password_verifier(
                Arc::clone(auth),
                fixed,
                data_dir.to_path_buf(),
                security.dual,
            ))
        } else {
            None
        };

        let account_trust = security.account_auto_trust && !security.account_require_password;
        let confirm = account_trust && security.account_prompt_only;
        let same_account = Arc::clone(&verified_account);
        let account_check: Option<AccountCheck> = if account_trust && (confirm || security.dual) {
            let dir = data_dir.to_path_buf();
            let local = node.addr.id;
            let verified = Arc::clone(&same_account);
            Some(Box::new(move |remote| {
                Box::pin(async move {
                    let access =
                        crate::account_host::verified_account_access(&dir, local, remote, confirm)
                            .await?;
                    verified.store(true, Ordering::Release);
                    Some(access)
                })
            }))
        } else {
            None
        };
        let regular_prompt = security.prompt || security.dual;
        let prompt_hook: Option<AuthorizerBoxed> = (regular_prompt || confirm).then(|| {
            let state = Arc::clone(state);
            let slot = Arc::clone(pending_prompt);
            let data_dir = data_dir.to_path_buf();
            Box::new(move |request: ConnectRequest| {
                let peer = short_id(&request.remote);
                let perm_label = if request.requested == permission::CONTROL {
                    "控制桌面"
                } else {
                    "仅查看画面"
                };
                let verified = same_account.load(Ordering::Acquire);
                let source = if verified {
                    "同账号设备"
                } else {
                    "设备"
                };
                let text = format!("{source} {peer} 请求连接并{perm_label}，是否允许？");
                let remote = request.remote;
                let requested = request.requested;
                Box::pin(async move {
                    if !regular_prompt && !verified {
                        return Decision::Reject(RejectReason::Unauthorized);
                    }
                    let mut nonce = [0u8; 16];
                    if getrandom::getrandom(&mut nonce).is_err() {
                        return Decision::Reject(RejectReason::Unauthorized);
                    };
                    let request_id = format!("{:032x}", u128::from_le_bytes(nonce));
                    let (reply, rx) = tokio::sync::oneshot::channel();
                    let active = ActivePrompt {
                        request_id: request_id.clone(),
                        slot,
                        state: Arc::clone(&state),
                    };
                    *active.slot.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some(PendingPrompt {
                            request_id: request_id.clone(),
                            reply,
                        });
                    state.update(|s| {
                        s.prompt = Some(PromptSnapshot {
                            request_id,
                            text,
                            trust_offered: !verified,
                        });
                    });
                    let (answer, trust) = rx.await.unwrap_or((PromptAnswer::Reject, false));
                    drop(active);
                    let decision = answer.to_decision();
                    if let Decision::Allow(wish) = decision
                        && !verified
                        && trust
                    {
                        let granted = clamp_grant(wish, requested);
                        if let Err(err) = trust_current(&data_dir, &remote, granted, &peer) {
                            tracing::warn!(error = %err, "写入可信设备失败");
                        } else {
                            let list = list_trusted_devices(&data_dir);
                            state.update(|s| s.security.trusted_devices = list);
                        }
                    }
                    decision
                })
                    as std::pin::Pin<Box<dyn std::future::Future<Output = Decision> + Send>>
            }) as AuthorizerBoxed
        });

        let hooks = AuthHooks {
            trusted: Arc::clone(trusted),
            password: verifier,
            prompt: prompt_hook,
        };
        (hooks, account_check)
    };

    #[cfg(windows)]
    let host_codecs = tokio::task::spawn_blocking(|| {
        yq_platform_windows::gpu::pick_render_gpu()
            .ok()
            .map(|g| yq_platform_windows::encoder::list_preferred_encoder_codecs(&g))
            .unwrap_or_else(|| vec![yq_core::protocol::Codec::H264])
    })
    .await
    .unwrap_or_else(|_| vec![yq_core::protocol::Codec::H264]);
    #[cfg(not(windows))]
    let host_codecs = vec![yq_core::protocol::Codec::H264];

    #[cfg(target_os = "macos")]
    let offer = crate::mac_host::offer(offer);
    // The Mac sends its nonempty announcement after installing the
    // pause/resume subscriber, so the first desktop request isn't lost.
    #[cfg(target_os = "macos")]
    let features = 0;
    #[cfg(not(target_os = "macos"))]
    let features = yq_core::protocol::our_features();
    #[cfg(windows)]
    let features = features
        | yq_core::protocol::FEATURE_VIRTUAL_DISPLAY_FOLLOW
        | yq_core::protocol::FEATURE_REMOTE_POWER;
    accept_controller_auth_codecs_with_account(
        node,
        offer,
        &host_codecs,
        busy,
        tokens.clone(),
        build_hooks,
        features,
    )
    .await
    .map(|outcome| (outcome, verified_account.load(Ordering::Acquire)))
}

// Auto-trusted and resumed sessions can skip the live account callback. Check
// the existing local binding without a network lookup or a new trust decision.
fn cached_bound_peer(data_dir: &Path, remote: &iroh::EndpointId) -> bool {
    use yq_core::settings::{AccountPeersStore, AccountSessionStore};

    let Ok(session) = AccountSessionStore::open(data_dir).and_then(|s| s.load()) else {
        return false;
    };
    if !session.device_bound || session.expires_unix_ms <= unix_ms_now() {
        return false;
    }
    let Ok(settings) = SettingsStore::open(data_dir).and_then(|s| s.load()) else {
        return false;
    };
    AccountPeersStore::open(data_dir)
        .and_then(|s| s.load())
        .is_ok_and(|peers| {
            crate::account_host::has_valid_account_peer_context(&settings, &session, &peers)
                && peers.contains_peer(remote)
        })
}

fn controlled_peer(
    state: &AppState,
    remote: &iroh::EndpointId,
    granted: u8,
    same_account: bool,
) -> crate::state::ControlledSessionSnapshot {
    let key = remote.to_string();
    let snap = state.lock();
    // Match the authenticated endpoint only. LAN names and short IDs alone
    // do not prove account ownership.
    let lan = snap.lan_devices.iter().find(|d| d.endpoint_id == key);
    let peer_label = lan
        .filter(|_| same_account)
        .map(|d| d.name.trim())
        .filter(|name| !name.is_empty() && !name.contains(char::is_control) && !name.contains(&key))
        .map(|name| name.chars().take(64).collect())
        .unwrap_or_else(|| short_id(remote));
    crate::state::ControlledSessionSnapshot {
        peer_label,
        started_at_ms: unix_ms_now(),
        read_only: granted != permission::CONTROL,
        same_account,
    }
}

#[test]
fn controlled_peer_requires_matching_login_and_endpoint_for_cached_binding() {
    use yq_core::settings::{
        AccountPeersFile, AccountPeersStore, AccountSessionFile, AccountSessionStore,
    };

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let remote = SecretKey::generate().public();
    let settings = SettingsStore::open(root).unwrap();
    let mut config = settings.load().unwrap();
    config.server_url = "http://127.0.0.1:8710".into();
    settings.save(&config).unwrap();
    let account = AccountSessionStore::open(root).unwrap();
    let mut session = AccountSessionFile {
        server_url: config.server_url.clone(),
        username: "alice".into(),
        session_token: "test".into(),
        expires_unix_ms: unix_ms_now() + 60_000,
        device_bound: true,
    };
    account.save(&session).unwrap();
    AccountPeersStore::open(root)
        .unwrap()
        .save(&AccountPeersFile {
            server_url: config.server_url,
            username: session.username.clone(),
            this_device_bound: true,
            updated_unix_ms: unix_ms_now(),
            peer_endpoint_ids: vec![remote.to_string()],
        })
        .unwrap();
    assert!(cached_bound_peer(root, &remote));
    assert!(!cached_bound_peer(root, &SecretKey::generate().public()));
    session.expires_unix_ms = 1;
    account.save(&session).unwrap();
    assert!(!cached_bound_peer(root, &remote));
}

#[test]
fn controlled_peer_shows_only_short_id_and_granted_permission() {
    let state = AppState::default();
    let remote = SecretKey::generate().public();
    let view = controlled_peer(&state, &remote, permission::VIEW, false);
    assert!(view.read_only);
    assert!(!view.same_account);
    assert_eq!(view.peer_label, short_id(&remote));
    assert!(!view.peer_label.contains(&remote.to_string()));
    let control = controlled_peer(&state, &remote, permission::CONTROL, true);
    assert!(!control.read_only);
    assert!(control.same_account);
}

/// Stop showing a live connection as soon as QUIC closes, even during encoder
/// startup or slow media joins. Finish draining before accepting the next peer.
pub(crate) async fn observe_controlled_session(
    session: &ControlledSession,
    state: &AppState,
    grace: &GraceTrust,
    running: impl Future<Output = ()>,
    stop_overlay: impl FnOnce(),
) {
    tokio::pin!(running);
    let finished = tokio::select! {
        _ = &mut running => true,
        _ = session.wait_closed() => false,
    };
    if session.controller_disconnected() {
        // The sender or a control stream may have stopped first.
        grace.forget(&session.remote_id());
    }
    state.update(|s| s.clear_controlled());
    stop_overlay();
    if !finished {
        running.await;
    }
}

/// Runs one active controlled session until disconnect, shutdown, or peer drop.
#[allow(clippy::too_many_arguments)]
async fn run_controlled_session(
    session: Arc<ControlledSession>,
    data_dir: PathBuf,
    state: Arc<AppState>,
    grace: &GraceTrust,
    cmd_rx: &mut mpsc::UnboundedReceiver<ControlledCommand>,
    shutdown_rx: &mut watch::Receiver<bool>,
    service_ctx: Option<crate::service_ipc::ServiceAgentContext>,
    #[cfg(windows)] overlay: Option<Arc<OverlayHandle>>,
) {
    #[cfg(windows)]
    {
        run_controlled_session_windows(
            session,
            data_dir,
            state,
            grace,
            cmd_rx,
            shutdown_rx,
            service_ctx,
            overlay,
        )
        .await
    }
    #[cfg(not(windows))]
    {
        let mut control = session.subscribe_control();
        #[cfg(target_os = "macos")]
        let desktop = crate::mac_host::Desktop::new(Arc::clone(&session), Arc::clone(&state)).await;
        #[cfg(target_os = "macos")]
        let input = desktop.can_input.then(|| desktop.input.clone());
        let health_summary = crate::service_ipc::collect_local_health();
        if !health_summary.is_empty() {
            let _ = session
                .send_control(ControlMessage::SystemHealth {
                    summary: health_summary,
                })
                .await;
        }
        let (pf_stop_tx, pf_stop_rx) = watch::channel(false);
        let pf_task = tokio::spawn(run_controlled_port_forward(
            Arc::clone(&session),
            pf_stop_rx,
        ));
        let (file_streams_tx, file_streams_rx) = mpsc::channel(FILE_STREAM_HANDOFF_CAP);
        let file_task = crate::file_host::spawn_controlled_file_task_with_service(
            Arc::clone(&session),
            file_streams_rx,
            None,
            service_ctx.clone(),
            Arc::clone(&state),
        );
        let incoming_session = Arc::clone(&session);
        let incoming_task = tokio::spawn(async move {
            #[cfg(target_os = "macos")]
            let mut readers = tokio::task::JoinSet::new();
            loop {
                match incoming_session.next_incoming().await {
                    #[cfg(target_os = "macos")]
                    Ok(Some(Incoming::Input(mut recv))) => {
                        // A single datagram reader, owned by this connection.
                        while readers.try_join_next().is_some() {}
                        if let Some(injector) = input.as_ref().filter(|_| readers.is_empty()) {
                            readers.spawn(yq_core::input::run_input(
                                Arc::clone(&incoming_session),
                                recv,
                                Box::new(injector.clone()),
                            ));
                        } else {
                            let _ = recv.stop(0u32.into());
                        }
                    }
                    Ok(Some(Incoming::File(recv))) => {
                        if let Err(err) = file_streams_tx.try_send(recv) {
                            let mut recv = err.into_inner();
                            let _ = recv.stop(0u32.into());
                        }
                    }
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => break,
                }
            }
        });
        let (mut term_host, mut term_rx) =
            ControlledTerminalHost::new_with_service(data_dir.clone(), service_ctx.clone());
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    grace.clear();
                    break;
                }
                _ = session.wait_closed() => {
                    if !session.controller_disconnected() {
                        grace.remember(&session.remote_id(), session.granted(), RESUME_GRACE);
                    }
                    break;
                }
                cmd = cmd_rx.recv() => {
                    let _ = cmd;
                    grace.clear();
                    break;
                }
                Some(ev) = term_rx.recv() => {
                    term_host.forward_event(&session, ev).await;
                }
                msg = control.recv() => match msg {
                    #[cfg(target_os = "macos")]
                    Ok(ControlMessage::SetVideoPaused { paused }) => desktop.pause(paused),
                    Ok(ControlMessage::WolRelayRequest { mac, broadcast }) => {
                        let s = Arc::clone(&session);
                        tokio::spawn(async move {
                            wol_host::handle_wol_relay_request(&s, mac, broadcast).await;
                        });
                    }
                    Ok(ControlMessage::SetColorMode { .. }) => {
                        let _ = session
                            .send_control(ControlMessage::ColorModeApplied {
                                mode: ColorMode::Yuv420,
                                reason: "当前被控端平台暂不支持 4:4:4 真彩编码".to_owned(),
                            })
                            .await;
                    }
                    Ok(ControlMessage::SetTargetFps { .. }) => {
                        let _ = session
                            .send_control(ControlMessage::TargetFpsApplied { fps: 0 })
                            .await;
                    }
                    Ok(ControlMessage::SetGamepadEnabled { .. }) => {
                        let _ = session
                            .send_control(ControlMessage::GamepadBackendState {
                                enabled: false,
                                backend: String::new(),
                                reason: "当前被控端平台暂不支持虚拟手柄注入".to_owned(),
                            })
                            .await;
                    }
                    Ok(ControlMessage::SetVirtualDisplay { .. }) => {
                        let _ = session
                            .send_control(ControlMessage::VirtualDisplayState {
                                mode: yq_core::protocol::VirtualDisplayMode::Off,
                                driver_ready: false,
                                active_display_id: 0,
                                width: DEFAULT_WIDTH,
                                height: DEFAULT_HEIGHT,
                                message: "当前被控端平台暂不支持虚拟显示器".to_owned(),
                            })
                            .await;
                    }
                    Ok(ControlMessage::AgentRequest { request_id, op }) => {
                        let s = Arc::clone(&session);
                        let dir = data_dir.clone();
                        let st = Arc::clone(&state);
                        let svc = service_ctx.clone();
                        tokio::spawn(async move {
                            crate::agent_host::handle_agent_request(
                                s,
                                dir,
                                Some(st),
                                svc,
                                request_id,
                                op,
                            )
                            .await;
                        });
                    }
                    Ok(other) => {
                        let _ = term_host.handle_control_message(&session, other).await;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        // A lost pause must fail closed.
                        #[cfg(target_os = "macos")]
                        desktop.pause(true);
                    }
                }
            }
        }
        #[cfg(target_os = "macos")]
        drop(desktop);
        let _ = pf_stop_tx.send(true);
        incoming_task.abort();
        file_task.abort();
        if tokio::time::timeout(PIPELINE_JOIN_BOUND, pf_task)
            .await
            .is_err()
        {}
        term_host.close_all();
        let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, session.close()).await;
    }
}

#[cfg(windows)]
struct OverlayNotingInjector {
    inner: SendInputInjector,
    overlay: Option<Arc<OverlayHandle>>,
}

#[cfg(windows)]
impl InputInjector for OverlayNotingInjector {
    fn inject(&mut self, event: &InputKind) -> Result<(), PlatformError> {
        if let Some(ov) = &self.overlay {
            ov.note_remote_input();
        }
        self.inner.inject(event)
    }

    fn release_all(&mut self) -> Result<(), PlatformError> {
        self.inner.release_all()
    }
}

#[cfg(windows)]
struct PrivacyCurtainGuard {
    handle: Option<PrivacyCurtainHandle>,
    mute_coord: Arc<SpeakerMuteCoordinator>,
}

#[cfg(windows)]
impl PrivacyCurtainGuard {
    fn new(mute_coord: Arc<SpeakerMuteCoordinator>) -> Self {
        Self {
            handle: None,
            mute_coord,
        }
    }

    fn is_active(&self) -> bool {
        self.handle
            .as_ref()
            .is_some_and(PrivacyCurtainHandle::is_active)
    }

    fn activate(
        &mut self,
        events: mpsc::UnboundedSender<PrivacyCurtainEvent>,
    ) -> Result<(), String> {
        if self.is_active() {
            return Ok(());
        }
        // Clean up any stale handle before creating a fresh curtain.
        self.deactivate();
        let handle = PrivacyCurtainHandle::activate(events).map_err(|e| e.to_string())?;
        let _ = self.mute_coord.set_muted(MuteReason::Privacy, true);
        self.handle = Some(handle);
        Ok(())
    }

    fn deactivate(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.shutdown();
        }
        let _ = self.mute_coord.set_muted(MuteReason::Privacy, false);
    }
}

#[cfg(windows)]
impl Drop for PrivacyCurtainGuard {
    fn drop(&mut self) {
        self.deactivate();
    }
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
async fn run_controlled_session_windows(
    session: Arc<ControlledSession>,
    data_dir: PathBuf,
    state: Arc<AppState>,
    grace: &GraceTrust,
    cmd_rx: &mut mpsc::UnboundedReceiver<ControlledCommand>,
    shutdown_rx: &mut watch::Receiver<bool>,
    service_ctx: Option<crate::service_ipc::ServiceAgentContext>,
    overlay: Option<Arc<OverlayHandle>>,
) {
    let negotiated_base_codec = session.negotiated_codec();
    // Snapshot once so every screen, codec and quality rebuild in this
    // session uses the same opt-in policy.
    let refinement = {
        let snapshot = state.lock();
        StaticRefineConfig {
            prioritize_motion: snapshot.prioritize_motion,
            repair_on_request: snapshot.prioritize_motion,
            pace_video: snapshot.prioritize_motion,
            adaptive_text: snapshot.adaptive_text,
            ..StaticRefineConfig::desktop_default()
        }
    };
    // Subscribe to control messages BEFORE media initialization so early
    // `SetVideoPaused` / `AgentRequest` / `TerminalOpen` frames sent right
    // after `Welcome` are buffered instead of dropped during GPU/encoder init.
    let mut display_control = session.subscribe_control();
    let mut active_color_mode = ColorMode::Yuv420;
    let mut active_target_fps: u16 = 0;
    let mut current_tier = QualityTier::Hd;
    let (init_codec, init_bitrate_kbps, init_adapt, init_max_fps, init_shrinks) =
        effective_sender_params_with_codec(
            active_color_mode,
            current_tier,
            session.path_kind(),
            active_target_fps,
            negotiated_base_codec,
        );
    let (vdd_session, session_vdd_guard) =
        crate::vdisplay_host::ControlledVddSession::new(data_dir.clone(), 0, initial_stream_dims());
    let media_res = tokio::task::spawn_blocking(move || {
        let (init_disp, (init_w, init_h)) =
            vdd_session.prepare_headless_before_capture(DEFAULT_WIDTH, DEFAULT_HEIGHT);
        let gpu = pick_render_gpu()?;
        let capture =
            controlled_capture_for(&gpu, init_disp, (u32::from(init_w), u32::from(init_h)))?;
        let encoder = controlled_encoder_for(
            &gpu,
            init_codec,
            init_w,
            init_h,
            init_bitrate_kbps,
            600,
            init_max_fps,
        )?;
        Ok::<_, PlatformError>((
            vdd_session,
            gpu,
            capture,
            encoder,
            init_disp,
            (init_w, init_h),
        ))
    })
    .await;

    let (mut vdd_session, gpu, capture, encoder, init_display_id, init_dims) = match media_res {
        Ok(Ok(m)) => m,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "被控端采集/编码初始化失败");
            let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, session.close()).await;
            return;
        }
        Err(err) => {
            tracing::warn!(error = %err, "被控端媒体构建任务失败");
            let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, session.close()).await;
            return;
        }
    };

    let sender_handle = match run_sender_with_refine(
        Arc::clone(&session),
        capture,
        BoxedEncoder(encoder),
        SenderConfig {
            codec: init_codec,
            bitrate_kbps: init_bitrate_kbps,
            keyframe_interval: 0,
            max_fps: init_max_fps,
            adapt: init_adapt,
            rebuild_shrinks_frames: init_shrinks,
            intra_refresh: false,
            fec: yq_core::media::fec::FecConfig::default(),
        },
        refinement,
    ) {
        Ok(h) => h,
        Err(err) => {
            tracing::warn!(error = %err, "启动发送管线失败");
            let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, session.close()).await;
            return;
        }
    };
    let mut snapshot: Option<watch::Receiver<SenderSnapshot>> =
        Some(sender_handle.snapshot.clone());
    let mut sender: Option<SenderHandle> = Some(sender_handle);

    let gamepad_bridge = Arc::new(ControlledGamepadBridge::new());
    let (pf_stop_tx, pf_stop_rx) = watch::channel(false);
    let mut pf_task = tokio::spawn(run_controlled_port_forward(
        Arc::clone(&session),
        pf_stop_rx,
    ));

    let control = session.subscribe_control();
    let display_map = DisplayMap::default();
    let mut incoming = tokio::spawn(incoming_loop_windows(
        Arc::clone(&session),
        control,
        display_map.clone(),
        overlay,
        Arc::clone(&gamepad_bridge),
        service_ctx.clone(),
        Arc::clone(&state),
    ));

    let mute_coord = Arc::new(SpeakerMuteCoordinator::new(data_dir.clone()));
    let session_mute_guard = mute_coord.session_guard();

    let (audio_shut_tx, audio_shut_rx) = watch::channel(false);
    let mut audio_task = tokio::spawn(run_audio_control_windows(
        Arc::clone(&session),
        session.granted() == permission::CONTROL,
        Arc::clone(&mute_coord),
        audio_shut_rx,
    ));

    let (cursor_shut_tx, cursor_shut_rx) = watch::channel(false);
    let cursor_task = tokio::spawn(run_cursor_monitor_windows(
        Arc::clone(&session),
        cursor_shut_rx,
    ));

    let mut entries = enumerate_display_entries(&gpu).await;
    if let (Some(rect), Some(desktop)) = (
        find_display_rect(init_display_id, &entries),
        virtual_desktop_bounds().or_else(|| compute_desktop_bounds(&entries)),
    ) {
        display_map.set(rect, desktop);
    }
    let _ = session
        .send_control(ControlMessage::DisplayList {
            displays: entries.clone(),
        })
        .await;
    let health_summary = crate::service_ipc::collect_local_health();
    if !health_summary.is_empty() {
        let _ = session
            .send_control(ControlMessage::SystemHealth {
                summary: health_summary,
            })
            .await;
    }

    let mut current_display = init_display_id;
    let mut current_dims = init_dims;
    let mut peer_features = session.subscribe_peer_features();
    vdd_session
        .announce_initial_if_needed(&session, current_display, current_dims)
        .await;

    let (curtain_ev_tx, mut curtain_ev_rx) = mpsc::unbounded_channel::<PrivacyCurtainEvent>();
    let mut privacy_guard = PrivacyCurtainGuard::new(Arc::clone(&mute_coord));
    let mut power_scheduled = false;
    let (mut term_host, mut term_rx) =
        ControlledTerminalHost::new_with_service(data_dir.clone(), service_ctx.clone());

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                grace.clear();
                break;
            }
            _ = session.wait_closed() => {
                if !session.controller_disconnected() {
                    grace.remember(&session.remote_id(), session.granted(), RESUME_GRACE);
                }
                break;
            }
            cmd = cmd_rx.recv() => match cmd {
                Some(ControlledCommand::NewTicket) | Some(ControlledCommand::Disconnect) | None => {
                    grace.clear();
                    break;
                }
            },
            _ = wait_sender_stopped_opt(&mut snapshot) => break,
            Some(ev) = term_rx.recv() => {
                term_host.forward_event(&session, ev).await;
            }
            ev = curtain_ev_rx.recv() => match ev {
                Some(PrivacyCurtainEvent::LocalExitHotkey) => {
                    privacy_guard.deactivate();
                    let _ = session
                        .send_control(ControlMessage::PrivacyModeState {
                            enabled: false,
                            reason: crate::state::LOCAL_EXIT_PRIVACY_REASON.to_owned(),
                        })
                        .await;
                }
                None => {}
            },
            Ok(()) = peer_features.changed() => {
                vdd_session
                    .announce_initial_if_needed(&session, current_display, current_dims)
                    .await;
            }
            msg = display_control.recv() => match msg {
                Ok(request @ (ControlMessage::SetVirtualDisplay { .. }
                    | ControlMessage::ResizeVirtualDisplay { .. })) => {
                    let params = effective_sender_params_with_codec(
                        active_color_mode,
                        current_tier,
                        session.path_kind(),
                        active_target_fps,
                        negotiated_base_codec,
                    );
                    vdd_session
                        .apply_and_sync_pipeline(
                            &session,
                            &gpu,
                            &mut entries,
                            &display_map,
                            &mut sender,
                            &mut snapshot,
                            &mut current_display,
                            &mut current_dims,
                            params,
                            refinement,
                            request,
                        )
                        .await;
                }
                Ok(ControlMessage::SelectDisplay { display_id }) => {
                    if !session.peer_features().has(FEATURE_MULTI_DISPLAY) {
                        continue;
                    }
                    let Some(target) = entries.iter().find(|d| d.info.display_id == display_id) else {
                        continue;
                    };
                    if display_id == current_display && sender.is_some() {
                        continue;
                    }
                    let (w, h) = (target.info.width, target.info.height);
                    let (codec, bitrate_kbps, adapt, max_fps, rebuild_shrinks) =
                        effective_sender_params_with_codec(
                            active_color_mode,
                            current_tier,
                            session.path_kind(),
                            active_target_fps,
                            negotiated_base_codec,
                        );
                    if let Some(new_sender) = rebuild_sender_pipeline(
                        &session,
                        &mut sender,
                        display_id,
                        codec,
                        w,
                        h,
                        bitrate_kbps,
                        adapt,
                        max_fps,
                        rebuild_shrinks,
                        refinement,
                    )
                    .await
                    {
                        snapshot = Some(new_sender.snapshot.clone());
                        sender = Some(new_sender);
                        current_display = display_id;
                        current_dims = (w, h);
                        if let (Some(rect), Some(desktop)) = (
                            find_display_rect(display_id, &entries),
                            virtual_desktop_bounds().or_else(|| compute_desktop_bounds(&entries)),
                        ) {
                            display_map.set(rect, desktop);
                        }
                        let _ = session
                            .send_control(ControlMessage::DisplaySwitched {
                                display_id,
                                width: w,
                                height: h,
                            })
                            .await;
                    }
                }
                Ok(ControlMessage::SetQualityTier { tier }) => {
                    let (codec, bitrate_kbps, adapt, max_fps, rebuild_shrinks) =
                        effective_sender_params_with_codec(
                            active_color_mode,
                            tier,
                            session.path_kind(),
                            active_target_fps,
                            negotiated_base_codec,
                        );
                    if tier == current_tier && sender.is_some() {
                        let _ = session
                            .send_control(ControlMessage::QualityTierApplied {
                                tier,
                                target_bitrate_kbps: bitrate_kbps,
                            })
                            .await;
                        continue;
                    }
                    if sender.is_none() {
                        current_tier = tier;
                        let _ = session
                            .send_control(ControlMessage::QualityTierApplied {
                                tier,
                                target_bitrate_kbps: bitrate_kbps,
                            })
                            .await;
                        continue;
                    }
                    let (w, h) = current_dims;
                    if let Some(new_sender) = rebuild_sender_pipeline(
                        &session,
                        &mut sender,
                        current_display,
                        codec,
                        w,
                        h,
                        bitrate_kbps,
                        adapt,
                        max_fps,
                        rebuild_shrinks,
                        refinement,
                    )
                    .await
                    {
                        snapshot = Some(new_sender.snapshot.clone());
                        sender = Some(new_sender);
                        current_tier = tier;
                        let _ = session
                            .send_control(ControlMessage::QualityTierApplied {
                                tier,
                                target_bitrate_kbps: bitrate_kbps,
                            })
                            .await;
                    } else {
                        let (fallback_kbps, _, _) =
                            quality_tier_params(current_tier, session.path_kind());
                        let _ = session
                            .send_control(ControlMessage::QualityTierApplied {
                                tier: current_tier,
                                target_bitrate_kbps: fallback_kbps,
                            })
                            .await;
                    }
                }
                Ok(ControlMessage::SetColorMode { mode }) => {
                    if session.granted() != permission::CONTROL
                        || !session.peer_features().has(FEATURE_TRUE_COLOR_444)
                    {
                        let _ = session
                            .send_control(ControlMessage::ColorModeApplied {
                                mode: active_color_mode,
                                reason: "当前会话无权或不支持真彩色彩切换".to_owned(),
                            })
                            .await;
                        continue;
                    }
                    if mode == active_color_mode && sender.is_some() {
                        let _ = session
                            .send_control(ControlMessage::ColorModeApplied {
                                mode,
                                reason: String::new(),
                            })
                            .await;
                        continue;
                    }
                    if sender.is_none() {
                        active_color_mode = mode;
                        let _ = session
                            .send_control(ControlMessage::ColorModeApplied {
                                mode,
                                reason: String::new(),
                            })
                            .await;
                        continue;
                    }
                    let (w, h) = current_dims;
                    let (codec, bitrate_kbps, adapt, max_fps, rebuild_shrinks) =
                        effective_sender_params_with_codec(
                            mode,
                            current_tier,
                            session.path_kind(),
                            active_target_fps,
                            negotiated_base_codec,
                        );
                    if let Some(new_sender) = rebuild_sender_pipeline(
                        &session,
                        &mut sender,
                        current_display,
                        codec,
                        w,
                        h,
                        bitrate_kbps,
                        adapt,
                        max_fps,
                        rebuild_shrinks,
                        refinement,
                    )
                    .await
                    {
                        snapshot = Some(new_sender.snapshot.clone());
                        sender = Some(new_sender);
                        active_color_mode = mode;
                        let _ = session
                            .send_control(ControlMessage::ColorModeApplied {
                                mode,
                                reason: String::new(),
                            })
                            .await;
                    } else {
                        let _ = session
                            .send_control(ControlMessage::ColorModeApplied {
                                mode: active_color_mode,
                                reason: "色彩模式重建失败，已保持当前编码".to_owned(),
                            })
                            .await;
                    }
                }
                Ok(ControlMessage::SetTargetFps { fps }) => {
                    if session.granted() != permission::CONTROL
                        || !session.peer_features().has(FEATURE_HIGH_FPS)
                        || !is_supported_target_fps(fps)
                    {
                        let _ = session
                            .send_control(ControlMessage::TargetFpsApplied {
                                fps: active_target_fps,
                            })
                            .await;
                        continue;
                    }
                    if sender.is_none() {
                        active_target_fps = fps;
                        let _ = session
                            .send_control(ControlMessage::TargetFpsApplied { fps })
                            .await;
                        continue;
                    }
                    let (w, h) = current_dims;
                    let (codec, bitrate_kbps, adapt, max_fps, rebuild_shrinks) =
                        effective_sender_params_with_codec(
                            active_color_mode,
                            current_tier,
                            session.path_kind(),
                            fps,
                            negotiated_base_codec,
                        );
                    if let Some(new_sender) = rebuild_sender_pipeline(
                        &session,
                        &mut sender,
                        current_display,
                        codec,
                        w,
                        h,
                        bitrate_kbps,
                        adapt,
                        max_fps,
                        rebuild_shrinks,
                        refinement,
                    )
                    .await
                    {
                        snapshot = Some(new_sender.snapshot.clone());
                        sender = Some(new_sender);
                        active_target_fps = fps;
                        let _ = session
                            .send_control(ControlMessage::TargetFpsApplied { fps })
                            .await;
                    } else {
                        let _ = session
                            .send_control(ControlMessage::TargetFpsApplied {
                                fps: active_target_fps,
                            })
                            .await;
                    }
                }
                Ok(ControlMessage::SetGamepadEnabled { enabled }) => {
                    let msg = gamepad_bridge.set_enabled(
                        enabled,
                        session.granted() == permission::CONTROL,
                        session.peer_features().has(FEATURE_GAMEPAD),
                    );
                    let _ = session.send_control(msg).await;
                }
                Ok(ControlMessage::PowerRequest { action }) => {
                    // A request buffered during media startup must not outlive
                    // the connection or a local disconnect command.
                    if session.is_closed() || *shutdown_rx.borrow() || !cmd_rx.is_empty() {
                        continue;
                    }
                    let result = power_host::request(
                        session.granted(),
                        session.peer_features().has(yq_core::protocol::FEATURE_REMOTE_POWER),
                        &mut power_scheduled,
                        action,
                        power_host::schedule,
                    ).await;
                    let _ = session.send_control(result).await;
                }
                Ok(ControlMessage::SetPrivacyMode { enabled }) => {
                    if session.granted() != permission::CONTROL {
                        let _ = session
                            .send_control(ControlMessage::PrivacyModeState {
                                enabled: false,
                                reason: "当前会话为仅查看模式，无权开启隐私屏".to_owned(),
                            })
                            .await;
                        continue;
                    }
                    if enabled {
                        match privacy_guard.activate(curtain_ev_tx.clone()) {
                            Ok(()) => {
                                let _ = session
                                    .send_control(ControlMessage::PrivacyModeState {
                                        enabled: true,
                                        reason: String::new(),
                                    })
                                    .await;
                            }
                            Err(reason) => {
                                tracing::warn!(reason = %reason, "隐私屏开启被拒绝");
                                let _ = session
                                    .send_control(ControlMessage::PrivacyModeState {
                                        enabled: false,
                                        reason,
                                    })
                                    .await;
                            }
                        }
                    } else {
                        privacy_guard.deactivate();
                        let _ = session
                            .send_control(ControlMessage::PrivacyModeState {
                                enabled: false,
                                reason: String::new(),
                            })
                            .await;
                    }
                }
                Ok(ControlMessage::SetVideoPaused { paused }) => {
                    if paused {
                        snapshot = None;
                        if let Some(old) = sender.take() {
                            old.stop();
                            let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, old.join()).await;
                        }
                    } else if sender.is_none() {
                        let (w, h) = current_dims;
                        let (codec, bitrate_kbps, adapt, max_fps, rebuild_shrinks) =
                            effective_sender_params_with_codec(
                                active_color_mode,
                                current_tier,
                                session.path_kind(),
                                active_target_fps,
                                negotiated_base_codec,
                            );
                        if let Some(new_sender) = rebuild_sender_pipeline(
                            &session,
                            &mut sender,
                            current_display,
                            codec,
                            w,
                            h,
                            bitrate_kbps,
                            adapt,
                            max_fps,
                            rebuild_shrinks,
                            refinement,
                        )
                        .await
                        {
                            snapshot = Some(new_sender.snapshot.clone());
                            sender = Some(new_sender);
                            let _ = session
                                .send_control(ControlMessage::DisplaySwitched {
                                    display_id: current_display,
                                    width: w,
                                    height: h,
                                })
                                .await;
                        }
                    }
                }
                Ok(ControlMessage::WolRelayRequest { mac, broadcast }) => {
                    let s = Arc::clone(&session);
                    tokio::spawn(async move {
                        wol_host::handle_wol_relay_request(&s, mac, broadcast).await;
                    });
                }
                Ok(ControlMessage::AgentRequest { request_id, op }) => {
                    let s = Arc::clone(&session);
                    let dir = data_dir.clone();
                    let st = Arc::clone(&state);
                    let svc = service_ctx.clone();
                    tokio::spawn(async move {
                        crate::agent_host::handle_agent_request(
                            s,
                            dir,
                            Some(st),
                            svc,
                            request_id,
                            op,
                        )
                        .await;
                    });
                }
                Ok(ControlMessage::WebRtcSignal {
                    session_tag,
                    kind,
                    payload: _,
                }) => {
                    // Acknowledge WebRTC direct-upgrade probes cleanly so
                    // browser clients fall back immediately to HTTP/WebCodecs
                    // when no standalone WebRTC media engine is attached.
                    if kind == "offer" {
                        let _ = session
                            .send_control(ControlMessage::WebRtcSignal {
                                session_tag,
                                kind: "fallback".to_owned(),
                                payload: "quic_http_gateway_active".to_owned(),
                            })
                            .await;
                    }
                }
                Ok(other) => {
                    let _ = term_host.handle_control_message(&session, other).await;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
            }
        }
    }

    let _ = cursor_shut_tx.send(true);
    cursor_task.abort();
    // Tear down privacy curtain and restore pre-session speaker mute state
    // IMMEDIATELY before awaiting any slow pipeline joins (`pf_task`,
    // `audio_task`, `sender.join()`, `session.close()`). `session_mute_guard`
    // also restores on `Drop` if this future is aborted mid-await.
    privacy_guard.deactivate();
    session_mute_guard.restore_now();

    term_host.close_all();
    let _ = pf_stop_tx.send(true);
    if tokio::time::timeout(PIPELINE_JOIN_BOUND, &mut pf_task)
        .await
        .is_err()
    {
        pf_task.abort();
    }

    let _ = audio_shut_tx.send(true);
    if tokio::time::timeout(PIPELINE_JOIN_BOUND, &mut audio_task)
        .await
        .is_err()
    {
        audio_task.abort();
    }
    if let Some(s) = sender.take() {
        s.stop();
        let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, s.join()).await;
    }
    session_vdd_guard.restore_now();
    let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, session.close()).await;
    if tokio::time::timeout(PIPELINE_JOIN_BOUND, &mut incoming)
        .await
        .is_err()
    {
        incoming.abort();
    }
}

#[cfg(windows)]
async fn wait_sender_stopped_opt(snapshot: &mut Option<watch::Receiver<SenderSnapshot>>) {
    let Some(rx) = snapshot.as_mut() else {
        return std::future::pending().await;
    };
    loop {
        if !rx.borrow_and_update().running {
            return;
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

#[cfg(windows)]
async fn incoming_loop_windows(
    session: Arc<ControlledSession>,
    control: tokio::sync::broadcast::Receiver<ControlMessage>,
    display_map: DisplayMap,
    overlay: Option<Arc<OverlayHandle>>,
    gamepad_bridge: Arc<ControlledGamepadBridge>,
    service_ctx: Option<crate::service_ipc::ServiceAgentContext>,
    state: Arc<AppState>,
) {
    let (incoming_tx, stage_coord) = if session.granted() == permission::CONTROL {
        let (in_tx, coord) =
            crate::folder_stage::spawn_controlled_rich_clipboard_windows_with_service(
                Arc::clone(&session),
                control,
                service_ctx.clone(),
            );
        (Some(in_tx), Some(coord))
    } else {
        drop(control);
        (None, None)
    };

    let (file_streams_tx, file_streams_rx) = mpsc::channel(FILE_STREAM_HANDOFF_CAP);
    let file_task = crate::file_host::spawn_controlled_file_task_with_service(
        Arc::clone(&session),
        file_streams_rx,
        stage_coord,
        service_ctx,
        state,
    );

    loop {
        match session.next_incoming().await {
            Ok(Some(Incoming::Input(recv))) => {
                let session = Arc::clone(&session);
                let map = display_map.clone();
                let ov = overlay.clone();
                let gp = gamepad_bridge.injector();
                tokio::spawn(async move {
                    let _ = run_input_with_gamepad(
                        session,
                        recv,
                        Box::new(OverlayNotingInjector {
                            inner: SendInputInjector::from_map(map),
                            overlay: ov,
                        }),
                        Some(gp),
                    )
                    .await;
                });
            }
            Ok(Some(Incoming::Clipboard(recv))) => {
                if let Some(tx) = &incoming_tx {
                    tokio::spawn(read_clipboard_stream(recv, tx.clone()));
                }
            }
            Ok(Some(Incoming::File(recv))) => {
                if let Err(err) = file_streams_tx.try_send(recv) {
                    let mut recv = err.into_inner();
                    let _ = recv.stop(0u32.into());
                }
            }
            Ok(None) | Err(_) => break,
        }
    }
    file_task.abort();
}

#[cfg(windows)]
async fn run_cursor_monitor_windows(
    session: Arc<ControlledSession>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut monitor = WinCursorMonitor::new();
    let mut ticker = tokio::time::interval(CURSOR_POLL_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = ticker.tick() => {
                if !session.peer_features().has(FEATURE_CURSOR_SHAPE) {
                    continue;
                }
                if let Some(state) = monitor.poll_change()
                    && session
                        .send_control(ControlMessage::CursorState {
                            shape: state.shape,
                            locked: state.locked,
                        })
                        .await
                        .is_err()
                {
                    break;
                }
            }
        }
    }
}

#[cfg(windows)]
async fn run_audio_control_windows(
    session: Arc<ControlledSession>,
    granted_control: bool,
    mute_coord: Arc<SpeakerMuteCoordinator>,
    mut shutdown: watch::Receiver<bool>,
) {
    const AUDIO_FORMAT: AudioFormat = AudioFormat {
        sample_rate: 48_000,
        channels: 2,
        frame_ms: 20,
        codec: AUDIO_CODEC_OPUS,
    };
    let mut control = session.subscribe_control();
    let mut sender: Option<(AudioSenderHandle, watch::Sender<bool>)> = None;

    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            msg = control.recv() => match msg {
                Ok(ControlMessage::AudioRequest { on: true }) => {
                    if sender.is_some() {
                        let _ = session
                            .send_control(ControlMessage::AudioStarted { format: AUDIO_FORMAT })
                            .await;
                        continue;
                    }
                    let built = (|| -> Result<(AudioSenderHandle, watch::Sender<bool>), String> {
                        let capture = LoopbackCapture::new().map_err(|e| e.to_string())?;
                        let codec = OpusCodec::new(AUDIO_FORMAT, 64_000).map_err(|e| e.to_string())?;
                        let (tx, rx) = watch::channel(true);
                        let handle = run_audio_sender(
                            Arc::clone(&session),
                            capture,
                            codec,
                            rx,
                        )
                        .map_err(|e| e.to_string())?;
                        Ok((handle, tx))
                    })();
                    match built {
                        Ok(pair) => {
                            sender = Some(pair);
                            let _ = session
                                .send_control(ControlMessage::AudioStarted { format: AUDIO_FORMAT })
                                .await;
                        }
                        Err(reason) => {
                            let _ = session
                                .send_control(ControlMessage::AudioRefused {
                                    reason: reason.chars().take(64).collect(),
                                })
                                .await;
                        }
                    }
                }
                Ok(ControlMessage::AudioRequest { on: false }) => {
                    if let Some((handle, _tx)) = sender.take() {
                        handle.stop();
                        let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, handle.join()).await;
                    }
                }
                Ok(ControlMessage::SetSpeakerMute { muted, restore_on_end }) => {
                    if granted_control {
                        let _ = mute_coord.set_remote_mute(muted, restore_on_end);
                    }
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                Err(_) => {}
            }
        }
    }

    if let Some((handle, _tx)) = sender.take() {
        handle.stop();
        let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, handle.join()).await;
    }
}
