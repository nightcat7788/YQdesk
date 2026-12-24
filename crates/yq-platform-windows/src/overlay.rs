//! Windows native always-on-top layered click-through overlay pill window for
//! controlled-side remote sessions.
//!
//! Driven by the pure state machine in [`yq_core::overlay`]:
//! - Mandatory 3-second full-bar intro (`Intro`) on every session start.
//! - Collapses to a `96×22` semi-transparent (`0.75`) click-through
//!   (`WS_EX_TRANSPARENT`) capsule showing a red live dot and `HH:MM:SS`.
//! - Hovering for 600ms expands to a `42px` tall interactive bar with peer
//!   name, elapsed timer, `隐藏`, and solid-red `断开` button; when anchored
//!   on the right (`OverlayAlign::Right`), `[断开][隐藏]` sit on the LEFT side
//!   to avoid accidental clicks after hovering the mini capsule.
//! - Supports dragging with 40px edge-snapping and per-monitor anchor
//!   persistence (`OverlayEvent::AnchorChanged`), blocks `WM_CLOSE`/`Alt+F4`
//!   while active, and enforces the 1.5s remote-input anti-hide guard.

use std::collections::VecDeque;
use std::mem::size_of;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use tokio::sync::mpsc;
use windows::Win32::Foundation::{
    COLORREF, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
    EndPaint, EnumDisplayMonitors, GetMonitorInfoW, HDC, HGDIOBJ, HMONITOR, InvalidateRect,
    MONITORINFO, PAINTSTRUCT, SRCCOPY, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_F4};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWL_EXSTYLE, GWLP_USERDATA,
    GetCursorPos, GetMessageExtraInfo, GetMessageW, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowLongW, GetWindowRect, HWND_TOPMOST, KillTimer, LWA_ALPHA, MONITORINFOF_PRIMARY, MSG,
    PostMessageW, PostQuitMessage, RegisterClassW, SC_CLOSE, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE,
    SW_SHOWNOACTIVATE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    SetLayeredWindowAttributes, SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW,
    SetWindowLongW, SetWindowPos, ShowWindow, TranslateMessage, WDA_EXCLUDEFROMCAPTURE, WM_APP,
    WM_CAPTURECHANGED, WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ERASEBKGND,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SETTINGCHANGE, WM_SYSCOMMAND,
    WM_SYSKEYDOWN, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{BOOL, PCWSTR, w};
use yq_core::overlay::{
    self, FULL_H, FULL_MAX_W, FULL_MIN_W, HideOutcome, MINI_H, MINI_W, OverlayAnchor, OverlayState,
    OverlayView, Rect, SavedOverlayPos,
};
use yq_core::platform::PlatformError;

use crate::overlay_paint::{
    ButtonKind, OverlayFonts, SurfacePaintParams, apply_pill_region, compute_full_layout,
    measure_text_width, query_window_dpi, render_surface, scale_px,
};

const OVERLAY_CLASS_NAME: PCWSTR = w!("YQdeskOverlayPillClass");
const WM_OVERLAY_COMMAND: u32 = WM_APP + 10;
const TICK_TIMER_ID: usize = 1;
const TICK_INTERVAL_MS: u32 = 120;
const WARNING_DURATION_MS: u64 = 3_000;
const DRAG_THRESHOLD_PX: i32 = 3;

const BLOCKED_INTRO_HIDE_MSG: &str = "连接刚开始 3 秒内不能隐藏提示条";
const BLOCKED_REMOTE_HIDE_MSG: &str = "对方正在操作这台电脑，不能替你隐藏提示条";
const BLOCKED_NO_TRAY_HIDE_MSG: &str = "系统托盘不可用，无法隐藏提示条";
const BLOCKED_SETTING_MSG: &str = "对方正在操作这台电脑，请稍后再关闭提示条";

/// Events emitted from the controlled-side overlay pill back to the desktop app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverlayEvent {
    Disconnect,
    HiddenByUser,
    AnchorChanged(SavedOverlayPos),
}

enum OverlayCommand {
    StartSession { peer_label: String },
    EndSession,
    ShowBar,
    SetShow(bool),
    Shutdown,
}

struct OverlayShared {
    epoch: Instant,
    /// `0` = no remote input recorded; `t + 1` = remote input at `t` ms since `epoch`.
    last_remote_input_ms_plus_one: AtomicU64,
    inner: Mutex<OverlaySharedInner>,
}

struct OverlaySharedInner {
    hwnd: isize,
    closed: bool,
    queue: VecDeque<OverlayCommand>,
}

impl OverlayShared {
    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    fn note_remote_input(&self) {
        let now = self.now_ms();
        self.last_remote_input_ms_plus_one
            .store(now.saturating_add(1), Ordering::Release);
    }

    fn clear_remote_input(&self) {
        self.last_remote_input_ms_plus_one
            .store(0, Ordering::Release);
    }

    fn last_remote_input_ms(&self) -> Option<u64> {
        let raw = self.last_remote_input_ms_plus_one.load(Ordering::Acquire);
        if raw == 0 { None } else { Some(raw - 1) }
    }
}

/// Handle to the dedicated Win32 layered overlay pill window thread.
///
/// Dropping or calling [`shutdown`](Self::shutdown) destroys the window, frees
/// all GDI resources, and joins the background thread cleanly.
pub struct OverlayHandle {
    shared: Arc<OverlayShared>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for OverlayHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let closed = self.shared.inner.lock().map(|s| s.closed).unwrap_or(true);
        f.debug_struct("OverlayHandle")
            .field("closed", &closed)
            .finish()
    }
}

