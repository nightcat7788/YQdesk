//! Controller-side remote session host: single-flight target resolution
//! (ticket / 9-digit directory short ID / LAN mDNS), pin-alert verification,
//! `supervise_sessions` reconnect supervision, hardware decode + zero-copy
//! [`FlutterDxgiPresenter`] video pipeline, audio receiver, clipboard sync,
//! multi-display switching, and zero-JSON low-latency input forwarding.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use iroh::{EndpointAddr, EndpointId, SecretKey};
use tokio::sync::{mpsc, watch};
use yq_core::clock::monotonic_ns;
use yq_core::discovery::{self, LanDevice};
use yq_core::panel::format_hud_telemetry;
use yq_core::pin::PinStore;
use yq_core::protocol::{
    Capabilities, Codec, ColorMode, ControlMessage, DisplayEntry, FEATURE_FILE_TRANSFER,
    FEATURE_GAMEPAD, FEATURE_HIGH_FPS, FEATURE_MAC_HOST, FEATURE_PORT_FORWARD,
    FEATURE_PRIVACY_MODE, FEATURE_QUALITY_TIER, FEATURE_REMOTE_POWER, FEATURE_TERMINAL,
    FEATURE_TRUE_COLOR_444, FEATURE_VIRTUAL_DISPLAY, FEATURE_WOL_RELAY, PowerAction, QualityTier,
    VirtualDisplayMode, permission,
};
use yq_core::settings::{SettingsStore, parse_share_text};
use yq_core::ticket::Ticket;
use yq_core::transport::RouteKind;
use yq_core::transport::controller::{
    ConnectError, ControllerSession, PasswordInput, SessionEvent, supervise_sessions,
};
use yq_core::transport::pin_alert::{PinAnswer, connect_trusting_new_key};

use crate::auth_store::{DirectoryHandle, NO_SERVER_HINT, record_recent_device};
use crate::clipboard_host::{ClipboardHostCmd, ControllerClipboardHost};
use crate::connection_trace::{ConnectionTrace, FailureReason, Stage};
use crate::file_host::{ControllerFileHost, FileHostCmd};
use crate::gamepad_host::ControllerGamepadHost;
pub use crate::input_sink::LiveInputSink;
#[cfg(test)]
pub(crate) use crate::input_sink::{map_mouse_button, norm_coord, remap_mac_key};
use crate::mac_desktop;
use crate::p2p_upgrade::{GnbRedial, UpgradeDecision, session_route};
use crate::port_forward_host::PortForwardCoordinator;
use crate::presence_host::LanDiscoveryCache;
use crate::preset_host::MacroReplayCoordinator;
use crate::state::{
    AppState, FrameStats, PinAlertSnapshot, SessionSnapshot, TargetKind, classify_target,
    format_elapsed, friendly_connect_error, map_displays, normalize_share_whitespace,
    normalize_short_id, short_id, signal_for, unix_ms_now,
};
use crate::terminal_host::{
    ControllerTerminalState, REFUSE_READ_ONLY, TERMINAL_CHUNK_MAX, split_utf8_chunks,
};
#[cfg(any(windows, target_os = "macos"))]
use crate::vdisplay_host::build_panel_numbers;
pub(crate) use crate::vdisplay_host::{
    apply_remote_cursor_state, reset_remote_cursor_state, should_rebuild_receiver_for_quality,
    should_send_quality_tier,
};
use crate::vdisplay_host::{
    apply_virtual_display_state, codec_for_color_mode, empty_panel_numbers, reset_display_state,
    send_controller_virtual_display, unquote_key,
};
use crate::video_surface::VideoSurfaceBridge;

#[cfg(any(windows, target_os = "macos"))]
use crate::controller_media::{
    DisplayWait, ResumeAck, SWITCH_TIMEOUT, accept_desktop_frame, invalidate_desktop,
    rebuild_desktop_receiver, report_video_failure, stop_desktop_receiver,
    teardown_desktop_session,
};
#[cfg(windows)]
use crate::controller_media::{build_windows_receiver, handle_audio_toggle_windows};
#[cfg(any(windows, target_os = "macos"))]
use yq_core::audio::recv::AudioReceiverHandle;
#[cfg(any(windows, target_os = "macos"))]
use yq_core::media::recv::ReceiverHandle;
#[cfg(windows)]
use yq_platform_windows::gpu::pick_render_gpu;

const LAN_BROWSE_WINDOW: Duration = Duration::from_secs(2);
const TEARDOWN_BOUND: Duration = Duration::from_secs(3);
const STATS_INTERVAL: Duration = Duration::from_millis(200);
const KEYFRAME_WAIT_NOTICE: &str = "画面中断，等待恢复…";

#[derive(Debug)]
enum SessionControlCmd {
    SelectDisplay(u8),
    SetAudio(bool),
    SetRemoteMute(bool),
    SetRelativeMouse(bool),
    SetQualityTier(QualityTier),
    SetColorMode(ColorMode),
    SetTargetFps(u16),
    SetGamepadEnabled(bool),
    SetPrivacyMode(bool),
    RemotePower {
        action: PowerAction,
        session_id: String,
        queued_at_ns: u64,
    },
    SetVirtualDisplay {
        mode: VirtualDisplayMode,
        width: u16,
        height: u16,
        refresh_hz: u16,
    },
    #[cfg(any(windows, target_os = "macos"))]
    ResizeVirtualDisplay {
        request_id: u64,
        display_id: u8,
        width: u16,
        height: u16,
        refresh_hz: u16,
        report_seq: u64,
        queued_at_ns: u64,
    },
    SetVideoPaused(bool),
    SetInputFeedback(bool),
    TerminalOpen {
        cols: u16,
        rows: u16,
    },
    TerminalInput {
        term_id: u32,
        data: String,
    },
    TerminalClear,
    TerminalClose,
    WolRelay {
        mac: [u8; 6],
        broadcast: String,
        reply: std::sync::mpsc::Sender<Result<String, String>>,
    },
    File(FileHostCmd),
    Clipboard(ClipboardHostCmd),
    TriggerGnbHotUpgrade,
    Disconnect,
}

struct ActiveControllerHandle {
    pause_requested: Arc<AtomicBool>,
    run_id: u64,
    cancelled: watch::Sender<bool>,
    cmd_tx: mpsc::UnboundedSender<SessionControlCmd>,
    pin_tx: mpsc::UnboundedSender<PinAnswer>,
}

/// Manages the single active outgoing controller session.
pub struct ControllerHost {
    runtime: tokio::runtime::Handle,
    data_dir: PathBuf,
    secret_key: SecretKey,
    state: Arc<AppState>,
    controlling_short_id: Arc<Mutex<Option<String>>>,
    lan_cache: Arc<LanDiscoveryCache>,
    flight: Arc<AtomicBool>,
    next_run_id: AtomicU64,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    active: Arc<Mutex<Option<ActiveControllerHandle>>>,
    pub input: Arc<LiveInputSink>,
    pub port_forward: Arc<PortForwardCoordinator>,
    pub macro_replay: Arc<MacroReplayCoordinator>,
}

impl ControllerHost {
    pub(crate) fn new(
        runtime: tokio::runtime::Handle,
        data_dir: PathBuf,
        secret_key: SecretKey,
        state: Arc<AppState>,
        controlling_short_id: Arc<Mutex<Option<String>>>,
        lan_cache: Arc<LanDiscoveryCache>,
    ) -> Self {
        let port_forward = Arc::new(PortForwardCoordinator::new(
            runtime.clone(),
            data_dir.clone(),
            Arc::clone(&state),
        ));
        let macro_replay = Arc::new(MacroReplayCoordinator::new(runtime.clone()));
        Self {
            runtime,
            data_dir,
            secret_key,
            state,
            controlling_short_id,
            lan_cache,
            flight: Arc::new(AtomicBool::new(false)),
            next_run_id: AtomicU64::new(0),
            task: Mutex::new(None),
            active: Arc::new(Mutex::new(None)),
            input: Arc::new(LiveInputSink::default()),
            port_forward,
            macro_replay,
        }
    }

    pub fn connect(
        &self,
        raw_target: &str,
        raw_code: Option<String>,
        perm_str: Option<&str>,
        headless_terminal: bool,
        headless_files: bool,
    ) -> Result<(), String> {
        // Support pasting full share text (including thin/non-breaking spaces) directly.
        let normalized_raw = normalize_share_whitespace(raw_target);
        let (target_str, code) = match parse_share_text(&normalized_raw) {
            Some((parsed_id, parsed_code)) => {
                let effective_code = raw_code.filter(|c| !c.trim().is_empty()).or(parsed_code);
                (parsed_id, effective_code)
            }
            None => (
                normalized_raw.trim().to_owned(),
                raw_code.filter(|c| !c.trim().is_empty()),
            ),
        };

        let kind = classify_target(&target_str);
        if kind == TargetKind::Invalid {
            let msg = "没有认出这个设备 ID：请粘贴连接票据、9 位设备 ID 或局域网地址".to_owned();
            self.state.update(|s| s.assist_hint = msg.clone());
            return Err(msg);
        }

        if self
            .flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            let msg = "已经有一个连接正在进行中".to_owned();
            self.state.update(|s| s.assist_hint = msg.clone());
            return Err(msg);
        }

        let requested_perm = if headless_terminal || headless_files {
            permission::CONTROL
        } else {
            match perm_str {
                Some("view") => permission::VIEW,
                _ => permission::CONTROL,
            }
        };

        let run_id = self.next_run_id.fetch_add(1, Ordering::Relaxed) + 1;
        let pause_requested = Arc::new(AtomicBool::new(false));
        let cancelled = watch::Sender::new(false);
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (pin_tx, pin_rx) = mpsc::unbounded_channel();
        *self.active.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(ActiveControllerHandle {
                pause_requested: Arc::clone(&pause_requested),
                run_id,
                cancelled: cancelled.clone(),
                cmd_tx,
                pin_tx,
            });

        let peer_label = if kind == TargetKind::ShortId {
            normalize_short_id(&target_str)
        } else if kind == TargetKind::Ticket {
            "票据连接".to_owned()
        } else if kind == TargetKind::LanDirect {
            let id_b64 = target_str.trim().strip_prefix("lan:").unwrap_or("").trim();
            self.lan_cache
                .get_by_id_b64(id_b64)
                .map(|d| {
                    if !d.name.trim().is_empty() {
                        d.name
                    } else {
                        d.addr.ip().to_string()
                    }
                })
                .unwrap_or_else(|| target_str.clone())
        } else {
            target_str.clone()
        };

        self.state.update(|s| {
            let touch_mode = s.session.touch_mode.clone();
            let mac_key_swap = s.session.mac_key_swap;
            s.assist_hint.clear();
            s.connection_trace = Some(ConnectionTrace::start());
            s.event(Stage::Checking, None, None);
            s.session = SessionSnapshot {
                phase: "connecting".to_owned(),
                hud_path_kind: yq_core::transport::RouteKind::Unknown.as_str().to_owned(),
                peer_label: peer_label.clone(),
                notice: "正在连接…".to_owned(),
                headless_terminal,
                headless_files,
                touch_mode,
                mac_key_swap,
                ..SessionSnapshot::default()
            };
        });

