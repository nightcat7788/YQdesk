//! Controlled-side standby host: endpoint, ticket rotation, authorization ladder
//! (`accept_controller_auth`), directory presence heartbeat, LAN mDNS announcer,
//! and Windows capture/encode/input/audio/clipboard/overlay/sleep session loop.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use iroh::{Endpoint, SecretKey, Watcher};
use tokio::sync::{mpsc, watch};
use yq_core::auth::GraceTrust;
use yq_core::directory::{DeviceRow, DirectoryError};
use yq_core::protocol::{
    ControlMessage, DisplayEntry, DisplayInfo, FEATURE_MULTI_DISPLAY, QualityTier, RejectReason,
    our_features, permission,
};
use yq_core::settings::{PasswordStoreFile, SettingsStore, TrustedDevices};
use yq_core::ticket::{TICKET_TTL, Ticket, generate_token, new_ticket};
use yq_core::transport::RelayOpt;
use yq_core::transport::controlled::{
    AcceptError, AcceptOutcome, AuthHooks, AuthorizerBoxed, ConnectRequest, ControlledSession,
    Decision, TicketTokens, VideoOffer, accept_controller_auth, clamp_grant,
};
use yq_core::transport::controller::RESUME_GRACE;
use yq_core::transport::endpoint::{EndpointConfig, NodeEndpoint, build_endpoint};

use crate::auth_store::{
    DirectoryHandle, FfiAuthState, NO_SERVER_HINT, REGISTRATION_REFUSED_HINT, list_trusted_devices,
    load_security, password_verifier, rotate_temp_code, save_overlay_pos, save_short_id,
    trust_current, trusted_closure,
};
use crate::state::{
    AppState, DeviceSnapshot, PromptSnapshot, current_platform, local_host_name,
    normalize_short_id, short_id, unix_ms_now,
};
use crate::terminal_host::ControlledTerminalHost;
use crate::wol_host;

#[cfg(windows)]
use yq_core::audio::opus::OpusCodec;
#[cfg(windows)]
use yq_core::audio::sender::{AudioSenderHandle, run_audio_sender};
#[cfg(windows)]
use yq_core::clipboard::{read_clipboard_stream, run_clipboard_sync, send_controlled_clipboard};
#[cfg(windows)]
use yq_core::input::run_input;
#[cfg(windows)]
use yq_core::media::send::{AdaptMode, SenderConfig, SenderHandle, SenderSnapshot, run_sender};
#[cfg(windows)]
use yq_core::platform::{InputInjector, PlatformError, SpeakerMute};
#[cfg(windows)]
use yq_core::protocol::{AUDIO_CODEC_OPUS, AudioFormat, Codec, InputKind};
#[cfg(windows)]
use yq_core::transport::Incoming;
#[cfg(windows)]
use yq_platform_windows::audio_capture::LoopbackCapture;
#[cfg(windows)]
use yq_platform_windows::audio_mute::EndpointMute;
#[cfg(windows)]
use yq_platform_windows::clipboard::WinClipboard;
#[cfg(windows)]
use yq_platform_windows::gpu::Gpu;
#[cfg(windows)]
use yq_platform_windows::input::{
    DisplayMap, DisplayRect, SendInputInjector, virtual_desktop_bounds,
};
#[cfg(windows)]
use yq_platform_windows::media::{ControlledMedia, controlled_media, enumerate_displays};
#[cfg(windows)]
use yq_platform_windows::overlay::{OverlayEvent, OverlayHandle};
#[cfg(windows)]
use yq_platform_windows::power::SleepInhibitor;
#[cfg(windows)]
use yq_platform_windows::privacy_curtain::{PrivacyCurtainEvent, PrivacyCurtainHandle};

const RENEW_AHEAD: Duration = Duration::from_secs(120);
const HEARTBEAT: Duration = Duration::from_secs(30);
const ANNOUNCE_POLL: Duration = Duration::from_secs(2);
const PIPELINE_JOIN_BOUND: Duration = Duration::from_secs(3);
const DEFAULT_WIDTH: u16 = 1920;
const DEFAULT_HEIGHT: u16 = 1080;
const SMOOTH_BITRATE_KBPS: u32 = 4_000;
const DEFAULT_BITRATE_KBPS: u32 = 8_000;
const ORIGINAL_BITRATE_KBPS: u32 = 24_000;
const RELAY_BITRATE_CAP_KBPS: u32 = 20_000;
const LOCAL_EXIT_PRIVACY_REASON: &str = "被控端按 Ctrl+Alt+P 退出了隐私屏";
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

#[derive(Debug)]
pub enum ControlledCommand {
    NewTicket,
    Disconnect,
}

#[derive(Debug, Clone, Copy)]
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

type TrustedFn = Arc<dyn Fn(&iroh::EndpointId) -> Option<u8> + Send + Sync>;

