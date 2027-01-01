//! Virtual display FFI host: local VDD driver probe & UAC `.inf` install
//! coordinator, controller-side `SetVirtualDisplay` / `VirtualDisplayState`
//! state synchronization, controlled-side `VirtualDisplayController` session
//! glue, and pure controller session helpers extracted to keep every source
//! file well below the 2,000-line ceiling.

use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};

use yq_core::panel::PanelNumbers;
use yq_core::protocol::{
    Codec, ColorMode, ControlMessage, CursorShape, DisplayEntry, FEATURE_VIRTUAL_DISPLAY,
    QualityTier, VirtualDisplayMode, permission,
};
use yq_core::transport::controller::{ControllerSession, RemoteDisplayState};
use yq_core::transport::{ConnectionInfo, PathKind};

use crate::state::{AppState, DisplayReport, SessionSnapshot, VddSnapshot, map_displays};

#[cfg(windows)]
use std::time::Duration;
#[cfg(windows)]
use tokio::sync::watch;
#[cfg(any(windows, target_os = "macos"))]
use yq_core::media::recv::ReceiverSnapshot;
#[cfg(windows)]
use yq_core::media::refine::StaticRefineConfig;
#[cfg(windows)]
use yq_core::media::send::{
    AdaptMode, SenderConfig, SenderHandle, SenderSnapshot, run_sender_with_refine,
};
#[cfg(windows)]
use yq_core::platform::{
    CapturedFrame, EncodedBytes, Encoder, EncoderCapabilities, PlatformError, ScaleTier,
};
#[cfg(windows)]
use yq_core::transport::controlled::ControlledSession;
#[cfg(windows)]
use yq_platform_windows::gpu::{Gpu, pick_render_gpu};
#[cfg(windows)]
use yq_platform_windows::input::{DisplayMap, DisplayRect, virtual_desktop_bounds};
#[cfg(windows)]
use yq_platform_windows::media::{
    controlled_capture_for, controlled_encoder_for, enumerate_displays,
};
#[cfg(windows)]
use yq_platform_windows::vdd_installer::{
    VddPackageSpec, current_arch_vdd_package, download_and_extract_vdd_driver_blocking,
    find_offline_vdd_inf,
};
#[cfg(windows)]
use yq_platform_windows::virtual_display::{
    MISSING_BUNDLED_VDD_MSG, SessionVirtualDisplayGuard, VddDriverInfo, VirtualDisplayController,
    VirtualDisplayOutcome, VirtualDisplayOutcomeState, detect_vdd_driver, install_vdd_inf,
};

#[cfg(windows)]
static VDD_INSTALL_BUSY: AtomicBool = AtomicBool::new(false);

pub const MIN_VDISPLAY_WIDTH: u16 = 640;
pub const MAX_VDISPLAY_WIDTH: u16 = 3840;
pub const MIN_VDISPLAY_HEIGHT: u16 = 480;
pub const MAX_VDISPLAY_HEIGHT: u16 = 2160;

// ===========================================================================
// 1. Pure controller helpers (shared by `controller_host` and unit tests)
// ===========================================================================

pub(crate) fn codec_for_color_mode(mode: ColorMode, base_codec: Codec) -> Codec {
    match mode {
        ColorMode::Yuv444 => Codec::Yuv444,
        ColorMode::Yuv420 => base_codec,
    }
}

/// Whether a controller `SetQualityTier` request needs to go over the wire.
/// Skipping no-op switches avoids triggering a redundant sender/receiver reset.
pub(crate) fn should_send_quality_tier(applied: QualityTier, requested: QualityTier) -> bool {
    applied != requested
}

/// Whether receiving `QualityTierApplied` requires rebuilding the local video
/// receiver so `last_decoded` resets cleanly for the controlled side's new
/// `run_sender` (whose frame sequence restarts at `seq = 0`).
pub(crate) fn should_rebuild_receiver_for_quality(
    applied: QualityTier,
    incoming: QualityTier,
) -> bool {
    applied != incoming
}

pub(crate) fn unquote_key(s: &str) -> String {
    s.trim().trim_matches('"').to_owned()
}

pub(crate) fn reset_remote_cursor_state(session: &mut SessionSnapshot) {
    session.cursor_shape = CursorShape::Default.as_str().to_owned();
    session.remote_cursor_locked = false;
}

pub(crate) fn apply_remote_cursor_state(state: &AppState, shape: CursorShape, locked: bool) {
    let shape_str = shape.as_str().to_owned();
    state.update(|s| {
        s.session.cursor_shape = shape_str;
        s.session.remote_cursor_locked = locked;
    });
}

