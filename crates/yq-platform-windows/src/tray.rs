//! Windows native system tray icon, popup menu, live-dot status badge, and
//! balloon notifications (`Shell_NotifyIconW`).
//!
//! Spawns a dedicated Win32 message-loop thread with a hidden message window
//! (`WM_APP + 1` callback). All GDI/Icon/Menu/Window/Tray resources are
//! created and destroyed on that thread, and [`TrayHandle::shutdown`] /
//! [`Drop`] cleanly tears down the tray icon and joins the thread.

use std::collections::VecDeque;
use std::mem::size_of;
use std::ptr;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use tokio::sync::mpsc;
use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS,
    DeleteObject, HBITMAP, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, EndMenu, GWLP_USERDATA, GetCursorPos,
    GetMessageW, GetSystemMetrics, GetWindowLongPtrW, HICON, ICONINFO, MF_CHECKED, MF_GRAYED,
    MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SM_CXSMICON, SetForegroundWindow, SetWindowLongPtrW, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_APP,
    WM_DESTROY, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_EX_TOOLWINDOW, WS_OVERLAPPED,
};
use windows::core::{PCWSTR, w};
use yq_core::platform::PlatformError;

const TRAY_CLASS_NAME: PCWSTR = w!("YQdeskTrayWindowClass");
const TRAY_ICON_ID: u32 = 1;
const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
const WM_TRAY_COMMAND: u32 = WM_APP + 2;

const CMD_SHOW_MAIN: usize = 1001;
const CMD_COPY_DEVICE_ID: usize = 1002;
const CMD_TOGGLE_ALLOW_REMOTE: usize = 1003;
const CMD_SHOW_OVERLAY: usize = 1004;
const CMD_DISCONNECT_ALL: usize = 1005;
const CMD_QUIT: usize = 1006;

fn tray_icon_size() -> usize {
    // SAFETY: querying standard small-icon system metric.
    let metric = unsafe { GetSystemMetrics(SM_CXSMICON) };
    metric.clamp(16, 64) as usize
}

/// User actions emitted from the system tray icon and its context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    ShowMainWindow,
    CopyDeviceId,
    ToggleAllowRemote,
    ShowOverlay,
    DisconnectAll,
    Quit,
}

/// Snapshot of application state reflected in the tray icon, tooltip, and
/// context menu.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrayState {
    pub device_id: String,
    pub allow_remote: bool,
    pub remote_peer: Option<String>,
    pub overlay_hidden: bool,
}

enum TrayCommand {
    Update(TrayState),
    ShowNotice { title: String, body: String },
    Shutdown,
}

struct TrayShared {
    hwnd: isize,
    closed: bool,
    queue: VecDeque<TrayCommand>,
}

/// Handle to the running Windows system tray icon thread.
///
/// Calling [`shutdown`](Self::shutdown) or dropping the handle removes the
/// tray icon, destroys all Win32 resources, and joins the message-loop thread.
pub struct TrayHandle {
    shared: Arc<Mutex<TrayShared>>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for TrayHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let closed = self.shared.lock().map(|s| s.closed).unwrap_or(true);
        f.debug_struct("TrayHandle")
            .field("closed", &closed)
            .finish()
    }
}