/// Control handles for driving the controlled standby host from the FFI layer.
pub struct ControlledBridge {
    pub allow_tx: watch::Sender<bool>,
    pub cmd_tx: mpsc::UnboundedSender<ControlledCommand>,
    pub prompt_tx: mpsc::Sender<PromptAnswer>,
    pub prompt_trust: Arc<AtomicBool>,
    pub presence_reload_tx: watch::Sender<u64>,
    pub shutdown_tx: watch::Sender<bool>,
    pub host_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    #[cfg(windows)]
    pub overlay: Option<Arc<OverlayHandle>>,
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

    pub fn answer_prompt(&self, answer: PromptAnswer, trust: bool) {
        self.prompt_trust.store(trust, Ordering::Release);
        let _ = self.prompt_tx.try_send(answer);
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
            ov.shutdown();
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
    let (allow_tx, allow_rx) = watch::channel(options.initial_allow_remote);
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (prompt_tx, prompt_rx) = mpsc::channel(1);
    let prompt_trust = Arc::new(AtomicBool::new(false));
    let (presence_reload_tx, presence_reload_rx) = watch::channel(0u64);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    #[cfg(windows)]
    let overlay = if options.spawn_overlay {
        let settings = SettingsStore::open(&data_dir)
            .and_then(|s| s.load())
            .unwrap_or_default();
        let (ov_tx, mut ov_rx) = mpsc::unbounded_channel::<OverlayEvent>();
        let handle =
            match OverlayHandle::spawn(settings.overlay_show, settings.overlay_pos, false, ov_tx) {
                Ok(h) => Some(Arc::new(h)),
                Err(error) => {
                    tracing::warn!(error = %error, "被控端提示条启动失败，继续无提示条运行");
                    None
                }
            };
        if handle.is_some() {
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
        }
        handle
    } else {
        None
    };

    let host_task = runtime.spawn(run_controlled_host(
        data_dir,
        secret_key,
        auth_state,
        state,
        controlling_short_id,
        allow_rx,
        cmd_rx,
        Arc::new(tokio::sync::Mutex::new(prompt_rx)),
        Arc::clone(&prompt_trust),
        presence_reload_rx,
        options.service_delegated_rx,
        shutdown_rx,
        #[cfg(windows)]
        overlay.clone(),
    ));

    ControlledBridge {
        allow_tx,
        cmd_tx,
        prompt_tx,
        prompt_trust,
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
    mut allow_rx: watch::Receiver<bool>,
    mut cmd_rx: mpsc::UnboundedReceiver<ControlledCommand>,
    prompt_rx: Arc<tokio::sync::Mutex<mpsc::Receiver<PromptAnswer>>>,
    prompt_trust: Arc<AtomicBool>,
    presence_reload_rx: watch::Receiver<u64>,
    service_delegated_rx: watch::Receiver<bool>,
    mut shutdown_rx: watch::Receiver<bool>,
    #[cfg(windows)] overlay: Option<Arc<OverlayHandle>>,
) {
    // Build endpoint: try default relays first; fall back to direct-only if offline.
    // Race against shutdown so rapid shutdown never blocks waiting for relay online.
    let default_cfg = EndpointConfig {
        relay: RelayOpt::Default,
        bind: None,
        accept: true,
        secret_key: Some(secret_key.clone()),
        cc: Default::default(),
    };
    let built_default = tokio::select! {
        _ = shutdown_rx.changed() => return,
        res = build_endpoint(&default_cfg) => res,
    };
    let node = match built_default {
        Ok(node) => node,
        Err(first_err) => {
            tracing::warn!(error = %first_err, "默认中继端点不可用，降级直连端点");
            let direct_cfg = EndpointConfig {
                relay: RelayOpt::Disabled,
                bind: None,
                accept: true,
                secret_key: Some(secret_key.clone()),
                cc: Default::default(),
            };
            let built_direct = tokio::select! {
                _ = shutdown_rx.changed() => return,
                res = build_endpoint(&direct_cfg) => res,
            };
            match built_direct {
                Ok(node) => node,
                Err(err) => {
                    tracing::error!(error = %err, "无法建立被控端端点");
                    state.update(|s| {
                        s.footer_status = format!("网络端点启动失败：{err}");
                        s.footer_online = false;
                    });
                    return;
                }
            }
        }
    };
    if *shutdown_rx.borrow_and_update() {
        let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, node.endpoint.close()).await;
        return;
    }

    let trusted_devices = match TrustedDevices::open(&data_dir) {
        Ok(td) => Arc::new(td),
        Err(err) => {
            tracing::error!(error = %err, "无法打开可信设备名单");
            return;
        }
    };
    let grace = Arc::new(GraceTrust::new());
    let trusted_fn = trusted_closure(trusted_devices, Arc::clone(&grace));
    let tokens = TicketTokens::default();

    // Presence supervisor task.
    let presence_task = tokio::spawn(run_presence_supervisor(
        data_dir.clone(),
        secret_key.clone(),
        node.endpoint.clone(),
        Arc::clone(&state),
        Arc::clone(&controlling_short_id),
        shutdown_rx.clone(),
        presence_reload_rx,
        service_delegated_rx.clone(),
    ));

    // LAN mDNS announcer task.
    let lan_task = tokio::spawn(run_lan_announcer(
        node.endpoint.clone(),
        node.addr.id,
        data_dir.clone(),
        Arc::clone(&state),
        shutdown_rx.clone(),
        service_delegated_rx.clone(),
    ));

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
        if *shutdown_rx.borrow_and_update() {
            break;
        }

        // Rotate ticket if missing or expiring soon.
        let must_renew = match current_ticket.as_ref() {
            None => true,
            Some(t) => ticket_remaining(t) < RENEW_AHEAD,
        };
        if must_renew && let Ok(t) = issue_fresh_ticket(&node, &tokens, &state) {
            current_ticket = Some(t);
        }

        let allow = *allow_rx.borrow_and_update();
        if !allow {
            grace.clear();
            if !*service_delegated_rx.borrow() {
                state.update(|s| s.being_controlled = false);
            }
            tokio::select! {
                _ = shutdown_rx.changed() => break,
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
                    &prompt_rx,
                    &prompt_trust,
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
            &prompt_rx,
            &prompt_trust,
        );

        let accepted = tokio::select! {
            _ = shutdown_rx.changed() => break,
            _ = allow_rx.changed() => continue,
            cmd = cmd_rx.recv() => match cmd {
                Some(ControlledCommand::NewTicket) => {
                    grace.clear();
                    current_ticket = None;
                    continue;
                }
                Some(ControlledCommand::Disconnect) => {
                    grace.clear();
                    state.update(|s| s.being_controlled = false);
                    continue;
                }
                None => break,
            },
            res = accept_fut => res,
        };

        match accepted {
            Ok(AcceptOutcome::Session(session)) => {
                let session = Arc::new(session);
                let peer_label = short_id(&session.remote_id());
                grace.remember(&session.remote_id(), session.granted(), RESUME_GRACE);
                state.update(|s| {
                    s.being_controlled = true;
                    s.prompt = None;
                });

                #[cfg(windows)]
                {
                    let _ = sleep_inhibitor.acquire();
                    if let Some(ov) = &overlay {
                        ov.start_session(peer_label.clone());
                    }
                }

                let lost = run_controlled_session(
                    Arc::clone(&session),
                    data_dir.clone(),
                    &grace,
                    &mut cmd_rx,
                    &mut shutdown_rx,
                    #[cfg(windows)]
                    overlay.clone(),
                )
                .await;

                #[cfg(windows)]
                {
                    if let Some(ov) = &overlay {
                        ov.end_session();
                    }
                    sleep_inhibitor.release();
                }

                if !lost {
                    state.update(|s| s.being_controlled = false);
                }

                // Rotate temporary code according to user policy after session ends.
                let sec = load_security(&data_dir);
                if rotate_temp_code(&auth, sec.refresh, unix_ms_now()).is_ok() {
                    let code = auth.current_code();
                    state.update(|s| s.device_code = code);
                }
                current_ticket = None;
            }
            Ok(AcceptOutcome::Busy) | Ok(AcceptOutcome::Rejected(_)) => {
                state.update(|s| s.prompt = None);
            }
            Err(AcceptError::Timeout) => {
                state.update(|s| {
                    s.prompt = None;
                    s.being_controlled = false;
                });
            }
            Err(err) => {
                tracing::debug!(error = %err, "接受回合出错，继续等待");
                state.update(|s| s.prompt = None);
            }
        }
    }

    presence_task.abort();
    lan_task.abort();
    let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, node.endpoint.close()).await;
}