        let ctx = SessionTaskCtx {
            pause_requested,
            runtime: self.runtime.clone(),
            data_dir: self.data_dir.clone(),
            secret_key: self.secret_key.clone(),
            state: Arc::clone(&self.state),
            controlling_short_id: Arc::clone(&self.controlling_short_id),
            lan_cache: Arc::clone(&self.lan_cache),
            flight: Arc::clone(&self.flight),
            active: Arc::clone(&self.active),
            input: Arc::clone(&self.input),
            port_forward: Arc::clone(&self.port_forward),
            macro_replay: Arc::clone(&self.macro_replay),
            run_id,
            cancelled,
            target_str,
            kind,
            code,
            requested_perm,
            peer_label,
            headless_terminal,
            headless_files,
        };
        *self.task.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(self.runtime.spawn(run_controller_task(ctx, cmd_rx, pin_rx)));
        Ok(())
    }

    pub(crate) fn take_task(&self) -> Option<tokio::task::JoinHandle<()>> {
        self.task
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    pub fn disconnect(&self) {
        self.macro_replay.cancel_and_release(&self.input);
        self.port_forward.teardown();
        let handle = self
            .active
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(h) = handle {
            // Notify the QUIC supervisor directly, even if the command loop is
            // waiting on a display rebuild or draining file transfers.
            h.cancelled.send_replace(true);
            let _ = h.cmd_tx.send(SessionControlCmd::Disconnect);
            let _ = h.pin_tx.send(PinAnswer::Cancel);
        }
        *self
            .controlling_short_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        self.state.update(|s| {
            s.finish_attempt();
            let touch_mode = s.session.touch_mode.clone();
            let mac_key_swap = s.session.mac_key_swap;
            s.session = SessionSnapshot {
                touch_mode,
                mac_key_swap,
                ..SessionSnapshot::default()
            };
        });
    }

    pub fn pin_answer(&self, trust: bool) {
        self.state.update(|s| s.session.pin_alert = None);
        let guard = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(handle) = guard.as_ref() {
            let ans = if trust {
                PinAnswer::Trust
            } else {
                PinAnswer::Cancel
            };
            let _ = handle.pin_tx.send(ans);
        }
    }

    pub fn select_display(&self, id: u8) -> Result<(), String> {
        self.send_cmd(SessionControlCmd::SelectDisplay(id))
    }

    pub fn set_audio(&self, enabled: bool) -> Result<(), String> {
        self.send_cmd(SessionControlCmd::SetAudio(enabled))
    }

    pub fn trigger_gnb_hot_upgrade(&self) -> Result<(), String> {
        self.send_cmd(SessionControlCmd::TriggerGnbHotUpgrade)
    }

    pub fn set_remote_mute(&self, muted: bool) -> Result<(), String> {
        self.send_cmd(SessionControlCmd::SetRemoteMute(muted))
    }

    pub fn set_clipboard(&self, enabled: bool) -> Result<(), String> {
        self.send_cmd(SessionControlCmd::Clipboard(ClipboardHostCmd::SetEnabled(
            enabled,
        )))
    }

    pub fn set_relative_mouse(&self, enabled: bool) -> Result<(), String> {
        self.send_cmd(SessionControlCmd::SetRelativeMouse(enabled))
    }

    pub fn set_quality_tier(&self, tier: QualityTier) -> Result<(), String> {
        self.send_cmd(SessionControlCmd::SetQualityTier(tier))
    }

    pub fn set_color_mode(&self, mode: ColorMode) -> Result<(), String> {
        self.send_cmd(SessionControlCmd::SetColorMode(mode))
    }

    pub fn set_target_fps(&self, fps: u16) -> Result<(), String> {
        if !matches!(fps, 0 | 60 | 120 | 144) {
            return Err("不支持的目标帧率档位，仅支持 0/60/120/144".to_owned());
        }
        self.send_cmd(SessionControlCmd::SetTargetFps(fps))
    }

    pub fn set_gamepad_enabled(&self, enabled: bool) -> Result<(), String> {
        self.send_cmd(SessionControlCmd::SetGamepadEnabled(enabled))
    }

    pub fn set_privacy_mode(&self, enabled: bool) -> Result<(), String> {
        self.send_cmd(SessionControlCmd::SetPrivacyMode(enabled))
    }

    pub fn remote_power(&self, action: PowerAction, session_id: String) -> Result<(), String> {
        if !power_target_matches(&self.state.lock().session, &session_id) {
            return Err("远控会话已变化或无电源操作权限，请重新确认".into());
        }
        self.send_cmd(SessionControlCmd::RemotePower {
            action,
            session_id,
            queued_at_ns: monotonic_ns(),
        })
    }

    pub fn set_virtual_display(
        &self,
        mode: VirtualDisplayMode,
        width: u16,
        height: u16,
        refresh_hz: u16,
    ) -> Result<(), String> {
        self.send_cmd(SessionControlCmd::SetVirtualDisplay {
            mode,
            width,
            height,
            refresh_hz,
        })
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub fn resize_virtual_display(
        &self,
        request_id: u64,
        display_id: u8,
        width: u16,
        height: u16,
        refresh_hz: u16,
    ) -> Result<(), String> {
        if request_id == 0 {
            return Err("虚拟屏跟随请求编号无效".to_owned());
        }
        let queued_at_ns = monotonic_ns();
        let report_seq = follow_target(&self.state.lock().session, display_id, request_id)
            .ok_or("当前虚拟屏不支持跟随窗口，请手动匹配分辨率")?;
        let (width, height, refresh_hz) =
            crate::vdisplay_host::sanitize_vdisplay_params(width, height, refresh_hz);
        self.send_cmd(SessionControlCmd::ResizeVirtualDisplay {
            request_id,
            display_id,
            width,
            height,
            refresh_hz,
            report_seq,
            queued_at_ns,
        })
    }

    pub fn set_input_feedback(&self, enabled: bool) -> Result<(), String> {
        self.send_cmd(SessionControlCmd::SetInputFeedback(enabled))
    }

    pub fn set_video_paused(&self, paused: bool) -> Result<(), String> {
        let guard = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        let handle = guard.as_ref().ok_or("当前没有活跃的远控会话")?;
        handle
            .cmd_tx
            .send(SessionControlCmd::SetVideoPaused(paused))
            .map_err(|_| "当前没有活跃的远控会话".to_owned())?;
        if paused {
            // Suppress a concurrent stats tick before returning to Flutter.
            // Only the session task can reopen input after a new frame arrives.
            handle.pause_requested.store(true, Ordering::Release);
            #[cfg(any(windows, target_os = "macos"))]
            self.state.update(|s| {
                self.input.wait_for_frame(true);
                s.session.frame_seq = 0;
                s.session.frame_stats.clear_video();
                s.session.fps = 0;
                s.session.bitrate_kbps = 0;
            });
        }
        Ok(())
    }

    pub fn terminal_open(&self, cols: u16, rows: u16) -> Result<(), String> {
        self.send_cmd(SessionControlCmd::TerminalOpen { cols, rows })
    }

    pub fn terminal_input(&self, data: String) -> Result<(), String> {
        let term_id = self.state.lock().session.terminal.term_id;
        self.send_cmd(SessionControlCmd::TerminalInput { term_id, data })
    }

    pub fn terminal_clear(&self) -> Result<(), String> {
        self.send_cmd(SessionControlCmd::TerminalClear)
    }

    pub fn terminal_close(&self) -> Result<(), String> {
        self.send_cmd(SessionControlCmd::TerminalClose)
    }

    pub fn wol_relay(&self, mac: [u8; 6], broadcast: String) -> Result<String, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.send_cmd(SessionControlCmd::WolRelay {
            mac,
            broadcast,
            reply: tx,
        })?;
        rx.recv_timeout(Duration::from_secs(4))
            .map_err(|_| "等待远控节点代发 WOL 响应超时".to_owned())?
    }

    pub fn dispatch_file(&self, cmd: FileHostCmd) -> Result<(), String> {
        {
            let state = self.state.lock();
            let session = &state.session;
            if session.phase != "connected" {
                return Err("当前没有已连接的远控会话，无法传输文件".to_owned());
            }
            // A Mac can grant file access without granting keyboard input.
            if !session.file_supported {
                if session.read_only {
                    return Err("仅观看模式下不可传输文件".to_owned());
                }
                if !matches!(
                    cmd,
                    FileHostCmd::BrowseLocal { .. } | FileHostCmd::BackLocal
                ) {
                    return Err("当前会话不支持文件传输或尚未就绪".to_owned());
                }
            }
        }
        self.send_cmd(SessionControlCmd::File(cmd))
    }

    pub fn clipboard_confirm_sync(&self) -> Result<(), String> {
        self.send_cmd(SessionControlCmd::Clipboard(ClipboardHostCmd::ConfirmSync))
    }

    pub fn clipboard_cancel_sync(&self) -> Result<(), String> {
        if self
            .send_cmd(SessionControlCmd::Clipboard(ClipboardHostCmd::CancelSync))
            .is_err()
        {
            self.state
                .update(|s| s.session.clipboard_sync = Default::default());
        }
        Ok(())
    }

    pub fn clipboard_dismiss(&self) -> Result<(), String> {
        if self
            .send_cmd(SessionControlCmd::Clipboard(ClipboardHostCmd::Dismiss))
            .is_err()
        {
            self.state
                .update(|s| s.session.clipboard_sync = Default::default());
        }
        Ok(())
    }

    pub fn clipboard_pull_resumable(&self) -> Result<(), String> {
        self.send_cmd(SessionControlCmd::Clipboard(
            ClipboardHostCmd::PullResumable,
        ))
    }

    fn send_cmd(&self, cmd: SessionControlCmd) -> Result<(), String> {
        let guard = self.active.lock().unwrap_or_else(PoisonError::into_inner);
        match guard.as_ref() {
            Some(handle) => handle
                .cmd_tx
                .send(cmd)
                .map_err(|_| "当前没有活跃的远控会话".to_owned()),
            None => Err("当前没有活跃的远控会话".to_owned()),
        }
    }
}

// Feature announcements replace the full bitset. Toggling the monitor
// must preserve clipboard, file, input and display negotiation.
fn controller_features(monitor_open: bool, desktop_control: bool) -> u64 {
    use yq_core::protocol::*;
    let mut flags = our_features() | FEATURE_INPUT_RECEIPT;
    if desktop_control {
        flags |= FEATURE_REMOTE_POWER;
    }
    if cfg!(any(windows, target_os = "macos")) {
        flags |= FEATURE_VIRTUAL_DISPLAY_FOLLOW;
        if monitor_open {
            flags |= FEATURE_INPUT_ECHO;
        }
    }
    flags
}

fn power_desktop(s: &SessionSnapshot) -> bool {
    s.phase == "connected"
        && !s.read_only
        && !s.headless_files
        && !s.headless_terminal
        && s.pin_alert.is_none()
}

fn power_target_matches(s: &SessionSnapshot, id: &str) -> bool {
    !id.is_empty() && id == s.power_session_id && power_desktop(s)
}

fn power_negotiated(session: &ControllerSession, desktop_control: bool) -> bool {
    desktop_control
        && session.permission() == permission::CONTROL
        && session.peer_features().has(FEATURE_REMOTE_POWER)
}

fn new_power_session_id() -> String {
    let mut id = [0u8; 16];
    if getrandom::getrandom(&mut id).is_err() {
        return String::new();
    }
    format!("{:032x}", u128::from_le_bytes(id))
}

fn power_result_notice(action: PowerAction, error: Option<String>) -> String {
    let verb = match action {
        PowerAction::Restart => "重启",
        PowerAction::Shutdown => "关机",
    };
    match error {
        Some(reason) => {
            let reason: String = reason
                .chars()
                .filter(|c| !c.is_control())
                .take(128)
                .collect();
            format!("远端{verb}失败：{reason}")
        }
        None => format!("远端系统已接受{verb}请求，预计 30 秒后执行"),
    }
}

/// Capture the latest explicit virtual-screen report. The command queue
/// survives automatic reconnects, so verify it again when consuming the command.
#[cfg(any(windows, target_os = "macos"))]
fn follow_target(session: &SessionSnapshot, display_id: u8, request_id: u64) -> Option<u64> {
    let report = &session.display_report;
    let mut active = session.displays.iter().filter(|d| d.active);
    (session.phase == "connected"
        && !session.read_only
        && !session.headless_files
        && !session.headless_terminal
        && session.pin_alert.is_none()
        && session.frame_seq > 0
        && session.virtual_display_supported
        && session.virtual_display_follow_supported
        && session.remote_vdd_ready
        && matches!(session.virtual_display_mode.as_str(), "match" | "extend")
        && report.seq > 0
        && report.request_id < request_id
        && (report.request_id == 0 || report.accepted)
        && report.width > 0
        && report.height > 0
        && report.display_id == Some(display_id)
        && active.next().is_some_and(|d| d.id == display_id)
        && active.next().is_none())
    .then_some(report.seq)
}

fn route_quality(route: RouteKind, manual: Option<QualityTier>) -> Option<QualityTier> {
    manual.or(match route {
        RouteKind::Lan => Some(QualityTier::Original),
        RouteKind::Unknown => None,
        _ => Some(QualityTier::Hd),
    })
}

fn clear_session_route(session: &mut SessionSnapshot) {
    session.power_session_id.clear();
    session.hud_path_kind = yq_core::transport::RouteKind::Unknown.as_str().to_owned();
    session.hud_relay = false;
    session.hud_gnb_upgrade_ready = false;
    session.hud_peer_gnb_ip.clear();
    session.hud_local_gnb_ip.clear();
    session.hud_telemetry.clear();
    session.frame_stats = FrameStats::default();
    session.rtt_ms = 0;
    session.frame_seq = 0;
    session.fps = 0;
    session.bitrate_kbps = 0;
    session.signal.clear();
}

/// Only restore work on the same authorized session. A fresh grant must not
/// silently widen a previously read-only session or inherit an old transfer.
#[derive(Default)]
struct RecoveryState {
    peer: Option<(EndpointId, u8)>,
    clipboard_disabled: bool,
    terminal_lost: bool,
    privacy_lost: bool,
    forwarding_lost: bool,
}

impl RecoveryState {
    fn verify(
        &mut self,
        peer: EndpointId,
        granted: u8,
        requested: u8,
    ) -> Result<(), (FailureReason, String)> {
        if let Some((old_peer, old_grant)) = self.peer {
            if old_peer != peer {
                return Err((
                    FailureReason::IdentityChanged,
                    "对端身份已变化，已停止恢复会话。请重新确认设备。".into(),
                ));
            }
            if old_grant != granted {
                return Err((
                    FailureReason::PermissionDenied,
                    "授权范围已变化，已停止恢复。请重新发起连接。".into(),
                ));
            }
        }
        if requested != permission::CONTROL && granted == permission::CONTROL {
            return Err((
                FailureReason::PermissionDenied,
                "仅观看连接不能自动切换为控制。".into(),
            ));
        }
        self.peer = Some((peer, granted));
        Ok(())
    }

    fn resume_notice(&self) -> String {
        let mut notes = Vec::new();
        if self.privacy_lost {
            notes.push("请重新确认隐私屏状态");
        }
        if self.terminal_lost {
            notes.push("原终端已断开，请重新打开");
        }
        if self.forwarding_lost {
            notes.push("请重新连接原转发通道");
        }
        notes.join("。")
    }
}

fn needs_desktop_receiver(headless_terminal: bool, headless_files: bool) -> bool {
    !headless_terminal && !headless_files
}

struct SessionTaskCtx {
    pause_requested: Arc<AtomicBool>,
    runtime: tokio::runtime::Handle,
    data_dir: PathBuf,
    secret_key: SecretKey,
    state: Arc<AppState>,
    controlling_short_id: Arc<Mutex<Option<String>>>,
    lan_cache: Arc<LanDiscoveryCache>,
    flight: Arc<AtomicBool>,
    active: Arc<Mutex<Option<ActiveControllerHandle>>>,
    input: Arc<LiveInputSink>,
    port_forward: Arc<PortForwardCoordinator>,
    macro_replay: Arc<MacroReplayCoordinator>,
    run_id: u64,
    cancelled: watch::Sender<bool>,
    target_str: String,
    kind: TargetKind,
    code: Option<String>,
    requested_perm: u8,
    peer_label: String,
    headless_terminal: bool,
    headless_files: bool,
}

impl SessionTaskCtx {
    fn is_cancelled(&self) -> bool {
        *self.cancelled.borrow()
    }
}

struct FlightResetGuard {
    run_id: u64,
    flight: Arc<AtomicBool>,
    active: Arc<Mutex<Option<ActiveControllerHandle>>>,
    controlling_short_id: Arc<Mutex<Option<String>>>,
    input: Arc<LiveInputSink>,
}

impl Drop for FlightResetGuard {
    fn drop(&mut self) {
        self.input.release_all();
        self.input.set(None);
        {
            let mut active = self.active.lock().unwrap_or_else(PoisonError::into_inner);
            if active.as_ref().is_some_and(|h| h.run_id == self.run_id) {
                *active = None;
            }
        }
        *self
            .controlling_short_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        VideoSurfaceBridge::global().clear_active();
        self.flight.store(false, Ordering::Release);
    }
}

#[derive(Clone)]
pub(crate) enum ResolvedTarget {
    Ticket(Ticket),
    Directory {
        peer: EndpointId,
        short_id: String,
        code: Option<String>,
    },
    Lan {
        device: LanDevice,
        code: Option<String>,
    },
}

fn known_mac_target(target: &ResolvedTarget, state: &AppState) -> bool {
    let mac = |platform: &str| matches!(platform.trim(), "macos" | "macos-desktop");
    match target {
        ResolvedTarget::Lan { device, .. } => mac(&device.platform),
        ResolvedTarget::Directory { short_id, .. } => {
            let snapshot = state.lock();
            snapshot
                .devices
                .iter()
                .any(|d| d.id == *short_id && mac(&d.platform))
                || snapshot
                    .lan_devices
                    .iter()
                    .any(|d| d.short_id == *short_id && mac(&d.platform))
        }
        ResolvedTarget::Ticket(_) => false,
    }
}

