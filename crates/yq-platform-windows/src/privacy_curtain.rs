//! Windows safe privacy curtain window for controlled-side remote sessions.
//!
//! Spawns a dedicated Win32 thread hosting a click-through, topmost, opaque
//! (`#0B0F19`) full-virtual-desktop window that hides the physical screen from
//! bystanders while keeping remote control 100% functional:
//!
//! 1. Extended style `WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE |
//!    WS_EX_LAYERED | WS_EX_TRANSPARENT` + `SetLayeredWindowAttributes(hwnd, 0,
//!    255, LWA_ALPHA)` ensures 100% physical opacity while `SendInput` mouse
//!    and keyboard events pass through unobstructed to underlying windows.
//! 2. `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` is invoked and
//!    verified BEFORE showing the window; on failure the window is immediately
//!    destroyed and `Err` is returned so the remote controller is never blinded.
//! 3. While active, registers global hotkey `Ctrl+Alt+P`
//!    (`MOD_CONTROL | MOD_ALT | MOD_NOREPEAT`, `0x50`): pressing it locally
//!    immediately hides the curtain, unregisters the hotkey, and emits
//!    [`PrivacyCurtainEvent::LocalExitHotkey`].
//! 4. `WM_DISPLAYCHANGE` dynamically resizes the curtain to cover the full
//!    virtual desktop (`SM_XVIRTUALSCREEN..SM_CYVIRTUALSCREEN`).
//! 5. Dropping [`PrivacyCurtainHandle`] or calling [`PrivacyCurtainHandle::shutdown`]
//!    unconditionally destroys the curtain and joins the Win32 thread.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use tokio::sync::mpsc;
use windows::Win32::Foundation::{
    COLORREF, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreateSolidBrush,
    DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER,
    DeleteObject, DrawTextW, EndPaint, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, FillRect, HFONT,
    HGDIOBJ, InvalidateRect, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VK_F4,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, HWND_TOPMOST, LWA_ALPHA, MSG, PostMessageW,
    PostQuitMessage, RegisterClassW, SC_CLOSE, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetWindowDisplayAffinity, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, TranslateMessage, WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_CLOSE,
    WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ERASEBKGND, WM_HOTKEY, WM_PAINT, WM_SYSCOMMAND,
    WM_SYSKEYDOWN, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, w};
use yq_core::platform::PlatformError;

const CURTAIN_CLASS_NAME: PCWSTR = w!("YQdeskPrivacyCurtainClass");
const WM_CURTAIN_SHUTDOWN: u32 = WM_APP + 20;
const PRIVACY_EXIT_HOTKEY_ID: i32 = 0x5951;
const VK_P: u32 = 0x50;
const BASE_DPI: u32 = 96;

/// Background `#0B0F19`, title `#F1F5F9`, subtitle `#94A3B8`.
const BG_COLOR: COLORREF = rgb(0x0B, 0x0F, 0x19);
const TITLE_COLOR: COLORREF = rgb(0xF1, 0xF5, 0xF9);
const SUBTITLE_COLOR: COLORREF = rgb(0x94, 0xA3, 0xB8);

const TITLE_TEXT: &str = "正在被远程控制 · 隐私防窥保护中";
const SUBTITLE_TEXT: &str = "本地按 Ctrl + Alt + P 可立即恢复屏幕显示";

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

/// Events emitted by the controlled-side privacy curtain back to the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrivacyCurtainEvent {
    /// Local user pressed `Ctrl+Alt+P`; the curtain has already been hidden
    /// and its global hotkey unregistered.
    LocalExitHotkey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct VirtualDesktopBounds {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    primary_width: i32,
    primary_height: i32,
}

impl VirtualDesktopBounds {
    fn query() -> Self {
        // SAFETY: `GetSystemMetrics` is a stateless Win32 query.
        unsafe {
            let primary_w = GetSystemMetrics(SM_CXSCREEN).max(640);
            let primary_h = GetSystemMetrics(SM_CYSCREEN).max(480);
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
            if vw > 0 && vh > 0 {
                Self {
                    x: vx,
                    y: vy,
                    width: vw,
                    height: vh,
                    primary_width: primary_w,
                    primary_height: primary_h,
                }
            } else {
                Self {
                    x: 0,
                    y: 0,
                    width: primary_w,
                    height: primary_h,
                    primary_width: primary_w,
                    primary_height: primary_h,
                }
            }
        }
    }