fn issue_fresh_ticket(
    node: &NodeEndpoint,
    tokens: &TicketTokens,
    state: &Arc<AppState>,
) -> Result<Ticket, String> {
    let token = generate_token().map_err(|e| format!("生成票据令牌失败：{e}"))?;
    let addr = node.endpoint.addr();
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
    prompt_rx: &Arc<tokio::sync::Mutex<mpsc::Receiver<PromptAnswer>>>,
    prompt_trust: &Arc<AtomicBool>,
) -> Result<AcceptOutcome, AcceptError> {
    let security = load_security(data_dir);
    let fixed = PasswordStoreFile::open(data_dir)
        .and_then(|s| s.load())
        .ok()
        .and_then(|f| f.fixed);

    let verifier = if security.code {
        Some(password_verifier(
            Arc::clone(auth),
            fixed,
            data_dir.to_path_buf(),
            security.dual,
        ))
    } else {
        None
    };

    let prompt_hook: Option<AuthorizerBoxed> = (security.prompt || security.dual).then(|| {
        let state = Arc::clone(state);
        let prompt_rx = Arc::clone(prompt_rx);
        let prompt_trust = Arc::clone(prompt_trust);
        let data_dir = data_dir.to_path_buf();
        Box::new(move |request: ConnectRequest| {
            let peer = short_id(&request.remote);
            let perm_label = if request.requested == permission::CONTROL {
                "控制桌面"
            } else {
                "仅查看画面"
            };
            let text = format!("设备 {peer} 请求连接并{perm_label}，是否允许？");
            let remote = request.remote;
            let requested = request.requested;
            Box::pin(async move {
                prompt_trust.store(false, Ordering::Release);
                state.update(|s| {
                    s.prompt = Some(PromptSnapshot {
                        text,
                        trust_offered: true,
                    });
                });
                let mut rx = prompt_rx.lock().await;
                // Drain any stale answer left over from a previous prompt.
                while rx.try_recv().is_ok() {}
                let answer = rx.recv().await.unwrap_or(PromptAnswer::Reject);
                drop(rx);
                state.update(|s| s.prompt = None);
                let decision = answer.to_decision();
                if let Decision::Allow(wish) = decision
                    && prompt_trust.load(Ordering::Acquire)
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
            }) as std::pin::Pin<Box<dyn std::future::Future<Output = Decision> + Send>>
        }) as AuthorizerBoxed
    });

    let hooks = AuthHooks {
        trusted: Arc::clone(trusted),
        password: verifier,
        prompt: prompt_hook,
    };

    accept_controller_auth(node, offer, busy, tokens.clone(), hooks, our_features()).await
}