async fn run_controller_task(
    ctx: SessionTaskCtx,
    mut cmd_rx: mpsc::UnboundedReceiver<SessionControlCmd>,
    pin_rx: mpsc::UnboundedReceiver<PinAnswer>,
) {
    let _guard = FlightResetGuard {
        run_id: ctx.run_id,
        flight: Arc::clone(&ctx.flight),
        active: Arc::clone(&ctx.active),
        controlling_short_id: Arc::clone(&ctx.controlling_short_id),
        input: Arc::clone(&ctx.input),
    };

    let settings = SettingsStore::open(&ctx.data_dir)
        .and_then(|s| s.load())
        .unwrap_or_default();
    let directory =
        DirectoryHandle::from_data_dir(&ctx.data_dir, &settings, ctx.secret_key.clone());

    let mut first_directory_addr = None;
    let mut browsed_epoch = None;
    let resolved = match ctx.kind {
        TargetKind::Ticket => match Ticket::decode_from_string(&ctx.target_str) {
            Ok(ticket) => ResolvedTarget::Ticket(ticket),
            Err(err) => {
                set_session_error(
                    &ctx.state,
                    FailureReason::InvalidTarget,
                    format!("连接票据无效：{err}"),
                );
                return;
            }
        },
        TargetKind::ShortId => {
            let sid = normalize_short_id(&ctx.target_str);
            let Some(dir_handle) = directory.as_ref() else {
                set_session_error(
                    &ctx.state,
                    FailureReason::DirectoryUnavailable,
                    NO_SERVER_HINT.to_owned(),
                );
                return;
            };
            // Only a fresh, unambiguous directory mapping can seed a short-ID
            // dial. Discovery supplies routes, never the expected public key.
            let peer = if let Some(peer) = ctx.lan_cache.directory_peer(&sid) {
                peer
            } else {
                match crate::gnb_dial::lookup_peer(dir_handle, &sid).await {
                    Ok(Some(addr)) => {
                        let peer = addr.id;
                        first_directory_addr = Some(addr);
                        peer
                    }
                    Ok(None) => {
                        set_session_error(
                            &ctx.state,
                            FailureReason::PeerOffline,
                            "对方不在线".to_owned(),
                        );
                        return;
                    }
                    Err(err) => {
                        set_session_error(
                            &ctx.state,
                            if err.is_transient() {
                                FailureReason::DirectoryUnavailable
                            } else {
                                FailureReason::IdentityChanged
                            },
                            friendly_connect_error(&err),
                        );
                        return;
                    }
                }
            };
            *ctx.controlling_short_id
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(sid.clone());
            ResolvedTarget::Directory {
                peer,
                short_id: sid,
                code: ctx.code.clone(),
            }
        }
        TargetKind::LanDirect => {
            let id_b64 = ctx
                .target_str
                .trim()
                .strip_prefix("lan:")
                .unwrap_or("")
                .trim();
            let Some(device) = ctx.lan_cache.get_by_id_b64(id_b64) else {
                set_session_error(
                    &ctx.state,
                    FailureReason::NoLanAddress,
                    "未找到该局域网设备，请刷新局域网列表后重试".to_owned(),
                );
                return;
            };
            let active_id = if !device.short_id.trim().is_empty() {
                device.short_id.trim().to_owned()
            } else {
                ctx.target_str.clone()
            };
            *ctx.controlling_short_id
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(active_id);
            ResolvedTarget::Lan {
                device,
                code: ctx.code.clone(),
            }
        }
        TargetKind::LanAddress => {
            let input = ctx.target_str.clone();
            let found = if let Some(cached) = ctx.lan_cache.resolve_input(&input) {
                Some(cached)
            } else {
                browsed_epoch = Some(ctx.lan_cache.gnb_epoch());
                let browsed =
                    tokio::task::spawn_blocking(move || discovery::browse(LAN_BROWSE_WINDOW)).await;
                match browsed {
                    Ok(Ok(list)) => discovery::resolve_input(&input, &list),
                    Ok(Err(err)) => {
                        set_session_error(
                            &ctx.state,
                            FailureReason::NoLanAddress,
                            format!("局域网发现失败：{err}"),
                        );
                        return;
                    }
                    Err(err) => {
                        set_session_error(
                            &ctx.state,
                            FailureReason::NoLanAddress,
                            format!("局域网发现任务失败：{err}"),
                        );
                        return;
                    }
                }
            };
            let Some(device) = found else {
                set_session_error(
                    &ctx.state,
                    FailureReason::NoLanAddress,
                    "未找到局域网设备".to_owned(),
                );
                return;
            };
            ResolvedTarget::Lan {
                device,
                code: ctx.code.clone(),
            }
        }
        TargetKind::Invalid => {
            set_session_error(
                &ctx.state,
                FailureReason::InvalidTarget,
                "无效的连接目标".to_owned(),
            );
            return;
        }
    };

    let lan_fallback_sid = match &resolved {
        ResolvedTarget::Lan { device, .. } if directory.is_some() => {
            ctx.lan_cache.resolve_short_id_for_lan_device(device)
        }
        _ => None,
    };
    let bind = crate::intranet::effective_physical_bind_addr(
        &settings,
        crate::gnb_host::load_gnb_settings(&ctx.data_dir).enabled,
    );
    let node = match crate::intranet::build(
        crate::intranet::Scope::Lan,
        Arc::clone(&ctx.state),
        Arc::clone(&ctx.lan_cache),
        &ctx.secret_key,
        bind,
    )
    .await
    {
        Ok(n) => n,
        Err(err) => {
            set_session_error(
                &ctx.state,
                FailureReason::Transport,
                format!("建立连接端点失败：{err}"),
            );
            return;
        }
    };

    let (use_zero_relay, custom_relay_host, target_short_id) =
        crate::gnb_dial::session_routing_context(
            &settings,
            &ctx.state,
            &resolved,
            lan_fallback_sid.as_deref(),
        );
    let gnb_node = if use_zero_relay {
        crate::intranet::build(
            crate::intranet::Scope::Gnb,
            Arc::clone(&ctx.state),
            Arc::clone(&ctx.lan_cache),
            &ctx.secret_key,
            None,
        )
        .await
        .map_err(|e| tracing::warn!(error = %e, "无法启动 GNB 会话端点"))
        .ok()
    } else {
        None
    };
    if ctx.is_cancelled() {
        if let Some(gn) = gnb_node {
            let _ = tokio::time::timeout(TEARDOWN_BOUND, gn.endpoint.close()).await;
        }
        let _ = tokio::time::timeout(TEARDOWN_BOUND, node.endpoint.close()).await;
        return;
    }

    let pins = match PinStore::open(&ctx.data_dir) {
        Ok(p) => Some(Arc::new(p)),
        Err(err) => {
            set_session_error(
                &ctx.state,
                FailureReason::IdentityChanged,
                format!("身份固定库错误：{err}"),
            );
            if let Some(gn) = gnb_node {
                let _ = tokio::time::timeout(TEARDOWN_BOUND, gn.endpoint.close()).await;
            }
            let _ = tokio::time::timeout(TEARDOWN_BOUND, node.endpoint.close()).await;
            return;
        }
    };

    #[cfg(windows)]
    let gpu = match pick_render_gpu() {
        Ok(g) => g,
        Err(err) => {
            set_session_error(
                &ctx.state,
                FailureReason::DecodeFailed,
                format!("显卡初始化失败：{err}"),
            );
            if let Some(gn) = gnb_node {
                let _ = tokio::time::timeout(TEARDOWN_BOUND, gn.endpoint.close()).await;
            }
            let _ = tokio::time::timeout(TEARDOWN_BOUND, node.endpoint.close()).await;
            return;
        }
    };

    let (events_tx, mut events_rx) = mpsc::channel::<SessionEvent>(4);
    let sup_shut_rx = ctx.cancelled.subscribe();

    let pin_rx = Arc::new(tokio::sync::Mutex::new(pin_rx));
    let dir_arc = directory.map(Arc::new);
    #[cfg(windows)]
    let advertised_codecs: Vec<u8> = yq_platform_windows::decoder::list_supported_decoders(&gpu)
        .into_iter()
        .map(Codec::as_u8)
        .collect();
    #[cfg(target_os = "android")]
    let advertised_codecs = vec![Codec::Hevc.as_u8(), Codec::H264.as_u8()];
    #[cfg(all(not(windows), not(target_os = "android")))]
    let advertised_codecs = vec![Codec::H264.as_u8()];
    let caps = Capabilities {
        codecs: advertised_codecs,
        max_width: 3840,
        max_height: 2160,
    };

    let (redial_tx, mut redial_rx) = mpsc::channel(1);
    // An explicitly typed LAN address may have been found by a one-off
    // browse while the background scanner is disabled.
    let rebrowse_on_miss = browsed_epoch.is_some() && lan_fallback_sid.is_none();
    let mut p2p_upgrader = crate::p2p_upgrade::RelayP2pUpgrader::new(
        &resolved,
        gnb_node.is_some(),
        lan_fallback_sid.as_deref(),
        redial_tx,
    );
    let desktop_control = ctx.requested_perm == permission::CONTROL
        && needs_desktop_receiver(ctx.headless_terminal, ctx.headless_files);
    supervise_sessions(
        {
            let node = node.clone();
            let gnb_node = gnb_node.clone();
            let lan_cache = Arc::clone(&ctx.lan_cache);
            let resolved = resolved.clone();
            let pins = pins.clone();
            let dir_arc = dir_arc.clone();
            let state = Arc::clone(&ctx.state);
            let pin_rx = Arc::clone(&pin_rx);
            let requested_perm = ctx.requested_perm;
            let caps = caps.clone();
            let mut retry = false;
            let stop = sup_shut_rx.clone();
            move || {
                let mut stop = stop.clone();
                if std::mem::replace(&mut retry, true) {
                    state.trace_event(Stage::Retrying, None, None);
                    state.trace_event(Stage::Checking, None, None);
                }
                let node = node.clone();
                let gnb_node = gnb_node.clone();
                let lan_cache = Arc::clone(&lan_cache);
                let resolved = resolved.clone();
                let pins = pins.clone();
                let dir_arc = dir_arc.clone();
                let state = Arc::clone(&state);
                let pin_rx = Arc::clone(&pin_rx);
                let caps = caps.clone();
                let attempt = DialAttempt {
                    desktop_control,
                    first_directory_addr: first_directory_addr.take(),
                    rebrowse_on_miss: rebrowse_on_miss && browsed_epoch.is_none(),
                    browsed_epoch: browsed_epoch.take(),
                    lan_fallback_sid: lan_fallback_sid.clone(),
                    upgrade: redial_rx.try_recv().ok(),
                };
                async move {
                    let result = tokio::select! {
                        biased;
                        _ = stop.changed() => return Err(ConnectError::Handshake("连接已取消".into())),
                        result = dial_once(
                            &node,
                            gnb_node.as_ref(),
                            attempt,
                            &lan_cache,
                            &resolved,
                            caps,
                            requested_perm,
                            pins.as_deref(),
                            dir_arc.as_deref(),
                            &state,
                            &pin_rx,
                        ) => result,
                    };
                    if let Err(err) = &result
                        && err.is_transient()
                    {
                        state.update(|s| {
                            if s.session.phase == "reconnecting" {
                                let reason = s.failure_reason(FailureReason::connection(err));
                                s.event(Stage::Retrying, None, Some(reason));
                                s.session.notice =
                                    format!("{}。正在重试…", friendly_connect_error(err));
                            }
                        });
                    }
                    result
                }
            }
        },
        events_tx,
        sup_shut_rx,
    );

    let t0 = monotonic_ns();
    let mut current_session: Option<Arc<ControllerSession>> = None;
    let mut current_control_rx: Option<tokio::sync::broadcast::Receiver<ControlMessage>> = None;
    let mut displays_raw: Vec<DisplayEntry> = Vec::new();
    let mut active_display_id: u8 = 0;
    let mut frame_dims: (u16, u16) = (0, 0);
    let mut applied_tier = QualityTier::Hd;
    let mut requested_tier = QualityTier::Hd;
    let mut manual_tier = None;
    let mut active_color_mode = ColorMode::Yuv420;
    let mut negotiated_base_codec = Codec::H264;
    let mut active_codec = Codec::H264;
    let mut active_target_fps: u16 = 0;
    let mut recorded_recent = false;
    let mut recovery = RecoveryState::default();
    let mut stats_ticker = tokio::time::interval(STATS_INTERVAL);
    let mut file_host: Option<ControllerFileHost> = None;
    let mut gamepad_host: Option<ControllerGamepadHost> = None;
    let mut headless_terminal = ctx.headless_terminal;
    let mut headless_files = ctx.headless_files;
    let known_mac = known_mac_target(&resolved, &ctx.state);
    let mut mac_desktop_started = false;
    let mut video_paused = headless_terminal || headless_files;
    #[cfg(any(windows, target_os = "macos"))]
    let mut resumed_display = ResumeAck::default();
    #[cfg(any(windows, target_os = "macos"))]
    let mut display_wait = DisplayWait::default();
    #[cfg(any(windows, target_os = "macos"))]
    let mut next_video_retry_ns = 0;
    let mut pending_headless_open = false;
    let mut connected_at_ns: u64 = 0;
    let mut term_state = ControllerTerminalState::new(Arc::clone(&ctx.state));
    let mut pending_wol_reply: Option<std::sync::mpsc::Sender<Result<String, String>>> = None;
    let mut clip_host = ControllerClipboardHost::new(Arc::clone(&ctx.state));
    // More than one change can be queued before the peer acknowledges the first.
    let mut pending_privacy_changes = 0u32;
    let mut pending_power = None;
    let mut pending_resume_transfers = crate::file_resume::ReconnectTransfers::default();
    let health_target_keys: Vec<String> = match &resolved {
        ResolvedTarget::Directory { short_id, .. } => vec![short_id.clone()],
        ResolvedTarget::Lan { device, .. } => {
            let mut keys = vec![format!("lan:{}", device.id_b64)];
            if !device.short_id.trim().is_empty() {
                keys.push(device.short_id.trim().to_owned());
            }
            keys
        }
        ResolvedTarget::Ticket(_) => Vec::new(),
    };

    #[cfg(any(windows, target_os = "macos"))]
    let mut receiver: Option<ReceiverHandle> = None;
    #[cfg(any(windows, target_os = "macos"))]
    let build_receiver = |session: &Arc<ControllerSession>,
                          codec: Codec,
                          dims: (u16, u16),
                          display: u8,
                          tier: QualityTier| {
        #[cfg(windows)]
        {
            build_windows_receiver(
                &gpu,
                session,
                &ctx.state,
                codec,
                dims,
                display,
                tier == QualityTier::Hd,
            )
        }
        #[cfg(target_os = "macos")]
        {
            let _ = (dims, tier);
            crate::mac_controller::build_mac_receiver(session, &ctx.state, codec, display)
        }
    };
    #[cfg(any(windows, target_os = "macos"))]
    let mut audio_handle: Option<(AudioReceiverHandle, watch::Sender<bool>)> = None;
    #[cfg(any(windows, target_os = "macos"))]
    let mut audio_lat_tx: Option<watch::Sender<Option<u64>>> = None;
    #[cfg(target_os = "android")]
    let mut android_video_task: Option<crate::android_media::AndroidVideoPump> = None;
    #[cfg(target_os = "android")]
    let mut android_audio_handle: Option<(
        yq_core::audio::recv::AudioReceiverHandle,
        watch::Sender<bool>,
    )> = None;

    let mut terminal_error: Option<(FailureReason, String)> = None;

    loop {
        #[cfg(any(windows, target_os = "macos"))]
        let mut rebuild_requested = false;
        #[cfg(any(windows, target_os = "macos"))]
        let mut follow_recovery = None;
        tokio::select! {
            ev = events_rx.recv() => match ev {
                None => break,
                Some(SessionEvent::Connected(session)) => {
                    if ctx.is_cancelled() { break; }
                    pending_power = None;
                    #[cfg(any(windows, target_os = "macos"))]
                    { display_wait = DisplayWait::default(); }
                    pending_privacy_changes = 0;
                    // Tear down any previous session resources before installing new ones.
                    ctx.macro_replay.cancel_and_release(&ctx.input);
                    ctx.port_forward.teardown();
                    if let Some(gp) = gamepad_host.take() {
                        gp.stop().await;
                    }
                    if let Some(mut fh) = file_host.take() {
                        pending_resume_transfers.merge(fh.take_incomplete_sources_for_reconnect());
                        fh.teardown();
                    }
                    clip_host.teardown_session();
                    #[cfg(any(windows, target_os = "macos"))]
                    {
                        teardown_desktop_session(&mut receiver, &mut audio_handle).await;
                        VideoSurfaceBridge::global().clear_active();
                        audio_lat_tx = None;
                    }

                    let session = Arc::new(*session);
                    if let Err(error) = recovery.verify(session.remote_id(), session.permission(), ctx.requested_perm) {
                        terminal_error = Some(error);
                        break;
                    }
                    let welcome = session.welcome().clone();
                    let can_control = session.permission() == permission::CONTROL;
                    // Features is stored by the transport, not broadcast. The Mac
                    // publishes it only when subscribed to desktop requests.
                    if known_mac && session.peer_features().is_empty() {
                        let _ = tokio::time::timeout(Duration::from_secs(2), async {
                            while session.peer_features().is_empty() && !ctx.is_cancelled() {
                                tokio::time::sleep(Duration::from_millis(8)).await;
                            }
                        }).await;
                    }
                    let flags = session.peer_features().bits();
                    let mac_host = flags & FEATURE_MAC_HOST != 0;
                    let can_input = mac_desktop::input_allowed(can_control, flags);
                    let clipboard_on = can_control && !mac_host && !recovery.clipboard_disabled;
                    video_paused = headless_terminal || headless_files || ctx.pause_requested.load(Ordering::Acquire);
                    #[cfg(any(windows, target_os = "macos"))]
                    {
                        resumed_display = ResumeAck::default();
                        next_video_retry_ns = 0;
                    }
                    mac_desktop_started = false;
                    if video_paused {
                        let _ = session.send_control(ControlMessage::SetVideoPaused { paused: true }).await;
                    } else if let Some(reason) = mac_desktop::desktop_error(known_mac, flags) {
                        terminal_error = Some((FailureReason::PermissionDenied, reason.to_owned()));
                        break;
                    }
                    frame_dims = (welcome.width, welcome.height);
                    active_display_id = welcome.display.display_id;
                    applied_tier = QualityTier::Hd;
                    requested_tier = QualityTier::Hd;
                    active_color_mode = ColorMode::Yuv420;
                    negotiated_base_codec = welcome.codec;
                    active_codec = welcome.codec;
                    active_target_fps = 0;
                    current_control_rx = Some(session.subscribe_control());
                    let generation = ctx.state.lock().gnb.generation;
                    let (_, selected) = session.connection_snapshot(None);
                    let route = session_route(selected, &ctx.state, &ctx.lan_cache, &session.remote_id());
                    ctx.state.update(|s| {
                        s.event(Stage::Authorized, None, None);
                        clear_session_route(&mut s.session);
                        if route != yq_core::transport::RouteKind::Gnb || (generation == s.gnb.generation && s.gnb.running) {
                            s.session.hud_path_kind = route.as_str().to_owned();
                        }
                        s.record_selected();
                        if recorded_recent {
                            s.event(Stage::Recovered, None, None);
                        }
                    });

                    #[cfg(any(windows, target_os = "macos"))]
                    ctx.input.wait_for_frame(true);
                    if can_input {
                        match session.open_input().await {
                            Ok(sender) => ctx.input.set(Some(sender)),
                            Err(err) => {
                                terminal_error = Some((FailureReason::InputFailed, format!("打开输入通道失败：{err}")));
                                break;
                            }
                        }
                    } else {
                        ctx.input.set(None);
                    }

                    #[cfg(any(windows, target_os = "macos"))]
                    {
                        if !video_paused && needs_desktop_receiver(headless_terminal, headless_files) {
                            match build_receiver(&session, active_codec, frame_dims, active_display_id, applied_tier) {
                                Ok(handle) => receiver = Some(handle),
                                Err(err) => {
                                    terminal_error = Some((FailureReason::DecodeFailed, format!("启动视频解码管线失败：{err}")));
                                    break;
                                }
                            }
                        }
                        #[cfg(windows)]
                        if can_control && !mac_host {
                            clip_host.start_windows_session(&session, clipboard_on).await;
                        }
                    }
                    #[cfg(target_os = "android")]
                    {
                        drop(android_video_task.take());
                        if let Some((prev_a, _)) = android_audio_handle.take() {
                            prev_a.stop();
                        }
                        android_video_task = Some(crate::android_media::spawn_android_video_pump(
                            Arc::clone(&session),
                            Arc::clone(&ctx.state),
                            welcome.codec,
                            active_display_id,
                        ));
                    }

                    if mac_host && !video_paused {
                        if session.send_control(ControlMessage::SetVideoPaused { paused: false }).await.is_err() {
                            terminal_error = Some((FailureReason::Transport, "无法向 Mac 发送桌面启动请求".to_owned()));
                            break;
                        }
                        mac_desktop_started = true;
                    }
                    current_session = Some(Arc::clone(&session));
                    let peer = session.peer_features();
                    let quality_supported = peer.has(FEATURE_QUALITY_TIER);
                    let privacy_supported = peer.has(FEATURE_PRIVACY_MODE) && can_control;
                    let file_supported = peer.has(FEATURE_FILE_TRANSFER) && can_control;
                    let terminal_supported = peer.has(FEATURE_TERMINAL) && can_control;
                    let color_supported = !cfg!(target_os = "macos") && peer.has(FEATURE_TRUE_COLOR_444) && can_control;
                    let high_fps_supported = peer.has(FEATURE_HIGH_FPS) && can_control;
                    let gamepad_supported = peer.has(FEATURE_GAMEPAD) && can_control;
                    let port_forward_supported = peer.has(FEATURE_PORT_FORWARD) && can_control;
                    let peer_name = if !ctx.peer_label.is_empty() {
                        ctx.peer_label.clone()
                    } else {
                        short_id(&session.remote_id())
                    };
                    pending_headless_open = false;
                    connected_at_ns = monotonic_ns();
                    ctx.state.update(|s| {
                        s.session.phase = "connected".to_owned();
                        s.session.peer_label = peer_name.clone();
                        s.session.notice = if ctx.requested_perm == permission::CONTROL && session.permission() == permission::VIEW {
                            "对方已允许仅观看，本次连接无法操作远程键鼠。".to_owned()
                        } else if mac_host && can_control && !can_input && !video_paused {
                            mac_desktop::READ_ONLY.to_owned()
                        } else {
                            recovery.resume_notice()
                        };
                        s.session.error.clear();
                        s.session.read_only = !can_input;
                        s.session.clipboard_on = clipboard_on;
                        s.session.audio_on = false;
                        s.session.remote_muted = false;
                        s.session.relative_mouse = false;
                        s.session.quality_tier = QualityTier::Hd.as_str().to_owned();
                        s.session.quality_supported = quality_supported;
                        s.session.privacy_mode = false;
                        s.session.privacy_supported = privacy_supported;
                        s.session.file_supported = file_supported;
                        s.session.headless_terminal = headless_terminal;
                        s.session.headless_files = headless_files;
                        s.session.terminal_supported = terminal_supported;
                        ControllerTerminalState::reset(&mut s.session.terminal);
                        // The Mac preview mounts only after the new receiver submits a buffer.
                        s.session.width = if cfg!(target_os = "macos") { 0 } else { u32::from(welcome.width) };
                        s.session.height = if cfg!(target_os = "macos") { 0 } else { u32::from(welcome.height) };
                        s.session.pin_alert = None;
                        if power_negotiated(&session, desktop_control) && power_desktop(&s.session) {
                            s.session.power_session_id = new_power_session_id();
                        }
                        s.session.color_mode = active_color_mode.as_str().to_owned();
                        s.session.color_supported = color_supported;
                        s.session.target_fps = active_target_fps;
                        s.session.high_fps_supported = high_fps_supported;
                        s.session.gamepad_enabled = false;
                        s.session.gamepad_supported = gamepad_supported;
                        s.session.gamepad_backend.clear();
                        s.session.port_forward_supported = port_forward_supported;
                        s.session.clipboard_sync = Default::default();
                        displays_raw = reset_display_state(&mut s.session, Some(&session));
                        reset_remote_cursor_state(&mut s.session);
                    });
                    if can_control && !mac_host {
                        gamepad_host = Some(ControllerGamepadHost::start(
                            &ctx.runtime,
                            Arc::clone(&ctx.input),
                            false,
                            false,
                        ));
                    }
                    ctx.port_forward.attach_session(&session);

                    if recovery.terminal_lost {
                        term_state.set_error("网络恢复，原终端已断开。请重新打开，之前的命令不会自动执行。".into());
                    } else if headless_terminal && !recorded_recent {
                        if !can_control {
                            term_state.set_error(REFUSE_READ_ONLY.to_owned());
                        } else if terminal_supported {
                            let tid = term_state.begin_open();
                            let _ = session
                                .send_control(ControlMessage::TerminalOpen {
                                    term_id: tid,
                                    cols: 120,
                                    rows: 32,
                                })
                                .await;
                        } else {
                            let _ = term_state.begin_open();
                            pending_headless_open = true;
                        }
                    }

                    if can_control {
                        let mut fh = ControllerFileHost::new_with_clipboard(
                            Arc::clone(&ctx.state),
                            Some(Arc::clone(clip_host.coordinator())),
                        );
                        let to_resume = std::mem::take(&mut pending_resume_transfers);
                        fh.queue_reconnect_resume(to_resume);
                        fh.attach_if_ready(&session);
                        file_host = Some(fh);
                    }

                    if !recorded_recent {
                        recorded_recent = true;
                        let (rec_id, rec_platform) = match &resolved {
                            ResolvedTarget::Directory { short_id, .. } => {
                                let platform = if mac_host { "macos-desktop" } else if known_mac { "macos" } else { "windows" };
                                (Some(short_id.clone()), platform.to_owned())
                            }
                            ResolvedTarget::Lan { device, .. } => {
                                let plat = if device.platform.trim().is_empty() {
                                    "windows".to_owned()
                                } else {
                                    device.platform.clone()
                                };
                                (Some(device.addr.ip().to_string()), plat)
                            }
                            ResolvedTarget::Ticket(_) => (None, "windows".to_owned()),
                        };
                        if let Some(id) = rec_id
                            && let Some(recent) = record_recent_device(
                                &ctx.data_dir,
                                id,
                                peer_name,
                                rec_platform,
                                unix_ms_now(),
                            )
                        {
                            ctx.state.update(|s| s.recent_devices = recent);
                        }
                    }
                }
                Some(SessionEvent::Down { .. }) => {
                    if ctx.is_cancelled() { break; }
                    pending_power = None;
                    p2p_upgrader.reset_path();
                    // Do not keep displaying a vanished path while media tears down.
                    ctx.state.update(|s| {
                        recovery.terminal_lost = matches!(s.session.terminal.phase.as_str(), "opening" | "open");
                        recovery.privacy_lost = s.session.privacy_mode || pending_privacy_changes != 0;
                        recovery.forwarding_lost = s.port_forwards.iter().any(|rule| rule.active_conns > 0);
                        s.session.clipboard_on = false;
                        s.session.read_only = true;
                        s.event(Stage::Disconnected, None, Some(FailureReason::ConnectionLost));
                        s.session.phase = "reconnecting".to_owned();
                        s.session.notice = "网络切换中，正在自动重连…".to_owned();
                        clear_session_route(&mut s.session);
                    });
                    ctx.macro_replay.cancel_and_release(&ctx.input);
                    ctx.input.release_all();
                    ctx.input.set(None);
                    if let Some(gp) = gamepad_host.take() {
                        gp.stop().await;
                    }
                    ctx.port_forward.teardown();
                    current_session = None;
                    current_control_rx = None;
                    applied_tier = QualityTier::Hd;
                    active_color_mode = ColorMode::Yuv420;
                    active_codec = Codec::H264;
                    active_target_fps = 0;
                    pending_headless_open = false;
                    if let Some(tx) = pending_wol_reply.take() {
                        let _ = tx.send(Err("远控连接中断，WOL 代发失败".to_owned()));
                    }
                    term_state.close();
                    if let Some(mut fh) = file_host.take() {
                        pending_resume_transfers.merge(fh.take_incomplete_sources_for_reconnect());
                        fh.teardown();
                    }
                    clip_host.teardown_session();
                    #[cfg(any(windows, target_os = "macos"))]
                    {
                        teardown_desktop_session(&mut receiver, &mut audio_handle).await;
                        VideoSurfaceBridge::global().clear_active();
                        audio_lat_tx = None;
                    }
                    #[cfg(target_os = "android")]
                    {
                        drop(android_video_task.take());
                        if let Some((prev_a, _)) = android_audio_handle.take() {
                            prev_a.stop();
                        }
                    }
                    ctx.state.update(|s| {
                        s.session.privacy_mode = false;
                        s.session.gamepad_enabled = false;
                        s.session.gamepad_backend.clear();
                        displays_raw = reset_display_state(&mut s.session, None);
                        reset_remote_cursor_state(&mut s.session);
                    });
                }
                Some(SessionEvent::GivenUp(err)) => {
                    terminal_error = Some((FailureReason::connection(&err), friendly_connect_error(&err)));
                    break;
                }
            },
            ctrl = recv_control_opt(&mut current_control_rx) => match ctrl {
                Some(ControlMessage::FirstInputApplied) => {
                    if current_session.as_ref().is_some_and(|session| session.permission() == permission::CONTROL) {
                        ctx.state.trace_event(Stage::FirstInput, None, None);
                    }
                }
                Some(ControlMessage::Features { .. }) => {
                    if let Some(session) = current_session.as_ref() {
                        sync_peer_capabilities(session, &ctx.state, &mut file_host, desktop_control);
                        ctx.port_forward.attach_session(session);
                        if pending_headless_open {
                            pending_headless_open = false;
                            if session.permission() == permission::CONTROL
                                && session.peer_features().has(FEATURE_TERMINAL)
                                && let Some(tid) = term_state.active_term_id()
                            {
                                let _ = session
                                    .send_control(ControlMessage::TerminalOpen {
                                        term_id: tid,
                                        cols: 120,
                                        rows: 32,
                                    })
                                    .await;
                            } else {
                                term_state.set_error("对端版本暂不支持远程终端".to_owned());
                            }
                        }
                    }
                }
                Some(ControlMessage::DisplayList { displays }) => {
                    displays_raw = displays;
                    let snaps = map_displays(&displays_raw, active_display_id);
                    ctx.state.update(|s| s.session.displays = snaps);
                }
                Some(ControlMessage::DisplaySwitched { display_id, width, height }) => {
                    #[cfg(any(windows, target_os = "macos"))]
                    display_wait.switched(display_id);
                    // A Windows sender confirms resume with DisplaySwitched.
                    // Keep the fresh receiver if this confirms the same screen:
                    // the sole IDR of a static desktop may already be in it.
                    #[cfg(any(windows, target_os = "macos"))]
                    let resume_ack = resumed_display.consume(display_id, (width, height), monotonic_ns(),
                        receiver.as_ref().is_some_and(ReceiverHandle::running));
                    active_display_id = display_id;
                    frame_dims = (width, height);
                    #[cfg(target_os = "android")]
                    if let Some(pump) = android_video_task.as_ref() {
                        pump.confirm_display(display_id);
                    }
                    let snaps = map_displays(&displays_raw, active_display_id);
                    ctx.state.update(|s| {
                        s.session.displays = snaps;
                        // An inventory switch is not a response to a resolution request.
                        if s.session.display_report.display_id != Some(display_id) {
                            s.session.display_report = crate::state::DisplayReport {
                                seq: s.session.display_report.seq,
                                ..Default::default()
                            };
                        }
                        s.session.width = u32::from(width);
                        s.session.height = u32::from(height);
                        #[cfg(any(windows, target_os = "macos"))]
                        if !resume_ack { rebuild_requested = invalidate_desktop(&mut s.session, &ctx.input); }
                    });
                }
                Some(ControlMessage::QualityTierApplied { tier, .. }) => {
                    let changed = should_rebuild_receiver_for_quality(applied_tier, tier);
                    if changed {
                        applied_tier = tier;
                    }
                    ctx.state.update(|s| {
                        s.session.quality_tier = tier.as_str().to_owned();
                        #[cfg(any(windows, target_os = "macos"))]
                        if changed {
                            rebuild_requested = invalidate_desktop(&mut s.session, &ctx.input);
                        }
                    });
                }
                Some(ControlMessage::ColorModeApplied { mode, reason }) => {
                    active_color_mode = mode;
                    active_codec = codec_for_color_mode(mode, negotiated_base_codec);
                    ctx.state.update(|s| {
                        s.session.color_mode = mode.as_str().to_owned();
                        if !reason.is_empty() {
                            s.session.notice = reason;
                        } else {
                            s.session.notice = match mode {
                                ColorMode::Yuv444 => {
                                    "已切换至 YUV 4:4:4 真彩无损文字模式".to_owned()
                                }
                                ColorMode::Yuv420 => "已切换至 YUV 4:2:0 均衡模式".to_owned(),
                            };
                        }
                        #[cfg(any(windows, target_os = "macos"))]
                        { rebuild_requested = invalidate_desktop(&mut s.session, &ctx.input); }
                    });
                }
                Some(ControlMessage::TargetFpsApplied { fps }) => {
                    active_target_fps = fps;
                    ctx.state.update(|s| {
                        s.session.target_fps = fps;
                        s.session.notice = if fps == 0 {
                            "已切换至自动帧率".to_owned()
                        } else {
                            format!("已切换至 {fps} Hz 高刷档位")
                        };
                        #[cfg(any(windows, target_os = "macos"))]
                        { rebuild_requested = invalidate_desktop(&mut s.session, &ctx.input); }
                    });
                }
                Some(ControlMessage::GamepadBackendState {
                    enabled,
                    backend,
                    reason,
                }) => {
                    let can_control = current_session
                        .as_ref()
                        .is_some_and(|s| s.permission() == permission::CONTROL);
                    if let Some(gp) = gamepad_host.as_ref() {
                        gp.set_read_only(!can_control);
                        gp.set_enabled(enabled && can_control);
                    }
                    ctx.state.update(|s| {
                        s.session.gamepad_enabled = enabled && can_control;
                        s.session.gamepad_backend = backend;
                        if !reason.is_empty() && !enabled {
                            s.session.notice = reason;
                        }
                    });
                }
                Some(ControlMessage::PrivacyModeState { enabled, reason }) => {
                    if reason != crate::state::LOCAL_EXIT_PRIVACY_REASON {
                        pending_privacy_changes = pending_privacy_changes.saturating_sub(1);
                    }
                    ctx.state.update(|s| {
                        s.session.privacy_mode = enabled;
                        if !reason.is_empty() {
                            s.session.notice = reason;
                        } else if s.session.notice.contains("隐私屏") {
                            s.session.notice.clear();
                        }
                    });
                }
                Some(ControlMessage::TerminalOpened { term_id, shell }) => {
                    term_state.on_opened(term_id, shell);
                }
                Some(ControlMessage::TerminalRefused { term_id, reason }) => {
                    term_state.on_refused(term_id, reason);
                }
                Some(ControlMessage::TerminalData { term_id, data }) => {
                    term_state.on_data(term_id, &data);
                }
                Some(ControlMessage::TerminalExited { term_id, exit_code }) => {
                    term_state.on_exited(term_id, exit_code);
                }
                Some(ControlMessage::PowerResult { action, error }) => {
                    if pending_power == Some(action) {
                        pending_power = None;
                        ctx.state.update(|s| {
                            s.session.notice = power_result_notice(action, error);
                        });
                    }
                }
                Some(ControlMessage::WolRelayResult { ok, message }) => {
                    if let Some(tx) = pending_wol_reply.take() {
                        let _ = tx.send(if ok { Ok(message) } else { Err(message) });
                    }
                }
                Some(ControlMessage::ClipboardStageFiles {
                    batch_id,
                    transfer_ids,
                }) => {
                    clip_host
                        .coordinator()
                        .on_resumable_pull_staged(batch_id, transfer_ids);
                }
                Some(ControlMessage::ClipboardFilesMounted {
                    batch_id,
                    ok,
                    message,
                }) => {
                    clip_host
                        .coordinator()
                        .on_remote_files_mounted(batch_id, ok, message);
                }
                Some(ControlMessage::CursorState { shape, locked }) => {
                    apply_remote_cursor_state(&ctx.state, shape, locked);
                }
                Some(ControlMessage::SystemHealth { summary }) => {
                    crate::service_ipc::cache_remote_health_and_sync(
                        &ctx.data_dir,
                        &ctx.state,
                        &health_target_keys,
                        &summary,
                    );
                }
                #[cfg(any(windows, target_os = "macos"))]
                Some(ControlMessage::VirtualDisplayResized {
                    request_id, accepted, mode, driver_ready,
                    active_display_id: reported_id, width, height, message,
                }) => {
                    if active_display_id != reported_id {
                        if display_wait.following() {
                            display_wait.cancel();
                            if receiver.is_none() && !video_paused {
                                rebuild_requested = true;
                            }
                        }
                    } else {
                        follow_recovery = display_wait.confirm_follow(request_id, reported_id, monotonic_ns());
                        if follow_recovery.is_some() {
                            crate::vdisplay_host::apply_display_report(&ctx.state,
                                yq_core::transport::controller::RemoteDisplayState {
                                    mode, driver_ready, active_display_id: reported_id, width, height,
                                }, message, request_id, accepted);
                        }
                    }
                }
                Some(ControlMessage::VirtualDisplayState {
                    mode,
                    driver_ready,
                    active_display_id: reported_id,
                    width,
                    height,
                    message,
                }) => {
                    #[cfg(any(windows, target_os = "macos"))]
                    if display_wait.following() {
                        continue;
                    }
                    apply_virtual_display_state(&ctx.state, yq_core::transport::controller::RemoteDisplayState {
                        mode, driver_ready, active_display_id: reported_id, width, height,
                    }, message);
                    #[cfg(any(windows, target_os = "macos"))]
                    if display_wait.waiting() {
                        display_wait.observed();
                        // A refusal or unchanged mode can produce only a state
                        // report. Recover the previous screen through a new
                        // receiver, never through its old texture.
                        if !display_wait.waiting() && receiver.is_none()
                            && active_display_id == reported_id && !video_paused
                        {
                            rebuild_requested = true;
                        }
                    }
                }
                _ => {}
            },
            cmd = cmd_rx.recv() => match cmd {
                Some(SessionControlCmd::Disconnect) | None => {
                    break;
                }
                Some(SessionControlCmd::SelectDisplay(id)) => {
                    if let Some(session) = current_session.as_ref() {
                        #[cfg(any(windows, target_os = "macos"))]
                        {
                            // The host ignores re-selecting its current screen.
                            // Preserve the numbered resize wait even if the
                            // driver reports an unchanged mode without a switch.
                            if id == active_display_id
                                && (!display_wait.waiting() || display_wait.following())
                            {
                                continue;
                            }
                            // Stop even native input while the peer changes its coordinate map.
                            // An earlier screen's ACK or same-sized texture cannot end this wait.
                            display_wait.select(id, monotonic_ns());
                            resumed_display = ResumeAck::default();
                            ctx.macro_replay.cancel_and_release(&ctx.input);
                            ctx.state.update(|s| {
                                invalidate_desktop(&mut s.session, &ctx.input);
                            });
                        }
                        #[cfg(target_os = "android")]
                        if let Some(pump) = android_video_task.as_ref() {
                            pump.request_display(id);
                        }
                        if session
                            .send_control(ControlMessage::SelectDisplay { display_id: id })
                            .await.is_err()
                        {
                            ctx.state.update(|s| {
                                s.session.notice = "切屏请求未送达，请重试或重新连接".to_owned();
                            });
                        }
                    }
                }
                Some(SessionControlCmd::Clipboard(cb_cmd)) => {
                    if let ClipboardHostCmd::SetEnabled(enabled) = &cb_cmd
                        && current_session.as_ref().is_some_and(|s| s.permission() == permission::CONTROL)
                    {
                        recovery.clipboard_disabled = !enabled;
                    }
                    clip_host.handle_cmd(cb_cmd, current_session.as_ref()).await;
                }
                Some(SessionControlCmd::SetRemoteMute(muted)) => {
                    if let Some(session) = current_session.as_ref()
                        && session.permission() == permission::CONTROL
                        && session
                            .send_control(ControlMessage::SetSpeakerMute {
                                muted,
                                restore_on_end: true,
                            })
                            .await
                            .is_ok()
                    {
                        ctx.state.update(|s| s.session.remote_muted = muted);
                    }
                }
                Some(SessionControlCmd::SetRelativeMouse(enabled)) => {
                    if let Some(session) = current_session.as_ref()
                        && session.permission() == permission::CONTROL
                    {
                        ctx.input.set_relative_mouse(enabled);
                        ctx.state.update(|s| s.session.relative_mouse = enabled);
                    }
                }
                Some(SessionControlCmd::SetQualityTier(tier)) => {
                    if let Some(session) = current_session.as_ref() {
                        if !session.peer_features().has(FEATURE_QUALITY_TIER) {
                            ctx.state.update(|s| {
                                s.session.notice = "对端版本暂不支持实时切换画质".to_owned();
                            });
                        } else {
                            manual_tier = Some(tier);
                            if should_send_quality_tier(applied_tier, tier) || requested_tier != tier {
                                requested_tier = tier;
                                let _ = session.send_control(ControlMessage::SetQualityTier { tier }).await;
                            }
                        }
                    }
                }
                Some(SessionControlCmd::SetColorMode(mode)) => {
                    if let Some(session) = current_session.as_ref() {
                        if session.permission() != permission::CONTROL {
                            ctx.state.update(|s| {
                                s.session.notice = "仅观看模式下不可切换色彩模式".to_owned();
                            });
                        } else if cfg!(target_os = "macos") || !session.peer_features().has(FEATURE_TRUE_COLOR_444) {
                            ctx.state.update(|s| {
                                s.session.notice = "对端版本暂不支持 4:4:4 真彩模式".to_owned();
                            });
                        } else if mode != active_color_mode {
                            let _ = session
                                .send_control(ControlMessage::SetColorMode { mode })
                                .await;
                        }
                    }
                }
                Some(SessionControlCmd::SetTargetFps(fps)) => {
                    if let Some(session) = current_session.as_ref() {
                        if session.permission() != permission::CONTROL {
                            ctx.state.update(|s| {
                                s.session.notice = "仅观看模式下不可调整目标帧率".to_owned();
                            });
                        } else if !session.peer_features().has(FEATURE_HIGH_FPS) {
                            ctx.state.update(|s| {
                                s.session.notice = "对端版本暂不支持高帧率档位".to_owned();
                            });
                        } else if matches!(fps, 0 | 60 | 120 | 144) && fps != active_target_fps {
                            let _ = session
                                .send_control(ControlMessage::SetTargetFps { fps })
                                .await;
                        }
                    }
                }
                Some(SessionControlCmd::SetGamepadEnabled(enabled)) => {
                    if let Some(session) = current_session.as_ref() {
                        if session.permission() != permission::CONTROL {
                            ctx.state.update(|s| {
                                s.session.notice = "仅观看模式下不可启用手柄透传".to_owned();
                            });
                        } else if !session.peer_features().has(FEATURE_GAMEPAD) {
                            ctx.state.update(|s| {
                                s.session.notice = "对端版本暂不支持手柄透传".to_owned();
                            });
                        } else {
                            if !enabled && let Some(gp) = gamepad_host.as_ref() {
                                gp.set_enabled(false);
                            }
                            let _ = session
                                .send_control(ControlMessage::SetGamepadEnabled { enabled })
                                .await;
                        }
                    }
                }
                Some(SessionControlCmd::RemotePower { action, session_id, queued_at_ns }) => {
                    // The command queue survives redials. Never forward an old confirmation.
                    let Some(session) = current_session.as_ref() else { continue; };
                    if ctx.is_cancelled() || !power_target_matches(&ctx.state.lock().session, &session_id) {
                        continue;
                    }
                    let notice = if !power_negotiated(session, desktop_control) {
                        "远端未授权电源操作"
                    } else if queued_at_ns < connected_at_ns || monotonic_ns().saturating_sub(queued_at_ns) >= 5_000_000_000 {
                        "电源请求已过期，请重新确认"
                    } else if pending_power.is_some() {
                        "正在等待远端确认电源请求，请勿重复操作"
                    } else if !matches!(tokio::time::timeout(
                        Duration::from_secs(2), session.send_control(ControlMessage::PowerRequest { action })
                    ).await, Ok(Ok(()))) {
                        "电源请求发送失败，请检查连接"
                    } else {
                        pending_power = Some(action);
                        "已发送电源请求，正在等待远端回复"
                    };
                    ctx.state.update(|s| s.session.notice = notice.to_owned());
                }
                Some(SessionControlCmd::SetPrivacyMode(enabled)) => {
                    if let Some(session) = current_session.as_ref() {
                        if session.permission() != permission::CONTROL {
                            ctx.state.update(|s| {
                                s.session.notice = "当前为仅查看会话，无权开关隐私屏".to_owned();
                            });
                        } else if !session.peer_features().has(FEATURE_PRIVACY_MODE) {
                            ctx.state.update(|s| {
                                s.session.notice = "对端版本暂不支持隐私屏".to_owned();
                            });
                        } else if session
                            .send_control(ControlMessage::SetPrivacyMode { enabled })
                            .await
                            .is_ok()
                        {
                            pending_privacy_changes = pending_privacy_changes.saturating_add(1);
                        }
                    }
                }
                #[cfg(any(windows, target_os = "macos"))]
                Some(SessionControlCmd::ResizeVirtualDisplay {
                    request_id, display_id, width, height, refresh_hz, report_seq, queued_at_ns,
                }) => {
                    let Some(session) = current_session.as_ref() else { continue; };
                    let now = monotonic_ns();
                    if queued_at_ns < connected_at_ns
                        || now.saturating_sub(queued_at_ns) >= 5_000_000_000
                        || video_paused || ctx.pause_requested.load(Ordering::Acquire)
                        || ctx.is_cancelled()
                        || active_display_id != display_id
                        || !crate::vdisplay_host::can_follow_display(session)
                        || follow_target(&ctx.state.lock().session, display_id, request_id) != Some(report_seq)
                        || !display_wait.follow(request_id, display_id, now)
                    {
                        continue;
                    }
                    resumed_display = ResumeAck::default();
                    ctx.macro_replay.cancel_and_release(&ctx.input);
                    ctx.state.update(|s| {
                        invalidate_desktop(&mut s.session, &ctx.input);
                    });
                    stop_desktop_receiver(&mut receiver).await;
                    session.discard_queued_video();
                    if !crate::vdisplay_host::can_follow_display(session)
                        || ctx.is_cancelled()
                        || session.send_control(ControlMessage::ResizeVirtualDisplay {
                            request_id, display_id, width, height, refresh_hz,
                        }).await.is_err()
                    {
                        display_wait.cancel();
                        if !ctx.is_cancelled() && !video_paused {
                            rebuild_requested = true;
                        }
                        ctx.state.update(|s| s.session.notice = "跟随窗口请求未送达，请重试画面".to_owned());
                    }
                }
                Some(SessionControlCmd::SetVirtualDisplay {
                    mode,
                    width,
                    height,
                    refresh_hz,
                }) => {
                    if let Some(session) = current_session.as_ref() {
                        #[cfg(any(windows, target_os = "macos"))]
                        if !video_paused && session.permission() == permission::CONTROL &&
                            session.peer_features().has(FEATURE_VIRTUAL_DISPLAY)
                        {
                            display_wait.resize(monotonic_ns());
                            resumed_display = ResumeAck::default();
                            ctx.macro_replay.cancel_and_release(&ctx.input);
                            ctx.state.update(|s| {
                                invalidate_desktop(&mut s.session, &ctx.input);
                            });
                            stop_desktop_receiver(&mut receiver).await;
                            session.discard_queued_video();
                        }
                        send_controller_virtual_display(
                            session,
                            &ctx.state,
                            mode,
                            width,
                            height,
                            refresh_hz,
                        )
                        .await;
                    }
                }
                Some(SessionControlCmd::SetInputFeedback(enabled)) => {
                    if cfg!(any(windows, target_os = "macos"))
                        && let Some(session) = current_session.as_ref()
                        && session.permission() == permission::CONTROL
                    {
                        let _ = session.send_control(ControlMessage::Features {
                            flags: controller_features(enabled, desktop_control),
                        }).await;
                    }
                }
                Some(SessionControlCmd::SetVideoPaused(paused)) => {
                    ctx.pause_requested.store(paused, Ordering::Release);
                    let Some(session) = current_session.as_ref() else { continue; };
                    #[cfg(any(windows, target_os = "macos"))]
                    if !paused && display_wait.waiting() {
                        // Explicit retry cancels an unconfirmed selection. An
                        // already running sender ignores resume, so stop it
                        // first to elicit a fresh active ID and keyframe.
                        if !video_paused && session.send_control(ControlMessage::SetVideoPaused { paused: true }).await.is_err() {
                            ctx.state.update(|s| s.session.notice = SWITCH_TIMEOUT.to_owned());
                            continue;
                        }
                        stop_desktop_receiver(&mut receiver).await;
                        video_paused = true;
                        display_wait.cancel();
                        next_video_retry_ns = 0;
                    }
                    #[cfg(any(windows, target_os = "macos"))]
                    let resuming = !paused && video_paused;
                    if !paused {
                        let flags = session.peer_features().bits();
                        if let Some(reason) = mac_desktop::desktop_error(known_mac, flags) {
                            ctx.state.update(|s| s.session.notice = reason.to_owned());
                            continue;
                        }
                        #[cfg(any(windows, target_os = "macos"))]
                        if receiver.is_none() || !video_paused && VideoSurfaceBridge::global().frame_metrics().1 == 0 {
                            let now = monotonic_ns();
                            if now < next_video_retry_ns { continue; }
                            next_video_retry_ns = now.saturating_add(1_000_000_000);
                            // A manual resume also recovers a failed video-only rebuild.
                            // Preserve file/terminal-only sessions if the first promotion fails.
                            ctx.input.wait_for_frame(true);
                            ctx.state.update(|s| {
                                invalidate_desktop(&mut s.session, &ctx.input);
                            });
                            if resuming {
                                // The previous sender may have queued frames after our
                                // receiver stopped. Drain before asking for the next IDR.
                                session.discard_queued_video();
                            }
                            if let Err(err) = rebuild_desktop_receiver(&mut receiver, || {
                                build_receiver(session, active_codec, frame_dims, active_display_id, applied_tier)
                            }).await {
                                report_video_failure(&ctx.state, &err);
                                continue;
                            }
                        }
                        #[cfg(any(windows, target_os = "macos"))]
                        if resuming && !session.peer_features().has(FEATURE_MAC_HOST) {
                            resumed_display.arm(active_display_id, frame_dims, monotonic_ns());
                        }
                        headless_terminal = false;
                        headless_files = false;
                        ctx.state.update(|s| {
                            s.session.headless_terminal = false;
                            s.session.headless_files = false;
                            if session.permission() == permission::CONTROL
                                && !mac_desktop::input_allowed(true, flags) {
                                s.session.notice = mac_desktop::READ_ONLY.to_owned();
                            }
                        });
                    }
                    #[cfg(any(windows, target_os = "macos"))]
                    if paused {
                        resumed_display = ResumeAck::default();
                        next_video_retry_ns = 0;
                        ctx.input.wait_for_frame(true);
                        ctx.macro_replay.cancel_and_release(&ctx.input);
                        ctx.state.update(|s| { invalidate_desktop(&mut s.session, &ctx.input); });
                        stop_desktop_receiver(&mut receiver).await;
                    }
                    video_paused = paused;
                    mac_desktop_started = !paused && session.peer_features().has(FEATURE_MAC_HOST);
                    if session.send_control(ControlMessage::SetVideoPaused { paused }).await.is_err() {
                        ctx.state.update(|s| s.session.notice = "画面状态同步失败，请检查连接后重试".to_owned());
                    } else {
                        #[cfg(any(windows, target_os = "macos"))]
                        if !paused && !resuming && VideoSurfaceBridge::global().frame_metrics().1 == 0 {
                            // An already-running sender ignores an unpause. Ask
                            // explicitly for the frame needed after manual retry.
                            let _ = session.send_control(ControlMessage::KeyframeRequest { after_seq: 0 }).await;
                        }
                    }
                }
                Some(SessionControlCmd::TerminalOpen { cols, rows }) => {
                    if let Some(session) = current_session.as_ref() {
                        if session.permission() != permission::CONTROL {
                            term_state.set_error(REFUSE_READ_ONLY.to_owned());
                        } else if !session.peer_features().has(FEATURE_TERMINAL) {
                            term_state.set_error("对端版本暂不支持远程终端".to_owned());
                        } else {
                            let tid = term_state.begin_open();
                            let _ = session
                                .send_control(ControlMessage::TerminalOpen {
                                    term_id: tid,
                                    cols: cols.clamp(20, 500),
                                    rows: rows.clamp(5, 200),
                                })
                                .await;
                        }
                    }
                }
                Some(SessionControlCmd::TerminalInput {term_id, data}) => {
                    if let Some(session) = current_session.as_ref()
                        && session.permission() == permission::CONTROL
                        && let Some(tid) = term_state.active_term_id()
                        && tid == term_id
                    {
                        for chunk in split_utf8_chunks(data.as_bytes(), TERMINAL_CHUNK_MAX) {
                            let _ = session
                                .send_control(ControlMessage::TerminalData {
                                    term_id: tid,
                                    data: chunk.to_vec(),
                                })
                                .await;
                        }
                    }
                }
                Some(SessionControlCmd::TerminalClear) => {
                    term_state.clear();
                }
                Some(SessionControlCmd::TerminalClose) => {
                    pending_headless_open = false;
                    if let Some(tid) = term_state.close()
                        && let Some(session) = current_session.as_ref()
                    {
                        let _ = session
                            .send_control(ControlMessage::TerminalClose { term_id: tid })
                            .await;
                    }
                }
                Some(SessionControlCmd::WolRelay {
                    mac,
                    broadcast,
                    reply,
                }) => {
                    let Some(session) = current_session.as_ref() else {
                        let _ = reply.send(Err("当前没有活跃的远控会话".to_owned()));
                        continue;
                    };
                    if session.permission() != permission::CONTROL {
                        let _ = reply.send(Err("只读观摩模式不允许代发 WOL 唤醒包".to_owned()));
                        continue;
                    }
                    if !session.peer_features().has(FEATURE_WOL_RELAY) {
                        let _ = reply.send(Err("对端版本暂不支持 WOL 局域网代发".to_owned()));
                        continue;
                    }
                    pending_wol_reply = Some(reply);
                    if session
                        .send_control(ControlMessage::WolRelayRequest { mac, broadcast })
                        .await
                        .is_err()
                        && let Some(tx) = pending_wol_reply.take()
                    {
                        let _ = tx.send(Err("发送 WOL 代发请求失败".to_owned()));
                    }
                }
                Some(SessionControlCmd::TriggerGnbHotUpgrade) => {
                    if let Some(session) = current_session.as_ref() {
                        ctx.port_forward.refresh_state_counters();
                        let (_, selected) = session.connection_snapshot(custom_relay_host.as_deref());
                        let peer = session.remote_id();
                        let decision = p2p_upgrader.evaluate_gnb_hot_swap(
                            peer,
                            session_route(selected, &ctx.state, &ctx.lan_cache, &peer),
                            &ctx.state,
                            pending_privacy_changes != 0,
                            true,
                            monotonic_ns(),
                        );
                        ctx.state.update(|s| {
                            s.session.hud_gnb_upgrade_ready = false;
                            s.session.notice = if decision == UpgradeDecision::Reconnect {
                                "正在切换至 GNB 内网…".to_owned()
                            } else {
                                "当前会话正忙或 GNB 内网尚未验证，保持现有连接".to_owned()
                            };
                        });
                        if decision == UpgradeDecision::Reconnect {
                            session.close_for_upgrade();
                        }
                    }
                }
                Some(SessionControlCmd::File(file_cmd)) => {
                    if let Some(fh) = file_host.as_mut() {
                        fh.handle_cmd(file_cmd).await;
                    }
                }
                Some(SessionControlCmd::SetAudio(enabled)) => {
                    #[cfg(windows)]
                    if let Some(session) = current_session.as_ref() {
                        handle_audio_toggle_windows(
                            session,
                            enabled,
                            &mut audio_handle,
                            &mut audio_lat_tx,
                            &ctx.state,
                        )
                        .await;
                    }
                    #[cfg(target_os = "android")]
                    if let Some(session) = current_session.as_ref() {
                        crate::android_media::handle_audio_toggle_android(
                            session,
                            enabled,
                            &mut android_audio_handle,
                            &ctx.state,
                        )
                        .await;
                    }
                    #[cfg(all(not(windows), not(target_os = "android")))]
                    {
                        let _ = enabled;
                    }
                }
            },
            _ = stats_ticker.tick() => {
                if let Some(session) = current_session.as_ref() {
                    // A raw ticket need not have directory metadata. Also catch
                    // permission revocation or a failed native capture startup.
                    let peer = session.peer_features();
                    if peer.has(FEATURE_MAC_HOST) && session.permission() == permission::CONTROL
                        && !mac_desktop::input_allowed(true, peer.bits()) && !ctx.state.lock().session.read_only
                    {
                        ctx.input.release_all();
                        ctx.input.set(None);
                        ctx.state.update(|s| {
                            s.session.read_only = true;
                            s.session.notice = mac_desktop::READ_ONLY.to_owned();
                        });
                    }
                    if peer.has(FEATURE_MAC_HOST) && !video_paused {
                        if let Some(reason) = mac_desktop::desktop_error(true, peer.bits()) {
                            terminal_error = Some((FailureReason::PermissionDenied, reason.to_owned()));
                            break;
                        }
                        if !mac_desktop_started {
                            let can_input = mac_desktop::input_allowed(
                                session.permission() == permission::CONTROL, peer.bits());
                            if !can_input { ctx.input.set(None); }
                            ctx.state.update(|s| {
                                s.session.read_only = !can_input;
                                s.session.clipboard_on = false;
                                if !can_input && session.permission() == permission::CONTROL {
                                    s.session.notice = mac_desktop::READ_ONLY.to_owned();
                                }
                            });
                            if session.send_control(ControlMessage::SetVideoPaused { paused: false }).await.is_err() {
                                terminal_error = Some((FailureReason::Transport, "无法启动 Mac 桌面".into()));
                                break;
                            }
                            mac_desktop_started = true;
                        }
                    }
                    let gnb_generation = ctx.state.lock().gnb.generation;
                    let (info, selected, ack_count) = session.connection_sample(custom_relay_host.as_deref());
                    #[cfg(any(windows, target_os = "macos"))]
                    if receiver.as_ref().is_some_and(|r| !r.running()) {
                        ctx.state.update(|s| { invalidate_desktop(&mut s.session, &ctx.input); });
                        ctx.macro_replay.cancel_and_release(&ctx.input);
                        receiver = None;
                        VideoSurfaceBridge::global().clear_active();
                        report_video_failure(&ctx.state, "视频接收管线已停止");
                    }
                    #[cfg(any(windows, target_os = "macos"))]
                    let metrics = receiver.as_ref().map_or((0, 0, 0), |_| VideoSurfaceBridge::global().frame_metrics());
                    #[cfg(any(windows, target_os = "macos"))]
                    {
                        follow_recovery = display_wait.follow_retry(
                            monotonic_ns(),
                            metrics.0 == 0 && receiver.is_some() && !video_paused
                                && !ctx.pause_requested.load(Ordering::Acquire),
                        );
                    }
                    #[cfg(not(any(windows, target_os = "macos")))]
                    let metrics = VideoSurfaceBridge::global().frame_metrics();
                    let (_, surf_w, surf_h) = metrics;
                    let (w,h) = if cfg!(target_os = "macos") || (surf_w > 0 && surf_h > 0) {
                        (surf_w, surf_h)
                    } else {
                        (u32::from(frame_dims.0), u32::from(frame_dims.1))
                    };

                    #[cfg(any(windows, target_os = "macos"))]
                    let (panel, awaiting_kf, mut frame_stats) = if let Some(recv) = receiver.as_mut() {
                        let snap = recv.snapshot.borrow_and_update().clone();
                        let p = build_panel_numbers(&snap, &info);
                        (p, snap.awaiting_keyframe, FrameStats::from_receiver(&snap))
                    } else {
                        (empty_panel_numbers(&info), false, FrameStats::default())
                    };
                    #[cfg(not(any(windows, target_os = "macos")))]
                    let (panel, awaiting_kf, mut frame_stats) = (empty_panel_numbers(&info), false, FrameStats::default());

                    #[cfg(any(windows, target_os = "macos"))]
                    if let Some(lat_tx) = audio_lat_tx.as_ref() {
                        let _ = lat_tx.send(frame_stats.glass_to_glass_p50_ns);
                    }

                    let telemetry = format_hud_telemetry(&panel, w as u16, h as u16);
                    let sig = signal_for(info.rtt_ms, info.lost_fraction).to_owned();
                    let elapsed = format_elapsed(t0, monotonic_ns());
                    // Use this tick's live counts before considering a disruptive reconnect.
                    ctx.port_forward.refresh_state_counters();
                    let route_tick = p2p_upgrader.tick_controller_route(
                        &node.endpoint,
                        session,
                        selected,
                        target_short_id.as_deref(),
                        &ctx.lan_cache,
                        &ctx.state,
                        pending_privacy_changes != 0,
                        monotonic_ns(),
                    );
                    // Features may arrive after Welcome. Only the peer's ACK changes the UI.
                    if !video_paused && peer.has(FEATURE_QUALITY_TIER)
                        && let Some(tier) = route_quality(route_tick.kind, manual_tier)
                        && requested_tier != tier
                    {
                        requested_tier = tier;
                        let _ = session.send_control(ControlMessage::SetQualityTier { tier }).await;
                    }
                    let rtt_ms = info
                        .rtt_ms
                        .filter(|v| v.is_finite() && *v >= 0.0)
                        // Reserve zero for absent samples. A fast LAN often measures below 1 ms.
                        .map(|v| (v.ceil() as u32).max(1))
                        .unwrap_or(0);
                    let fps = if panel.fps.is_finite() && panel.fps >= 0.0 { panel.fps.round() as u32 } else { 0 };
                    let bitrate_kbps = ((panel.decoded_bytes_per_sec.saturating_mul(8)) / 1000)
                        .min(u64::from(u32::MAX)) as u32;
                    sync_peer_capabilities(session, &ctx.state, &mut file_host, desktop_control);
                    if pending_headless_open && peer.has(FEATURE_MAC_HOST | FEATURE_TERMINAL)
                        && session.permission() == permission::CONTROL
                        && let Some(term_id) = term_state.active_term_id()
                    {
                        pending_headless_open = false;
                        let _ = session.send_control(ControlMessage::TerminalOpen {
                            term_id, cols: 120, rows: 32,
                        }).await;
                    } else if pending_headless_open
                        && monotonic_ns().saturating_sub(connected_at_ns) >= 2_000_000_000
                    {
                        pending_headless_open = false;
                        term_state.set_error("对端版本暂不支持远程终端".to_owned());
                    }
                    ctx.state.update_hud(|s| {
                        frame_stats.network_seq = if rtt_ms > 0 { ack_count } else { 0 };
                        s.session.frame_stats = frame_stats;
                        s.session.signal = sig;
                        s.session.session_time = elapsed;
                        s.session.hud_telemetry = telemetry;
                        route_tick.apply_to(s, gnb_generation);
                        s.session.rtt_ms = rtt_ms;
                        s.session.fps = fps;
                        s.session.bitrate_kbps = bitrate_kbps;
                        s.session.width = w;
                        s.session.height = h;
                        #[cfg(any(windows, target_os = "macos"))]
                        {
                            if display_wait.waiting() || video_paused || ctx.pause_requested.load(Ordering::Acquire) {
                                s.session.frame_seq = 0;
                                s.session.fps = 0;
                                s.session.bitrate_kbps = 0;
                            } else {
                                #[cfg(target_os = "macos")]
                                if metrics.0 == 0 {
                                    ctx.input.wait_for_frame(true);
                                    s.session.frame_seq = 0;
                                }
                                accept_desktop_frame(&mut s.session, &ctx.input, metrics);
                            }
                            if s.session.frame_seq == 0 {
                                s.session.frame_stats.clear_video();
                            }
                        }
                        #[cfg(not(any(windows, target_os = "macos")))]
                        if s.session.frame_seq == 0 && metrics.0 > 0 && surf_w > 0 && surf_h > 0 {
                            s.session.frame_seq = metrics.0;
                        }
                        if s.session.phase == "connected" {
                            #[cfg(any(windows, target_os = "macos"))]
                            if display_wait.timed_out(monotonic_ns()) {
                                if s.session.notice != SWITCH_TIMEOUT {
                                    s.session.notice = SWITCH_TIMEOUT.to_owned();
                                }
                                return;
                            }
                            if awaiting_kf && !headless_terminal && !headless_files {
                                s.session.notice = KEYFRAME_WAIT_NOTICE.to_owned();
                            } else if s.session.notice == KEYFRAME_WAIT_NOTICE {
                                s.session.notice.clear();
                            }
                        }
                    });
                    ctx.state.trace_route_change();
                }
            }
        }

        #[cfg(any(windows, target_os = "macos"))]
        // DisplaySwitched can arrive before the numbered result. Start the
        // new receiver only after that result, never on an intermediate screen.
        if (rebuild_requested || follow_recovery.is_some())
            && !display_wait.following()
            && let Some(session) = current_session.as_ref()
        {
            resumed_display = ResumeAck::default();
            if video_paused || ctx.pause_requested.load(Ordering::Acquire) {
                continue;
            }
            ctx.macro_replay.cancel_and_release(&ctx.input);
            let build = || {
                build_receiver(
                    session,
                    active_codec,
                    frame_dims,
                    active_display_id,
                    applied_tier,
                )
            };
            if let Some(action) = follow_recovery {
                if let Err(err) = display_wait
                    .recover_follow(
                        action,
                        session,
                        &mut receiver,
                        &mut resumed_display,
                        (active_display_id, frame_dims),
                        build,
                    )
                    .await
                {
                    report_video_failure(&ctx.state, &err);
                }
                continue;
            }
            let needs_keyframe = receiver.is_none();
            if needs_keyframe {
                session.discard_queued_video();
            }
            if let Err(err) = rebuild_desktop_receiver(&mut receiver, build).await {
                report_video_failure(&ctx.state, &err);
            } else if needs_keyframe {
                let _ = session
                    .send_control(ControlMessage::KeyframeRequest { after_seq: 0 })
                    .await;
            }
        }
    }

    #[cfg(target_os = "android")]
    drop(android_video_task.take());
    if let Some((reason, error)) = terminal_error.take()
        && !ctx.is_cancelled()
    {
        // Stop timing at the failure, not after draining the media pipeline.
        set_session_error(&ctx.state, reason, error);
    } else {
        ctx.state.update(|s| {
            s.finish_attempt();
            let touch_mode = s.session.touch_mode.clone();
            let mac_key_swap = s.session.mac_key_swap;
            s.session = SessionSnapshot {
                touch_mode,
                mac_key_swap,
                ..SessionSnapshot::default()
            };
        });
    }
    ctx.cancelled.send_replace(true);
    drop(events_rx);
    ctx.macro_replay.cancel_and_release(&ctx.input);
    if let Some(gp) = gamepad_host.take() {
        gp.stop().await;
    }
    ctx.port_forward.teardown();
    ctx.input.release_all();
    ctx.input.set(None);
    if let Some(mut fh) = file_host.take() {
        fh.teardown();
    }
    clip_host.teardown_session();
    #[cfg(any(windows, target_os = "macos"))]
    teardown_desktop_session(&mut receiver, &mut audio_handle).await;
    // Give the supervisor's per-session close precedence over endpoint shutdown.
    let _ = tokio::time::timeout(TEARDOWN_BOUND, ctx.cancelled.closed()).await;
    if let Some(gn) = gnb_node {
        let _ = tokio::time::timeout(TEARDOWN_BOUND, gn.endpoint.close()).await;
    }
    let _ = tokio::time::timeout(TEARDOWN_BOUND, node.endpoint.close()).await;

    if let Some(tx) = pending_wol_reply.take() {
        let _ = tx.send(Err("远控会话已断开".to_owned()));
    }
}