impl TrayHandle {
    /// Spawns the tray message-loop thread, registers the tray icon, and
    /// delivers user clicks/menu actions on `events`.
    pub fn spawn(
        initial: TrayState,
        events: mpsc::UnboundedSender<TrayEvent>,
    ) -> Result<Self, PlatformError> {
        let shared = Arc::new(Mutex::new(TrayShared {
            hwnd: 0,
            closed: false,
            queue: VecDeque::new(),
        }));
        let thread_shared = Arc::clone(&shared);
        let (ready_tx, ready_rx) = std_mpsc::sync_channel::<Result<(), PlatformError>>(1);

        let join = thread::Builder::new()
            .name("yq-tray".into())
            .spawn(move || {
                tray_thread_main(initial, events, thread_shared, ready_tx);
            })
            .map_err(|e| PlatformError::Other(format!("启动系统托盘线程失败：{e}")))?;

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
                Err(PlatformError::Other("系统托盘线程初始化前意外退出".into()))
            }
        }
    }

    /// Updates the tray icon badge, tooltip, and popup menu state.
    pub fn update(&self, state: TrayState) {
        self.enqueue(TrayCommand::Update(state));
    }

    /// Shows a Windows system balloon notification attached to the tray icon.
    pub fn show_notice(&self, title: &str, body: &str) {
        self.enqueue(TrayCommand::ShowNotice {
            title: title.to_owned(),
            body: body.to_owned(),
        });
    }

    /// Removes the tray icon and stops the tray thread. Idempotent.
    pub fn shutdown(&self) {
        let hwnd_raw = {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.closed {
                guard.closed = true;
                guard.queue.push_back(TrayCommand::Shutdown);
            }
            guard.hwnd
        };
        if hwnd_raw != 0 {
            // SAFETY: posting a private `WM_APP` wake message to our hidden window.
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(hwnd_raw as *mut _)),
                    WM_TRAY_COMMAND,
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

    fn enqueue(&self, cmd: TrayCommand) {
        let hwnd_raw = {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            if guard.closed {
                return;
            }
            guard.queue.push_back(cmd);
            guard.hwnd
        };
        if hwnd_raw != 0 {
            // SAFETY: posting a private `WM_APP` wake message to our hidden window.
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(hwnd_raw as *mut _)),
                    WM_TRAY_COMMAND,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        }
    }
}

impl Drop for TrayHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct TrayWindowCtx {
    state: TrayState,
    events: mpsc::UnboundedSender<TrayEvent>,
    shared: Arc<Mutex<TrayShared>>,
    normal_icon: HICON,
    active_icon: HICON,
    taskbar_created_msg: u32,
    icon_added: bool,
    window_destroyed: bool,
    in_menu: bool,
    pending_shutdown: bool,
    last_icon_active: bool,
    last_tooltip: String,
}

impl TrayWindowCtx {
    fn current_icon(&self) -> HICON {
        if self.state.remote_peer.is_some() {
            self.active_icon
        } else {
            self.normal_icon
        }
    }

    fn add_icon(&mut self, hwnd: HWND) -> Result<(), PlatformError> {
        let mut nid = base_nid(hwnd);
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY_CALLBACK;
        nid.hIcon = self.current_icon();
        let tip = format_tooltip(&self.state);
        write_wide_buf(&mut nid.szTip, &tip);

        // SAFETY: `nid` is fully initialized with valid `cbSize`, `hWnd`, and `hIcon`.
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };
        if !ok.as_bool() {
            return Err(PlatformError::Other(
                "Shell_NotifyIconW(NIM_ADD) 失败".into(),
            ));
        }
        self.icon_added = true;
        self.last_icon_active = self.state.remote_peer.is_some();
        self.last_tooltip = tip;
        Ok(())
    }

    fn readd_icon_on_taskbar_created(&mut self, hwnd: HWND) {
        if self.add_icon(hwnd).is_ok() {
            return;
        }
        // Explorer may already retain the icon entry across a shell broadcast;
        // fall back to `NIM_MODIFY` so the icon & tooltip stay refreshed.
        let mut nid = base_nid(hwnd);
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY_CALLBACK;
        nid.hIcon = self.current_icon();
        let tip = format_tooltip(&self.state);
        write_wide_buf(&mut nid.szTip, &tip);
        // SAFETY: `nid` is fully initialized with valid `cbSize`, `hWnd`, and `hIcon`.
        let ok = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
        if ok.as_bool() {
            self.icon_added = true;
            self.last_icon_active = self.state.remote_peer.is_some();
            self.last_tooltip = tip;
        } else {
            tracing::warn!("TaskbarCreated: Shell_NotifyIconW NIM_ADD and NIM_MODIFY both failed");
        }
    }

    fn modify_icon(&mut self, hwnd: HWND, active: bool, tip: &str) {
        if !self.icon_added {
            return;
        }
        let mut nid = base_nid(hwnd);
        nid.uFlags = NIF_ICON | NIF_TIP;
        nid.hIcon = if active {
            self.active_icon
        } else {
            self.normal_icon
        };
        write_wide_buf(&mut nid.szTip, tip);

        // SAFETY: `nid` is valid and icon was added.
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
        self.last_icon_active = active;
        self.last_tooltip = tip.to_owned();
    }

    fn show_balloon(&self, hwnd: HWND, title: &str, body: &str) {
        if !self.icon_added {
            return;
        }
        let mut nid = base_nid(hwnd);
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = NIIF_INFO;
        write_wide_buf(&mut nid.szInfoTitle, title);
        write_wide_buf(&mut nid.szInfo, body);

        // SAFETY: `nid` is valid and icon was added.
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
    }

    fn remove_icon(&mut self, hwnd: HWND) {
        if !self.icon_added {
            return;
        }
        let nid = base_nid(hwnd);
        // SAFETY: removes our previously added tray icon.
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
        self.icon_added = false;
    }

    fn drain_commands(&mut self, hwnd: HWND) -> bool {
        let commands: Vec<TrayCommand> = {
            let mut guard = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            guard.queue.drain(..).collect()
        };
        for cmd in commands {
            match cmd {
                TrayCommand::Update(new_state) => {
                    self.state = new_state;
                    let active = self.state.remote_peer.is_some();
                    let tip = format_tooltip(&self.state);
                    if active != self.last_icon_active || tip != self.last_tooltip {
                        self.modify_icon(hwnd, active, &tip);
                    }
                }
                TrayCommand::ShowNotice { title, body } => {
                    self.show_balloon(hwnd, &title, &body);
                }
                TrayCommand::Shutdown => {
                    self.remove_icon(hwnd);
                    return true;
                }
            }
        }
        false
    }
}