    /// Computes the primary monitor rectangle in curtain client coordinates so
    /// guidance text stays centered on the primary display rather than split
    /// across a dual-monitor bezel.
    fn primary_client_rect(self) -> RECT {
        let left = (-self.x).clamp(0, self.width);
        let top = (-self.y).clamp(0, self.height);
        let right = (left + self.primary_width).min(self.width);
        let bottom = (top + self.primary_height).min(self.height);
        if right > left && bottom > top {
            RECT {
                left,
                top,
                right,
                bottom,
            }
        } else {
            RECT {
                left: 0,
                top: 0,
                right: self.width,
                bottom: self.height,
            }
        }
    }
}

struct PrivacyCurtainShared {
    active: AtomicBool,
    hwnd: Mutex<isize>,
    closed: AtomicBool,
}

/// RAII handle to an active Windows safe privacy curtain thread.
///
/// Dropping the handle unconditionally destroys the curtain window, unregisters
/// `Ctrl+Alt+P`, frees GDI resources, and joins the dedicated Win32 thread.
pub struct PrivacyCurtainHandle {
    shared: Arc<PrivacyCurtainShared>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for PrivacyCurtainHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrivacyCurtainHandle")
            .field("active", &self.is_active())
            .finish()
    }
}

impl PrivacyCurtainHandle {
    /// Spawns the dedicated Win32 thread, verifies `WDA_EXCLUDEFROMCAPTURE`
    /// and `Ctrl+Alt+P` hotkey registration BEFORE showing the curtain, and
    /// displays the opaque click-through curtain over the full virtual desktop.
    pub fn activate(
        events: mpsc::UnboundedSender<PrivacyCurtainEvent>,
    ) -> Result<Self, PlatformError> {
        let shared = Arc::new(PrivacyCurtainShared {
            active: AtomicBool::new(false),
            hwnd: Mutex::new(0),
            closed: AtomicBool::new(false),
        });
        let thread_shared = Arc::clone(&shared);
        let (ready_tx, ready_rx) = std_mpsc::sync_channel::<Result<(), PlatformError>>(1);

        let join = thread::Builder::new()
            .name("yq-privacy-curtain".into())
            .spawn(move || {
                curtain_thread_main(events, thread_shared, ready_tx);
            })
            .map_err(|e| PlatformError::Other(format!("启动隐私屏线程失败：{e}")))?;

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
                Err(PlatformError::Other("隐私屏线程初始化前意外退出".into()))
            }
        }
    }

    /// Returns whether the curtain is currently visible and guarding the screen.
    pub fn is_active(&self) -> bool {
        self.shared.active.load(Ordering::Acquire)
    }

    /// Destroys the curtain window and joins the Win32 thread. Idempotent.
    pub fn shutdown(&self) {
        self.shared.active.store(false, Ordering::Release);
        self.shared.closed.store(true, Ordering::Release);

        let hwnd_raw = *self.shared.hwnd.lock().unwrap_or_else(|e| e.into_inner());
        if hwnd_raw != 0 {
            // SAFETY: posting our private shutdown message to our own Win32 window.
            let _ = unsafe {
                PostMessageW(
                    Some(HWND(hwnd_raw as *mut _)),
                    WM_CURTAIN_SHUTDOWN,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        }

        let join = self.join.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = join
            && thread::current().id() != handle.thread().id()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for PrivacyCurtainHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct CurtainFonts {
    title: HFONT,
    subtitle: HFONT,
}

impl CurtainFonts {
    fn create(dpi: u32) -> Self {
        let title_h = -scale_px(26, dpi).max(1);
        let sub_h = -scale_px(15, dpi).max(1);
        // SAFETY: creating standard system GDI fonts; released in `destroy`.
        unsafe {
            let title = CreateFontW(
                title_h,
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                w!("Microsoft YaHei UI"),
            );
            let subtitle = CreateFontW(
                sub_h,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                w!("Microsoft YaHei UI"),
            );
            Self { title, subtitle }
        }
    }

    fn destroy(&mut self) {
        // SAFETY: freeing GDI font handles owned exclusively by this thread.
        unsafe {
            if !self.title.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.title.0));
                self.title = HFONT::default();
            }
            if !self.subtitle.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.subtitle.0));
                self.subtitle = HFONT::default();
            }
        }
    }
}

