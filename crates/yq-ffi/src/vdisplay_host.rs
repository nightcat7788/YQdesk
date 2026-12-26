//! Virtual display FFI host: local VDD driver probe & UAC `.inf` install
//! coordinator, controller-side `SetVirtualDisplay` / `VirtualDisplayState`
//! state synchronization, controlled-side `VirtualDisplayController` session
//! glue, and pure controller session helpers extracted to keep every source
//! file well below the 2,000-line ceiling.

#[cfg(windows)]
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};

use yq_core::panel::PanelNumbers;
use yq_core::protocol::{
    Codec, ColorMode, ControlMessage, CursorShape, FEATURE_VIRTUAL_DISPLAY, QualityTier,
    VirtualDisplayMode, permission,
};
use yq_core::transport::controller::ControllerSession;
use yq_core::transport::{ConnectionInfo, PathKind};

use crate::state::{AppState, SessionSnapshot, VddSnapshot};

#[cfg(windows)]
use std::time::Duration;
#[cfg(windows)]
use tokio::sync::watch;
#[cfg(windows)]
use yq_core::media::recv::ReceiverSnapshot;
#[cfg(windows)]
use yq_core::media::send::{AdaptMode, SenderConfig, SenderHandle, SenderSnapshot, run_sender};
#[cfg(windows)]
use yq_core::platform::{
    CapturedFrame, EncodedBytes, Encoder, EncoderCapabilities, PlatformError, ScaleTier,
};
#[cfg(windows)]
use yq_core::protocol::DisplayEntry;
#[cfg(windows)]
use yq_core::transport::controlled::ControlledSession;
#[cfg(windows)]
use yq_platform_windows::capture_dxgi::DxgiCapture;
#[cfg(windows)]
use yq_platform_windows::gpu::{Gpu, pick_render_gpu};
#[cfg(windows)]
use yq_platform_windows::input::{DisplayMap, DisplayRect, virtual_desktop_bounds};
#[cfg(windows)]
use yq_platform_windows::media::{controlled_encoder_for, enumerate_displays};
#[cfg(windows)]
use yq_platform_windows::virtual_display::{
    MISSING_BUNDLED_VDD_MSG, SessionVirtualDisplayGuard, VddDriverInfo, VirtualDisplayController,
    VirtualDisplayOutcome, detect_vdd_driver, find_bundled_vdd_inf, install_bundled_vdd_driver,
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

pub(crate) fn codec_for_color_mode(mode: ColorMode) -> Codec {
    match mode {
        ColorMode::Yuv444 => Codec::Yuv444,
        ColorMode::Yuv420 => Codec::H264,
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

#[cfg(windows)]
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
pub(crate) fn refresh_local_vdd(state: &AppState) -> VddSnapshot {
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

/// Dispatches `{"op": "vdd_install"}` using the running executable's directory.
pub(crate) fn dispatch_vdd_install(state: &Arc<AppState>) -> Result<String, String> {
    #[cfg(windows)]
    {
        let exe_dir = resolve_exe_dir();
        dispatch_vdd_install_from_dir(state, &exe_dir)
    }
    #[cfg(not(windows))]
    {
        let msg = "当前平台暂不支持安装 Windows 虚拟显示器驱动".to_owned();
        state.update(|s| s.vdd.status_message = msg.clone());
        Err(msg)
    }
}

#[cfg(windows)]
pub(crate) fn dispatch_vdd_install_from_dir(
    state: &Arc<AppState>,
    exe_dir: &Path,
) -> Result<String, String> {
    if find_bundled_vdd_inf(exe_dir).is_none() {
        let msg = MISSING_BUNDLED_VDD_MSG.to_owned();
        state.update(|s| s.vdd.status_message = msg.clone());
        return Err(msg);
    }

    if VDD_INSTALL_BUSY
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err("正在安装虚拟显示器驱动，请稍候".to_owned());
    }

    state.update(|s| {
        s.vdd.status_message = "等待管理员授权并安装虚拟显示器驱动…".to_owned();
    });

    let state_clone = Arc::clone(state);
    let dir_owned = exe_dir.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("yq-vdd-install".into())
        .spawn(move || {
            struct BusyGuard;
            impl Drop for BusyGuard {
                fn drop(&mut self) {
                    VDD_INSTALL_BUSY.store(false, Ordering::Release);
                }
            }
            let _guard = BusyGuard;
            let outcome = install_bundled_vdd_driver(&dir_owned);
            let mut snap = vdd_info_to_snapshot(detect_vdd_driver());
            match outcome {
                Ok(ok_msg) => {
                    if !snap.installed {
                        snap.status_message = ok_msg;
                    }
                }
                Err(err_msg) => {
                    snap.status_message = err_msg;
                }
            }
            state_clone.update(|s| s.vdd = snap);
        });

    if let Err(err) = spawned {
        VDD_INSTALL_BUSY.store(false, Ordering::Release);
        let msg = format!("无法启动驱动安装线程：{err}");
        state.update(|s| s.vdd.status_message = msg.clone());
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

/// Resets `SessionSnapshot` virtual display fields on connect, reconnect, or
/// disconnect.
pub(crate) fn reset_virtual_display_state(session: &mut SessionSnapshot, clear_supported: bool) {
    session.virtual_display_mode = VirtualDisplayMode::Off.as_str().to_owned();
    session.remote_vdd_ready = false;
    if clear_supported {
        session.virtual_display_supported = false;
    }
}

/// Applies an incoming `ControlMessage::VirtualDisplayState` onto `AppState`,
/// writing any non-empty `message` into `session.notice` for HUD toast feedback.
pub(crate) fn apply_virtual_display_state(
    state: &AppState,
    mode: VirtualDisplayMode,
    driver_ready: bool,
    message: String,
) {
    let mode_str = mode.as_str().to_owned();
    state.update(|s| {
        s.session.virtual_display_mode = mode_str;
        s.session.remote_vdd_ready = driver_ready;
        if !message.trim().is_empty() {
            s.session.notice = message;
        }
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
    let _ = session
        .send_control(ControlMessage::SetVirtualDisplay {
            mode,
            width,
            height,
            refresh_hz,
        })
        .await;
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
}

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
            let driver_ready = tokio::task::spawn_blocking(move || ctrl.detect_driver().installed)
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

    /// Executes `SetVirtualDisplay` end-to-end on the controlled session:
    /// refreshes `DisplayList`, updates `DisplayMap`, rebuilds `run_sender`,
    /// and emits `DisplaySwitched` before `VirtualDisplayState` whenever the
    /// active display or resolution changed (`[media/sender-rebuild-seq-reset]`).
    #[allow(clippy::too_many_arguments)]
    pub async fn apply_and_sync_pipeline(
        &self,
        session: &Arc<ControlledSession>,
        gpu: &Gpu,
        entries: &mut Vec<DisplayEntry>,
        display_map: &DisplayMap,
        sender: &mut Option<SenderHandle>,
        snapshot: &mut Option<watch::Receiver<SenderSnapshot>>,
        current_display: &mut u8,
        current_dims: &mut (u16, u16),
        sender_params: ControlledSenderParams,
        mode: VirtualDisplayMode,
        width: u16,
        height: u16,
        refresh_hz: u16,
    ) {
        let outcome = match self
            .handle_set_request(
                session,
                mode,
                width,
                height,
                refresh_hz,
                *current_display,
                *current_dims,
            )
            .await
        {
            Ok(out) => out,
            Err(refusal) => {
                let _ = session.send_control(refusal).await;
                return;
            }
        };

        let mut st = outcome.state;
        if outcome.should_switch_capture {
            *entries = enumerate_display_entries(gpu).await;
            let target_id = st.active_display_id;
            let (w, h) = entries
                .iter()
                .find(|d| d.info.display_id == target_id)
                .map(|d| (d.info.width, d.info.height))
                .unwrap_or((st.width, st.height));
            let _ = session
                .send_control(ControlMessage::DisplayList {
                    displays: entries.clone(),
                })
                .await;
            if let (Some(rect), Some(desktop)) = (
                find_display_rect(target_id, entries),
                virtual_desktop_bounds().or_else(|| compute_desktop_bounds(entries)),
            ) {
                display_map.set(rect, desktop);
            }
            if sender.is_some() {
                let (codec, bitrate_kbps, adapt, max_fps, rebuild_shrinks) = sender_params;
                if let Some(new_sender) = rebuild_sender_pipeline_with_retry(
                    session,
                    sender,
                    target_id,
                    codec,
                    w,
                    h,
                    bitrate_kbps,
                    adapt,
                    max_fps,
                    rebuild_shrinks,
                )
                .await
                {
                    *snapshot = Some(new_sender.snapshot.clone());
                    *sender = Some(new_sender);
                    *current_display = target_id;
                    *current_dims = (w, h);
                    st.active_display_id = target_id;
                    st.width = w;
                    st.height = h;
                    let _ = session
                        .send_control(ControlMessage::DisplaySwitched {
                            display_id: target_id,
                            width: w,
                            height: h,
                        })
                        .await;
                } else {
                    st.mode = VirtualDisplayMode::Off;
                    st.active_display_id = *current_display;
                    st.width = current_dims.0;
                    st.height = current_dims.1;
                    st.message = "虚拟显示器采集管线重建失败，请重试".to_owned();
                }
            } else {
                *current_display = target_id;
                *current_dims = (w, h);
                st.active_display_id = target_id;
                st.width = w;
                st.height = h;
            }
        }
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
) -> Option<SenderHandle> {
    if let Some(old) = sender.take() {
        old.stop();
        let _ = tokio::time::timeout(Duration::from_secs(3), old.join()).await;
    }
    let rebuilt = tokio::task::spawn_blocking(move || {
        let gpu = pick_render_gpu()?;
        let capture = Box::new(DxgiCapture::new(&gpu, display_id)?);
        let encoder =
            controlled_encoder_for(&gpu, codec, width, height, bitrate_kbps, 120, max_fps)?;
        Ok::<_, PlatformError>((capture, encoder))
    })
    .await;
    match rebuilt {
        Ok(Ok((capture, encoder))) => match run_sender(
            Arc::clone(session),
            capture,
            BoxedEncoder(encoder),
            SenderConfig {
                codec,
                bitrate_kbps,
                keyframe_interval: 120,
                max_fps,
                adapt,
                rebuild_shrinks_frames,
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
        apply_virtual_display_state(&state, VirtualDisplayMode::Off, true, String::new());
        let snap1 = state.snapshot();
        assert_eq!(snap1.session.virtual_display_mode, "off");
        assert!(snap1.session.remote_vdd_ready);
        assert_eq!(snap1.session.notice, "");

        apply_virtual_display_state(
            &state,
            VirtualDisplayMode::ExtendSecond,
            true,
            "已开启无线扩展副屏（显示屏 2 · 2560×1600）".to_owned(),
        );
        let snap2 = state.snapshot();
        assert_eq!(snap2.session.virtual_display_mode, "extend");
        assert!(snap2.session.remote_vdd_ready);
        assert!(snap2.session.notice.contains("无线扩展副屏"));

        state.update(|s| reset_virtual_display_state(&mut s.session, true));
        let snap3 = state.snapshot();
        assert_eq!(snap3.session.virtual_display_mode, "off");
        assert!(!snap3.session.virtual_display_supported);
        assert!(!snap3.session.remote_vdd_ready);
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
        use std::time::{Duration, Instant};
        use yq_core::protocol::{Capabilities, DisplayEntry, DisplayInfo, our_features};
        use yq_core::ticket::{TICKET_TTL, new_ticket};
        use yq_core::transport::controlled::{AcceptOutcome, VideoOffer, accept_controller_within};
        use yq_core::transport::controller::connect_controller;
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

        // Wait for mutual `FEATURE_VIRTUAL_DISPLAY` announcement.
        let deadline = Instant::now() + Duration::from_secs(3);
        while !controller.peer_features().has(FEATURE_VIRTUAL_DISPLAY)
            || !controlled.peer_features().has(FEATURE_VIRTUAL_DISPLAY)
        {
            assert!(Instant::now() < deadline, "FEATURE_VIRTUAL_DISPLAY missing");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let mut controller_rx = controller.subscribe_control();
        let mut controlled_rx = controlled.subscribe_control();
        let controller_state = AppState::default();

        let (mut vdd_sess, vdd_guard) =
            ControlledVddSession::with_controller(Arc::clone(&vdd_ctrl));

        // 1. Controlled announces initial `VirtualDisplayState { mode: Off, driver_ready: true }`.
        vdd_sess
            .announce_initial_if_needed(&controlled, 0, (1920, 1080))
            .await;
        let msg = tokio::time::timeout(Duration::from_secs(2), controller_rx.recv())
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
                apply_virtual_display_state(&controller_state, mode, driver_ready, message);
            }
            other => panic!("expected initial VirtualDisplayState, got {other:?}"),
        }
        assert!(controller_state.snapshot().session.remote_vdd_ready);
        assert_eq!(
            controller_state.snapshot().session.virtual_display_mode,
            "off"
        );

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
            DisplayEntry::new(
                DisplayInfo {
                    display_id: 0,
                    width: 1920,
                    height: 1080,
                },
                "Primary".to_owned(),
                0,
                0,
                60_000,
                1000,
            ),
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
                    message,
                    ..
                } => {
                    apply_virtual_display_state(&controller_state, mode, driver_ready, message);
                    saw_vstate = true;
                }
                _ => {}
            }
        }
        assert_eq!(
            controller_state.snapshot().session.virtual_display_mode,
            "extend"
        );
        assert!(
            controller_state
                .snapshot()
                .session
                .notice
                .contains("无线扩展副屏")
        );

        // 3. Session teardown drops `vdd_guard` -> immediately restores physical topology & deletes recovery file!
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
            out_ext.state.mode,
            out_ext.state.driver_ready,
            out_ext.state.message,
        );
        assert_eq!(state.snapshot().session.virtual_display_mode, "off");
        assert!(!state.snapshot().session.remote_vdd_ready);
        assert_eq!(state.snapshot().session.notice, EXTEND_NO_VDD_MSG);

        controlled.close().await;
        let _ = controlled_ep.endpoint.close().await;
        let _ = controller_ep.endpoint.close().await;
    }
}