struct DialAttempt {
    desktop_control: bool,
    first_directory_addr: Option<EndpointAddr>,
    browsed_epoch: Option<u64>,
    rebrowse_on_miss: bool,
    lan_fallback_sid: Option<String>,
    upgrade: Option<GnbRedial>,
}

/// Reuse the initial lookup once. If local routes are missing, refresh
/// without ever sending the previous session's credentials to another peer.
async fn directory_addr_for_attempt(
    peer: EndpointId,
    first: Option<EndpointAddr>,
    refresh: impl Future<Output = Result<EndpointAddr, ConnectError>>,
) -> Result<EndpointAddr, ConnectError> {
    let addr = match first {
        Some(addr) => addr,
        None => refresh.await?,
    };
    if addr.id != peer {
        return Err(ConnectError::Handshake(
            "目录返回的设备身份已改变，已停止重连".into(),
        ));
    }
    Ok(addr)
}

/// LAN cache reads enforce the observation TTL. Only a fresh, explicit
/// mDNS browse can seed the first dial outside the cache. An empty address
/// lets the existing LAN dialer take its peer-checked directory fallback.
fn lan_addr_for_attempt(
    device: &LanDevice,
    cache: &LanDiscoveryCache,
    browsed_epoch: Option<u64>,
) -> Result<EndpointAddr, ConnectError> {
    let peer = discovery::id_from_txt(&device.id_b64)
        .ok_or_else(|| ConnectError::Handshake("局域网设备身份无效".into()))?;
    let fresh = cache.get_by_id_b64(&device.id_b64);
    let seed = browsed_epoch
        .filter(|epoch| *epoch == cache.gnb_epoch())
        .map(|_| device);
    let Some(current) = fresh.as_ref().or(seed) else {
        cache.trigger_refresh();
        return Ok(EndpointAddr::new(peer));
    };
    discovery::lan_endpoint_addr(current).map_err(|e| ConnectError::Transport(e.to_string()))
}