struct CurtainWindowCtx {
    shared: Arc<PrivacyCurtainShared>,
    events: mpsc::UnboundedSender<PrivacyCurtainEvent>,
    bounds: VirtualDesktopBounds,
    dpi: u32,
    fonts: CurtainFonts,
    hotkey_registered: bool,
    window_destroyed: bool,
}

impl CurtainWindowCtx {
    fn unregister_hotkey(&mut self, hwnd: HWND) {
        if self.hotkey_registered {
            // SAFETY: unregistering the hotkey previously registered for `hwnd`.
            let _ = unsafe { UnregisterHotKey(Some(hwnd), PRIVACY_EXIT_HOTKEY_ID) };
            self.hotkey_registered = false;
        }
    }

    fn on_hotkey(&mut self, hwnd: HWND) {
        self.unregister_hotkey(hwnd);
        self.shared.active.store(false, Ordering::Release);
        // SAFETY: hide the physical curtain immediately on the Win32 thread.
        let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        let _ = self.events.send(PrivacyCurtainEvent::LocalExitHotkey);
    }

    fn sync_virtual_desktop(&mut self, hwnd: HWND) {
        self.bounds = VirtualDesktopBounds::query();
        if !self.shared.active.load(Ordering::Acquire) {
            return;
        }
        // SAFETY: repositions our topmost non-activating curtain over the updated virtual desktop.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                self.bounds.x,
                self.bounds.y,
                self.bounds.width,
                self.bounds.height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }

    fn apply_dpi(&mut self, new_dpi: u32) {
        let new_dpi = if new_dpi == 0 { BASE_DPI } else { new_dpi };
        if new_dpi == self.dpi {
            return;
        }
        self.dpi = new_dpi;
        self.fonts.destroy();
        self.fonts = CurtainFonts::create(new_dpi);
    }

    fn paint(&self, hwnd: HWND) {
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: paired `BeginPaint`/`EndPaint` on the window's own thread.
        unsafe {
            let hdc = BeginPaint(hwnd, &mut ps);
            if hdc.is_invalid() {
                return;
            }
            let full_rect = RECT {
                left: 0,
                top: 0,
                right: self.bounds.width,
                bottom: self.bounds.height,
            };
            let bg_brush = CreateSolidBrush(BG_COLOR);
            if !bg_brush.is_invalid() {
                FillRect(hdc, &full_rect, bg_brush);
                let _ = DeleteObject(HGDIOBJ(bg_brush.0));
            }

            let center_area = self.bounds.primary_client_rect();
            let center_y = center_area.top + (center_area.bottom - center_area.top) / 2;
            let title_h = scale_px(44, self.dpi);
            let sub_h = scale_px(32, self.dpi);
            let gap = scale_px(10, self.dpi);

            let mut title_rect = RECT {
                left: center_area.left,
                top: center_y - title_h - gap / 2,
                right: center_area.right,
                bottom: center_y - gap / 2,
            };
            let mut sub_rect = RECT {
                left: center_area.left,
                top: center_y + gap / 2,
                right: center_area.right,
                bottom: center_y + gap / 2 + sub_h,
            };

            SetBkMode(hdc, TRANSPARENT);
            let fmt = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX;

            if !self.fonts.title.is_invalid() {
                let prev = SelectObject(hdc, HGDIOBJ(self.fonts.title.0));
                SetTextColor(hdc, TITLE_COLOR);
                let mut wide: Vec<u16> = TITLE_TEXT.encode_utf16().collect();
                DrawTextW(hdc, &mut wide, &mut title_rect, fmt);
                SelectObject(hdc, prev);
            }

            if !self.fonts.subtitle.is_invalid() {
                let prev = SelectObject(hdc, HGDIOBJ(self.fonts.subtitle.0));
                SetTextColor(hdc, SUBTITLE_COLOR);
                let mut wide: Vec<u16> = SUBTITLE_TEXT.encode_utf16().collect();
                DrawTextW(hdc, &mut wide, &mut sub_rect, fmt);
                SelectObject(hdc, prev);
            }

            let _ = EndPaint(hwnd, &ps);
        }
    }
}

fn scale_px(px: i32, dpi: u32) -> i32 {
    let dpi = if dpi == 0 { BASE_DPI } else { dpi };
    ((px as f32) * (dpi as f32 / BASE_DPI as f32)).round() as i32
}

fn query_window_dpi(hwnd: HWND) -> u32 {
    // SAFETY: returns 0 if unsupported; guarded with `BASE_DPI` fallback.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { BASE_DPI } else { dpi }
}