impl OverlayHandle {
    /// Spawns the overlay message-loop thread and creates the hidden layered
    /// pill window.
    pub fn spawn(
        show_setting: bool,
        saved_pos: Option<SavedOverlayPos>,
        tray_available: bool,
        events: mpsc::UnboundedSender<OverlayEvent>,
    ) -> Result<Self, PlatformError> {
        let shared = Arc::new(OverlayShared {
            epoch: Instant::now(),
            last_remote_input_ms_plus_one: AtomicU64::new(0),
            inner: Mutex::new(OverlaySharedInner {
                hwnd: 0,
                closed: false,
                queue: VecDeque::new(),
            }),
        });
        let thread_shared = Arc::clone(&shared);
        let (ready_tx, ready_rx) = std_mpsc::sync_channel::<Result<(), PlatformError>>(1);

        let join = thread::Builder::new()
            .name("yq-overlay".into())
            .spawn(move || {
                overlay_thread_main(
                    show_setting,
                    saved_pos,
                    tray_available,
                    events,
                    thread_shared,
                    ready_tx,
                );
            })
            .map_err(|e| PlatformError::Other(format!("启动悬浮提示条线程失败：{e}")))?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                shared,
                join: Mutex::new(Some(join)),
            }),
            Ok(Err(err)) => {
                let _ = join.join();
                Err(err)
            }
            Err(_) => {
                let _ = join.join();
                Err(PlatformError::Other(
                    "悬浮提示条线程初始化前意外退出".into(),
                ))
            }
        }
    }

    /// Starts (or refreshes) the mandatory 3-second intro bar for a controlled
    /// session with `peer_label`.
    pub fn start_session(&self, peer_label: String) {
        self.shared.clear_remote_input();
        self.enqueue(OverlayCommand::StartSession { peer_label });
    }

    /// Ends the current controlled session and hides the overlay bar.
    pub fn end_session(&self) {
        self.shared.clear_remote_input();
        self.enqueue(OverlayCommand::EndSession);
    }

    /// Records a remote-injected input event for the 1.5s anti-hide guard.
    ///
    /// Lock-free and safe to call on every injected mouse/keyboard event.
    pub fn note_remote_input(&self) {
        self.shared.note_remote_input();
    }

    /// Expands and shows the overlay bar immediately (e.g. from the tray menu).
    pub fn show_bar(&self) {
        self.enqueue(OverlayCommand::ShowBar);
    }

    /// Updates the user's `overlay_show` preference.
    ///
    /// Refuses turning the bar off if remote input occurred within the last
    /// 1.5 seconds (`yq_core::overlay::REMOTE_INPUT_GUARD_MS`).
    pub fn set_overlay_show(&self, show: bool) -> Result<(), String> {
        if !show
            && overlay::is_remote_input_active(
                self.shared.now_ms(),
                self.shared.last_remote_input_ms(),
            )
        {
            return Err(BLOCKED_SETTING_MSG.to_owned());
        }
        self.enqueue(OverlayCommand::SetShow(show));
        Ok(())
    }

    /// Destroys the overlay window and joins the background thread. Idempotent.
    pub fn shutdown(&self) {
        let hwnd_raw = {
            let mut guard = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.closed {
                guard.closed = true;
                guard.queue.push_back(OverlayCommand::Shutdown);
            }
            guard.hwnd
        };
        if hwnd_raw != 0 {
            // SAFETY: waking our own Win32 message loop with a private `WM_APP` message.
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(hwnd_raw as *mut _)),
                    WM_OVERLAY_COMMAND,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        }

        let join = {
            let mut slot = self.join.lock().unwrap_or_else(|e| e.into_inner());
            slot.take()
        };
        if let Some(handle) = join
            && thread::current().id() != handle.thread().id()
        {
            let _ = handle.join();
        }
    }

    fn enqueue(&self, cmd: OverlayCommand) {
        let hwnd_raw = {
            let mut guard = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.closed {
                return;
            }
            guard.queue.push_back(cmd);
            guard.hwnd
        };
        if hwnd_raw != 0 {
            // SAFETY: waking our own Win32 message loop with a private `WM_APP` message.
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(hwnd_raw as *mut _)),
                    WM_OVERLAY_COMMAND,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        }
    }
}

impl Drop for OverlayHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[derive(Clone, Copy, Debug)]
struct DragState {
    start_cursor_x: i32,
    start_cursor_y: i32,
    start_win_x: i32,
    start_win_y: i32,
    moved: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MeasuredWidthCache {
    peer_label: String,
    warning_text: Option<&'static str>,
    dpi: u32,
    full_width: i32,
}

struct OverlayWindowCtx {
    shared: Arc<OverlayShared>,
    events: mpsc::UnboundedSender<OverlayEvent>,
    tray_available: bool,
    show_setting: bool,
    session_active: bool,
    peer_label: String,
    session_started_ms: u64,
    state: OverlayState,
    saved_pos: Option<SavedOverlayPos>,
    anchor: OverlayAnchor,
    work_area: Rect,
    current_bounds: Rect,
    applied_view: Option<OverlayView>,
    applied_rgn_size: (i32, i32),
    last_rendered_sec: u64,
    warning_text: Option<&'static str>,
    warning_since_ms: Option<u64>,
    hover_btn: Option<ButtonKind>,
    pressed_btn: Option<ButtonKind>,
    drag: Option<DragState>,
    timer_running: bool,
    window_destroyed: bool,
    dpi: u32,
    fonts: OverlayFonts,
    width_cache: Option<MeasuredWidthCache>,
}

impl OverlayWindowCtx {
    fn status_text(&self, now_ms: u64) -> String {
        if let Some(warn) = self.warning_text {
            return warn.to_owned();
        }
        let elapsed = now_ms.saturating_sub(self.session_started_ms);
        let hms = overlay::format_elapsed_hms(elapsed);
        let peer = if self.peer_label.trim().is_empty() {
            "远端设备"
        } else {
            self.peer_label.trim()
        };
        format!("{peer} 正在远程控制本机 · {hms}")
    }