fn show_context_menu(hwnd: HWND, state: &TrayState) -> Option<TrayEvent> {
    // SAFETY: creating, populating, displaying, and destroying a popup menu
    // strictly on the tray window's owning thread; caller holds no `&mut`
    // reference to `TrayWindowCtx` across the modal `TrackPopupMenu` loop.
    unsafe {
        let Ok(hmenu) = CreatePopupMenu() else {
            return None;
        };

        if let Some(peer) = state.remote_peer.as_deref() {
            let status = format_remote_status_label(peer);
            let status_w = to_wide_null(&status);
            let _ = AppendMenuW(hmenu, MF_STRING | MF_GRAYED, 0, PCWSTR(status_w.as_ptr()));
            let show_overlay_flags = if state.overlay_hidden {
                MF_STRING
            } else {
                MF_STRING | MF_GRAYED
            };
            let _ = AppendMenuW(
                hmenu,
                show_overlay_flags,
                CMD_SHOW_OVERLAY,
                w!("显示提示条"),
            );
            let _ = AppendMenuW(hmenu, MF_STRING, CMD_DISCONNECT_ALL, w!("断开所有远控"));
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        }

        let _ = AppendMenuW(hmenu, MF_STRING, CMD_SHOW_MAIN, w!("显示主窗口"));
        let _ = AppendMenuW(hmenu, MF_STRING, CMD_COPY_DEVICE_ID, w!("复制本设备 ID"));
        let allow_flags = MF_STRING
            | if state.allow_remote {
                MF_CHECKED
            } else {
                MF_UNCHECKED
            };
        let _ = AppendMenuW(
            hmenu,
            allow_flags,
            CMD_TOGGLE_ALLOW_REMOTE,
            w!("允许他人远程协助"),
        );
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(hmenu, MF_STRING, CMD_QUIT, w!("退出"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(
            hmenu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        // MSDN: post WM_NULL after TrackPopupMenu so subsequent right-clicks
        // and click-away dismissal behave reliably.
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(hmenu);

        command_to_event(chosen.0 as usize)
    }
}

fn tray_thread_main(
    initial: TrayState,
    events: mpsc::UnboundedSender<TrayEvent>,
    shared: Arc<Mutex<TrayShared>>,
    ready_tx: std_mpsc::SyncSender<Result<(), PlatformError>>,
) {
    let icon_size = tray_icon_size();
    let normal_icon = match create_tray_icon(false, icon_size) {
        Ok(icon) => icon,
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            return;
        }
    };
    let active_icon = match create_tray_icon(true, icon_size) {
        Ok(icon) => icon,
        Err(e) => {
            // SAFETY: `normal_icon` was just created and is not owned elsewhere.
            let _ = unsafe { DestroyIcon(normal_icon) };
            let _ = ready_tx.send(Err(e));
            return;
        }
    };

    let hwnd = match create_hidden_tray_window() {
        Ok(hwnd) => hwnd,
        Err(e) => {
            // SAFETY: icons were created above and are freed on early error.
            unsafe {
                let _ = DestroyIcon(normal_icon);
                let _ = DestroyIcon(active_icon);
            }
            let _ = ready_tx.send(Err(e));
            return;
        }
    };

    // SAFETY: `RegisterWindowMessageW` accepts a static NUL-terminated UTF-16 string.
    let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };

    let mut ctx = Box::new(TrayWindowCtx {
        state: initial,
        events,
        shared: Arc::clone(&shared),
        normal_icon,
        active_icon,
        taskbar_created_msg,
        icon_added: false,
        window_destroyed: false,
        in_menu: false,
        pending_shutdown: false,
        last_icon_active: false,
        last_tooltip: String::new(),
    });

    if let Err(e) = ctx.add_icon(hwnd) {
        // SAFETY: window and icons belong solely to this thread.
        unsafe {
            let _ = DestroyWindow(hwnd);
            let _ = DestroyIcon(ctx.normal_icon);
            let _ = DestroyIcon(ctx.active_icon);
        }
        let _ = ready_tx.send(Err(e));
        return;
    }

    let ctx_ptr = Box::into_raw(ctx);
    // SAFETY: `hwnd` was created on this thread; `ctx_ptr` stays valid until
    // reclaimed right after the message loop exits.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr as isize);
    }

    {
        let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
        guard.hwnd = hwnd.0 as isize;
    }

    let _ = ready_tx.send(Ok(()));

    // Process any commands that raced between `ready_tx.send` and entering the loop.
    // SAFETY: `ctx_ptr` is uniquely accessed on this thread; borrow ends before `DestroyWindow`.
    let should_destroy = unsafe { (*ctx_ptr).drain_commands(hwnd) };
    if should_destroy {
        let _ = unsafe { DestroyWindow(hwnd) };
    }

    // SAFETY: standard Win32 message loop for the hidden window on this thread.
    // Check `.0 > 0` so an error return (-1) exits instead of spinning.
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    // Clear shared hwnd so no further `PostMessageW` calls target a destroyed window.
    {
        let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
        guard.hwnd = 0;
        guard.closed = true;
    }

    // SAFETY: message loop has ended; detach and reclaim `ctx_ptr` and free icons.
    unsafe {
        let mut ctx = Box::from_raw(ctx_ptr);
        ctx.remove_icon(hwnd);
        if !ctx.window_destroyed {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
        let _ = DestroyIcon(ctx.normal_icon);
        let _ = DestroyIcon(ctx.active_icon);
    }
}

fn create_hidden_tray_window() -> Result<HWND, PlatformError> {
    // SAFETY: `GetModuleHandleW(None)` returns the current executable's HMODULE.
    let hinstance = unsafe {
        GetModuleHandleW(None)
            .map_err(|e| PlatformError::Other(format!("GetModuleHandleW 失败：{e}")))?
    };

    let wc = WNDCLASSW {
        lpfnWndProc: Some(tray_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: TRAY_CLASS_NAME,
        ..Default::default()
    };

    // SAFETY: `wc` holds valid function pointer, module handle, and static class name.
    let atom = unsafe { RegisterClassW(&wc) };
    if atom == 0 {
        // SAFETY: reading thread-local Win32 last error immediately after failure.
        let err = unsafe { GetLastError() };
        if err != ERROR_CLASS_ALREADY_EXISTS {
            return Err(PlatformError::Other(format!(
                "RegisterClassW(tray) 失败：{err:?}"
            )));
        }
    }

    // SAFETY: creates a hidden top-level tool window (top-level so it receives
    // `TaskbarCreated` broadcasts if Explorer restarts).
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            TRAY_CLASS_NAME,
            w!("YQdesk Tray"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
        .map_err(|e| PlatformError::Other(format!("CreateWindowExW(tray) 失败：{e}")))?
    };

    Ok(hwnd)
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: `GWLP_USERDATA` is set to a valid `*mut TrayWindowCtx` on this
    // thread and cleared before destruction.
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut TrayWindowCtx;
    if !ptr.is_null() {
        if msg == WM_TRAY_CALLBACK {
            let mouse_msg = (lparam.0 & 0xFFFF) as u32;
            match mouse_msg {
                WM_LBUTTONUP => {
                    // SAFETY: short non-reentrant borrow on the tray thread.
                    let _ = unsafe { &*ptr }.events.send(TrayEvent::ShowMainWindow);
                }
                WM_RBUTTONUP => {
                    // Guard against re-entrant nested `TrackPopupMenu` loops if
                    // another right-click arrives while the popup menu is open.
                    let already_in_menu = unsafe { &*ptr }.in_menu;
                    if already_in_menu {
                        return LRESULT(0);
                    }
                    // Clone state + sender before entering TrackPopupMenu's modal loop
                    // so re-entrant WM_TRAY_COMMAND messages never alias a live `&mut`.
                    let (state, events) = {
                        let ctx = unsafe { &mut *ptr };
                        ctx.in_menu = true;
                        (ctx.state.clone(), ctx.events.clone())
                    };
                    let chosen = show_context_menu(hwnd, &state);
                    // Re-read GWLP_USERDATA in case WM_DESTROY ran during modal loop.
                    let ptr_after =
                        unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut TrayWindowCtx;
                    let should_destroy = if !ptr_after.is_null() {
                        let ctx = unsafe { &mut *ptr_after };
                        ctx.in_menu = false;
                        ctx.pending_shutdown
                    } else {
                        false
                    };
                    if should_destroy {
                        let _ = unsafe { DestroyWindow(hwnd) };
                    } else if let Some(event) = chosen {
                        let _ = events.send(event);
                    }
                }
                _ => {}
            }
            return LRESULT(0);
        }

        if msg == WM_TRAY_COMMAND {
            let (should_destroy, dismiss_menu) = {
                let ctx = unsafe { &mut *ptr };
                let sd = ctx.drain_commands(hwnd);
                if sd && ctx.in_menu {
                    ctx.pending_shutdown = true;
                    (false, true)
                } else {
                    (sd, false)
                }
            };
            if dismiss_menu {
                // SAFETY: dismiss the active modal popup menu so TrackPopupMenu
                // returns cleanly and the post-menu handler destroys `hwnd`.
                let _ = unsafe { EndMenu() };
            } else if should_destroy {
                // SAFETY: `&mut` borrow ended before `DestroyWindow` dispatches `WM_DESTROY`.
                let _ = unsafe { DestroyWindow(hwnd) };
            }
            return LRESULT(0);
        }

        if msg == WM_DESTROY {
            let ctx = unsafe { &mut *ptr };
            ctx.remove_icon(hwnd);
            ctx.window_destroyed = true;
            // SAFETY: clear pointer so subsequent teardown messages don't dereference it.
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                PostQuitMessage(0);
            }
            return LRESULT(0);
        }

        let taskbar_created = unsafe { &*ptr }.taskbar_created_msg;
        if taskbar_created != 0 && msg == taskbar_created {
            unsafe { &mut *ptr }.readd_icon_on_taskbar_created(hwnd);
            return LRESULT(0);
        }
    }

    // SAFETY: forward unhandled messages to the default window procedure.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn base_nid(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        ..Default::default()
    }
}

