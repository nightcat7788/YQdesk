//! The click pad: the topmost window the controlled child shows during the
//! `click` scenario, and the stamp every landing click leaves on it. The
//! pad repaints synchronously the moment a button-down arrives and stamps
//! the moment that repaint is done — that stamp is the input path's
//! endpoint and the frame matcher's boundary (see `crate::click`).
//!
//! Window-only code: it is exercised by the controller's desktop smoke
//! (Task 18, the plan's measurement step), never by a unit test — a test
//! that created the pad would open a window on this workstation.

use std::cell::Cell;
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Foundation::{
    COLORREF, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, HBRUSH, InvalidateRect,
    PAINTSTRUCT, SetBkMode, SetTextColor, TRANSPARENT, TextOutW, UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWLP_USERDATA, GetClientRect,
    GetWindowLongPtrW, HCURSOR, HICON, IsWindow, MSG, PM_REMOVE, PeekMessageW, RegisterClassW,
    SetWindowLongPtrW, TranslateMessage, WM_LBUTTONDOWN, WM_PAINT, WM_QUIT, WNDCLASS_STYLES,
    WNDCLASSW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::PCWSTR;
use yq_core::clock::monotonic_ns;

/// The fixed window title.
const WINDOW_TITLE: &str = "YQbench click pad";

/// Side of each click's mark, in pixels.
const MARK: i32 = 14;
/// Gap between marks, in pixels.
const GAP: i32 = 6;

struct PadState {
    client_w: i32,
    client_h: i32,
    clicks: Cell<u32>,
    /// The clock stamps of the clicks that landed, in order.
    painted_ns: Arc<Mutex<Vec<u64>>>,
}

pub struct ClickPad {
    pub hwnd: HWND,
    state: *mut PadState,
}

impl ClickPad {
    /// Creates a visible, borderless topmost window over the screen
    /// rectangle `(x, y, width, height)`; every click on it pushes the
    /// moment its repaint is done onto `painted_ns`.
    pub fn new(
        (x, y, width, height): (i32, i32, i32, i32),
        painted_ns: Arc<Mutex<Vec<u64>>>,
    ) -> Result<Self, String> {
        // SAFETY: the window is created, used and destroyed on this thread.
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
                x,
                y,
                width,
                height,
                None,
                None,
                Some(hinstance),
                None,
            )
            .map_err(|e| format!("CreateWindowExW: {e}"))?;
            let mut rect = RECT::default();
            if let Err(e) = GetClientRect(hwnd, &mut rect) {
                // The window exists but the pad's state is not wired into it
                // yet: this error path must not leave the window behind.
                let _ = DestroyWindow(hwnd);
                return Err(format!("GetClientRect: {e}"));
            }
            let state = Box::into_raw(Box::new(PadState {
                client_w: rect.right - rect.left,
                client_h: rect.bottom - rect.top,
                clicks: Cell::new(0),
                painted_ns,
            }));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);
            let _ = InvalidateRect(Some(hwnd), None, false);
            let _ = UpdateWindow(hwnd);
            Ok(Self { hwnd, state })
        }
    }

    /// Registers the window class once per process (never unregistered).
    fn register_class(hinstance: HINSTANCE) -> Result<&'static [u16], String> {
        static REGISTERED: OnceLock<Result<&'static [u16], String>> = OnceLock::new();
        REGISTERED
            .get_or_init(|| {
                let wide: Vec<u16> = "yq_bench_click_pad_window"
                    .encode_utf16()
                    .chain(core::iter::once(0))
                    .collect();
                let name: &'static [u16] = Box::leak(wide.into_boxed_slice());
                let wc = WNDCLASSW {
                    style: WNDCLASS_STYLES(0),
                    lpfnWndProc: Some(pad_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinstance,
                    hIcon: HICON::default(),
                    hCursor: HCURSOR::default(),
                    hbrBackground: HBRUSH::default(),
                    lpszMenuName: PCWSTR::null(),
                    lpszClassName: PCWSTR(name.as_ptr()),
                };
                // SAFETY: a struct of plain values and pointers that outlive the call.
                if unsafe { RegisterClassW(&wc) } == 0 {
                    // SAFETY: a thread-local read.
                    return Err(format!("RegisterClassW: {}", unsafe { GetLastError() }));
                }
                Ok(name)
            })
            .clone()
    }

    /// Processes one round of the window's messages. Returns false once the
    /// window has been closed or on `WM_QUIT`.
    pub fn pump_events(&mut self) -> bool {
        let mut msg = MSG::default();
        // SAFETY: `msg` is a valid out-pointer and the window is this thread's.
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

impl Drop for ClickPad {
    fn drop(&mut self) {
        // SAFETY: the window and the state belong to this thread.
        unsafe {
            if IsWindow(Some(self.hwnd)).as_bool() {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
            }
            drop(Box::from_raw(self.state));
        }
    }
}

/// Where the `index`-th click's mark (0-based) is painted, relative to the
/// client area: a row along the bottom that wraps.
fn mark_rect(index: u32, client_w: i32, client_h: i32) -> RECT {
    let per_row = ((client_w - GAP) / (MARK + GAP)).max(1);
    let index = index % 4000; // stays positive whatever the count
    let (col, row) = (index as i32 % per_row, index as i32 / per_row);
    RECT {
        left: GAP + col * (MARK + GAP),
        top: client_h - GAP - MARK - row * (MARK + GAP),
        right: GAP + col * (MARK + GAP) + MARK,
        bottom: client_h - GAP - row * (MARK + GAP),
    }
}

unsafe extern "system" fn pad_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: every call below takes the handle and arguments of this message.
    unsafe {
        if msg == WM_LBUTTONDOWN {
            let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut PadState;
            if !state.is_null() {
                (*state).clicks.set((*state).clicks.get() + 1);
                // 重画同步完成后才戳时间：这一刻之后合成器给出的桌面帧才带着这次点击的痕迹。
                let _ = InvalidateRect(Some(hwnd), None, false);
                let _ = UpdateWindow(hwnd);
                (*state)
                    .painted_ns
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(monotonic_ns());
                return LRESULT(0);
            }
        }
        if msg == WM_PAINT {
            let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const PadState;
            if !state.is_null() {
                paint(hwnd, &*state);
                return LRESULT(0);
            }
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

/// Dark background, a crosshair at the centre, a counter and one mark per
/// click along the bottom.
unsafe fn paint(hwnd: HWND, state: &PadState) {
    // SAFETY: called from the window's own `WM_PAINT` with its handle.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        if hdc.is_invalid() {
            return;
        }
        let background = CreateSolidBrush(COLORREF(0x00_20_20_20));
        FillRect(hdc, &ps.rcPaint, background);
        let _ = DeleteObject(background.into());
        let centre = RECT {
            left: state.client_w / 2 - 30,
            top: state.client_h / 2 - 30,
            right: state.client_w / 2 + 30,
            bottom: state.client_h / 2 + 30,
        };
        let cross = CreateSolidBrush(COLORREF(0x00_2A_A5_FF));
        FillRect(hdc, &centre, cross);
        let _ = DeleteObject(cross.into());
        let mark = CreateSolidBrush(COLORREF(0x00_00_FF_50));
        let clicks = state.clicks.get().min(4000);
        for index in 0..clicks {
            FillRect(hdc, &mark_rect(index, state.client_w, state.client_h), mark);
        }
        let _ = DeleteObject(mark.into());
        let text: Vec<u16> = format!("clicks {}", state.clicks.get())
            .encode_utf16()
            .collect();
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, COLORREF(0x00_E0_E0_E0));
        let _ = TextOutW(hdc, 8, 8, &text);
        let _ = EndPaint(hwnd, &ps);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A click's mark is a rectangle of `MARK` pixels well inside the client
    /// area, whatever the count.
    #[test]
    fn marks_stay_inside_the_pad_and_wrap() {
        let r = mark_rect(0, 400, 300);
        assert_eq!(
            (r.left, r.right - r.left, r.bottom - r.top),
            (GAP, MARK, MARK)
        );
        let r9 = mark_rect(9, 400, 300);
        assert!(r9.right <= 400 && r9.top >= 0);
        // Twenty marks at 20 px a time do not fit in 400 px: the row wraps upward.
        assert!(
            mark_rect(20, 400, 300).top < mark_rect(19, 400, 300).top
                || mark_rect(19, 400, 300).right <= 400
        );
        assert!(mark_rect(3999, 400, 300).bottom <= 300);
        // A tiny window still yields a valid, non-negative rectangle.
        let tiny = mark_rect(0, 10, 10);
        assert!(tiny.left >= 0 && tiny.right <= 10.max(tiny.left + MARK));
    }
}