    fn mini_text(&self, now_ms: u64) -> String {
        let elapsed = now_ms.saturating_sub(self.session_started_ms);
        overlay::format_elapsed_hms(elapsed)
    }

    fn measure_full_width(&mut self, hwnd: HWND) -> i32 {
        if let Some(cached) = &self.width_cache
            && cached.peer_label == self.peer_label
            && cached.warning_text == self.warning_text
            && cached.dpi == self.dpi
        {
            return cached.full_width;
        }
        // Measure using a stable "88:88:88" timer placeholder so the pill width
        // does not jitter as digits change each second.
        let sample = if let Some(warn) = self.warning_text {
            warn.to_owned()
        } else {
            let peer = if self.peer_label.trim().is_empty() {
                "远端设备"
            } else {
                self.peer_label.trim()
            };
            format!("{peer} 正在远程控制本机 · 88:88:88")
        };

        let text_px = measure_text_width(hwnd, self.fonts.ui, &sample, self.dpi);
        // Dot + left/right padding + gaps + [隐藏](52) + [断开](56) = 172px chrome at 96 DPI.
        let chrome = scale_px(172, self.dpi);
        let min_w = scale_px(FULL_MIN_W, self.dpi);
        let max_w = scale_px(FULL_MAX_W, self.dpi);
        let full_width = text_px.saturating_add(chrome).clamp(min_w, max_w);
        self.width_cache = Some(MeasuredWidthCache {
            peer_label: self.peer_label.clone(),
            warning_text: self.warning_text,
            dpi: self.dpi,
            full_width,
        });
        full_width
    }

    fn apply_dpi(&mut self, new_dpi: u32) -> bool {
        let new_dpi = if new_dpi == 0 {
            crate::overlay_paint::BASE_DPI
        } else {
            new_dpi
        };
        if new_dpi == self.dpi {
            return false;
        }
        self.dpi = new_dpi;
        self.fonts.destroy();
        self.fonts = OverlayFonts::create(new_dpi);
        self.width_cache = None;
        true
    }

    fn refresh_monitors(&mut self, hwnd: HWND) {
        let (monitors, primary) = enumerate_monitors();
        if monitors.contains(&self.work_area) {
            let current = SavedOverlayPos::from_anchor(self.anchor, self.work_area);
            self.anchor = overlay::restore_anchor(Some(current), &monitors, primary);
        } else {
            let candidate = self.saved_pos.filter(|s| monitors.contains(&s.display));
            self.work_area = candidate.map_or(primary, |s| s.display);
            self.anchor = overlay::restore_anchor(candidate, &monitors, primary);
        }
        let dpi = query_window_dpi(hwnd);
        self.apply_dpi(dpi);
    }

    fn on_dpi_changed(&mut self, hwnd: HWND, new_dpi: u32) {
        let dpi = if new_dpi == 0 {
            query_window_dpi(hwnd)
        } else {
            new_dpi
        };
        self.apply_dpi(dpi);
        if self.session_active {
            self.sync_window(hwnd, true);
        }
    }

    fn start_timer(&mut self, hwnd: HWND) {
        if !self.timer_running {
            // SAFETY: installs a periodic timer on our own window.
            let id = unsafe { SetTimer(Some(hwnd), TICK_TIMER_ID, TICK_INTERVAL_MS, None) };
            self.timer_running = id != 0;
        }
    }

    fn stop_timer(&mut self, hwnd: HWND) {
        if self.timer_running {
            // SAFETY: stops our timer on our own window.
            let _ = unsafe { KillTimer(Some(hwnd), TICK_TIMER_ID) };
            self.timer_running = false;
        }
    }

    fn sync_window(&mut self, hwnd: HWND, force_repaint: bool) {
        if !self.session_active {
            if self.applied_view.is_some_and(|v| v.visible) {
                // SAFETY: hiding our own overlay window.
                let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
            }
            self.applied_view = Some(OverlayView {
                visible: false,
                expanded: false,
                opacity: 0.0,
                click_through: true,
            });
            return;
        }

        let now_ms = self.shared.now_ms();
        let v = overlay::view(self.state);
        let prev = self.applied_view;

        if !v.visible {
            if prev.is_none_or(|p| p.visible) {
                // SAFETY: hiding our own overlay window.
                let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
            }
            self.applied_view = Some(v);
            return;
        }

        let (target_w, target_h) = if v.expanded {
            (self.measure_full_width(hwnd), scale_px(FULL_H, self.dpi))
        } else {
            (scale_px(MINI_W, self.dpi), scale_px(MINI_H, self.dpi))
        };

        // Keep window at its dragged position while dragging; otherwise compute
        // from anchor.
        let target_bounds = if self.drag.is_some() {
            Rect {
                x: self.current_bounds.x,
                y: self.current_bounds.y,
                width: target_w,
                height: target_h,
            }
        } else {
            overlay::bounds_for(self.anchor, self.work_area, target_w, target_h)
        };

        let bounds_changed = target_bounds != self.current_bounds;
        let was_visible = prev.is_some_and(|p| p.visible);
        let click_through_changed = prev.is_none_or(|p| p.click_through != v.click_through);

        // Toggle WS_EX_TRANSPARENT whenever click_through changes.
        if click_through_changed {
            // SAFETY: updating extended style on our own window.
            unsafe {
                let mut ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
                if v.click_through {
                    ex |= WS_EX_TRANSPARENT.0 as i32;
                } else {
                    ex &= !(WS_EX_TRANSPARENT.0 as i32);
                }
                SetWindowLongW(hwnd, GWL_EXSTYLE, ex);
            }
        }

        // Update layered opacity whenever opacity changes.
        let alpha = (v.opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
        let prev_alpha = prev.map(|p| (p.opacity.clamp(0.0, 1.0) * 255.0).round() as u8);
        if prev_alpha != Some(alpha) {
            // SAFETY: setting per-window alpha on our WS_EX_LAYERED window.
            let _ = unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA) };
        }