fn command_to_event(cmd: usize) -> Option<TrayEvent> {
    match cmd {
        CMD_SHOW_MAIN => Some(TrayEvent::ShowMainWindow),
        CMD_COPY_DEVICE_ID => Some(TrayEvent::CopyDeviceId),
        CMD_TOGGLE_ALLOW_REMOTE => Some(TrayEvent::ToggleAllowRemote),
        CMD_SHOW_OVERLAY => Some(TrayEvent::ShowOverlay),
        CMD_DISCONNECT_ALL => Some(TrayEvent::DisconnectAll),
        CMD_QUIT => Some(TrayEvent::Quit),
        _ => None,
    }
}

/// Formats the tray hover tooltip (`<= 127` UTF-16 code units).
fn format_tooltip(state: &TrayState) -> String {
    if let Some(peer) = state.remote_peer.as_deref() {
        let label = if peer.is_empty() {
            "远端设备"
        } else {
            peer
        };
        format!("YQdesk - {label} 正在远程控制本机")
    } else if !state.device_id.is_empty() {
        format!("YQdesk - 设备 ID: {}", state.device_id)
    } else {
        "YQdesk".to_owned()
    }
}

fn format_remote_status_label(peer: &str) -> String {
    let label = if peer.is_empty() {
        "远端设备"
    } else {
        peer
    };
    format!("● {label} 正在远程控制本机")
}

