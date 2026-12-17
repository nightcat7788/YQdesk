//! A plain top-level Win32 window for the direct D3D11 present path: the
//! swap chain is created against its HWND, so unlike the Slint window this
//! one lives on the thread that presents to it. `pump_events` drains the
//! message queue without blocking and reports whether the window is still
//! open; `Drop` destroys the window so a run never leaves one behind.

use std::cell::Cell;
use std::sync::OnceLock;

use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRect, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, HCURSOR, HICON, MSG,
    PM_REMOVE, PeekMessageW, RegisterClassW, SetWindowLongPtrW, TranslateMessage, UnregisterClassW,
    WINDOW_EX_STYLE, WM_CLOSE, WNDCLASS_STYLES, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::PCWSTR;

/// What the window proc tracks across messages: whether the user closed
/// the window (WM_CLOSE), read by `pump_events`.
struct WindowState {
    closed: Cell<bool>,
}

pub struct Win32Window {
    /// The native window handle; the window is destroyed when this
    /// `Win32Window` is dropped.
    pub hwnd: HWND,
    /// The *requested* client-area width in pixels - what the swap chain
    /// targets. The OS clamps the actual client area when this does not
    /// fit the screen (`actual_client` reports what the window got;
    /// `DXGI_SCALING_STRETCH` bridges the difference).
    pub width: u32,
    /// The *requested* client-area height in pixels.
    pub height: u32,
    /// The client area the window actually received after any OS clamp.
    actual_client: (u32, u32),
    class_name: &'static [u16],
    hinstance: HINSTANCE,
    state: *mut WindowState,
}

impl Win32Window {
    /// Creates a visible `width` x `height` (client area) window with the
    /// given title. A normal overlapped window, not topmost: it sits on the
    /// user's desktop like any application window.
    pub fn new(title: &str, width: u32, height: u32) -> Result<Self, String> {
        unsafe {
            let hmodule = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
            let hinstance = HINSTANCE(hmodule.0);
            let class_name = Self::register_class(hinstance)?;

            // Size the outer window so the client area is exactly the
            // requested size: the swap chain covers the client area.
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: width as i32,
                bottom: height as i32,
            };
            AdjustWindowRect(&mut rect, WS_OVERLAPPEDWINDOW, false)
                .map_err(|e| format!("AdjustWindowRect: {e}"))?;
            let outer_w = rect.right - rect.left;
            let outer_h = rect.bottom - rect.top;

            let mut wide_title = title.encode_utf16().collect::<Vec<_>>();
            wide_title.push(0);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_name.as_ptr()),
                PCWSTR(wide_title.as_ptr()),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                outer_w,
                outer_h,
                None,
                None,
                Some(hinstance),
                None,
            )
            .map_err(|e| format!("CreateWindowExW: {e}"))?;

            let state = Box::into_raw(Box::new(WindowState {
                closed: Cell::new(false),
            }));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize);

            // Report the client area the window actually got. On a screen
            // smaller than the requested frame Windows clamps the outer
            // window; that is fine here - the swap chain keeps the
            // requested size and `DXGI_SCALING_STRETCH` fits it to the
            // client area, so the measured stages are unaffected.
            let mut client = RECT::default();
            if let Err(e) = GetClientRect(hwnd, &mut client) {
                // `Self` was never constructed, so its `Drop` will not run;
                // tear the window down by hand before bailing out.
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
                let _ = UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(hinstance));
                drop(Box::from_raw(state));
                return Err(format!("GetClientRect: {e}"));
            }
            let client_w = (client.right - client.left) as u32;
            let client_h = (client.bottom - client.top) as u32;
            if client_w != width || client_h != height {
                println!(
                    "win32_window: client area {client_w}x{client_h} != requested \
                     {width}x{height}; the swap chain keeps {width}x{height} and \
                     is stretched to fit"
                );
            }

            Ok(Self {
                hwnd,
                actual_client: (client_w, client_h),
                width,
                height,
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
            let wide = "media_loop_win32_window"
                .encode_utf16()
                .chain(core::iter::once(0))
                .collect::<Vec<_>>();
            Box::leak(wide.into_boxed_slice()) as &'static [u16]
        });
        let wc = WNDCLASSW {
            style: WNDCLASS_STYLES(0),
            lpfnWndProc: Some(win32_wnd_proc),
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
            // A second Win32Window in one process just reuses the class.
            let err = unsafe { GetLastError() };
            if err != ERROR_CLASS_ALREADY_EXISTS {
                return Err(format!("RegisterClassW: {err}"));
            }
        }
        Ok(name)
    }

    /// The client area the window actually received, which the OS may have
    /// clamped below the requested size on a smaller screen.
    pub fn actual_client(&self) -> (u32, u32) {
        self.actual_client
    }

    /// Dispatches the window's pending messages without blocking. Returns
    /// false once the user closed the window (WM_CLOSE).
    pub fn pump_events(&mut self) -> bool {
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, Some(self.hwnd), 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        !unsafe { (*self.state).closed.get() }
    }
}

impl Drop for Win32Window {
    fn drop(&mut self) {
        unsafe {
            // Detach the state first so a message arriving during
            // destruction cannot touch freed memory.
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
            let _ = UnregisterClassW(PCWSTR(self.class_name.as_ptr()), Some(self.hinstance));
            drop(Box::from_raw(self.state));
        }
    }
}

unsafe extern "system" fn win32_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if msg == WM_CLOSE {
            let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState;
            if !state.is_null() {
                (*state).closed.set(true);
            }
            let _ = DestroyWindow(hwnd);
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}