/// Runs one active controlled session until disconnect, shutdown, or peer drop.
/// Returns `true` if the peer dropped unexpectedly (so grace reconnect applies).
async fn run_controlled_session(
    session: Arc<ControlledSession>,
    data_dir: PathBuf,
    grace: &GraceTrust,
    cmd_rx: &mut mpsc::UnboundedReceiver<ControlledCommand>,
    shutdown_rx: &mut watch::Receiver<bool>,
    #[cfg(windows)] overlay: Option<Arc<OverlayHandle>>,
) -> bool {
    #[cfg(windows)]
    {
        run_controlled_session_windows(session, data_dir, grace, cmd_rx, shutdown_rx, overlay).await
    }
    #[cfg(not(windows))]
    {
        let mut control = session.subscribe_control();
        let (mut term_host, mut term_rx) = ControlledTerminalHost::new(data_dir);
        let lost = loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    grace.clear();
                    break false;
                }
                _ = session.wait_closed() => {
                    grace.remember(&session.remote_id(), session.granted(), RESUME_GRACE);
                    break true;
                }
                cmd = cmd_rx.recv() => {
                    let _ = cmd;
                    grace.clear();
                    break false;
                }
                Some(ev) = term_rx.recv() => {
                    term_host.forward_event(&session, ev).await;
                }
                msg = control.recv() => match msg {
                    Ok(ControlMessage::WolRelayRequest { mac, broadcast }) => {
                        let s = Arc::clone(&session);
                        tokio::spawn(async move {
                            wol_host::handle_wol_relay_request(&s, mac, broadcast).await;
                        });
                    }
                    Ok(other) => {
                        let _ = term_host.handle_control_message(&session, other).await;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break false,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                }
            }
        };
        term_host.close_all();
        let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, session.close()).await;
        lost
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
    pre_privacy_muted: Option<bool>,
}

#[cfg(windows)]
impl PrivacyCurtainGuard {
    fn new() -> Self {
        Self {
            handle: None,
            pre_privacy_muted: None,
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
        let pre_muted = EndpointMute::new().ok().and_then(|mut dev| {
            let orig = dev.get_muted().ok();
            let _ = dev.set_muted(true);
            orig
        });
        self.handle = Some(handle);
        self.pre_privacy_muted = pre_muted;
        Ok(())
    }

    fn deactivate(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.shutdown();
        }
        if let Some(prev_muted) = self.pre_privacy_muted.take()
            && let Ok(mut dev) = EndpointMute::new()
        {
            let _ = dev.set_muted(prev_muted);
        }
    }
}

#[cfg(windows)]
impl Drop for PrivacyCurtainGuard {
    fn drop(&mut self) {
        self.deactivate();
    }
}