/// Copies `text` into a fixed-size UTF-16 buffer, guaranteed NUL-terminated and
/// never splitting a surrogate pair.
fn write_wide_buf<const N: usize>(buf: &mut [u16; N], text: &str) {
    buf.fill(0);
    if N <= 1 {
        return;
    }
    let max_units = N - 1;
    let mut written = 0usize;
    let mut tmp = [0u16; 2];
    for ch in text.chars() {
        let encoded = ch.encode_utf16(&mut tmp);
        if written + encoded.len() > max_units {
            break;
        }
        buf[written..written + encoded.len()].copy_from_slice(encoded);
        written += encoded.len();
    }
    buf[written] = 0;
}

fn to_wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Renders a `size × size` ARGB (BGRA byte order) YQdesk tray icon.
///
/// Uses 4×4 supersampling in canonical 32×32 design coordinates for smooth
/// rounded corners and crisp edges at any DPI-scaled small-icon metric:
/// - Blue rounded badge (`#2563EB` -> `#1D4ED8`) with a clean white monitor
///   emblem inside.
/// - When `remote_active` is `true`, overlays a crisp red live dot (`#EF4444`)
///   with a clean white separating ring at the bottom-right corner.
fn render_icon_bgra(remote_active: bool, size: usize) -> Vec<u8> {
    let size = size.clamp(16, 64);
    let scale = 32.0 / size as f32;
    let mut buf = vec![0u8; size * size * 4];
    for py in 0..size {
        for px in 0..size {
            let mut acc_r = 0.0f32;
            let mut acc_g = 0.0f32;
            let mut acc_b = 0.0f32;
            let mut acc_a = 0.0f32;

            for sy in 0..4 {
                for sx in 0..4 {
                    let x = (px as f32 + (sx as f32 + 0.5) * 0.25) * scale;
                    let y = (py as f32 + (sy as f32 + 0.5) * 0.25) * scale;
                    let (r, g, b, a) = sample_icon_pixel(x, y, remote_active);
                    acc_r += r * a;
                    acc_g += g * a;
                    acc_b += b * a;
                    acc_a += a;
                }
            }

            let a = (acc_a / 16.0).clamp(0.0, 1.0);
            let (r, g, b) = if acc_a > 1e-4 {
                (
                    (acc_r / acc_a).clamp(0.0, 1.0),
                    (acc_g / acc_a).clamp(0.0, 1.0),
                    (acc_b / acc_a).clamp(0.0, 1.0),
                )
            } else {
                (0.0, 0.0, 0.0)
            };

            // Windows 32bpp alpha icons use premultiplied BGRA.
            let idx = (py * size + px) * 4;
            buf[idx] = (b * a * 255.0).round() as u8;
            buf[idx + 1] = (g * a * 255.0).round() as u8;
            buf[idx + 2] = (r * a * 255.0).round() as u8;
            buf[idx + 3] = (a * 255.0).round() as u8;
        }
    }
    buf
}