        // Update window position/size and rounded stadium clipping region.
        if bounds_changed || !was_visible || click_through_changed {
            self.current_bounds = target_bounds;
            let mut flags = SWP_NOACTIVATE;
            if click_through_changed {
                flags |= SWP_FRAMECHANGED;
            }
            // SAFETY: positioning our topmost non-activating window.
            let _ = unsafe {
                SetWindowPos(
                    hwnd,
                    Some(HWND_TOPMOST),
                    target_bounds.x,
                    target_bounds.y,
                    target_bounds.width,
                    target_bounds.height,
                    flags,
                )
            };
        }

        if self.applied_rgn_size != (target_bounds.width, target_bounds.height) {
            apply_pill_region(hwnd, target_bounds.width, target_bounds.height);
            self.applied_rgn_size = (target_bounds.width, target_bounds.height);
        }

        if !was_visible {
            // SAFETY: showing window without stealing focus.
            let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
        }

        let elapsed_sec = now_ms.saturating_sub(self.session_started_ms) / 1_000;
        let need_repaint = force_repaint
            || bounds_changed
            || prev != Some(v)
            || elapsed_sec != self.last_rendered_sec;

        self.applied_view = Some(v);
        if need_repaint {
            self.last_rendered_sec = elapsed_sec;
            // SAFETY: requesting a repaint of our own client area.
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
        }
    }

    fn drain_commands(&mut self, hwnd: HWND) -> bool {
        let commands: Vec<OverlayCommand> = {
            let mut guard = self.shared.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.queue.drain(..).collect()
        };
        for cmd in commands {
            let now_ms = self.shared.now_ms();
            match cmd {
                OverlayCommand::StartSession { peer_label } => {
                    self.session_active = true;
                    self.peer_label = peer_label;
                    self.session_started_ms = now_ms;
                    self.warning_text = None;
                    self.warning_since_ms = None;
                    self.hover_btn = None;
                    self.pressed_btn = None;
                    self.drag = None;
                    self.refresh_monitors(hwnd);
                    self.state = overlay::on_new_session(self.state, now_ms);
                    self.start_timer(hwnd);
                    self.sync_window(hwnd, true);
                }
                OverlayCommand::EndSession => {
                    self.session_active = false;
                    self.warning_text = None;
                    self.warning_since_ms = None;
                    self.hover_btn = None;
                    self.pressed_btn = None;
                    if self.drag.take().is_some() {
                        // SAFETY: release capture if a drag was active when session ended.
                        let _ = unsafe { ReleaseCapture() };
                    }
                    self.stop_timer(hwnd);
                    self.sync_window(hwnd, false);
                }
                OverlayCommand::ShowBar => {
                    if self.session_active {
                        self.refresh_monitors(hwnd);
                        self.state = overlay::show(self.state, now_ms);
                        self.sync_window(hwnd, true);
                    }
                }
                OverlayCommand::SetShow(show) => {
                    self.show_setting = show;
                    self.state = overlay::apply_setting(self.state, show);
                    if self.session_active {
                        self.sync_window(hwnd, true);
                    }
                }
                OverlayCommand::Shutdown => {
                    self.session_active = false;
                    self.stop_timer(hwnd);
                    return true;
                }
            }
        }
        false
    }

    fn on_timer(&mut self, hwnd: HWND) {
        if !self.session_active {
            self.stop_timer(hwnd);
            self.sync_window(hwnd, false);
            return;
        }

        let now_ms = self.shared.now_ms();
        let mut warning_cleared = false;
        if let Some(since) = self.warning_since_ms
            && now_ms.saturating_sub(since) >= WARNING_DURATION_MS
        {
            self.warning_text = None;
            self.warning_since_ms = None;
            warning_cleared = true;
        }

        let inside = if self.drag.is_some() {
            true
        } else {
            let mut pt = POINT::default();
            // SAFETY: querying global cursor position.
            if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                self.current_bounds.contains_point(pt.x, pt.y)
            } else {
                false
            }
        };

        let prev_state = self.state;
        self.state = overlay::tick(self.state, now_ms, inside);

        let expanded = overlay::view(self.state).expanded;
        let mut hover_cleared = false;
        if (!expanded || !inside) && self.hover_btn.is_some() {
            self.hover_btn = None;
            hover_cleared = true;
        }
        if !expanded {
            self.pressed_btn = None;
        }

