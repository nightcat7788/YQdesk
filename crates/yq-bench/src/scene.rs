//! The animated test window the capture films during a measurement run.
//! Rewritten from the spike's `AnimWindow`
//! (`spikes/media-loop/src/anim_window.rs`; `crates/` must not depend on
//! the spikes): the spike has a bordered `WS_OVERLAPPEDWINDOW` window with
//! no explicit position, this one is a borderless `WS_POPUP`, pinned
//! topmost via `WS_EX_TOPMOST`, created at an explicit (0, 0). The content
//! is diagonal stripes scrolling with the frame number plus a frame
//! counter, so the desktop keeps producing fresh frames for the capture.

use std::cell::Cell;
use std::sync::OnceLock;

use windows::Win32::Foundation::{
    COLORREF, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreatePen, CreateSolidBrush, DeleteObject, EndPaint, FillRect, HBRUSH,
    InvalidateRect, LineTo, MoveToEx, PAINTSTRUCT, PS_SOLID, SelectObject, SetBkMode, SetTextColor,
    TRANSPARENT, TextOutW, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetClientRect,
    GetWindowLongPtrW, HCURSOR, HICON, IsWindow, MSG, PM_REMOVE, PeekMessageW, RegisterClassW,
    SetWindowLongPtrW, TranslateMessage, WM_PAINT, WM_QUIT, WNDCLASS_STYLES, WNDCLASSW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::PCWSTR;

/// The fixed window title; `capture_exclude` and the scenarios address the
/// window by it.
const WINDOW_TITLE: &str = "YQbench scene";

/// Distance between stripe center lines, in pixels.
const STRIPE_PERIOD: i32 = 48;
/// Stripe thickness, in pixels.
const STRIPE_WIDTH: i32 = 12;
/// Horizontal scroll per frame, in pixels.
const SCROLL_PER_FRAME: i32 = 6;

/// What the window proc needs to paint: the client size (fixed at
/// creation) and the current frame number.
struct SceneState {
    client_w: i32,
    client_h: i32,
    frame: Cell<u32>,
}

pub struct SceneWindow {
    /// The native window handle; the window is destroyed when this
    /// `SceneWindow` is dropped.
    pub hwnd: HWND,
    state: *mut SceneState,
}

impl SceneWindow {
    /// Creates a visible, borderless `width` x `height` window at screen
    /// position (0, 0), pinned on top so the animation stays visible on
    /// the captured screen.
    pub fn new(width: u32, height: u32) -> Result<Self, String> {
        unsafe {
            let hmodule = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
            let hinstance = HINSTANCE(hmodule.0);
            let class_name = Self::register_class(hinstance)?;
            let title_wide: Vec<u16> = WINDOW_TITLE
                .encode_utf16()
                .chain(core::iter::once(0))
                .collect();
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title_wide.as_ptr()),
                WS_POPUP | WS_VISIBLE,
                // 显式位置 (0,0)：主屏左上角，不依赖窗口管理器的摆放。
                0,
                0,
                width as i32,
                height as i32,
                None,
                None,
                Some(hinstance),
                None,
            )
            .map_err(|e| format!("CreateWindowExW: {e}"))?;

            let mut rect = RECT::default();
            GetClientRect(hwnd, &mut rect).map_err(|e| format!("GetClientRect: {e}"))?;
            let state = Box::into_raw(Box::new(SceneState {
                client_w: rect.right - rect.left,
                client_h: rect.bottom - rect.top,
                frame: Cell::new(0),
            }));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);

            // Paint frame 0 right away, so a capture session started after
            // SceneWindow::new sees changed content from the first tick.
            let _ = InvalidateRect(Some(hwnd), None, false);
            let _ = UpdateWindow(hwnd);

            Ok(Self { hwnd, state })
        }
    }

    /// Registers the window class once per process; the class is never
    /// unregistered, so any number of `SceneWindow` instances can be
    /// created afterwards — sequential or concurrent. A genuine
    /// `RegisterClassW` failure is remembered and returned to every later
    /// caller.
    fn register_class(hinstance: HINSTANCE) -> Result<&'static [u16], String> {
        static REGISTERED: OnceLock<Result<&'static [u16], String>> = OnceLock::new();
        REGISTERED
            .get_or_init(|| {
                // The class name is leaked on purpose: Windows may reference
                // it for the rest of the process.
                let wide = "yq_bench_scene_window"
                    .encode_utf16()
                    .chain(core::iter::once(0))
                    .collect::<Vec<_>>();
                let name: &'static [u16] = Box::leak(wide.into_boxed_slice());
                let wc = WNDCLASSW {
                    style: WNDCLASS_STYLES(0),
                    lpfnWndProc: Some(scene_wnd_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinstance,
                    hIcon: HICON::default(),
                    hCursor: HCURSOR::default(),
                    hbrBackground: HBRUSH::default(),
                    lpszMenuName: PCWSTR::null(),
                    lpszClassName: PCWSTR(name.as_ptr()),
                };
                if unsafe { RegisterClassW(&wc) } == 0 {
                    return Err(format!("RegisterClassW: {}", unsafe { GetLastError() }));
                }
                Ok(name)
            })
            .clone()
    }

    /// Stores the picture for `frame` and repaints synchronously:
    /// `UpdateWindow` runs WM_PAINT before returning, so the tick rate is
    /// the rate at which screen content actually changes.
    pub fn tick(&mut self, frame: u32) {
        let state = unsafe { &*self.state };
        state.frame.set(frame);
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
            let _ = UpdateWindow(self.hwnd);
        }
    }

    /// Processes one round of the window's messages. Returns false once
    /// the window has been closed (a WM_CLOSE went through the default
    /// proc and destroyed it) or on WM_QUIT.
    pub fn pump_events(&mut self) -> bool {
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, Some(self.hwnd), 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return false;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            IsWindow(Some(self.hwnd)).as_bool()
        }
    }
}