fn sample_icon_pixel(x: f32, y: f32, remote_active: bool) -> (f32, f32, f32, f32) {
    // 1. Live red dot + separating ring at bottom-right when controlled.
    if remote_active {
        let dx = x - 24.5;
        let dy = y - 24.5;
        let dist2 = dx * dx + dy * dy;
        if dist2 <= 5.2 * 5.2 {
            // Crisp live red (#EF4444)
            return (239.0 / 255.0, 68.0 / 255.0, 68.0 / 255.0, 1.0);
        }
        if dist2 <= 7.1 * 7.1 {
            // Clear/white contrast ring
            return (1.0, 1.0, 1.0, 1.0);
        }
    }

    // 2. Blue rounded square badge (x,y in 1.5..30.5, radius 6.5).
    if !inside_rounded_rect(x, y, 1.5, 1.5, 30.5, 30.5, 6.5) {
        return (0.0, 0.0, 0.0, 0.0);
    }

    // 3. White desktop monitor glyph inside the blue badge.
    let in_screen_outer = inside_rounded_rect(x, y, 6.5, 7.5, 25.5, 20.5, 2.2);
    let in_screen_inner = inside_rounded_rect(x, y, 9.0, 10.0, 23.0, 18.0, 1.0);
    let in_stand_stem = (14.5..=17.5).contains(&x) && (20.5..=23.2).contains(&y);
    let in_stand_base = inside_rounded_rect(x, y, 11.2, 23.0, 20.8, 25.2, 1.1);
    let in_center_dot = {
        let dx = x - 16.0;
        let dy = y - 14.0;
        dx * dx + dy * dy <= 2.1 * 2.1
    };

    if (in_screen_outer && !in_screen_inner) || in_stand_stem || in_stand_base || in_center_dot {
        return (1.0, 1.0, 1.0, 1.0);
    }

    // Subtle vertical gradient from #3B82F6 (top) to #1D4ED8 (bottom).
    let t = ((y - 1.5) / 29.0).clamp(0.0, 1.0);
    let r = (59.0 + (29.0 - 59.0) * t) / 255.0;
    let g = (130.0 + (78.0 - 130.0) * t) / 255.0;
    let b = (246.0 + (216.0 - 246.0) * t) / 255.0;
    (r, g, b, 1.0)
}