async fn rediscover_lan_peer(
    cache: &LanDiscoveryCache,
    peer: EndpointId,
    browse: impl Future<Output = Vec<LanDevice>>,
) -> Result<EndpointAddr, ConnectError> {
    let epoch = cache.gnb_epoch();
    let id = discovery::txt_id(&peer);
    let devices = browse.await;
    let Some(device) = devices.into_iter().find(|d| d.id_b64 == id) else {
        return Err(ConnectError::Transport("尚未重新发现原局域网设备".into()));
    };
    lan_addr_for_attempt(&device, cache, Some(epoch))
}

#[allow(clippy::too_many_arguments)]
async fn dial_once(
    node: &yq_core::transport::endpoint::NodeEndpoint,
    gnb_node: Option<&yq_core::transport::endpoint::NodeEndpoint>,
    attempt: DialAttempt,
    lan_cache: &LanDiscoveryCache,
    resolved: &ResolvedTarget,
    caps: Capabilities,
    requested_perm: u8,
    pins: Option<&PinStore>,
    directory: Option<&DirectoryHandle>,
    state: &Arc<AppState>,
    pin_rx: &Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<PinAnswer>>>,
) -> Result<ControllerSession, ConnectError> {
    let mut fallback_sid = attempt.lan_fallback_sid;
    let (label, target_addr, password): (String, Option<EndpointAddr>, Option<PasswordInput>) =
        match resolved {
            ResolvedTarget::Ticket(ticket) => {
                let lbl = serde_json::to_string(&ticket.addr.id)
                    .unwrap_or_else(|_| ticket.addr.id.to_string());
                (lbl, None, None)
            }
            ResolvedTarget::Directory {
                peer,
                short_id,
                code,
            } => {
                let seed = if attempt.first_directory_addr.is_none()
                    && (attempt.upgrade.is_some()
                        || crate::gnb_dial::has_local_route(
                            state,
                            lan_cache,
                            *peer,
                            gnb_node.is_some(),
                        )) {
                    // Defer the directory to the dialer's one-shot fallback.
                    // Re-read sockets after a pin prompt, never freeze them here.
                    fallback_sid = Some(short_id.clone());
                    Some(EndpointAddr::new(*peer))
                } else {
                    attempt.first_directory_addr
                };
                let addr = directory_addr_for_attempt(*peer, seed, async {
                    let Some(dir) = directory else {
                        state.trace_event(
                            Stage::Unavailable,
                            None,
                            Some(FailureReason::DirectoryUnavailable),
                        );
                        return Err(ConnectError::Transport("目录服务器未配置".into()));
                    };
                    match crate::gnb_dial::lookup_peer(dir, short_id).await {
                        Ok(Some(addr)) => Ok(addr),
                        Ok(None) => {
                            state.trace_event(
                                Stage::Unavailable,
                                None,
                                Some(FailureReason::PeerOffline),
                            );
                            Err(ConnectError::Transport("对方不在线".into()))
                        }
                        Err(e) => {
                            if e.is_transient() {
                                state.trace_event(
                                    Stage::Unavailable,
                                    None,
                                    Some(FailureReason::DirectoryUnavailable),
                                );
                            }
                            Err(e)
                        }
                    }
                })
                .await
                .inspect_err(|e| {
                    if !e.is_transient() {
                        state.trace_event(
                            Stage::Unavailable,
                            None,
                            Some(FailureReason::IdentityChanged),
                        );
                    }
                })?;
                let lbl = addr.id.to_string();
                let pw = code
                    .clone()
                    .map(PasswordInput::new)
                    .filter(|p| !p.expose().is_empty());
                (lbl, Some(addr), pw)
            }
            ResolvedTarget::Lan { device, code } => {
                let peer = discovery::id_from_txt(&device.id_b64)
                    .ok_or_else(|| ConnectError::Handshake("局域网设备身份无效".into()))?;
                let lbl = peer.to_string();
                let pw = code
                    .clone()
                    .map(PasswordInput::new)
                    .filter(|p| !p.expose().is_empty());
                (lbl, Some(EndpointAddr::new(peer)), pw)
            }
        };

    let pin_pair = pins.map(|p| (p, label.as_str()));
    let captured_keys: Arc<Mutex<Option<(String, String)>>> = Arc::new(Mutex::new(None));
    let mut rx = pin_rx.lock().await;
    while rx.try_recv().is_ok() {}

    let mut first_dial = true;
    let res = connect_trusting_new_key(
        || {
            let captured_keys = Arc::clone(&captured_keys);
            let state = Arc::clone(state);
            let caps = caps.clone();
            let mut addr_ref = target_addr.clone();
            let upgrade = attempt.upgrade.as_ref();
            let after_pin = !std::mem::take(&mut first_dial);
            let browsed_epoch = attempt.browsed_epoch.filter(|_| !after_pin);
            let rebrowse =
                attempt.rebrowse_on_miss || (after_pin && attempt.browsed_epoch.is_some());
            let mut fb_sid = fallback_sid.clone();
            let pw_ref = password
                .as_ref()
                .map(|p| PasswordInput::new(p.expose().to_owned()));
            async move {
                // This closure also runs after pin confirmation. Never reuse
                // the overlay address from before that potentially long wait.
                let mut gnb_ref = None;
                match (resolved, addr_ref.as_mut()) {
                    (ResolvedTarget::Directory { short_id, .. }, Some(addr)) => {
                        if after_pin {
                            addr.addrs.clear();
                            fb_sid = Some(short_id.clone());
                        }
                        if lan_cache
                            .directory_peer(short_id)
                            .is_some_and(|expected| expected != addr.id)
                        {
                            state.trace_event(
                                Stage::Unavailable,
                                None,
                                Some(FailureReason::IdentityChanged),
                            );
                            return Err(ConnectError::Handshake(
                                "目录返回的设备身份已改变，已停止重连".into(),
                            ));
                        }
                        gnb_ref = upgrade.and_then(|request| {
                            request.current_addr(&state, addr.id, monotonic_ns())
                        });
                    }
                    (ResolvedTarget::Lan { device, .. }, Some(addr)) => {
                        *addr = match upgrade {
                            Some(request) => request
                                .current_addr(&state, addr.id, monotonic_ns())
                                .unwrap_or_else(|| EndpointAddr::new(addr.id)),
                            // The dialer re-reads live cache observations between routes.
                            None if lan_cache.get_by_id_b64(&device.id_b64).is_some() => {
                                EndpointAddr::new(addr.id)
                            }
                            None => lan_addr_for_attempt(device, lan_cache, browsed_epoch)?,
                        };
                        if rebrowse
                            && addr.addrs.is_empty()
                            && !crate::gnb_dial::has_local_route(
                                &state,
                                lan_cache,
                                addr.id,
                                gnb_node.is_some(),
                            )
                        {
                            *addr = rediscover_lan_peer(lan_cache, addr.id, async {
                                tokio::task::spawn_blocking(|| discovery::browse(LAN_BROWSE_WINDOW))
                                    .await
                                    .ok()
                                    .and_then(Result::ok)
                                    .unwrap_or_default()
                            })
                            .await?;
                        }
                    }
                    _ => {}
                }
                let on_auth = {
                    let state = Arc::clone(&state);
                    move || {
                        state.update(|s| {
                            s.event(Stage::Authorizing, None, None);
                            s.session.notice = "等待对方确认授权…".to_owned();
                        });
                    }
                };
                let out = crate::gnb_dial::dial_resolved_target(
                    &state,
                    lan_cache,
                    node,
                    gnb_node,
                    resolved,
                    addr_ref,
                    gnb_ref,
                    fb_sid,
                    directory,
                    caps,
                    requested_perm,
                    pin_pair,
                    pw_ref.as_ref(),
                    controller_features(false, attempt.desktop_control),
                    on_auth,
                )
                .await;
                if let Err(ConnectError::IdentityChanged { pinned, presented }) = &out {
                    *captured_keys.lock().unwrap_or_else(PoisonError::into_inner) =
                        Some((pinned.clone(), presented.clone()));
                }
                out
            }
        },
        pin_pair,
        &mut rx,
        |_alert_text| {
            let (expected_key, actual_key) = captured_keys
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
                .unwrap_or_default();
            state.update(|s| {
                s.session.pin_alert = Some(PinAlertSnapshot {
                    peer_id: label.clone(),
                    expected_key: unquote_key(&expected_key),
                    actual_key: unquote_key(&actual_key),
                });
            });
        },
    )
    .await;

    state.update(|s| s.session.pin_alert = None);
    res
}