        let changed = self.state != prev_state || warning_cleared || hover_cleared;
        self.sync_window(hwnd, changed);
    }

    fn on_lbutton_down(&mut self, hwnd: HWND, lx: i32, ly: i32) {
        if !self.session_active || !overlay::view(self.state).expanded {
            return;
        }
        let align = overlay::expand_align(self.anchor, self.work_area);
        let layout = compute_full_layout(
            self.current_bounds.width,
            self.current_bounds.height,
            align,
            self.dpi,
        );

        if layout.disconnect_rect.contains_point(lx, ly) {
            self.pressed_btn = Some(ButtonKind::Disconnect);
            // SAFETY: capturing mouse on our own window for button click tracking.
            unsafe {
                SetCapture(hwnd);
            }
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            return;
        }
        if layout.hide_rect.contains_point(lx, ly) {
            self.pressed_btn = Some(ButtonKind::Hide);
            // SAFETY: capturing mouse on our own window for button click tracking.
            unsafe {
                SetCapture(hwnd);
            }
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            return;
        }

        // Start dragging the overlay bar.
        let mut cursor = POINT::default();
        // SAFETY: querying current screen cursor position.
        if unsafe { GetCursorPos(&mut cursor) }.is_ok() {
            self.drag = Some(DragState {
                start_cursor_x: cursor.x,
                start_cursor_y: cursor.y,
                start_win_x: self.current_bounds.x,
                start_win_y: self.current_bounds.y,
                moved: false,
            });
            // SAFETY: capturing mouse during drag.
            unsafe {
                SetCapture(hwnd);
            }
        }
    }

    fn on_mouse_move(&mut self, hwnd: HWND, lx: i32, ly: i32) {
        if let Some(drag) = self.drag.as_mut() {
            let mut cursor = POINT::default();
            // SAFETY: querying global cursor position while dragging.
            if unsafe { GetCursorPos(&mut cursor) }.is_ok() {
                let dx = cursor.x.saturating_sub(drag.start_cursor_x);
                let dy = cursor.y.saturating_sub(drag.start_cursor_y);
                let threshold = scale_px(DRAG_THRESHOLD_PX, self.dpi).max(1);
                if dx.abs() >= threshold || dy.abs() >= threshold {
                    drag.moved = true;
                }
                let nx = drag.start_win_x.saturating_add(dx);
                let ny = drag.start_win_y.saturating_add(dy);
                if nx != self.current_bounds.x || ny != self.current_bounds.y {
                    self.current_bounds.x = nx;
                    self.current_bounds.y = ny;
                    // SAFETY: moving our own window during drag.
                    let _ = unsafe {
                        SetWindowPos(
                            hwnd,
                            None,
                            nx,
                            ny,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        )
                    };
                }
            }
            return;
        }

        if !self.session_active || !overlay::view(self.state).expanded {
            return;
        }

        let align = overlay::expand_align(self.anchor, self.work_area);
        let layout = compute_full_layout(
            self.current_bounds.width,
            self.current_bounds.height,
            align,
            self.dpi,
        );
        let next_hover = if layout.disconnect_rect.contains_point(lx, ly) {
            Some(ButtonKind::Disconnect)
        } else if layout.hide_rect.contains_point(lx, ly) {
            Some(ButtonKind::Hide)
        } else {
            None
        };

        if next_hover != self.hover_btn {
            self.hover_btn = next_hover;
            // SAFETY: repainting hover highlight.
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
        }
    }

    fn on_lbutton_up(&mut self, hwnd: HWND, lx: i32, ly: i32) {
        if let Some(drag) = self.drag.take() {
            // SAFETY: releasing mouse capture acquired on button down.
            let _ = unsafe { ReleaseCapture() };

            let mut win_rc = RECT::default();
            // SAFETY: reading final window bounds after drag.
            if unsafe { GetWindowRect(hwnd, &mut win_rc) }.is_ok() {
                let bounds = Rect {
                    x: win_rc.left,
                    y: win_rc.top,
                    width: win_rc.right.saturating_sub(win_rc.left),
                    height: win_rc.bottom.saturating_sub(win_rc.top),
                };
                let (monitors, primary) = enumerate_monitors();
                let target_work = pick_monitor_for_rect(bounds, &monitors, primary);
                let new_anchor = overlay::anchor_from_bounds(bounds, target_work, true);
                self.work_area = target_work;
                self.anchor = new_anchor;
                let dpi = query_window_dpi(hwnd);
                self.apply_dpi(dpi);
                self.sync_window(hwnd, true);

                if drag.moved {
                    let saved = SavedOverlayPos::from_anchor(self.anchor, self.work_area);
                    self.saved_pos = Some(saved);
                    let _ = self.events.send(OverlayEvent::AnchorChanged(saved));
                }
            }
            return;
        }

        if let Some(btn) = self.pressed_btn.take() {
            // SAFETY: releasing mouse capture acquired on button down.
            let _ = unsafe { ReleaseCapture() };
            let align = overlay::expand_align(self.anchor, self.work_area);
            let layout = compute_full_layout(
                self.current_bounds.width,
                self.current_bounds.height,
                align,
                self.dpi,
            );
            let still_inside = match btn {
                ButtonKind::Disconnect => layout.disconnect_rect.contains_point(lx, ly),
                ButtonKind::Hide => layout.hide_rect.contains_point(lx, ly),
            };
            if still_inside {
                match btn {
                    ButtonKind::Disconnect => {
                        let _ = self.events.send(OverlayEvent::Disconnect);
                    }
                    ButtonKind::Hide => {
                        self.handle_hide_click(hwnd);
                    }
                }
            } else {
                // SAFETY: clearing pressed state visuals.
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            }
        }
    }

    fn handle_hide_click(&mut self, hwnd: HWND) {
        let now_ms = self.shared.now_ms();
        let last_input = self.shared.last_remote_input_ms();
        let (next, outcome) =
            overlay::try_hide(self.state, now_ms, last_input, self.tray_available);
        self.state = next;
        match outcome {
            HideOutcome::Hidden => {
                self.warning_text = None;
                self.warning_since_ms = None;
                self.sync_window(hwnd, true);
                let _ = self.events.send(OverlayEvent::HiddenByUser);
            }
            HideOutcome::BlockedIntro => {
                self.warning_text = Some(BLOCKED_INTRO_HIDE_MSG);
                self.warning_since_ms = Some(now_ms);
                self.sync_window(hwnd, true);
            }
            HideOutcome::BlockedRemoteActive => {
                self.warning_text = Some(BLOCKED_REMOTE_HIDE_MSG);
                self.warning_since_ms = Some(now_ms);
                self.sync_window(hwnd, true);
            }
            HideOutcome::BlockedNoTray => {
                self.warning_text = Some(BLOCKED_NO_TRAY_HIDE_MSG);
                self.warning_since_ms = Some(now_ms);
                self.sync_window(hwnd, true);
            }
        }
    }

    fn paint(&self, hwnd: HWND) {
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: paired `BeginPaint`/`EndPaint` with double-buffered memory DC
        // where every created GDI object is restored and deleted before returning.
        unsafe {
            let hdc = BeginPaint(hwnd, &mut ps);
            if hdc.is_invalid() {
                return;
            }
            let w = self.current_bounds.width.max(1);
            let h = self.current_bounds.height.max(1);

            let mem_dc = CreateCompatibleDC(Some(hdc));
            let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
            if mem_dc.is_invalid() || mem_bmp.is_invalid() {
                if !mem_bmp.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(mem_bmp.0));
                }
                if !mem_dc.is_invalid() {
                    let _ = DeleteDC(mem_dc);
                }
                let _ = EndPaint(hwnd, &ps);
                return;
            }

            let old_bmp = SelectObject(mem_dc, HGDIOBJ(mem_bmp.0));
            let now_ms = self.shared.now_ms();
            let expanded = overlay::view(self.state).expanded;
            let text = if expanded {
                self.status_text(now_ms)
            } else {
                self.mini_text(now_ms)
            };
            let params = SurfacePaintParams {
                w,
                h,
                dpi: self.dpi,
                expanded,
                align: overlay::expand_align(self.anchor, self.work_area),
                has_warning: self.warning_text.is_some(),
                tray_available: self.tray_available,
                hover_btn: self.hover_btn,
                pressed_btn: self.pressed_btn,
                text: &text,
                fonts: &self.fonts,
            };
            render_surface(mem_dc, &params);
            let _ = BitBlt(hdc, 0, 0, w, h, Some(mem_dc), 0, 0, SRCCOPY);
            SelectObject(mem_dc, old_bmp);
            let _ = DeleteObject(HGDIOBJ(mem_bmp.0));
            let _ = DeleteDC(mem_dc);
            let _ = EndPaint(hwnd, &ps);
        }
    }
}

