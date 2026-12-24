//! A small GDI window with a moving colored block. The desktop only yields
//! capture frames when its content changes, so the capture tests drive this
//! window: `tick` moves the block and repaints synchronously, `pump_events`
//! drains the message queue between ticks. Ported from the phase 0
//! `media-loop` spike (`anim_window.rs`).

use std::cell::Cell;
use std::sync::OnceLock;

use windows::Win32::Foundation::{
    COLORREF, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, RECT,
    WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, HBRUSH, InvalidateRect,
    PAINTSTRUCT, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetClientRect,
    GetWindowLongPtrW, HCURSOR, HICON, HWND_TOPMOST, MSG, PM_REMOVE, PeekMessageW, RegisterClassW,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos,
    TranslateMessage, UnregisterClassW, WINDOW_EX_STYLE, WM_PAINT, WM_QUIT, WNDCLASS_STYLES,
    WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

/// Side length of the moving block, in logical pixels.
const BLOCK: i32 = 32;

/// What the window proc needs to paint: the client size (fixed at creation)
/// and the block's current position.
struct AnimState {
    client_w: i32,
    client_h: i32,
    block: Cell<(i32, i32)>,
}

pub struct AnimWindow {
    /// The native window handle; the window is destroyed when this
    /// `AnimWindow` is dropped.
    pub hwnd: HWND,
    class_name: &'static [u16],
    hinstance: HINSTANCE,
    state: *mut AnimState,
}

impl AnimWindow {
    /// Creates a visible `width` x `height` (logical pixels; this process is
    /// not DPI-aware) window on the primary monitor, pinned on top of other
    /// windows so the animation stays visible on the captured screen.
    pub fn new(width: u32, height: u32) -> Result<Self, String> {
        unsafe {
            let hmodule = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
            let hinstance = HINSTANCE(hmodule.0);
            let class_name = Self::register_class(hinstance)?;
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_name.as_ptr()),
                w!("media-loop anim"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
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
            let state = Box::into_raw(Box::new(AnimState {
                client_w: rect.right - rect.left,
                client_h: rect.bottom - rect.top,
                block: Cell::new((0, 0)),
            }));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
            .map_err(|e| format!("SetWindowPos: {e}"))?;

            // Paint the first frame right away, so a capture session started
            // after AnimWindow::new sees changed content from the first tick.
            let _ = InvalidateRect(Some(hwnd), None, false);
            let _ = UpdateWindow(hwnd);

            Ok(Self {
                hwnd,
                class_name,
                hinstance,
                state,
            })
        }
    }

    /// Registers the window class once per process. The class name is leaked
    /// on purpose: Windows may reference it for the rest of the process.
    fn register_class(hinstance: HINSTANCE) -> Result<&'static [u16], String> {
        static CLASS_NAME: OnceLock<&'static [u16]> = OnceLock::new();
        let name = CLASS_NAME.get_or_init(|| {
            let wide = "media_loop_anim_window"
                .encode_utf16()
                .chain(core::iter::once(0))
                .collect::<Vec<_>>();
            Box::leak(wide.into_boxed_slice()) as &'static [u16]
        });
        let wc = WNDCLASSW {
            style: WNDCLASS_STYLES(0),
            lpfnWndProc: Some(anim_wnd_proc),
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
            // A second AnimWindow in one process just reuses the class.
            let err = unsafe { GetLastError() };
            if err != ERROR_CLASS_ALREADY_EXISTS {
                return Err(format!("RegisterClassW: {err}"));
            }
        }
        Ok(name)
    }

    /// Moves the block to its position for `frame_no` and repaints. The
    /// movement invalidates the window, so the compositor gets new content
    /// to capture on every call.
    pub fn tick(&mut self, frame_no: u32) {
        let state = unsafe { &*self.state };
        let max_x = (state.client_w - BLOCK).max(1);
        let max_y = (state.client_h - BLOCK).max(1);
        let x = (frame_no as i32 * 13) % max_x;
        let y = (frame_no as i32 * 7) % max_y;
        state.block.set((x, y));
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
            // UpdateWindow runs WM_PAINT synchronously: the pixels are on
            // screen by the time tick returns, so the tick rate is the rate
            // at which screen content actually changes.
            let _ = UpdateWindow(self.hwnd);
        }
    }

    /// Dispatches the window's pending messages. Returns false on WM_QUIT,
    /// which this code path never posts in practice.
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
        }
        true
    }
}

impl Drop for AnimWindow {
    fn drop(&mut self) {
        unsafe {
            // Detach the paint state first so a message arriving during
            // destruction cannot touch freed memory.
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
            let _ = UnregisterClassW(PCWSTR(self.class_name.as_ptr()), Some(self.hinstance));
            drop(Box::from_raw(self.state));
        }
    }
}

unsafe extern "system" fn anim_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if msg == WM_PAINT {
            let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const AnimState;
            if !state.is_null() {
                paint(hwnd, &*state);
                return LRESULT(0);
            }
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

/// Fills the window dark and paints the block at its current position.
unsafe fn paint(hwnd: HWND, state: &AnimState) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        if hdc.is_invalid() {
            return;
        }
        let background = CreateSolidBrush(COLORREF(0x00_20_20_20));
        let block = CreateSolidBrush(COLORREF(0x00_2A_A5_FF));
        FillRect(hdc, &ps.rcPaint, background);
        let (x, y) = state.block.get();
        let rect = RECT {
            left: x,
            top: y,
            right: x + BLOCK,
            bottom: y + BLOCK,
        };
        FillRect(hdc, &rect, block);
        let _ = DeleteObject(background.into());
        let _ = DeleteObject(block.into());
        let _ = EndPaint(hwnd, &ps);
    }
}