fn sync_peer_capabilities(
    session: &Arc<ControllerSession>,
    state: &Arc<AppState>,
    file_host: &mut Option<ControllerFileHost>,
    desktop_control: bool,
) {
    let can_control = session.permission() == permission::CONTROL;
    let peer = session.peer_features();
    let quality_supported = peer.has(FEATURE_QUALITY_TIER);
    let privacy_supported = peer.has(FEATURE_PRIVACY_MODE) && can_control;
    let file_supported = peer.has(FEATURE_FILE_TRANSFER) && can_control;
    let terminal_supported = peer.has(FEATURE_TERMINAL) && can_control;
    let color_supported =
        !cfg!(target_os = "macos") && peer.has(FEATURE_TRUE_COLOR_444) && can_control;
    let high_fps_supported = peer.has(FEATURE_HIGH_FPS) && can_control;
    let gamepad_supported = peer.has(FEATURE_GAMEPAD) && can_control;
    let port_forward_supported = peer.has(FEATURE_PORT_FORWARD) && can_control;
    let virtual_display_supported = peer.has(FEATURE_VIRTUAL_DISPLAY) && can_control;
    let follow_supported = crate::vdisplay_host::can_follow_display(session);
    {
        let mut s = state.lock();
        if s.session.quality_supported != quality_supported {
            s.session.quality_supported = quality_supported;
        }
        if s.session.privacy_supported != privacy_supported {
            s.session.privacy_supported = privacy_supported;
        }
        let power = power_negotiated(session, desktop_control) && power_desktop(&s.session);
        if power && s.session.power_session_id.is_empty() {
            s.session.power_session_id = new_power_session_id();
        } else if !power && !s.session.power_session_id.is_empty() {
            s.session.power_session_id.clear();
        }
        if s.session.file_supported != file_supported {
            s.session.file_supported = file_supported;
        }
        if s.session.terminal_supported != terminal_supported {
            s.session.terminal_supported = terminal_supported;
        }
        if s.session.color_supported != color_supported {
            s.session.color_supported = color_supported;
        }
        if s.session.high_fps_supported != high_fps_supported {
            s.session.high_fps_supported = high_fps_supported;
        }
        if s.session.gamepad_supported != gamepad_supported {
            s.session.gamepad_supported = gamepad_supported;
        }
        if s.session.port_forward_supported != port_forward_supported {
            s.session.port_forward_supported = port_forward_supported;
        }
        if s.session.virtual_display_supported != virtual_display_supported {
            s.session.virtual_display_supported = virtual_display_supported;
        }
        if s.session.virtual_display_follow_supported != follow_supported {
            s.session.virtual_display_follow_supported = follow_supported;
        }
    }
    if file_supported && let Some(fh) = file_host.as_mut() {
        fh.attach_if_ready(session);
    }
}