pub(crate) fn empty_panel_numbers(info: &ConnectionInfo) -> PanelNumbers {
    PanelNumbers {
        path: match info.path {
            PathKind::Direct => "直连",
            PathKind::Relay => "中转",
            PathKind::Unknown => "",
        },
        rtt_ms: info.rtt_ms,
        lost_fraction: info.lost_fraction,
        ..PanelNumbers::default()
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn build_panel_numbers(snap: &ReceiverSnapshot, info: &ConnectionInfo) -> PanelNumbers {
    PanelNumbers {
        path: match info.path {
            PathKind::Direct => "直连",
            PathKind::Relay => "中转",
            PathKind::Unknown => "",
        },
        rtt_ms: info.rtt_ms,
        lost_fraction: info.lost_fraction,
        decoded_bytes_per_sec: snap.decoded_bytes_per_sec,
        fps: snap.fps,
        glass_to_glass_p50_ns: snap.glass_to_glass_p50_ns,
        capture_to_recv_p50_ns: snap.capture_to_recv_p50_ns,
        decode_p50_ns: snap.decode_p50_ns,
        render_p50_ns: snap.render_p50_ns,
        late: snap.report.late,
        dropped_stale: snap.report.dropped_stale,
        last_seq: snap.last_seq,
    }
}

// ===========================================================================
// 2. Local VDD detection, startup display self-healing, and `.inf` install
// ===========================================================================

#[cfg(windows)]
fn vdd_info_to_snapshot(info: VddDriverInfo) -> VddSnapshot {
    VddSnapshot {
        supported: info.supported,
        installed: info.installed,
        ready: info.ready,
        busy: false,
        backend: info.backend,
        status_message: info.status_message,
    }
}

/// Probes the local host's virtual display driver status without side effects.
pub(crate) fn probe_local_vdd_snapshot() -> VddSnapshot {
    #[cfg(windows)]
    {
        vdd_info_to_snapshot(detect_vdd_driver())
    }
    #[cfg(not(windows))]
    {
        VddSnapshot::default()
    }
}

/// Re-runs read-only VDD detection and updates `AppStateSnapshot.vdd`.
/// Preserves `busy = true` and the live progress message while an online
/// download or driver install is actively in flight.
pub(crate) fn refresh_local_vdd(state: &AppState) -> VddSnapshot {
    #[cfg(windows)]
    if VDD_INSTALL_BUSY.load(Ordering::Acquire) {
        return state.snapshot().vdd;
    }
    let snap = probe_local_vdd_snapshot();
    state.update(|s| s.vdd = snap.clone());
    snap
}

#[cfg(windows)]
fn resolve_exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Dispatches `{"op": "vdd_install"}`: checks offline driver packages
/// (`YQDESK_VDD_DIR` -> `<exe_dir>\drivers\vdd` -> `<data_dir>\drivers\vdd`),
/// falling back in production to SHA-256 verified automatic download and
/// pure-Rust bounded ZIP extraction into `<data_dir>\drivers\vdd\`, then
/// requests administrator approval to install the driver and refreshes `vdd`.
pub(crate) fn dispatch_vdd_install(
    state: &Arc<AppState>,
    data_dir: &Path,
) -> Result<String, String> {
    #[cfg(windows)]
    {
        let exe_dir = resolve_exe_dir();
        let allow_online = !cfg!(test) || std::env::var_os("YQDESK_VDD_DOWNLOAD_URLS").is_some();
        dispatch_vdd_install_with_runner(
            state,
            &exe_dir,
            data_dir,
            None,
            allow_online,
            install_vdd_inf,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = data_dir;
        let msg = "当前平台暂不支持安装 Windows 虚拟显示器驱动".to_owned();
        state.update(|s| {
            s.vdd.busy = false;
            s.vdd.status_message = msg.clone();
        });
        Err(msg)
    }
}

#[cfg(all(windows, test))]
pub(crate) fn dispatch_vdd_install_from_dir(
    state: &Arc<AppState>,
    exe_dir: &Path,
) -> Result<String, String> {
    if VDD_INSTALL_BUSY.load(Ordering::Acquire) {
        return Err("正在下载或安装虚拟显示器驱动，请稍候".to_owned());
    }
    if yq_platform_windows::virtual_display::find_bundled_vdd_inf(exe_dir).is_none() {
        let msg = MISSING_BUNDLED_VDD_MSG.to_owned();
        state.update(|s| {
            s.vdd.busy = false;
            s.vdd.status_message = msg.clone();
        });
        return Err(msg);
    }
    dispatch_vdd_install_with_runner(state, exe_dir, exe_dir, None, false, install_vdd_inf)
}

#[cfg(windows)]
pub(crate) fn dispatch_vdd_install_with_runner<F>(
    state: &Arc<AppState>,
    exe_dir: &Path,
    data_dir: &Path,
    package_override: Option<VddPackageSpec>,
    allow_default_online: bool,
    pnp_runner: F,
) -> Result<String, String>
where
    F: FnOnce(&Path) -> Result<String, String> + Send + 'static,
{
    if VDD_INSTALL_BUSY
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err("正在下载或安装虚拟显示器驱动，请稍候".to_owned());
    }

    let offline_inf = find_offline_vdd_inf(exe_dir, data_dir);
    if offline_inf.is_none() && package_override.is_none() && !allow_default_online {
        VDD_INSTALL_BUSY.store(false, Ordering::Release);
        let msg = MISSING_BUNDLED_VDD_MSG.to_owned();
        state.update(|s| {
            s.vdd.busy = false;
            s.vdd.status_message = msg.clone();
        });
        return Err(msg);
    }

    let online_spec = if offline_inf.is_none() {
        match package_override {
            Some(spec) => Some(spec),
            None => match current_arch_vdd_package() {
                Ok(spec) => Some(spec),
                Err(err) => {
                    VDD_INSTALL_BUSY.store(false, Ordering::Release);
                    state.update(|s| {
                        s.vdd.busy = false;
                        s.vdd.status_message = err.clone();
                    });
                    return Err(err);
                }
            },
        }
    } else {
        None
    };

    let init_msg = if offline_inf.is_some() {
        "检测到本地离线驱动包，等待管理员授权并安装虚拟显示器驱动…".to_owned()
    } else {
        "本地未找到离线包，正在自动下载并校验开源签名 MttVDD 驱动…".to_owned()
    };
    state.update(|s| {
        s.vdd.busy = true;
        s.vdd.status_message = init_msg;
    });

    let state_clone = Arc::clone(state);
    let data_dir_owned = data_dir.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("yq-vdd-install".into())
        .spawn(move || {
            struct BusyGuard(Arc<AppState>);
            impl Drop for BusyGuard {
                fn drop(&mut self) {
                    VDD_INSTALL_BUSY.store(false, Ordering::Release);
                    self.0.update(|s| s.vdd.busy = false);
                }
            }
            let _guard = BusyGuard(Arc::clone(&state_clone));

            let resolved_inf = match offline_inf {
                Some(inf) => Ok(inf),
                None => {
                    let spec = online_spec.expect("online_spec resolved when offline_inf is None");
                    download_and_extract_vdd_driver_blocking(&data_dir_owned, &spec)
                }
            };

            let outcome = match resolved_inf {
                Ok(inf_path) => {
                    state_clone.update(|s| {
                        s.vdd.busy = true;
                        s.vdd.status_message =
                            "驱动包就绪，等待管理员授权并安装虚拟显示器驱动…".to_owned();
                    });
                    pnp_runner(&inf_path)
                }
                Err(dl_err) => Err(dl_err),
            };

            let mut snap = vdd_info_to_snapshot(detect_vdd_driver());
            snap.busy = false;
            // The installer can require a reboot or complete before a
            // monitor is usable. Keep both its result and the fresh probe.
            snap.status_message = match outcome {
                Ok(msg) => format!("{msg}。{}", snap.status_message),
                Err(err_msg) => err_msg,
            };
            state_clone.update(|s| s.vdd = snap);
        });

    if let Err(err) = spawned {
        VDD_INSTALL_BUSY.store(false, Ordering::Release);
        let msg = format!("无法启动驱动安装线程：{err}");
        state.update(|s| {
            s.vdd.busy = false;
            s.vdd.status_message = msg.clone();
        });
        return Err(msg);
    }

    Ok("已发起虚拟显示器驱动安装".to_owned())
}

// ===========================================================================
// 3. Controller-side virtual display request sanitization & state sync
// ===========================================================================

/// Even-aligns and clamps `(width, height)` into `640..=3840` × `480..=2160`
/// and normalizes `refresh_hz` to `{60, 120, 144}`.
pub(crate) fn sanitize_vdisplay_params(
    width: u16,
    height: u16,
    refresh_hz: u16,
) -> (u16, u16, u16) {
    let w = width.clamp(MIN_VDISPLAY_WIDTH, MAX_VDISPLAY_WIDTH) & !1;
    let h = height.clamp(MIN_VDISPLAY_HEIGHT, MAX_VDISPLAY_HEIGHT) & !1;
    let hz = if refresh_hz >= 132 {
        144
    } else if refresh_hz >= 90 {
        120
    } else {
        60
    };
    (w, h, hz)
}

/// Parses and validates an FFI `set_virtual_display` payload.
pub(crate) fn parse_virtual_display_request(
    mode_raw: &str,
    width: u16,
    height: u16,
    refresh_hz: u16,
) -> Result<(VirtualDisplayMode, u16, u16, u16), String> {
    let normalized = mode_raw.trim().to_ascii_lowercase();
    let Some(mode) = VirtualDisplayMode::from_name(&normalized) else {
        return Err(format!(
            "未知虚拟显示器模式：{mode_raw}（仅支持 off / match / extend）"
        ));
    };
    let (w, h, hz) = sanitize_vdisplay_params(width, height, refresh_hz);
    Ok((mode, w, h, hz))
}

/// Seed from this connection after subscribing to control messages. On
/// disconnect, clear the previous host's displays, mode and permissions.
pub(crate) fn reset_display_state(
    session: &mut SessionSnapshot,
    controller: Option<&ControllerSession>,
) -> Vec<DisplayEntry> {
    let displays = controller
        .and_then(ControllerSession::last_display_list)
        .unwrap_or_default();
    let active = controller.map_or(0, |c| c.welcome().display.display_id);
    session.displays = map_displays(&displays, active);
    session.display_report = DisplayReport::default();
    session.virtual_display_mode = VirtualDisplayMode::Off.as_str().to_owned();
    session.remote_vdd_ready = false;
    if let Some(report) = controller.and_then(ControllerSession::last_display_state) {
        record_display_report(session, report, String::new());
    }
    session.virtual_display_supported = controller.is_some_and(|c| {
        c.permission() == permission::CONTROL && c.peer_features().has(FEATURE_VIRTUAL_DISPLAY)
    });
    session.virtual_display_follow_supported = controller.is_some_and(can_follow_display);
    displays
}

pub(crate) fn can_follow_display(controller: &ControllerSession) -> bool {
    cfg!(any(windows, target_os = "macos"))
        && controller.permission() == permission::CONTROL
        && controller
            .peer_features()
            .has(FEATURE_VIRTUAL_DISPLAY | yq_core::protocol::FEATURE_VIRTUAL_DISPLAY_FOLLOW)
}

// The display may be larger than the decoded video. Only the receiver can
// publish a new frame or re-enable input after a screen transition.
fn record_display_report(
    session: &mut SessionSnapshot,
    report: RemoteDisplayState,
    message: String,
) {
    session.virtual_display_mode = report.mode.as_str().to_owned();
    session.remote_vdd_ready = report.driver_ready;
    session.display_report = DisplayReport {
        seq: session.display_report.seq.saturating_add(1),
        display_id: Some(report.active_display_id),
        width: report.width,
        height: report.height,
        message,
        ..DisplayReport::default()
    };
}

pub(crate) fn apply_virtual_display_state(
    state: &AppState,
    report: RemoteDisplayState,
    message: String,
) {
    apply_display_report(state, report, message, 0, false);
}

pub(crate) fn apply_display_report(
    state: &AppState,
    report: RemoteDisplayState,
    message: String,
    request_id: u64,
    accepted: bool,
) {
    state.update(|s| {
        if !message.trim().is_empty() {
            s.session.notice.clone_from(&message);
        }
        record_display_report(&mut s.session, report, message);
        s.session.display_report.request_id = request_id;
        s.session.display_report.accepted = accepted;
    });
}

/// Sends `ControlMessage::SetVirtualDisplay` from the controller session after
/// verifying `permission::CONTROL` and `FEATURE_VIRTUAL_DISPLAY`.
pub(crate) async fn send_controller_virtual_display(
    session: &Arc<ControllerSession>,
    state: &AppState,
    mode: VirtualDisplayMode,
    width: u16,
    height: u16,
    refresh_hz: u16,
) {
    if session.permission() != permission::CONTROL {
        state.update(|s| {
            s.session.notice = "仅观看模式下不可切换虚拟显示器".to_owned();
        });
        return;
    }
    if !session.peer_features().has(FEATURE_VIRTUAL_DISPLAY) {
        state.update(|s| {
            s.session.notice = "对端版本暂不支持虚拟显示器与扩展副屏".to_owned();
        });
        return;
    }
    if session
        .send_control(ControlMessage::SetVirtualDisplay {
            mode,
            width,
            height,
            refresh_hz,
        })
        .await
        .is_err()
    {
        state.update(|s| s.session.notice = "分辨率请求未送达，请重试画面或重新连接".to_owned());
    }
}

// ===========================================================================
// 4. Controlled-side virtual display session coordinator (Windows)
// ===========================================================================

#[cfg(windows)]
pub(crate) type ControlledSenderParams = (Codec, u32, AdaptMode, u32, bool);

#[cfg(windows)]
pub(crate) struct ControlledVddSession {
    ctrl: Arc<VirtualDisplayController>,
    announced_initial: bool,
    last_resize_id: u64,
}

#[cfg(windows)]
#[path = "vdisplay_follow.rs"]
mod follow;
#[cfg(all(windows, test))]
use follow::display_reply;

#[cfg(windows)]
impl ControlledVddSession {
    pub fn new(
        data_dir: PathBuf,
        initial_display_id: u8,
        initial_dims: (u16, u16),
    ) -> (Self, SessionVirtualDisplayGuard) {
        let ctrl = Arc::new(VirtualDisplayController::new(
            data_dir,
            initial_display_id,
            initial_dims,
        ));
        Self::with_controller(ctrl)
    }

    pub fn with_controller(
        ctrl: Arc<VirtualDisplayController>,
    ) -> (Self, SessionVirtualDisplayGuard) {
        let guard = ctrl.session_guard();
        (
            Self {
                ctrl,
                announced_initial: false,
                last_resize_id: 0,
            },
            guard,
        )
    }

    /// Ensures a headless host (`0` active physical displays) with VDD installed
    /// mounts a `1920x1080@60` fallback virtual display BEFORE `DxgiCapture::new`
    /// opens output duplication.
    pub fn prepare_headless_before_capture(
        &self,
        default_width: u16,
        default_height: u16,
    ) -> (u8, (u16, u16)) {
        match self.ctrl.ensure_headless_fallback() {
            Ok(Some(vout)) => {
                tracing::info!(
                    display_id = vout.display_id,
                    width = vout.width,
                    height = vout.height,
                    "检测到无物理显示器输出且已安装 VDD，已自动激活 1920x1080@60 保底虚拟屏"
                );
                (vout.display_id, (vout.width, vout.height))
            }
            Ok(None) => (0, (default_width, default_height)),
            Err(err) => {
                tracing::warn!(error = %err, "无屏主机自动挂载保底虚拟屏失败");
                (0, (default_width, default_height))
            }
        }
    }

    /// Sends the initial `VirtualDisplayState { mode: Off, driver_ready, ... }`
    /// exactly once as soon as the controller's `FEATURE_VIRTUAL_DISPLAY` bit
    /// is observed so `session.remoteVddReady` populates immediately.
    pub async fn announce_initial_if_needed(
        &mut self,
        session: &ControlledSession,
        current_display: u8,
        current_dims: (u16, u16),
    ) {
        if self.announced_initial || !session.peer_features().has(FEATURE_VIRTUAL_DISPLAY) {
            return;
        }
        self.announced_initial = true;
        let ctrl = Arc::clone(&self.ctrl);
        let Ok(st) =
            tokio::task::spawn_blocking(move || ctrl.initial_state(current_display, current_dims))
                .await
        else {
            return;
        };
        let _ = session
            .send_control(ControlMessage::VirtualDisplayState {
                mode: st.mode,
                driver_ready: st.driver_ready,
                active_display_id: st.active_display_id,
                width: st.width,
                height: st.height,
                message: st.message,
            })
            .await;
    }

    /// Processes an incoming `ControlMessage::SetVirtualDisplay`, enforcing
    /// `permission::CONTROL` and running the [`VirtualDisplayController`] state
    /// transition on Tokio's blocking pool.
    #[allow(clippy::too_many_arguments)]
    pub async fn handle_set_request(
        &self,
        session: &ControlledSession,
        mode: VirtualDisplayMode,
        width: u16,
        height: u16,
        refresh_hz: u16,
        current_display: u8,
        current_dims: (u16, u16),
    ) -> Result<VirtualDisplayOutcome, ControlMessage> {
        if session.granted() != permission::CONTROL {
            let ctrl = Arc::clone(&self.ctrl);
            let driver_ready = tokio::task::spawn_blocking(move || ctrl.detect_driver().ready)
                .await
                .unwrap_or(false);
            return Err(ControlMessage::VirtualDisplayState {
                mode: VirtualDisplayMode::Off,
                driver_ready,
                active_display_id: current_display,
                width: current_dims.0,
                height: current_dims.1,
                message: "当前会话为仅查看模式，无权切换虚拟显示器".to_owned(),
            });
        }
        let ctrl = Arc::clone(&self.ctrl);
        tokio::task::spawn_blocking(move || {
            ctrl.apply_mode(
                mode,
                width,
                height,
                refresh_hz,
                current_display,
                current_dims,
            )
        })
        .await
        .map_err(|err| ControlMessage::VirtualDisplayState {
            mode: VirtualDisplayMode::Off,
            driver_ready: false,
            active_display_id: current_display,
            width: current_dims.0,
            height: current_dims.1,
            message: format!("切换虚拟显示器任务异常：{err}"),
        })
    }
}

#[cfg(windows)]
pub(crate) struct BoxedEncoder(pub Box<dyn Encoder>);

#[cfg(windows)]
impl Encoder for BoxedEncoder {
    fn encode(
        &mut self,
        frame: CapturedFrame,
        force_keyframe: bool,
    ) -> Result<EncodedBytes, PlatformError> {
        self.0.encode(frame, force_keyframe)
    }

    fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) -> Result<bool, PlatformError> {
        self.0.set_bitrate_kbps(bitrate_kbps)
    }

    fn rebuild_at(&mut self, bitrate_kbps: u32) -> Result<(), PlatformError> {
        self.0.rebuild_at(bitrate_kbps)
    }

    fn rebuild_scaled(&mut self, bitrate_kbps: u32, scale: ScaleTier) -> Result<(), PlatformError> {
        self.0.rebuild_scaled(bitrate_kbps, scale)
    }

    fn set_intra_refresh(&mut self, period: Option<u32>) -> Result<bool, PlatformError> {
        self.0.set_intra_refresh(period)
    }

    fn capabilities(&self) -> EncoderCapabilities {
        self.0.capabilities()
    }
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn rebuild_sender_pipeline_with_retry(
    session: &Arc<ControlledSession>,
    sender: &mut Option<SenderHandle>,
    display_id: u8,
    codec: Codec,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    adapt: AdaptMode,
    max_fps: u32,
    rebuild_shrinks_frames: bool,
    refinement: StaticRefineConfig,
) -> Option<SenderHandle> {
    for attempt in 0..3 {
        if let Some(h) = rebuild_sender_pipeline(
            session,
            sender,
            display_id,
            codec,
            width,
            height,
            bitrate_kbps,
            adapt,
            max_fps,
            rebuild_shrinks_frames,
            refinement,
        )
        .await
        {
            return Some(h);
        }
        if attempt < 2 {
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }
    None
}

#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn rebuild_sender_pipeline(
    session: &Arc<ControlledSession>,
    sender: &mut Option<SenderHandle>,
    display_id: u8,
    codec: Codec,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    adapt: AdaptMode,
    max_fps: u32,
    rebuild_shrinks_frames: bool,
    refinement: StaticRefineConfig,
) -> Option<SenderHandle> {
    if let Some(old) = sender.take() {
        old.stop();
        let _ = tokio::time::timeout(Duration::from_secs(3), old.join()).await;
    }
    let rebuilt = tokio::task::spawn_blocking(move || {
        let gpu = pick_render_gpu()?;
        let capture =
            controlled_capture_for(&gpu, display_id, (u32::from(width), u32::from(height)))?;
        let encoder =
            controlled_encoder_for(&gpu, codec, width, height, bitrate_kbps, 600, max_fps)?;
        Ok::<_, PlatformError>((capture, encoder))
    })
    .await;
    match rebuilt {
        Ok(Ok((capture, encoder))) => match run_sender_with_refine(
            Arc::clone(session),
            capture,
            BoxedEncoder(encoder),
            SenderConfig {
                codec,
                bitrate_kbps,
                keyframe_interval: 0,
                max_fps,
                adapt,
                rebuild_shrinks_frames,
                intra_refresh: false,
                fec: yq_core::media::fec::FecConfig::default(),
            },
            refinement,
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
pub(crate) async fn enumerate_display_entries(gpu: &Gpu) -> Vec<DisplayEntry> {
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
pub(crate) fn find_display_rect(display_id: u8, displays: &[DisplayEntry]) -> Option<DisplayRect> {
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
pub(crate) fn compute_desktop_bounds(displays: &[DisplayEntry]) -> Option<DisplayRect> {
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

#[cfg(all(windows, test))]
#[path = "vdisplay_follow_tests.rs"]
mod follow_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_sanitize_vdisplay_requests_enforce_modes_even_dims_and_hz() {
        let (m, w, h, hz) = parse_virtual_display_request(" MATCH ", 1919, 1079, 119).unwrap();
        assert_eq!(m, VirtualDisplayMode::MatchClient);
        assert_eq!((w, h, hz), (1918, 1078, 120));

        let (m2, w2, h2, hz2) = parse_virtual_display_request("extend", 100, 100, 165).unwrap();
        assert_eq!(m2, VirtualDisplayMode::ExtendSecond);
        assert_eq!((w2, h2, hz2), (640, 480, 144));

        let (m3, w3, h3, hz3) = parse_virtual_display_request("off", 9999, 9999, 0).unwrap();
        assert_eq!(m3, VirtualDisplayMode::Off);
        assert_eq!((w3, h3, hz3), (3840, 2160, 60));

        assert!(parse_virtual_display_request("mirror", 1920, 1080, 60).is_err());
    }

    #[test]
    fn apply_and_reset_virtual_display_state_updates_session_and_notice() {
        let state = AppState::default();
        assert_eq!(state.snapshot().session.virtual_display_mode, "off");
        assert!(!state.snapshot().session.virtual_display_supported);
        assert!(!state.snapshot().session.remote_vdd_ready);

        state.update(|s| s.session.virtual_display_supported = true);
        let report = RemoteDisplayState {
            mode: VirtualDisplayMode::Off,
            driver_ready: true,
            active_display_id: 0,
            width: 1920,
            height: 1080,
        };
        apply_virtual_display_state(&state, report, String::new());
        let snap1 = state.snapshot();
        assert_eq!(snap1.session.virtual_display_mode, "off");
        assert!(snap1.session.remote_vdd_ready);
        assert_eq!(snap1.session.notice, "");

        apply_virtual_display_state(
            &state,
            RemoteDisplayState {
                mode: VirtualDisplayMode::ExtendSecond,
                active_display_id: 1,
                width: 2560,
                height: 1600,
                ..report
            },
            "已开启无线扩展副屏（显示屏 2 · 2560×1600）".to_owned(),
        );
        let snap2 = state.snapshot();
        assert_eq!(snap2.session.virtual_display_mode, "extend");
        assert!(snap2.session.remote_vdd_ready);
        assert!(snap2.session.notice.contains("无线扩展副屏"));
        let got = &snap2.session.display_report;
        assert_eq!(
            (got.seq, got.display_id, got.width, got.height),
            (2, Some(1), 2560, 1600)
        );
        assert_eq!(got.message, snap2.session.notice);
        assert_eq!(snap2.session.frame_seq, 0);
        assert_eq!(snap2.session.width, snap1.session.width);
        assert_eq!(snap2.session.height, snap1.session.height);

        state.update(|s| {
            reset_display_state(&mut s.session, None);
        });
        let snap3 = state.snapshot();
        assert_eq!(snap3.session.virtual_display_mode, "off");
        assert!(!snap3.session.virtual_display_supported);
        assert!(!snap3.session.remote_vdd_ready);
        assert_eq!(snap3.session.display_report.seq, 0);
        assert_eq!(snap3.session.display_report.display_id, None);
    }

    #[cfg(windows)]
    #[test]
    fn missing_bundled_vdd_inf_returns_friendly_guidance_without_uac() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::default());
        let err = dispatch_vdd_install_from_dir(&state, dir.path()).unwrap_err();
        assert_eq!(err, MISSING_BUNDLED_VDD_MSG);
        assert_eq!(state.snapshot().vdd.status_message, MISSING_BUNDLED_VDD_MSG);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn loopback_virtual_display_negotiation_emits_display_switched_and_recovers_on_drop() {
        exercise_late_virtual_display_announcement(permission::CONTROL).await;
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn loopback_virtual_display_early_state_cannot_grant_control_to_viewers() {
        exercise_late_virtual_display_announcement(permission::VIEW).await;
    }

    #[cfg(windows)]
    async fn exercise_late_virtual_display_announcement(grant: u8) {
        use std::time::{Duration, Instant};
        use yq_core::protocol::{
            Capabilities, DisplayEntry, DisplayInfo, FEATURE_VIRTUAL_DISPLAY_FOLLOW, our_features,
        };
        use yq_core::ticket::{TICKET_TTL, new_ticket};
        use yq_core::transport::controlled::{AcceptOutcome, VideoOffer, accept_controller_within};
        use yq_core::transport::controller::connect_controller_within;
        use yq_core::transport::{EndpointConfig, RelayOpt, build_endpoint};
        use yq_platform_windows::virtual_display::{FakeVddBackend, display_recovery_path};

        let dir = tempfile::tempdir().unwrap();
        let rec_path = display_recovery_path(dir.path());
        let (fake, fake_state) = FakeVddBackend::with_single_physical(true, Some(rec_path.clone()));
        let vdd_ctrl = Arc::new(VirtualDisplayController::with_backend(
            dir.path().to_path_buf(),
            Box::new(fake),
            0,
            (1920, 1080),
        ));

        let controlled_ep = build_endpoint(&EndpointConfig {
            relay: RelayOpt::Disabled,
            bind: Some("127.0.0.1:0".parse().unwrap()),
            accept: true,
            ..Default::default()
        })
        .await
        .unwrap();
        let controller_ep = build_endpoint(&EndpointConfig {
            relay: RelayOpt::Disabled,
            bind: Some("127.0.0.1:0".parse().unwrap()),
            accept: false,
            ..Default::default()
        })
        .await
        .unwrap();

        let token = [0x5Au8; 32];
        let ticket = new_ticket(controlled_ep.addr.clone(), token, TICKET_TTL).unwrap();
        let offer = VideoOffer {
            display: DisplayInfo {
                display_id: 0,
                width: 1920,
                height: 1080,
            },
            codec: Codec::H264,
            width: 1920,
            height: 1080,
        };

        let accepted_task = tokio::spawn({
            let ep = controlled_ep.clone();
            async move {
                accept_controller_within(
                    &ep,
                    token,
                    offer,
                    false,
                    Duration::from_secs(5),
                    our_features() | FEATURE_VIRTUAL_DISPLAY_FOLLOW,
                )
                .await
                .unwrap()
            }
        });

        let caps = Capabilities {
            codecs: vec![Codec::H264.as_u8()],
            max_width: 3840,
            max_height: 2160,
        };
        let controller = Arc::new(
            connect_controller_within(
                &controller_ep,
                &ticket,
                caps,
                grant,
                None,
                Duration::from_secs(5),
                Duration::from_secs(5),
                || {},
                our_features() & !FEATURE_VIRTUAL_DISPLAY,
            )
            .await
            .unwrap(),
        );
        let AcceptOutcome::Session(controlled) = accepted_task.await.unwrap() else {
            panic!("expected session");
        };
        let controlled = Arc::new(controlled);

        // Let the controlled side check for VDD support before the bit arrives.
        let deadline = Instant::now() + Duration::from_secs(3);
        while !controller.peer_features().has(FEATURE_VIRTUAL_DISPLAY)
            || controlled.peer_features().is_empty()
        {
            assert!(Instant::now() < deadline, "FEATURE_VIRTUAL_DISPLAY missing");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let mut controlled_rx = controlled.subscribe_control();
        let mut features = controlled.subscribe_peer_features();
        let mut observer = controller.subscribe_control();
        assert!(controller.last_virtual_display().is_none());
        let controller_state = AppState::default();

        let (mut vdd_sess, vdd_guard) =
            ControlledVddSession::with_controller(Arc::clone(&vdd_ctrl));

        vdd_sess
            .announce_initial_if_needed(&controlled, 0, (1920, 1080))
            .await;
        assert!(!vdd_sess.announced_initial);
        let resize = |request_id| ControlMessage::ResizeVirtualDisplay {
            request_id,
            display_id: 1,
            width: 1280,
            height: 720,
            refresh_hz: 60,
        };
        assert!(
            vdd_sess
                .handle_display_request(&controlled, resize(50), true, 1, (2560, 1600))
                .await
                .is_none()
        );
        assert_eq!(vdd_sess.last_resize_id, 0);
        controller
            .send_control(ControlMessage::Features {
                flags: our_features() | FEATURE_VIRTUAL_DISPLAY_FOLLOW,
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), features.changed())
            .await
            .unwrap()
            .unwrap();
        assert!(controlled.peer_features().has(FEATURE_VIRTUAL_DISPLAY));

        let primary = DisplayEntry::new(
            controller.welcome().display.clone(),
            "Primary".to_owned(),
            0,
            0,
            60_000,
            1000,
        );
        controlled
            .send_control(ControlMessage::DisplayList {
                displays: vec![primary.clone()],
            })
            .await
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), observer.recv())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::DisplayList { .. }
        ));

        // 1. Controlled announces initial `VirtualDisplayState { mode: Off, driver_ready: true }`.
        vdd_sess
            .announce_initial_if_needed(&controlled, 0, (1920, 1080))
            .await;
        let msg = tokio::time::timeout(Duration::from_secs(2), observer.recv())
            .await
            .unwrap()
            .unwrap();
        match msg {
            ControlMessage::VirtualDisplayState {
                mode,
                driver_ready,
                active_display_id,
                width,
                height,
                message,
            } => {
                assert_eq!(mode, VirtualDisplayMode::Off);
                assert!(driver_ready);
                assert_eq!((active_display_id, width, height), (0, 1920, 1080));
                assert!(message.is_empty());
            }
            other => panic!("expected initial VirtualDisplayState, got {other:?}"),
        }
        // The UI subscribes only after the initial announcement was delivered.
        drop(observer);
        let mut controller_rx = controller.subscribe_control();
        controller_state.update(|s| {
            let displays = reset_display_state(&mut s.session, Some(&controller));
            assert_eq!(displays.len(), 1);
        });
        let initial = controller_state.snapshot().session;
        assert_eq!(initial.displays.len(), 1);
        assert!(initial.displays[0].active);
        assert_eq!(initial.displays[0].name, "Primary");
        assert!(initial.remote_vdd_ready);
        let r = &initial.display_report;
        assert_eq!(
            (r.seq, r.display_id, r.width, r.height),
            (1, Some(0), 1920, 1080)
        );
        assert_eq!(initial.virtual_display_mode, "off");
        assert_eq!(
            initial.virtual_display_supported,
            grant == permission::CONTROL
        );
        assert_eq!(
            initial.virtual_display_follow_supported,
            grant == permission::CONTROL
        );
        if grant == permission::VIEW {
            let denied = vdd_sess
                .handle_display_request(&controlled, resize(1), true, 1, (2560, 1600))
                .await;
            assert!(matches!(
                denied,
                Some(Err(ControlMessage::VirtualDisplayResized {
                    request_id: 1,
                    accepted: false,
                    ..
                }))
            ));
            assert!(fake_state.lock().unwrap().ensure_calls.is_empty());
            controller_state.update(|s| {
                assert!(reset_display_state(&mut s.session, None).is_empty());
                assert!(s.session.displays.is_empty());
                assert!(!s.session.remote_vdd_ready);
            });
            controlled.close().await;
            let _ = controlled_ep.endpoint.close().await;
            let _ = controller_ep.endpoint.close().await;
            return;
        }

        // 2. Controller requests `ExtendSecond` at 2561x1601@120 -> sanitized to 2560x1600@120.
        let (_, sw, sh, shz) = parse_virtual_display_request("extend", 2561, 1601, 120).unwrap();
        send_controller_virtual_display(
            &controller,
            &controller_state,
            VirtualDisplayMode::ExtendSecond,
            sw,
            sh,
            shz,
        )
        .await;

        let req = loop {
            match tokio::time::timeout(Duration::from_secs(2), controlled_rx.recv())
                .await
                .unwrap()
                .unwrap()
            {
                m @ ControlMessage::SetVirtualDisplay { .. } => break m,
                _ => continue,
            }
        };
        let ControlMessage::SetVirtualDisplay {
            mode,
            width,
            height,
            refresh_hz,
        } = req
        else {
            unreachable!()
        };
        let outcome = vdd_sess
            .handle_set_request(
                &controlled,
                mode,
                width,
                height,
                refresh_hz,
                0,
                (1920, 1080),
            )
            .await
            .expect("SetVirtualDisplay should succeed on FakeVddBackend");
        assert!(outcome.should_switch_capture);
        assert_eq!(outcome.state.mode, VirtualDisplayMode::ExtendSecond);
        assert_eq!(outcome.state.active_display_id, 1);
        assert_eq!((outcome.state.width, outcome.state.height), (2560, 1600));
        assert!(rec_path.exists());

        // Controlled emits `DisplayList` + `DisplaySwitched` + `VirtualDisplayState`
        // (enforcing `[media/sender-rebuild-seq-reset]`).
        let entries = vec![
            primary,
            DisplayEntry::new(
                DisplayInfo {
                    display_id: 1,
                    width: 2560,
                    height: 1600,
                },
                "MttVDD Virtual Display".to_owned(),
                1920,
                0,
                120_000,
                1000,
            ),
        ];
        controlled
            .send_control(ControlMessage::DisplayList { displays: entries })
            .await
            .unwrap();
        controlled
            .send_control(ControlMessage::DisplaySwitched {
                display_id: outcome.state.active_display_id,
                width: outcome.state.width,
                height: outcome.state.height,
            })
            .await
            .unwrap();
        controlled
            .send_control(ControlMessage::VirtualDisplayState {
                mode: outcome.state.mode,
                driver_ready: outcome.state.driver_ready,
                active_display_id: outcome.state.active_display_id,
                width: outcome.state.width,
                height: outcome.state.height,
                message: outcome.state.message,
            })
            .await
            .unwrap();

        let mut saw_list = false;
        let mut saw_switched = false;
        let mut saw_vstate = false;
        while !(saw_list && saw_switched && saw_vstate) {
            match tokio::time::timeout(Duration::from_secs(2), controller_rx.recv())
                .await
                .unwrap()
                .unwrap()
            {
                ControlMessage::DisplayList { displays } => {
                    assert_eq!(displays.len(), 2);
                    saw_list = true;
                }
                ControlMessage::DisplaySwitched {
                    display_id,
                    width,
                    height,
                } => {
                    assert_eq!((display_id, width, height), (1, 2560, 1600));
                    saw_switched = true;
                }
                ControlMessage::VirtualDisplayState {
                    mode,
                    driver_ready,
                    active_display_id,
                    width,
                    height,
                    message,
                } => {
                    apply_virtual_display_state(
                        &controller_state,
                        RemoteDisplayState {
                            mode,
                            driver_ready,
                            active_display_id,
                            width,
                            height,
                        },
                        message,
                    );
                    saw_vstate = true;
                }
                _ => {}
            }
        }
        assert_eq!(
            controller_state.snapshot().session.virtual_display_mode,
            "extend"
        );
        assert_eq!(
            controller.last_virtual_display(),
            Some((VirtualDisplayMode::ExtendSecond, true))
        );
        assert!(
            controller_state
                .snapshot()
                .session
                .notice
                .contains("无线扩展副屏")
        );

        // 3. Only a live, matching capture accepts window-follow requests.
        for (id, live, screen) in [(0, true, 1), (1, false, 1), (2, true, 0)] {
            assert!(matches!(vdd_sess.handle_display_request(
                &controlled, resize(id), live, screen, (2560, 1600),
            ).await, Some(Err(ControlMessage::VirtualDisplayResized {
                request_id, accepted: false, .. })) if request_id == id));
        }
        let request_id = 3;
        controller.send_control(resize(request_id)).await.unwrap();
        let incoming = tokio::time::timeout(Duration::from_secs(2), controlled_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(incoming, resize(request_id));
        let resized = vdd_sess
            .handle_display_request(&controlled, incoming, true, 1, (2560, 1600))
            .await
            .unwrap()
            .unwrap();
        assert!(resized.should_switch_capture);
        assert_eq!((resized.state.width, resized.state.height), (1280, 720));
        controlled
            .send_control(ControlMessage::DisplaySwitched {
                display_id: 1,
                width: resized.state.width,
                height: resized.state.height,
            })
            .await
            .unwrap();
        controlled
            .send_control(display_reply(resized.state, Some(request_id), true))
            .await
            .unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), controller_rx.recv())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::DisplaySwitched {
                display_id: 1,
                width: 1280,
                height: 720
            }
        ));
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), controller_rx.recv())
                .await
                .unwrap()
                .unwrap(),
            ControlMessage::VirtualDisplayResized {
                request_id: 3,
                accepted: true,
                mode: VirtualDisplayMode::ExtendSecond,
                driver_ready: true,
                active_display_id: 1,
                width: 1280,
                height: 720,
                ..
            }
        ));
        assert!(matches!(
            vdd_sess
                .handle_display_request(&controlled, resize(request_id), true, 1, (1280, 720),)
                .await,
            Some(Err(ControlMessage::VirtualDisplayResized {
                request_id: 3,
                accepted: false,
                ..
            }))
        ));
        assert_eq!(fake_state.lock().unwrap().ensure_calls.len(), 1);

        let restored = vdd_sess
            .rollback_resize(1, (1280, 720), (2560, 1600), 120)
            .await
            .expect("return to last working virtual resolution");
        assert_eq!((restored.width, restored.height), (2560, 1600));
        assert_eq!(fake_state.lock().unwrap().outputs[1].refresh_hz, 120);
        assert!(matches!(
            display_reply(restored, Some(request_id), false),
            ControlMessage::VirtualDisplayResized {
                request_id: 3,
                accepted: false,
                ..
            }
        ));

        // 4. Session teardown restores the physical topology and removes the recovery file.
        drop(vdd_guard);
        assert!(!rec_path.exists());
        assert_eq!(fake_state.lock().unwrap().outputs.len(), 1);
        assert_eq!(fake_state.lock().unwrap().restore_calls, 1);

        controlled.close().await;
        let _ = controlled_ep.endpoint.close().await;
        let _ = controller_ep.endpoint.close().await;
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn loopback_vdd_absent_and_view_only_refuse_safely_without_mutating_host() {
        use std::time::{Duration, Instant};
        use yq_core::protocol::{Capabilities, DisplayInfo, our_features};
        use yq_core::ticket::{TICKET_TTL, new_ticket};
        use yq_core::transport::controlled::{AcceptOutcome, VideoOffer, accept_controller_within};
        use yq_core::transport::controller::connect_controller;
        use yq_core::transport::{EndpointConfig, RelayOpt, build_endpoint};
        use yq_platform_windows::virtual_display::{
            EXTEND_NO_VDD_MSG, FakeVddBackend, MATCH_NO_VDD_MSG, display_recovery_path,
        };

        let dir = tempfile::tempdir().unwrap();
        let rec_path = display_recovery_path(dir.path());
        let (fake, fake_state) =
            FakeVddBackend::with_single_physical(false, Some(rec_path.clone()));
        let vdd_ctrl = Arc::new(VirtualDisplayController::with_backend(
            dir.path().to_path_buf(),
            Box::new(fake),
            0,
            (1920, 1080),
        ));

        let controlled_ep = build_endpoint(&EndpointConfig {
            relay: RelayOpt::Disabled,
            bind: Some("127.0.0.1:0".parse().unwrap()),
            accept: true,
            ..Default::default()
        })
        .await
        .unwrap();
        let controller_ep = build_endpoint(&EndpointConfig {
            relay: RelayOpt::Disabled,
            bind: Some("127.0.0.1:0".parse().unwrap()),
            accept: false,
            ..Default::default()
        })
        .await
        .unwrap();

        let token = [0x99u8; 32];
        let ticket = new_ticket(controlled_ep.addr.clone(), token, TICKET_TTL).unwrap();
        let offer = VideoOffer {
            display: DisplayInfo {
                display_id: 0,
                width: 1920,
                height: 1080,
            },
            codec: Codec::H264,
            width: 1920,
            height: 1080,
        };

        let accepted_task = tokio::spawn({
            let ep = controlled_ep.clone();
            async move {
                accept_controller_within(
                    &ep,
                    token,
                    offer,
                    false,
                    Duration::from_secs(5),
                    our_features(),
                )
                .await
                .unwrap()
            }
        });
        let caps = Capabilities {
            codecs: vec![Codec::H264.as_u8()],
            max_width: 3840,
            max_height: 2160,
        };
        let controller = Arc::new(
            connect_controller(&controller_ep, &ticket, caps, permission::CONTROL, None)
                .await
                .unwrap(),
        );
        let AcceptOutcome::Session(controlled) = accepted_task.await.unwrap() else {
            panic!("expected session");
        };
        let controlled = Arc::new(controlled);
        let deadline = Instant::now() + Duration::from_secs(3);
        while !controller.peer_features().has(FEATURE_VIRTUAL_DISPLAY)
            || !controlled.peer_features().has(FEATURE_VIRTUAL_DISPLAY)
        {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let (vdd_sess, _guard) = ControlledVddSession::with_controller(vdd_ctrl);
        let out_match = vdd_sess
            .handle_set_request(
                &controlled,
                VirtualDisplayMode::MatchClient,
                2560,
                1600,
                120,
                0,
                (1920, 1080),
            )
            .await
            .unwrap();
        assert!(!out_match.should_switch_capture);
        assert_eq!(out_match.state.mode, VirtualDisplayMode::Off);
        assert!(!out_match.state.driver_ready);
        assert_eq!(out_match.state.message, MATCH_NO_VDD_MSG);

        let out_ext = vdd_sess
            .handle_set_request(
                &controlled,
                VirtualDisplayMode::ExtendSecond,
                2560,
                1600,
                120,
                0,
                (1920, 1080),
            )
            .await
            .unwrap();
        assert!(!out_ext.should_switch_capture);
        assert_eq!(out_ext.state.mode, VirtualDisplayMode::Off);
        assert_eq!(out_ext.state.message, EXTEND_NO_VDD_MSG);
        assert!(!rec_path.exists());
        assert!(fake_state.lock().unwrap().ensure_calls.is_empty());

        let state = AppState::default();
        apply_virtual_display_state(
            &state,
            RemoteDisplayState {
                mode: out_ext.state.mode,
                driver_ready: out_ext.state.driver_ready,
                active_display_id: out_ext.state.active_display_id,
                width: out_ext.state.width,
                height: out_ext.state.height,
            },
            out_ext.state.message,
        );
        assert_eq!(state.snapshot().session.virtual_display_mode, "off");
        assert!(!state.snapshot().session.remote_vdd_ready);
        assert_eq!(state.snapshot().session.notice, EXTEND_NO_VDD_MSG);

        controlled.close().await;
        let _ = controlled_ep.endpoint.close().await;
        let _ = controller_ep.endpoint.close().await;
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn vdd_install_online_fallback_tracks_busy_verifies_sha256_extracts_inf_and_rejects_tampering()
     {
        use flate2::Compression;
        use flate2::Crc;
        use flate2::write::DeflateEncoder;
        use sha2::{Digest, Sha256};
        use std::io::Write as _;
        use std::time::{Duration, Instant};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        fn make_single_file_zip(name: &str, data: &[u8]) -> Vec<u8> {
            let mut crc = Crc::new();
            crc.update(data);
            let crc32 = crc.sum();
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(data).unwrap();
            let comp = enc.finish().unwrap();
            let nb = name.as_bytes();
            let mut out = Vec::new();
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&8u16.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&crc32.to_le_bytes());
            out.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(nb.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(nb);
            out.extend_from_slice(&comp);
            let cd_off = out.len() as u32;
            let mut cd = Vec::new();
            cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&8u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&crc32.to_le_bytes());
            cd.extend_from_slice(&(comp.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(nb.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(nb);
            let cd_len = cd.len() as u32;
            out.extend_from_slice(&cd);
            out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&cd_len.to_le_bytes());
            out.extend_from_slice(&cd_off.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out
        }

        async fn serve_bytes_once(body: Vec<u8>) -> String {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            tokio::spawn(async move {
                if let Ok((mut sock, _)) = listener.accept().await {
                    let mut r = [0u8; 512];
                    let _ = sock.read(&mut r).await;
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                }
            });
            format!("http://{addr}/vdd.zip")
        }

        let zip = make_single_file_zip(
            "MttVDD/MttVDD.inf",
            b"[Version]\r\nSignature=\"$WINDOWS NT$\"\r\n",
        );
        let digest: [u8; 32] = Sha256::digest(&zip).into();
        let sha_hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();

        // Check serde backward-compat for `VddSnapshot.busy` (`#[serde(default)]`).
        let legacy: VddSnapshot = serde_json::from_str(
            r#"{"supported":true,"installed":false,"backend":"","statusMessage":"ok"}"#,
        )
        .unwrap();
        assert!(!legacy.busy);

        let exe_dir = tempfile::tempdir().unwrap();
        let data_dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::default());

        // 1. Valid local HTTP download -> `busy = true` -> extract `.inf` -> mock pnp_runner -> `busy = false`.
        let url_ok = serve_bytes_once(zip.clone()).await;
        let spec_ok = VddPackageSpec {
            arch: "x86_64",
            urls: vec![url_ok],
            expected_sha256_hex: sha_hex.clone(),
            connect_timeout: Duration::from_secs(3),
            total_timeout: Duration::from_secs(5),
        };
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
        let installed_inf = Arc::new(std::sync::Mutex::new(None::<PathBuf>));
        let installed_inf_clone = Arc::clone(&installed_inf);

        dispatch_vdd_install_with_runner(
            &state,
            exe_dir.path(),
            data_dir.path(),
            Some(spec_ok),
            false,
            move |inf_path| {
                let _ = gate_rx.recv_timeout(Duration::from_secs(3));
                *installed_inf_clone.lock().unwrap() = Some(inf_path.to_path_buf());
                Ok("模拟 pnputil 驱动安装成功".to_owned())
            },
        )
        .unwrap();

        assert!(
            state.snapshot().vdd.busy,
            "vdd.busy must be true while active"
        );
        // Double-click while busy is rejected cleanly.
        assert!(dispatch_vdd_install_from_dir(&state, exe_dir.path()).is_err());
        // `refresh_local_vdd` preserves `busy == true`.
        assert!(refresh_local_vdd(&state).busy);

        let _ = gate_tx.send(());
        let deadline = Instant::now() + Duration::from_secs(5);
        while state.snapshot().vdd.busy {
            assert!(Instant::now() < deadline, "vdd install did not finish");
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let landed_inf = installed_inf
            .lock()
            .unwrap()
            .clone()
            .expect("pnp_runner invoked");
        assert!(landed_inf.is_file());
        let result = state.snapshot().vdd;
        assert!(
            result
                .status_message
                .starts_with("模拟 pnputil 驱动安装成功。")
        );
        assert!(result.status_message.len() > "模拟 pnputil 驱动安装成功。".len());
        assert!(landed_inf.starts_with(data_dir.path().join("drivers").join("vdd")));

        // 2. Tampered SHA-256 download (fresh empty data_dir) -> rejected before `pnp_runner`, `busy = false`.
        let data_dir2 = tempfile::tempdir().unwrap();
        let mut tampered = zip;
        tampered[10] ^= 0x55;
        let url_bad = serve_bytes_once(tampered).await;
        let spec_bad = VddPackageSpec {
            arch: "x86_64",
            urls: vec![url_bad],
            expected_sha256_hex: sha_hex,
            connect_timeout: Duration::from_secs(3),
            total_timeout: Duration::from_secs(5),
        };
        let pnp_called = Arc::new(AtomicBool::new(false));
        let pnp_called_clone = Arc::clone(&pnp_called);
        dispatch_vdd_install_with_runner(
            &state,
            exe_dir.path(),
            data_dir2.path(),
            Some(spec_bad),
            false,
            move |_| {
                pnp_called_clone.store(true, Ordering::Release);
                Ok("should never run".to_owned())
            },
        )
        .unwrap();

        let deadline2 = Instant::now() + Duration::from_secs(5);
        while state.snapshot().vdd.busy {
            assert!(
                Instant::now() < deadline2,
                "tampered vdd install did not finish"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(!pnp_called.load(Ordering::Acquire));
        assert!(state.snapshot().vdd.status_message.contains("SHA-256"));
        assert!(!data_dir2.path().join("drivers").join("vdd").exists());
    }
}