fn overlay_thread_main(
    show_setting: bool,
    saved_pos: Option<SavedOverlayPos>,
    tray_available: bool,
    events: mpsc::UnboundedSender<OverlayEvent>,
    shared: Arc<OverlayShared>,
    ready_tx: std_mpsc::SyncSender<Result<(), PlatformError>>,
) {
    let hwnd = match create_overlay_window() {
        Ok(hwnd) => hwnd,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    let (monitors, primary) = enumerate_monitors();
    let anchor = overlay::restore_anchor(saved_pos, &monitors, primary);
    let work_area = saved_pos
        .map(|s| s.display)
        .filter(|d| monitors.contains(d))
        .unwrap_or(primary);

    let now_ms = shared.now_ms();
    let dpi = query_window_dpi(hwnd);
    let fonts = OverlayFonts::create(dpi);

    let ctx = Box::new(OverlayWindowCtx {
        shared: Arc::clone(&shared),
        events,
        tray_available,
        show_setting,
        session_active: false,
        peer_label: String::new(),
        session_started_ms: now_ms,
        state: overlay::initial_state(now_ms, show_setting, false),
        saved_pos,
        anchor,
        work_area,
        current_bounds: overlay::bounds_for(
            anchor,
            work_area,
            scale_px(MINI_W, dpi),
            scale_px(MINI_H, dpi),
        ),
        applied_view: None,
        applied_rgn_size: (0, 0),
        last_rendered_sec: u64::MAX,
        warning_text: None,
        warning_since_ms: None,
        hover_btn: None,
        pressed_btn: None,
        drag: None,
        timer_running: false,
        window_destroyed: false,
        dpi,
        fonts,
        width_cache: None,
    });

    let ctx_ptr = Box::into_raw(ctx);
    // SAFETY: `hwnd` was created on this thread and `ctx_ptr` outlives the loop.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr as isize);
    }

    {
        let mut guard = shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.hwnd = hwnd.0 as isize;
    }

    let _ = ready_tx.send(Ok(()));

    // Drain any commands that arrived before entering the message loop.
    // SAFETY: `ctx_ptr` is uniquely accessed on this thread; borrow ends before `DestroyWindow`.
    let should_destroy = unsafe { (*ctx_ptr).drain_commands(hwnd) };
    if should_destroy {
        let _ = unsafe { DestroyWindow(hwnd) };
    }

    // SAFETY: standard Win32 message loop; `.0 > 0` exits cleanly on WM_QUIT (0)
    // and on error (-1).
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    {
        let mut guard = shared.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.hwnd = 0;
        guard.closed = true;
    }

    // SAFETY: message loop has exited; clean up timer, window (if still alive),
    // and all GDI font handles before dropping `ctx`.
    unsafe {
        let mut ctx = Box::from_raw(ctx_ptr);
        ctx.stop_timer(hwnd);
        if !ctx.window_destroyed {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
        ctx.fonts.destroy();
    }
}

fn create_overlay_window() -> Result<HWND, PlatformError> {
    // SAFETY: `GetModuleHandleW(None)` returns the current executable's HMODULE.
    let hinstance = unsafe {
        GetModuleHandleW(None)
            .map_err(|e| PlatformError::Other(format!("GetModuleHandleW 失败：{e}")))?
    };

    let wc = WNDCLASSW {
        lpfnWndProc: Some(overlay_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: OVERLAY_CLASS_NAME,
        ..Default::default()
    };

    // SAFETY: registering our static window class once per process.
    let atom = unsafe { RegisterClassW(&wc) };
    if atom == 0 {
        // SAFETY: reading last error immediately after failure.
        let err = unsafe { GetLastError() };
        if err != ERROR_CLASS_ALREADY_EXISTS {
            return Err(PlatformError::Other(format!(
                "RegisterClassW(overlay) 失败：{err:?}"
            )));
        }
    }

    let ex_style =
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT;

    // SAFETY: creates a hidden topmost layered non-activating popup window.
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            OVERLAY_CLASS_NAME,
            w!("YQdesk 远程控制提示"),
            WS_POPUP,
            0,
            0,
            MINI_W,
            MINI_H,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
        .map_err(|e| PlatformError::Other(format!("CreateWindowExW(overlay) 失败：{e}")))?
    };

    // SAFETY: initialize layered alpha attribute immediately so the window is ready.
    let _ = unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA) };

    // Exclude the controlled-side anti-scam bar from desktop capture so the
    // remote controller never sees (or confuses) the local overlay bar.
    // Best effort: older Windows builds without WDA_EXCLUDEFROMCAPTURE log a warning.
    // SAFETY: `hwnd` is a valid top-level window owned by this thread.
    if let Err(err) = unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) } {
        tracing::warn!(error = %err, "SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE) failed");
    }

    Ok(hwnd)
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: `GWLP_USERDATA` holds our thread-owned `*mut OverlayWindowCtx`
    // while the window is alive.
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut OverlayWindowCtx;
    if !ptr.is_null() {
        // Only borrow `ctx` inside message arms that actually access it, so
        // synchronous nested messages (e.g., WM_WINDOWPOSCHANGED from
        // SetWindowPos or WM_DESTROY from DestroyWindow) never alias `&mut`.
        match msg {
            WM_OVERLAY_COMMAND => {
                let should_destroy = unsafe { &mut *ptr }.drain_commands(hwnd);
                if should_destroy {
                    let _ = unsafe { DestroyWindow(hwnd) };
                }
                return LRESULT(0);
            }
            WM_TIMER => {
                if wparam.0 == TICK_TIMER_ID {
                    unsafe { &mut *ptr }.on_timer(hwnd);
                }
                return LRESULT(0);
            }
            WM_ERASEBKGND => {
                return LRESULT(1);
            }
            WM_PAINT => {
                unsafe { &mut *ptr }.paint(hwnd);
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                // Ignore remote-injected mouse events so a controller cannot
                // click or drag the host's anti-scam bar.
                if crate::input::is_injected(unsafe { GetMessageExtraInfo() }.0 as usize) {
                    return LRESULT(0);
                }
                let (lx, ly) = unpack_lparam_xy(lparam);
                unsafe { &mut *ptr }.on_lbutton_down(hwnd, lx, ly);
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                if crate::input::is_injected(unsafe { GetMessageExtraInfo() }.0 as usize) {
                    return LRESULT(0);
                }
                let (lx, ly) = unpack_lparam_xy(lparam);
                unsafe { &mut *ptr }.on_mouse_move(hwnd, lx, ly);
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                if crate::input::is_injected(unsafe { GetMessageExtraInfo() }.0 as usize) {
                    return LRESULT(0);
                }
                let (lx, ly) = unpack_lparam_xy(lparam);
                unsafe { &mut *ptr }.on_lbutton_up(hwnd, lx, ly);
                return LRESULT(0);
            }
            WM_CAPTURECHANGED => {
                let ctx = unsafe { &mut *ptr };
                ctx.drag = None;
                if ctx.pressed_btn.take().is_some() {
                    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                }
                return LRESULT(0);
            }
            WM_DPICHANGED => {
                let new_dpi = (wparam.0 & 0xFFFF) as u32;
                unsafe { &mut *ptr }.on_dpi_changed(hwnd, new_dpi);
                return LRESULT(0);
            }
            WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
                let ctx = unsafe { &mut *ptr };
                if ctx.drag.is_none() {
                    ctx.refresh_monitors(hwnd);
                    if ctx.session_active {
                        ctx.sync_window(hwnd, true);
                    }
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                let active = unsafe { &*ptr }.session_active;
                if active {
                    // Block user/remote Alt+F4 or WM_CLOSE while a controlled
                    // session is active.
                    return LRESULT(0);
                }
                // Even when idle, hide rather than destroying the shared handle.
                let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
                return LRESULT(0);
            }
            WM_SYSCOMMAND => {
                if unsafe { &*ptr }.session_active && (wparam.0 & 0xFFF0) == SC_CLOSE as usize {
                    return LRESULT(0);
                }
            }
            WM_SYSKEYDOWN => {
                if unsafe { &*ptr }.session_active && wparam.0 == VK_F4.0 as usize {
                    return LRESULT(0);
                }
            }
            WM_DESTROY => {
                let ctx = unsafe { &mut *ptr };
                ctx.stop_timer(hwnd);
                ctx.window_destroyed = true;
                // SAFETY: detach pointer before posting quit.
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    PostQuitMessage(0);
                }
                return LRESULT(0);
            }
            _ => {}
        }
    }

    // SAFETY: forward unhandled messages to the default window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn unpack_lparam_xy(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