fn set_session_error(state: &Arc<AppState>, cause: FailureReason, error: String) {
    state.update(|s| {
        if s.session.phase == "idle" {
            return;
        }
        let reason = s.failure_reason(cause);
        s.event(Stage::Failed, None, Some(reason));
        clear_session_route(&mut s.session);
        s.session.phase = "error".to_owned();
        s.session.error = error;
        s.session.notice.clear();
        s.session.pin_alert = None;
        s.session.headless_terminal = false;
        s.session.headless_files = false;
        reset_display_state(&mut s.session, None);
        reset_remote_cursor_state(&mut s.session);
    });
}

async fn recv_control_opt(
    rx: &mut Option<tokio::sync::broadcast::Receiver<ControlMessage>>,
) -> Option<ControlMessage> {
    let Some(channel) = rx.as_mut() else {
        return std::future::pending().await;
    };
    loop {
        match channel.recv().await {
            Ok(msg) => return Some(msg),
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                *rx = None;
                return None;
            }
        }
    }
}

#[cfg(test)]
#[path = "controller_route_tests.rs"]
mod route_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_quality_waits_for_a_verified_lan_and_respects_manual_choices() {
        assert_eq!(route_quality(RouteKind::Unknown, None), None);
        assert_eq!(
            route_quality(RouteKind::Lan, None),
            Some(QualityTier::Original)
        );
        for route in [
            RouteKind::Gnb,
            RouteKind::P2p,
            RouteKind::PublicRelay,
            RouteKind::SelfRelay,
        ] {
            assert_eq!(route_quality(route, None), Some(QualityTier::Hd));
        }
        for tier in [QualityTier::Hd, QualityTier::Smooth, QualityTier::Original] {
            assert_eq!(route_quality(RouteKind::Lan, Some(tier)), Some(tier));
            assert_eq!(route_quality(RouteKind::Gnb, Some(tier)), Some(tier));
        }
    }

    #[test]
    fn remote_power_requires_current_desktop_grant() {
        assert_eq!(controller_features(false, false) & FEATURE_REMOTE_POWER, 0);
        assert_eq!(controller_features(true, false) & FEATURE_REMOTE_POWER, 0);
        assert_ne!(controller_features(false, true) & FEATURE_REMOTE_POWER, 0);
        let id = new_power_session_id();
        let mut live = SessionSnapshot {
            phase: "connected".into(),
            read_only: false,
            power_session_id: id.clone(),
            ..SessionSnapshot::default()
        };
        assert!(power_target_matches(&live, &id));
        assert_eq!(serde_json::to_value(&live).unwrap()["powerSessionId"], id);
        let refused = |patch: fn(&mut SessionSnapshot)| {
            let mut s = live.clone();
            patch(&mut s);
            assert!(!power_target_matches(&s, &id));
        };
        refused(|s| s.read_only = true);
        refused(|s| s.headless_files = true);
        refused(|s| s.headless_terminal = true);
        refused(|s| s.phase = "reconnecting".into());
        refused(|s| s.power_session_id.clear());
        clear_session_route(&mut live);
        assert!(live.power_session_id.is_empty());
        assert!(!power_target_matches(&live, ""));
        live.power_session_id = new_power_session_id();
        assert!(!power_target_matches(&live, &id));
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn follow_targets_only_the_confirmed_live_virtual_screen() {
        use crate::state::DisplaySnapshot;
        use crate::vdisplay_host::apply_display_report;
        use yq_core::transport::controller::RemoteDisplayState;

        let state = AppState::default();
        state.update(|s| {
            s.session.phase = "connected".into();
            s.session.read_only = false;
            s.session.frame_seq = 7;
            s.session.virtual_display_supported = true;
            s.session.virtual_display_follow_supported = true;
            s.session.displays.push(DisplaySnapshot {
                id: 2,
                name: "Session".into(),
                width: 1920,
                height: 1080,
                scale_permille: 1000,
                primary: false,
                active: true,
            });
        });
        let report = RemoteDisplayState {
            mode: VirtualDisplayMode::ExtendSecond,
            driver_ready: true,
            active_display_id: 2,
            width: 1920,
            height: 1080,
        };
        apply_display_report(&state, report, String::new(), 16, true);
        let ready = state.snapshot().session;
        assert_eq!(follow_target(&ready, 2, 17), Some(1));
        assert_eq!(follow_target(&ready, 2, 16), None);
        assert_eq!(follow_target(&ready, 1, 17), None);
        assert_eq!(ready.display_report.request_id, 16);
        assert!(ready.display_report.accepted);

        let refused = |change: fn(&mut SessionSnapshot)| {
            let mut session = ready.clone();
            change(&mut session);
            assert_eq!(follow_target(&session, 2, 17), None);
        };
        refused(|s| s.virtual_display_follow_supported = false);
        refused(|s| s.virtual_display_supported = false);
        refused(|s| s.remote_vdd_ready = false);
        refused(|s| s.phase = "reconnecting".into());
        refused(|s| s.read_only = true);
        refused(|s| s.headless_files = true);
        refused(|s| s.frame_seq = 0);
        refused(|s| s.virtual_display_mode = "off".into());
        refused(|s| s.display_report.display_id = Some(1));
        refused(|s| s.display_report.accepted = false);
        refused(|s| s.displays[0].active = false);
        refused(|s| s.displays.push(s.displays[0].clone()));
        apply_virtual_display_state(&state, report, String::new());
        let manual = state.snapshot().session;
        assert_eq!(follow_target(&manual, 2, 17), Some(2));
        assert_eq!(manual.display_report.request_id, 0);
        assert!(!manual.display_report.accepted);
        state.update(|s| {
            reset_display_state(&mut s.session, None);
            assert!(!s.session.virtual_display_follow_supported);
            assert_eq!(follow_target(&s.session, 2, 17), None);
        });
    }

    #[tokio::test]
    async fn reconnect_refreshes_directory_addresses_but_cannot_change_the_peer() {
        let peer = SecretKey::from([13; 32]).public();
        let addr = |id, port| {
            EndpointAddr::from_parts(
                id,
                [iroh::TransportAddr::Ip(([192, 168, 1, 2], port).into())],
            )
        };
        let initial = addr(peer, 5100);
        let refreshed = addr(peer, 5200);
        let first = directory_addr_for_attempt(peer, Some(initial.clone()), async {
            panic!("must not query the directory twice on the first dial")
        })
        .await
        .unwrap();
        assert_eq!(first, initial);
        let retry = directory_addr_for_attempt(peer, None, async { Ok(refreshed.clone()) })
            .await
            .unwrap();
        assert_eq!(retry, refreshed);
        let reassigned = addr(SecretKey::from([15; 32]).public(), 5200);
        let error = directory_addr_for_attempt(peer, None, async { Ok(reassigned) })
            .await
            .unwrap_err();
        assert!(matches!(error, ConnectError::Handshake(_)));
        assert!(!error.is_transient());
        let timeout = directory_addr_for_attempt(peer, None, async { Err(ConnectError::Timeout) })
            .await
            .unwrap_err();
        assert!(timeout.is_transient());
    }

    #[test]
    fn lan_reconnect_drops_stale_overlay_and_uses_new_socket_for_same_peer() {
        let cache = LanDiscoveryCache::new();
        let peer = SecretKey::from([17; 32]).public();
        let device_at = |addr| LanDevice {
            id_b64: discovery::txt_id(&peer),
            addr,
            addrs: vec![addr],
            name: "test".into(),
            platform: "windows".into(),
            short_id: "123456789".into(),
        };
        let first = device_at("10.88.2.1:5100".parse().unwrap());
        let epoch = cache.gnb_epoch();
        let seed = lan_addr_for_attempt(&first, &cache, Some(epoch)).unwrap();
        assert_eq!(
            seed.ip_addrs().copied().collect::<Vec<_>>(),
            vec![first.addr]
        );
        assert!(cache.upsert_gnb_batch(
            epoch,
            vec![first.clone()],
            None,
            std::time::Instant::now(),
            0,
        ));
        assert_eq!(lan_addr_for_attempt(&first, &cache, None).unwrap(), seed);
        cache.invalidate_gnb();
        for old in [None, Some(epoch)] {
            let missing = lan_addr_for_attempt(&first, &cache, old).unwrap();
            assert_eq!(missing.id, peer);
            assert!(missing.addrs.is_empty());
        }
        let next = device_at("192.168.1.10:5200".parse().unwrap());
        cache.upsert_batch(vec![next.clone()], None, std::time::Instant::now(), 1);
        let fresh = lan_addr_for_attempt(&first, &cache, None).unwrap();
        assert_eq!(fresh.id, peer);
        assert_eq!(
            fresh.ip_addrs().copied().collect::<Vec<_>>(),
            vec![next.addr]
        );
    }

    #[tokio::test]
    async fn typed_lan_recovery_matches_identity_and_discards_a_browse_across_reset() {
        let cache = LanDiscoveryCache::new();
        let peer = SecretKey::from([31; 32]).public();
        let device = LanDevice {
            id_b64: discovery::txt_id(&peer),
            addr: "192.168.1.8:5300".parse().unwrap(),
            addrs: vec![],
            name: "test".into(),
            platform: "windows".into(),
            short_id: "123456789".into(),
        };
        let other = LanDevice {
            id_b64: discovery::txt_id(&SecretKey::from([32; 32]).public()),
            ..device.clone()
        };
        let error = rediscover_lan_peer(&cache, peer, async { vec![other.clone()] })
            .await
            .unwrap_err();
        assert!(error.is_transient());
        let fresh = rediscover_lan_peer(&cache, peer, async { vec![other, device.clone()] })
            .await
            .unwrap();
        assert_eq!(fresh.id, peer);
        assert_eq!(fresh.ip_addrs().next(), Some(&device.addr));
        let stale = rediscover_lan_peer(&cache, peer, async {
            cache.invalidate_gnb();
            vec![device]
        })
        .await
        .unwrap();
        assert!(stale.addrs.is_empty());
    }

    #[test]
    fn reconnect_clears_old_path_until_transport_selects_a_new_one() {
        let mut session = SessionSnapshot {
            hud_path_kind: "self_relay".into(),
            hud_relay: true,
            hud_gnb_upgrade_ready: true,
            hud_peer_gnb_ip: "10.199.1.8".into(),
            hud_local_gnb_ip: "10.199.1.7".into(),
            hud_telemetry: "Relay".into(),
            signal: "good".into(),
            rtt_ms: 10,
            ..Default::default()
        };
        clear_session_route(&mut session);
        assert_eq!(session.hud_path_kind, "unknown");
        assert!(!session.hud_relay);
        assert!(!session.hud_gnb_upgrade_ready);
        assert!(session.hud_peer_gnb_ip.is_empty());
        assert!(session.hud_local_gnb_ip.is_empty());
        assert!(session.hud_telemetry.is_empty());
        assert!(session.signal.is_empty());
        assert_eq!(session.rtt_ms, 0);
    }

    #[test]
    fn recovery_checks_original_grant_and_peer_before_restoring_work() {
        let mut recovery = RecoveryState::default();
        let peer = SecretKey::generate().public();
        let other = SecretKey::generate().public();
        let view = permission::VIEW;
        let control = permission::CONTROL;
        assert_eq!(
            recovery.verify(peer, control, view).unwrap_err().0,
            FailureReason::PermissionDenied
        );
        assert!(recovery.peer.is_none());
        recovery.verify(peer, view, control).unwrap();
        recovery.verify(peer, view, control).unwrap();
        assert_eq!(
            recovery.verify(other, view, control).unwrap_err().0,
            FailureReason::IdentityChanged
        );
        assert_eq!(
            recovery.verify(peer, control, control).unwrap_err().0,
            FailureReason::PermissionDenied
        );
        assert_eq!(recovery.peer, Some((peer, view)));
        assert!(recovery.resume_notice().is_empty());
        recovery.privacy_lost = true;
        recovery.terminal_lost = true;
        recovery.forwarding_lost = true;
        let note = recovery.resume_notice();
        for token in ["隐私屏", "终端", "转发"] {
            assert!(note.contains(token));
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn opening_the_monitor_only_enables_input_feedback() {
        use yq_core::protocol::*;
        let closed = controller_features(false, true);
        assert_eq!(
            closed,
            our_features()
                | FEATURE_INPUT_RECEIPT
                | FEATURE_VIRTUAL_DISPLAY_FOLLOW
                | FEATURE_REMOTE_POWER
        );
        assert_eq!(closed & FEATURE_INPUT_ECHO, 0);
        assert_eq!(controller_features(true, true), closed | FEATURE_INPUT_ECHO);
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn file_and_terminal_only_sessions_defer_the_desktop_pipeline() {
        assert!(!needs_desktop_receiver(true, false));
        assert!(!needs_desktop_receiver(false, true));
        assert!(!needs_desktop_receiver(true, true));
        assert!(needs_desktop_receiver(false, false));
    }

    #[test]
    fn disconnect_resets_error_and_orphaned_session_to_idle_immediately() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::default());
        let controlling = Arc::new(Mutex::new(Some("730534867".to_owned())));
        let lan_cache = Arc::new(LanDiscoveryCache::new());
        let host = ControllerHost::new(
            rt.handle().clone(),
            dir.path().to_path_buf(),
            SecretKey::generate(),
            Arc::clone(&state),
            Arc::clone(&controlling),
            lan_cache,
        );

        // Simulate run_controller_task having exited with PasswordRequired error
        // (`FlightResetGuard` already cleared `active` and dropped `cmd_rx`).
        state.update(|s| {
            s.session.phase = "error".to_owned();
            s.session.peer_label = "730 534 867".to_owned();
            s.session.error = "对方需要验证码或访问密码，请填写后再试".to_owned();
            s.session.touch_mode = "direct".to_owned();
            s.session.mac_key_swap = true;
        });

        host.disconnect();

        let snap = state.snapshot();
        assert_eq!(
            snap.session.phase, "idle",
            "disconnect() on error overlay must immediately return session phase to idle"
        );
        assert!(snap.session.error.is_empty());
        assert_eq!(snap.session.touch_mode, "direct");
        assert!(snap.session.mac_key_swap);
        assert!(
            controlling
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_none()
        );
    }
}