fn curtain_thread_main(
    events: mpsc::UnboundedSender<PrivacyCurtainEvent>,
    shared: Arc<PrivacyCurtainShared>,
    ready_tx: std_mpsc::SyncSender<Result<(), PlatformError>>,
) {
    let bounds = VirtualDesktopBounds::query();
    let hwnd = match create_and_verify_curtain_window(bounds) {
        Ok(h) => h,
        Err(err) => {
            shared.closed.store(true, Ordering::Release);
            let _ = ready_tx.send(Err(err));
            return;
        }
    };

    // Register `Ctrl+Alt+P` BEFORE showing the curtain so the local user
    // always has a verified hardware escape hatch.
    // SAFETY: `hwnd` is owned by this thread.
    if let Err(err) = unsafe {
        RegisterHotKey(
            Some(hwnd),
            PRIVACY_EXIT_HOTKEY_ID,
            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
            VK_P,
        )
    } {
        // SAFETY: destroy hidden window immediately before reporting failure.
        let _ = unsafe { DestroyWindow(hwnd) };
        shared.closed.store(true, Ordering::Release);
        let _ = ready_tx.send(Err(PlatformError::Other(format!(
            "无法注册本地退出快捷键 Ctrl+Alt+P（{err}），已取消开启隐私屏"
        ))));
        return;
    }

    let dpi = query_window_dpi(hwnd);
    let fonts = CurtainFonts::create(dpi);
    let ctx = Box::new(CurtainWindowCtx {
        shared: Arc::clone(&shared),
        events,
        bounds,
        dpi,
        fonts,
        hotkey_registered: true,
        window_destroyed: false,
    });
    let ctx_ptr = Box::into_raw(ctx);

    // SAFETY: `hwnd` was created on this thread and `ctx_ptr` outlives the loop.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr as isize);
    }
    *shared.hwnd.lock().unwrap_or_else(|e| e.into_inner()) = hwnd.0 as isize;
    shared.active.store(true, Ordering::Release);

    // Show the curtain only AFTER `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`
    // and `RegisterHotKey(Ctrl+Alt+P)` have both succeeded.
    // SAFETY: `hwnd` is a valid layered click-through popup owned by this thread.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            bounds.x,
            bounds.y,
            bounds.width,
            bounds.height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        let _ = InvalidateRect(Some(hwnd), None, false);
    }

    let _ = ready_tx.send(Ok(()));

    // If `shutdown` was called concurrently before we stored `hwnd`, exit now.
    if shared.closed.load(Ordering::Acquire) {
        // SAFETY: destroy our own window on its owning thread.
        let _ = unsafe { DestroyWindow(hwnd) };
    }

    // SAFETY: standard Win32 message loop; exits on `WM_QUIT` (0) or error (-1).
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    *shared.hwnd.lock().unwrap_or_else(|e| e.into_inner()) = 0;
    shared.active.store(false, Ordering::Release);
    shared.closed.store(true, Ordering::Release);

    // SAFETY: message loop exited; reclaim `ctx`, ensure hotkey & window & fonts are cleaned up.
    unsafe {
        let mut ctx = Box::from_raw(ctx_ptr);
        ctx.unregister_hotkey(hwnd);
        if !ctx.window_destroyed {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
        ctx.fonts.destroy();
    }
}