struct MonitorCollector {
    monitors: Vec<Rect>,
    primary: Option<Rect>,
}

unsafe extern "system" fn enum_monitors_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let collector = unsafe { &mut *(data.0 as *mut MonitorCollector) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmonitor, &mut info) }.as_bool() {
        let rc = info.rcWork;
        let work = Rect {
            x: rc.left,
            y: rc.top,
            width: rc.right.saturating_sub(rc.left),
            height: rc.bottom.saturating_sub(rc.top),
        };
        if (info.dwFlags & MONITORINFOF_PRIMARY) != 0 {
            collector.primary = Some(work);
        }
        collector.monitors.push(work);
    }
    BOOL(1)
}

fn enumerate_monitors() -> (Vec<Rect>, Rect) {
    let mut collector = MonitorCollector {
        monitors: Vec::new(),
        primary: None,
    };
    // SAFETY: `collector` lives for the entire synchronous `EnumDisplayMonitors` call.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitors_proc),
            LPARAM((&mut collector as *mut MonitorCollector) as isize),
        );
    }
    if collector.monitors.is_empty() {
        // SAFETY: fallback to primary screen dimensions if monitor enumeration fails.
        let (w, h) = unsafe {
            (
                GetSystemMetrics(SM_CXSCREEN).max(640),
                GetSystemMetrics(SM_CYSCREEN).max(480),
            )
        };
        let fallback = Rect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        };
        return (vec![fallback], fallback);
    }
    let primary = collector.primary.unwrap_or(collector.monitors[0]);
    (collector.monitors, primary)
}