impl Drop for SceneWindow {
    fn drop(&mut self) {
        unsafe {
            // Detach the paint state and destroy the window, unless it was
            // already closed externally. The window class itself stays
            // registered: it lives for the whole process (see
            // `register_class`), so later instances keep working.
            if IsWindow(Some(self.hwnd)).as_bool() {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
            }
            drop(Box::from_raw(self.state));
        }
    }
}

unsafe extern "system" fn scene_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if msg == WM_PAINT {
            let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const SceneState;
            if !state.is_null() {
                paint(hwnd, &*state);
                return LRESULT(0);
            }
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

/// Fills the window dark, paints the diagonal stripes scrolled to the
/// current frame, and writes the frame counter top-left.
unsafe fn paint(hwnd: HWND, state: &SceneState) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        if hdc.is_invalid() {
            return;
        }
        let background = CreateSolidBrush(COLORREF(0x00_20_20_20));
        FillRect(hdc, &ps.rcPaint, background);
        let _ = DeleteObject(background.into());

        // 45-degree stripes: each line runs from (x, 0) to (x + h, h), so
        // stepping x by STRIPE_PERIOD tiles the client. The whole pattern
        // shifts right with the frame number and wraps at STRIPE_PERIOD.
        let pen = CreatePen(PS_SOLID, STRIPE_WIDTH, COLORREF(0x00_2A_A5_FF));
        let old_pen = SelectObject(hdc, pen.into());
        let span = state.client_w + state.client_h;
        let mut x = (state.frame.get() as i32 * SCROLL_PER_FRAME) % STRIPE_PERIOD - STRIPE_PERIOD;
        while x < span {
            let _ = MoveToEx(hdc, x, 0, None);
            let _ = LineTo(hdc, x + state.client_h, state.client_h);
            x += STRIPE_PERIOD;
        }
        let _ = SelectObject(hdc, old_pen);
        let _ = DeleteObject(pen.into());

        let text: Vec<u16> = format!("frame {}", state.frame.get())
            .encode_utf16()
            .collect();
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, COLORREF(0x00_E0_E0_E0));
        let _ = TextOutW(hdc, 8, 8, &text);

        let _ = EndPaint(hwnd, &ps);
    }
}