fn create_and_verify_curtain_window(bounds: VirtualDesktopBounds) -> Result<HWND, PlatformError> {
    // SAFETY: current executable's HMODULE.
    let hinstance = unsafe {
        GetModuleHandleW(None)
            .map_err(|e| PlatformError::Other(format!("GetModuleHandleW 失败：{e}")))?
    };

    let wc = WNDCLASSW {
        lpfnWndProc: Some(curtain_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: CURTAIN_CLASS_NAME,
        ..Default::default()
    };

    // SAFETY: registering static class name once per process.
    let atom = unsafe { RegisterClassW(&wc) };
    if atom == 0 {
        let err = unsafe { GetLastError() };
        if err != ERROR_CLASS_ALREADY_EXISTS {
            return Err(PlatformError::Other(format!(
                "RegisterClassW(privacy_curtain) 失败：{err:?}"
            )));
        }
    }

    let ex_style =
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT;

    // SAFETY: creates a HIDDEN topmost layered click-through popup window.
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            CURTAIN_CLASS_NAME,
            w!("YQdesk 隐私防窥屏"),
            WS_POPUP,
            bounds.x,
            bounds.y,
            bounds.width,
            bounds.height,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
        .map_err(|e| PlatformError::Other(format!("创建隐私屏窗口失败：{e}")))?
    };

    // Enforce 100% opaque physical appearance (`alpha = 255`) while keeping
    // `WS_EX_TRANSPARENT` click-through semantics intact.
    // SAFETY: `hwnd` is a valid layered top-level window created above.
    if let Err(err) = unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA) } {
        let _ = unsafe { DestroyWindow(hwnd) };
        return Err(PlatformError::Other(format!(
            "设置隐私屏不透明属性失败：{err}"
        )));
    }

    // CRITICAL SAFETY GATE: must succeed BEFORE showing the window so DXGI/WGC
    // capture never captures the curtain and blinds the remote controller.
    // SAFETY: `hwnd` is a valid top-level window owned by this thread.
    if let Err(err) = unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) } {
        let _ = unsafe { DestroyWindow(hwnd) };
        return Err(PlatformError::Other(format!(
            "当前系统不支持防采集排除（WDA_EXCLUDEFROMCAPTURE：{err}），已拒绝开启隐私屏"
        )));
    }

    Ok(hwnd)
}

unsafe extern "system" fn curtain_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: `GWLP_USERDATA` holds our thread-owned `*mut CurtainWindowCtx`.
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut CurtainWindowCtx;
    if !ptr.is_null() {
        match msg {
            WM_CURTAIN_SHUTDOWN => {
                {
                    let ctx = unsafe { &mut *ptr };
                    ctx.unregister_hotkey(hwnd);
                    ctx.shared.active.store(false, Ordering::Release);
                }
                let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
                let _ = unsafe { DestroyWindow(hwnd) };
                return LRESULT(0);
            }
            WM_HOTKEY => {
                if wparam.0 == PRIVACY_EXIT_HOTKEY_ID as usize {
                    unsafe { &mut *ptr }.on_hotkey(hwnd);
                    return LRESULT(0);
                }
            }
            WM_DISPLAYCHANGE => {
                unsafe { &mut *ptr }.sync_virtual_desktop(hwnd);
                return LRESULT(0);
            }
            WM_DPICHANGED => {
                let new_dpi = (wparam.0 & 0xFFFF) as u32;
                let ctx = unsafe { &mut *ptr };
                ctx.apply_dpi(new_dpi);
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                unsafe { &*ptr }.paint(hwnd);
                return LRESULT(0);
            }
            WM_CLOSE => {
                if unsafe { &*ptr }.shared.active.load(Ordering::Acquire) {
                    return LRESULT(0);
                }
            }
            WM_SYSCOMMAND => {
                if unsafe { &*ptr }.shared.active.load(Ordering::Acquire)
                    && (wparam.0 & 0xFFF0) == SC_CLOSE as usize
                {
                    return LRESULT(0);
                }
            }
            WM_SYSKEYDOWN => {
                if unsafe { &*ptr }.shared.active.load(Ordering::Acquire)
                    && wparam.0 == VK_F4.0 as usize
                {
                    return LRESULT(0);
                }
            }
            WM_DESTROY => {
                let ctx = unsafe { &mut *ptr };
                ctx.unregister_hotkey(hwnd);
                ctx.shared.active.store(false, Ordering::Release);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_packs_bgr_colorref_correctly() {
        // `#0B0F19` -> R=0x0B, G=0x0F, B=0x19 -> COLORREF 0x00190F0B.
        assert_eq!(BG_COLOR.0, 0x0019_0F0B);
        assert_eq!(TITLE_COLOR.0, 0x00F9_F5F1);
        assert_eq!(SUBTITLE_COLOR.0, 0x00B8_A394);
    }

    #[test]
    fn primary_client_rect_centers_on_primary_monitor_for_multi_monitor_offset() {
        // Left secondary monitor (-1920..0) + primary (0..1920).
        let b = VirtualDesktopBounds {
            x: -1920,
            y: 0,
            width: 3840,
            height: 1080,
            primary_width: 1920,
            primary_height: 1080,
        };
        let r = b.primary_client_rect();
        assert_eq!((r.left, r.top, r.right, r.bottom), (1920, 0, 3840, 1080));
    }

    #[test]
    fn privacy_curtain_handle_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<PrivacyCurtainHandle>();
    }
}