/// Picks the monitor work area containing the center of `bounds`, or the
/// nearest monitor by squared center distance if dragged outside all monitors.
fn pick_monitor_for_rect(bounds: Rect, monitors: &[Rect], fallback: Rect) -> Rect {
    let cx = bounds.x.saturating_add(bounds.width / 2);
    let cy = bounds.y.saturating_add(bounds.height / 2);
    if let Some(&m) = monitors.iter().find(|m| m.contains_point(cx, cy)) {
        return m;
    }
    monitors
        .iter()
        .copied()
        .min_by_key(|m| {
            let clamped_x = cx.clamp(m.x, m.right());
            let clamped_y = cy.clamp(m.y, m.bottom());
            let dx = i64::from(cx - clamped_x);
            let dy = i64::from(cy - clamped_y);
            dx * dx + dy * dy
        })
        .unwrap_or(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay_paint::BASE_DPI;
    use yq_core::overlay::OverlayAlign;

    #[test]
    fn right_align_places_buttons_on_left_and_text_on_right() {
        let layout = compute_full_layout(420, FULL_H, OverlayAlign::Right, BASE_DPI);
        assert!(
            layout.disconnect_rect.right() < layout.hide_rect.x,
            "disconnect should sit left of hide"
        );
        assert!(
            layout.hide_rect.right() < layout.dot_rect.x,
            "buttons should sit left of live dot"
        );
        assert!(
            layout.dot_rect.right() < layout.text_rect.x,
            "live dot should sit left of status text"
        );
        assert!(layout.text_rect.width > 100);
    }

    #[test]
    fn left_and_center_align_place_buttons_on_right() {
        for align in [OverlayAlign::Left, OverlayAlign::Center] {
            let layout = compute_full_layout(420, FULL_H, align, BASE_DPI);
            assert!(layout.dot_rect.right() < layout.text_rect.x);
            assert!(layout.text_rect.right() < layout.hide_rect.x);
            assert!(layout.hide_rect.right() < layout.disconnect_rect.x);
            assert!(layout.disconnect_rect.right() < 420);
        }
    }

    #[test]
    fn dpi_scaling_scales_layout_proportionally() {
        let h_150 = scale_px(FULL_H, 144);
        assert_eq!(h_150, 63);
        let l1 = compute_full_layout(420, FULL_H, OverlayAlign::Left, 96);
        let l2 = compute_full_layout(scale_px(420, 144), h_150, OverlayAlign::Left, 144);
        assert!(l2.disconnect_rect.width > l1.disconnect_rect.width);
        assert!(l2.hide_rect.width > l1.hide_rect.width);
        assert!(l2.disconnect_rect.height > l1.disconnect_rect.height);
        assert!(l2.disconnect_rect.right() < scale_px(420, 144));
    }

    #[test]
    fn pick_monitor_selects_containing_or_nearest_monitor() {
        let m1 = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };
        let m2 = Rect {
            x: 1920,
            y: 0,
            width: 2560,
            height: 1400,
        };
        let monitors = [m1, m2];

        let on_second = Rect {
            x: 2200,
            y: 10,
            width: 300,
            height: 42,
        };
        assert_eq!(pick_monitor_for_rect(on_second, &monitors, m1), m2);

        let slightly_above_first = Rect {
            x: 400,
            y: -30,
            width: 300,
            height: 42,
        };
        assert_eq!(
            pick_monitor_for_rect(slightly_above_first, &monitors, m2),
            m1
        );
    }

    #[test]
    fn overlay_handle_spawn_guard_and_clean_shutdown() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let handle = OverlayHandle::spawn(true, None, true, tx).expect("spawn overlay");

        // Turning off when no remote input occurred succeeds.
        handle
            .set_overlay_show(false)
            .expect("allow toggle off when idle");
        handle.set_overlay_show(true).expect("allow toggle on");

        // Recording remote input blocks turning off within 1.5s.
        handle.note_remote_input();
        let blocked = handle.set_overlay_show(false);
        assert!(
            blocked.is_err(),
            "remote input must block disabling overlay"
        );

        // Ending the session clears the remote-input guard.
        handle.end_session();
        handle
            .set_overlay_show(false)
            .expect("end_session clears remote input guard");

        // Idempotent shutdown + drop.
        handle.shutdown();
        handle.shutdown();
    }
}