#[cfg(windows)]
async fn run_controlled_session_windows(
    session: Arc<ControlledSession>,
    data_dir: PathBuf,
    grace: &GraceTrust,
    cmd_rx: &mut mpsc::UnboundedReceiver<ControlledCommand>,
    shutdown_rx: &mut watch::Receiver<bool>,
    overlay: Option<Arc<OverlayHandle>>,
) -> bool {
    let mut current_tier = QualityTier::Hd;
    let (init_bitrate_kbps, init_adapt, init_max_fps) =
        quality_tier_params(current_tier, session.path_kind());
    let media_res = tokio::task::spawn_blocking(move || {
        controlled_media(
            Codec::H264,
            DEFAULT_WIDTH,
            DEFAULT_HEIGHT,
            init_bitrate_kbps,
            120,
            0,
            false,
        )
    })
    .await;

    let media: ControlledMedia = match media_res {
        Ok(Ok(m)) => m,
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "被控端采集/编码初始化失败");
            let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, session.close()).await;
            return false;
        }
        Err(err) => {
            tracing::warn!(error = %err, "被控端媒体构建任务失败");
            let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, session.close()).await;
            return false;
        }
    };

    let sender_handle = match run_sender(
        Arc::clone(&session),
        media.capture,
        media.encoder,
        SenderConfig {
            codec: Codec::H264,
            bitrate_kbps: init_bitrate_kbps,
            keyframe_interval: 120,
            max_fps: init_max_fps,
            adapt: init_adapt,
            rebuild_shrinks_frames: true,
            intra_refresh: false,
            fec: yq_core::media::fec::FecConfig::default(),
        },
    ) {
        Ok(h) => h,
        Err(err) => {
            tracing::warn!(error = %err, "启动发送管线失败");
            let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, session.close()).await;
            return false;
        }
    };
    let mut snapshot: Option<watch::Receiver<SenderSnapshot>> =
        Some(sender_handle.snapshot.clone());
    let mut sender: Option<SenderHandle> = Some(sender_handle);

    let control = session.subscribe_control();
    let display_map = DisplayMap::default();
    let mut incoming = tokio::spawn(incoming_loop_windows(
        Arc::clone(&session),
        control,
        display_map.clone(),
        overlay,
    ));

    let (audio_shut_tx, audio_shut_rx) = watch::channel(false);
    let mut audio_task = tokio::spawn(run_audio_control_windows(
        Arc::clone(&session),
        session.granted() == permission::CONTROL,
        audio_shut_rx,
    ));

    let entries = enumerate_display_entries(&media.gpu).await;
    if let (Some(rect), Some(desktop)) = (
        find_display_rect(0, &entries),
        virtual_desktop_bounds().or_else(|| compute_desktop_bounds(&entries)),
    ) {
        display_map.set(rect, desktop);
    }
    let _ = session
        .send_control(ControlMessage::DisplayList {
            displays: entries.clone(),
        })
        .await;

    let mut display_control = session.subscribe_control();
    let mut current_display = 0u8;
    let mut current_dims = initial_stream_dims();

    let (curtain_ev_tx, mut curtain_ev_rx) = mpsc::unbounded_channel::<PrivacyCurtainEvent>();
    let mut privacy_guard = PrivacyCurtainGuard::new();
    let (mut term_host, mut term_rx) = ControlledTerminalHost::new(data_dir);

    let lost = loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                grace.clear();
                break false;
            }
            _ = session.wait_closed() => {
                grace.remember(&session.remote_id(), session.granted(), RESUME_GRACE);
                break true;
            }
            cmd = cmd_rx.recv() => match cmd {
                Some(ControlledCommand::NewTicket) | Some(ControlledCommand::Disconnect) | None => {
                    grace.clear();
                    break false;
                }
            },
            _ = wait_sender_stopped_opt(&mut snapshot) => break false,
            Some(ev) = term_rx.recv() => {
                term_host.forward_event(&session, ev).await;
            }
            ev = curtain_ev_rx.recv() => match ev {
                Some(PrivacyCurtainEvent::LocalExitHotkey) => {
                    privacy_guard.deactivate();
                    let _ = session
                        .send_control(ControlMessage::PrivacyModeState {
                            enabled: false,
                            reason: LOCAL_EXIT_PRIVACY_REASON.to_owned(),
                        })
                        .await;
                }
                None => {}
            },
            msg = display_control.recv() => match msg {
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
                    let (bitrate_kbps, adapt, max_fps) =
                        quality_tier_params(current_tier, session.path_kind());
                    if let Some(new_sender) = rebuild_sender_pipeline(
                        &session,
                        &mut sender,
                        display_id,
                        w,
                        h,
                        bitrate_kbps,
                        adapt,
                        max_fps,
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
                    let (bitrate_kbps, adapt, max_fps) =
                        quality_tier_params(tier, session.path_kind());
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
                        w,
                        h,
                        bitrate_kbps,
                        adapt,
                        max_fps,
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
                        let (bitrate_kbps, adapt, max_fps) =
                            quality_tier_params(current_tier, session.path_kind());
                        if let Some(new_sender) = rebuild_sender_pipeline(
                            &session,
                            &mut sender,
                            current_display,
                            w,
                            h,
                            bitrate_kbps,
                            adapt,
                            max_fps,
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
                Ok(other) => {
                    let _ = term_host.handle_control_message(&session, other).await;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break false,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
            }
        }
    };

    term_host.close_all();
    // Always tear down privacy curtain and restore pre-privacy mute BEFORE
    // audio_task finishes its own session-level mute restoration.
    privacy_guard.deactivate();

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
    let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, session.close()).await;
    if tokio::time::timeout(PIPELINE_JOIN_BOUND, &mut incoming)
        .await
        .is_err()
    {
        incoming.abort();
    }
    lost
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
async fn rebuild_sender_pipeline(
    session: &Arc<ControlledSession>,
    sender: &mut Option<SenderHandle>,
    display_id: u8,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    adapt: AdaptMode,
    max_fps: u32,
) -> Option<SenderHandle> {
    if let Some(old) = sender.take() {
        old.stop();
        let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, old.join()).await;
    }
    let rebuilt = tokio::task::spawn_blocking(move || {
        controlled_media(
            Codec::H264,
            width,
            height,
            bitrate_kbps,
            120,
            display_id,
            false,
        )
    })
    .await;
    match rebuilt {
        Ok(Ok(new_media)) => match run_sender(
            Arc::clone(session),
            new_media.capture,
            new_media.encoder,
            SenderConfig {
                codec: Codec::H264,
                bitrate_kbps,
                keyframe_interval: 120,
                max_fps,
                adapt,
                rebuild_shrinks_frames: true,
                intra_refresh: false,
                fec: yq_core::media::fec::FecConfig::default(),
            },
        ) {
            Ok(new_sender) => Some(new_sender),
            Err(err) => {
                tracing::warn!(error = %err, "重建发送管线失败");
                None
            }
        },
        Ok(Err(err)) => {
            tracing::warn!(error = %err, "重建被控端采集/编码失败");
            None
        }
        Err(err) => {
            tracing::warn!(error = %err, "重建被控端媒体任务失败");
            None
        }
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
    mut control: tokio::sync::broadcast::Receiver<ControlMessage>,
    display_map: DisplayMap,
    overlay: Option<Arc<OverlayHandle>>,
) {
    let incoming_tx = if session.granted() == permission::CONTROL {
        let (sync_tx, sync_rx) = watch::channel(false);
        let (out_tx, out_rx) = mpsc::channel(16);
        let (in_tx, in_rx) = mpsc::channel(16);
        tokio::spawn(run_clipboard_sync(
            Box::new(WinClipboard::new()),
            out_tx,
            in_rx,
            sync_rx,
        ));
        tokio::spawn(send_controlled_clipboard(out_rx, Arc::clone(&session)));
        tokio::spawn(async move {
            loop {
                match control.recv().await {
                    Ok(ControlMessage::SetClipboardSync { enabled }) => {
                        let _ = sync_tx.send(enabled);
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        Some(in_tx)
    } else {
        drop(control);
        None
    };

    let (file_streams_tx, file_streams_rx) = mpsc::channel(FILE_STREAM_HANDOFF_CAP);
    let file_task =
        crate::file_host::spawn_controlled_file_task(Arc::clone(&session), file_streams_rx);

    loop {
        match session.next_incoming().await {
            Ok(Some(Incoming::Input(recv))) => {
                let session = Arc::clone(&session);
                let map = display_map.clone();
                let ov = overlay.clone();
                tokio::spawn(async move {
                    let _ = run_input(
                        session,
                        recv,
                        Box::new(OverlayNotingInjector {
                            inner: SendInputInjector::from_map(map),
                            overlay: ov,
                        }),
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
async fn run_audio_control_windows(
    session: Arc<ControlledSession>,
    granted_control: bool,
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
    let mut mute_device = EndpointMute::new().ok();
    let original_muted = mute_device.as_ref().and_then(|d| d.get_muted().ok());
    let mut mute_changed = false;
    let mut restore_on_end = true;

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
                Ok(ControlMessage::SetSpeakerMute { muted, restore_on_end: restore }) => {
                    if granted_control
                        && let Some(dev) = mute_device.as_mut()
                        && dev.set_muted(muted).is_ok()
                    {
                        mute_changed = true;
                        restore_on_end = restore;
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
    if restore_on_end
        && mute_changed
        && let (Some(dev), Some(orig)) = (mute_device.as_mut(), original_muted)
    {
        let _ = dev.set_muted(orig);
    }
}

#[cfg(windows)]
async fn enumerate_display_entries(gpu: &Gpu) -> Vec<DisplayEntry> {
    let gpu = gpu.clone();
    match tokio::time::timeout(
        Duration::from_secs(5),
        tokio::task::spawn_blocking(move || enumerate_displays(&gpu)),
    )
    .await
    {
        Ok(Ok(Ok(list))) => list.into_iter().map(|d| d.entry).collect(),
        _ => Vec::new(),
    }
}

#[cfg(windows)]
fn find_display_rect(display_id: u8, displays: &[DisplayEntry]) -> Option<DisplayRect> {
    displays
        .iter()
        .find(|d| d.info.display_id == display_id)
        .map(|d| DisplayRect {
            x: d.x,
            y: d.y,
            width: i32::from(d.info.width),
            height: i32::from(d.info.height),
        })
}

#[cfg(windows)]
fn compute_desktop_bounds(displays: &[DisplayEntry]) -> Option<DisplayRect> {
    let first = displays.first()?;
    let mut left = first.x;
    let mut top = first.y;
    let mut right = first.x + i32::from(first.info.width);
    let mut bottom = first.y + i32::from(first.info.height);
    for d in displays.iter().skip(1) {
        left = left.min(d.x);
        top = top.min(d.y);
        right = right.max(d.x + i32::from(d.info.width));
        bottom = bottom.max(d.y + i32::from(d.info.height));
    }
    Some(DisplayRect {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_presence_supervisor(
    data_dir: PathBuf,
    secret: SecretKey,
    endpoint: Endpoint,
    state: Arc<AppState>,
    controlling_short_id: Arc<Mutex<Option<String>>>,
    mut shutdown: watch::Receiver<bool>,
    mut reload: watch::Receiver<u64>,
    mut service_delegated: watch::Receiver<bool>,
) {
    loop {
        if *shutdown.borrow_and_update() {
            break;
        }
        let settings = SettingsStore::open(&data_dir)
            .and_then(|s| s.load())
            .unwrap_or_default();

        let Some(handle) = DirectoryHandle::from_settings(&settings, secret.clone()) else {
            if !*service_delegated.borrow() {
                state.update(|s| {
                    s.footer_status = "未配置目录服务器".to_owned();
                    s.footer_online = false;
                    if s.assist_hint.is_empty() {
                        s.assist_hint = NO_SERVER_HINT.to_owned();
                    }
                });
            }
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = service_delegated.changed() => continue,
                res = reload.changed() => {
                    if res.is_err() {
                        break;
                    }
                    continue;
                }
            }
        };

        let mut ticker = tokio::time::interval(HEARTBEAT);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut watcher = endpoint.watch_addr();
        let mut registered: Option<String> = None;

        loop {
            let step = tokio::select! {
                _ = shutdown.changed() => 0u8,
                res = reload.changed() => {
                    if res.is_err() { 0 } else { 1 }
                }
                res = service_delegated.changed() => {
                    if res.is_err() { 0 } else { 1 }
                }
                _ = ticker.tick() => 2,
                changed = watcher.updated() => {
                    if changed.is_ok() { 2 } else { 0 }
                }
            };
            if step == 0 {
                return;
            }
            if step == 1 {
                break;
            }

            if *service_delegated.borrow_and_update() {
                // While YQdeskService is active, NEVER register/publish GUI's
                // endpoint address so the service remains the sole directory
                // heartbeat owner. Keep the device list fresh (read-only) for
                // outgoing controller sessions.
                if let Ok(rows) = handle.dir.devices(&handle.secret).await {
                    let local_id = {
                        let cur = state.lock().device_id.clone();
                        if cur.is_empty() {
                            settings.short_id.clone()
                        } else {
                            Some(cur)
                        }
                    };
                    apply_directory_devices(
                        &state,
                        &controlling_short_id,
                        local_id.as_deref(),
                        rows,
                    );
                }
                continue;
            }

            if registered.is_none() {
                let snap = SettingsStore::open(&data_dir)
                    .and_then(|s| s.load())
                    .unwrap_or_default();
                let name = if snap.device_alias.trim().is_empty() {
                    local_host_name()
                } else {
                    snap.device_alias.trim().to_owned()
                };
                match handle
                    .dir
                    .register(
                        &handle.secret,
                        &name,
                        current_platform(),
                        &snap.registration_code,
                    )
                    .await
                {
                    Ok(short_id) => {
                        let _ = save_short_id(&data_dir, &short_id);
                        registered = Some(short_id.clone());
                        state.update(|s| {
                            s.device_id = short_id.clone();
                            s.footer_status = "已连接目录服务器 · 在线".to_owned();
                            s.footer_online = true;
                            s.network_status = format!("已连接服务器，设备 ID：{short_id}");
                            s.network_status_kind = "success".to_owned();
                            if s.assist_hint == NO_SERVER_HINT
                                || s.assist_hint == REGISTRATION_REFUSED_HINT
                            {
                                s.assist_hint.clear();
                            }
                        });
                    }
                    Err(DirectoryError::Status(401)) => {
                        state.update(|s| {
                            s.footer_status = "目录注册被拒绝".to_owned();
                            s.footer_online = false;
                            s.network_status = REGISTRATION_REFUSED_HINT.to_owned();
                            s.network_status_kind = "error".to_owned();
                            s.assist_hint = REGISTRATION_REFUSED_HINT.to_owned();
                        });
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "目录注册失败，稍后重试");
                        state.update(|s| {
                            s.footer_status = "目录服务器连接失败".to_owned();
                            s.footer_online = false;
                            s.network_status = "无法连接服务器，请检查地址与网络后重试".to_owned();
                            s.network_status_kind = "error".to_owned();
                        });
                    }
                }
            }

            if registered.is_some() {
                let addr = watcher.get();
                let _ = handle.dir.publish(&handle.secret, &addr).await;
                if let Ok(rows) = handle.dir.devices(&handle.secret).await {
                    apply_directory_devices(
                        &state,
                        &controlling_short_id,
                        registered.as_deref(),
                        rows,
                    );
                }
            }
        }
    }
}

pub(crate) fn apply_directory_devices(
    state: &Arc<AppState>,
    controlling_short_id: &Arc<Mutex<Option<String>>>,
    local_short_id: Option<&str>,
    rows: Vec<DeviceRow>,
) {
    let active_target = controlling_short_id
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();

    let mut online_map = std::collections::HashMap::new();
    let mut list: Vec<DeviceSnapshot> = Vec::with_capacity(rows.len());
    for row in rows {
        online_map.insert(row.short_id.clone(), row.online);
        if local_short_id == Some(row.short_id.as_str()) {
            continue;
        }
        let controlled = active_target.as_deref() == Some(row.short_id.as_str());
        list.push(DeviceSnapshot {
            id: row.short_id,
            name: row.name,
            platform: "windows".to_owned(),
            online: row.online,
            controlled,
            mac: String::new(),
            broadcast: String::new(),
        });
    }
    state.update(|s| {
        let bindings: std::collections::HashMap<String, (String, String)> = s
            .wol_targets
            .iter()
            .map(|t| {
                (
                    normalize_short_id(&t.id),
                    (t.mac.clone(), t.broadcast.clone()),
                )
            })
            .collect();
        for dev in &mut list {
            let key = normalize_short_id(&dev.id);
            if let Some((mac, broadcast)) = bindings.get(&key) {
                dev.mac = mac.clone();
                dev.broadcast = broadcast.clone();
            }
        }
        s.devices = list;
        for rec in &mut s.recent_devices {
            if let Some(&online) = online_map.get(&rec.id) {
                rec.online = online;
            }
        }
        for target in &mut s.wol_targets {
            let key = normalize_short_id(&target.id);
            if let Some(&online) = online_map.get(&key) {
                target.online = online;
            }
        }
    });
}

async fn run_lan_announcer(
    endpoint: Endpoint,
    id: iroh::EndpointId,
    data_dir: PathBuf,
    state: Arc<AppState>,
    mut shutdown: watch::Receiver<bool>,
    mut service_delegated: watch::Receiver<bool>,
) {
    let mut watcher = endpoint.watch_addr();
    let mut announcer: Option<yq_core::discovery::Announcer> = None;
    let mut announced: Option<(String, std::net::SocketAddr)> = None;
    let mut ticker = tokio::time::interval(ANNOUNCE_POLL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            changed = watcher.updated() => {
                if changed.is_err() {
                    break;
                }
            }
            _ = service_delegated.changed() => {}
            _ = shutdown.changed() => break,
        }
        if *service_delegated.borrow_and_update() {
            if let Some(old) = announcer.take() {
                let _ = tokio::task::spawn_blocking(move || old.stop()).await;
            }
            announced = None;
            let msg = "局域网发现已交由系统服务托管";
            state.update(|s| {
                if s.discovery_status != msg {
                    s.discovery_status = msg.to_owned();
                }
            });
            continue;
        }
        let loaded = SettingsStore::open(&data_dir).and_then(|s| s.load());
        let enabled = loaded.as_ref().map(|f| f.lan_discovery).unwrap_or(false);
        let file = loaded.unwrap_or_default();
        let direct = watcher
            .get()
            .ip_addrs()
            .copied()
            .find(|addr| addr.port() != yq_core::discovery::SERVICE_PORT_FALLBACK);

        match (enabled, direct) {
            (true, Some(direct)) => {
                let instance = match file.short_id.as_deref() {
                    Some(short) if !short.trim().is_empty() => format!("YQdesk-{short}"),
                    _ => format!("YQdesk-{}", yq_core::discovery::id_hex_prefix(&id)),
                };
                if announced.as_ref() != Some(&(instance.clone(), direct)) {
                    if let Some(old) = announcer.take() {
                        let _ = tokio::task::spawn_blocking(move || old.stop()).await;
                    }
                    announced = None;
                    let inst_clone = instance.clone();
                    match tokio::task::spawn_blocking(move || {
                        yq_core::discovery::Announcer::announce(&inst_clone, &id, direct)
                    })
                    .await
                    {
                        Ok(Ok(new_ann)) => {
                            announcer = Some(new_ann);
                            announced = Some((instance, direct));
                            state.update(|s| {
                                s.discovery_status =
                                    "局域网发现开启中：本机正在局域网里宣告，其他设备输入 IP 就能直连"
                                        .to_owned();
                            });
                        }
                        Ok(Err(err)) => {
                            state.update(|s| {
                                s.discovery_status =
                                    format!("局域网发现开启中，但宣告失败：{err}（稍后重试）");
                            });
                        }
                        Err(err) => {
                            state.update(|s| {
                                s.discovery_status =
                                    format!("局域网发现开启中，但宣告失败：{err}（稍后重试）");
                            });
                        }
                    }
                }
            }
            _ => {
                if let Some(old) = announcer.take() {
                    let _ = tokio::task::spawn_blocking(move || old.stop()).await;
                }
                announced = None;
                let msg = if enabled {
                    "局域网发现开启中：等待可宣告的直连地址…"
                } else {
                    "局域网发现已关闭"
                };
                state.update(|s| {
                    if s.discovery_status != msg {
                        s.discovery_status = msg.to_owned();
                    }
                });
            }
        }
    }

    if let Some(old) = announcer.take() {
        let _ = tokio::task::spawn_blocking(move || old.stop()).await;
    }
}