fn inside_rounded_rect(x: f32, y: f32, x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> bool {
    if x < x0 || x > x1 || y < y0 || y > y1 {
        return false;
    }
    let cx = if x < x0 + r {
        x0 + r
    } else if x > x1 - r {
        x1 - r
    } else {
        return true;
    };
    let cy = if y < y0 + r {
        y0 + r
    } else if y > y1 - r {
        y1 - r
    } else {
        return true;
    };
    let dx = x - cx;
    let dy = y - cy;
    dx * dx + dy * dy <= r * r
}

/// Builds a `size × size` ARGB `HICON` via `CreateIconIndirect` and frees all
/// intermediate GDI bitmaps before returning.
fn create_tray_icon(remote_active: bool, size: usize) -> Result<HICON, PlatformError> {
    let size = size.clamp(16, 64);
    let pixels = render_icon_bgra(remote_active, size);

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32,
            biHeight: -(size as i32), // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    // SAFETY: `CreateDIBSection`, `CreateBitmap`, `CreateIconIndirect`, and
    // `DeleteObject` are paired so neither GDI bitmap leaks on any path.
    unsafe {
        let mut bits: *mut std::ffi::c_void = ptr::null_mut();
        let hbm_color: HBITMAP =
            CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(|e| PlatformError::Other(format!("CreateDIBSection 失败：{e}")))?;
        if bits.is_null() {
            let _ = DeleteObject(HGDIOBJ(hbm_color.0));
            return Err(PlatformError::Other(
                "CreateDIBSection 返回空像素指针".into(),
            ));
        }
        ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u8>(), pixels.len());

        // All-zero 1bpp mask (WORD-aligned scanlines per CreateBitmap contract);
        // the alpha channel in the 32bpp color DIB controls transparency.
        let mask_row_bytes = size.div_ceil(16) * 2;
        let mask_bits = vec![0u8; mask_row_bytes * size];
        let hbm_mask = CreateBitmap(
            size as i32,
            size as i32,
            1,
            1,
            Some(mask_bits.as_ptr().cast()),
        );
        if hbm_mask.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(hbm_color.0));
            return Err(PlatformError::Other("CreateBitmap(mask) 失败".into()));
        }

        let icon_info = ICONINFO {
            fIcon: true.into(),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let icon_res = CreateIconIndirect(&icon_info);

        // `CreateIconIndirect` copies both bitmaps; free them unconditionally.
        let _ = DeleteObject(HGDIOBJ(hbm_mask.0));
        let _ = DeleteObject(HGDIOBJ(hbm_color.0));

        icon_res.map_err(|e| PlatformError::Other(format!("CreateIconIndirect 失败：{e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_reflects_remote_peer_and_device_id() {
        let idle = TrayState {
            device_id: "123 456 789".into(),
            allow_remote: true,
            remote_peer: None,
            overlay_hidden: false,
        };
        assert_eq!(format_tooltip(&idle), "YQdesk - 设备 ID: 123 456 789");

        let active = TrayState {
            remote_peer: Some("Alice-PC".into()),
            ..idle
        };
        assert_eq!(
            format_tooltip(&active),
            "YQdesk - Alice-PC 正在远程控制本机"
        );

        let empty = TrayState::default();
        assert_eq!(format_tooltip(&empty), "YQdesk");
    }

    #[test]
    fn wide_buf_truncates_safely_without_splitting_surrogates() {
        let mut buf = [0u16; 4]; // max 3 UTF-16 units + NUL
        // '😀' is 2 UTF-16 units; "ab😀" would need 4 units -> must stop at "ab".
        write_wide_buf(&mut buf, "ab😀");
        assert_eq!(buf, ['a' as u16, 'b' as u16, 0, 0]);
    }

    #[test]
    fn icon_variants_render_and_create_valid_hicons() {
        const SIZE: usize = 32;
        let normal_px = render_icon_bgra(false, SIZE);
        let active_px = render_icon_bgra(true, SIZE);

        // Pixel at bottom-right live dot center (24, 24) should be red in active
        // variant and blue in normal variant.
        let idx = (24 * SIZE + 24) * 4;
        assert!(active_px[idx + 2] > 200, "active dot should have high red");
        assert!(active_px[idx] < 100, "active dot should have low blue");
        assert!(normal_px[idx] > 180, "normal badge should have high blue");

        for sz in [16usize, 24, 32, 48, 64] {
            let normal = create_tray_icon(false, sz).expect("normal HICON");
            let active = create_tray_icon(true, sz).expect("active HICON");
            // SAFETY: destroy test icons immediately.
            unsafe {
                DestroyIcon(normal).expect("destroy normal icon");
                DestroyIcon(active).expect("destroy active icon");
            }
        }
    }

    #[test]
    fn command_mapping_covers_all_menu_entries() {
        assert_eq!(
            command_to_event(CMD_SHOW_MAIN),
            Some(TrayEvent::ShowMainWindow)
        );
        assert_eq!(
            command_to_event(CMD_COPY_DEVICE_ID),
            Some(TrayEvent::CopyDeviceId)
        );
        assert_eq!(
            command_to_event(CMD_TOGGLE_ALLOW_REMOTE),
            Some(TrayEvent::ToggleAllowRemote)
        );
        assert_eq!(
            command_to_event(CMD_SHOW_OVERLAY),
            Some(TrayEvent::ShowOverlay)
        );
        assert_eq!(
            command_to_event(CMD_DISCONNECT_ALL),
            Some(TrayEvent::DisconnectAll)
        );
        assert_eq!(command_to_event(CMD_QUIT), Some(TrayEvent::Quit));
        assert_eq!(command_to_event(0), None);
    }
}
