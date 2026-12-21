//! The injector's desktop tests. All three call `SendInput`, so none runs
//! by default:
//! `cargo test -p yq-platform-windows -j 6 --test input_inject -- --ignored --nocapture --test-threads 1`
//! Run them only on an unlocked desktop with the user away. The first test
//! swallows what it injects with low-level hooks before any window sees it;
//! the second and third ones inject onto the test's own topmost window, so
//! an event the filter missed still lands on that window alone, and the
//! third one only clicks after its first assertions proved the filter
//! drops tagged clicks. None injects a wheel notch.
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT, SendInput,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
    GetForegroundWindow, GetSystemMetrics, HCURSOR, HICON, HWND_TOPMOST, MSG, PM_REMOVE,
    PeekMessageW, RegisterClassExW, SM_CXSCREEN, SM_CYCAPTION, SM_CYSCREEN, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetCursorPos, SetForegroundWindow, SetWindowPos,
    TranslateMessage, WINDOW_EX_STYLE, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_MOUSEMOVE, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMBUTTONDOWN, WM_NCMBUTTONUP,
    WM_NCRBUTTONDOWN, WM_NCRBUTTONUP, WM_NCXBUTTONDOWN, WM_NCXBUTTONUP, WM_XBUTTONDOWN,
    WNDCLASSEXW, WS_CAPTION, WS_POPUP, WS_VISIBLE,
};
use yq_core::platform::InputInjector;
use yq_core::protocol::{InputKind, MouseButton};
use yq_platform_windows::input::{InjectedInputFilter, SendInputInjector};

static SEEN_MOUSE: AtomicUsize = AtomicUsize::new(0);
static SEEN_KEYS: AtomicUsize = AtomicUsize::new(0);
static SEEN_LDOWN: AtomicUsize = AtomicUsize::new(0);
static SEEN_DBLCLK: AtomicUsize = AtomicUsize::new(0);
static SEEN_NC_BUTTON: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn probe_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEMOVE | WM_XBUTTONDOWN => {
            SEEN_MOUSE.fetch_add(1, Ordering::SeqCst);
        }
        WM_KEYDOWN | WM_KEYUP => {
            SEEN_KEYS.fetch_add(1, Ordering::SeqCst);
        }
        WM_LBUTTONDOWN => {
            SEEN_LDOWN.fetch_add(1, Ordering::SeqCst);
        }
        WM_LBUTTONDBLCLK => {
            SEEN_DBLCLK.fetch_add(1, Ordering::SeqCst);
        }
        WM_NCLBUTTONDOWN | WM_NCLBUTTONUP | WM_NCRBUTTONDOWN | WM_NCRBUTTONUP
        | WM_NCMBUTTONDOWN | WM_NCMBUTTONUP | WM_NCXBUTTONDOWN | WM_NCXBUTTONUP => {
            SEEN_NC_BUTTON.fetch_add(1, Ordering::SeqCst);
        }
        _ => {}
    }
    // SAFETY: default processing for a window this test owns.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// A topmost empty window over the centre of the primary screen, made the
/// foreground window. Fails when it cannot take the foreground: keys go to
/// the foreground window, and the test must not inject keys into any other
/// program. The caller pumps and destroys the window on this same thread.
fn probe_window() -> Result<HWND, String> {
    let class_name: Vec<u16> = "yq_inject_probe_window"
        .encode_utf16()
        .chain(core::iter::once(0))
        .collect();
    // SAFETY: every call below is made on this thread with arguments built
    // here; the window this builds stays on this thread.
    unsafe {
        let hmodule = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            // CS_DBLCLKS so the system really builds double clicks from two
            // quick tagged clicks: the filter must still drop them.
            style: CS_DBLCLKS,
            lpfnWndProc: Some(probe_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: HINSTANCE(hmodule.0),
            hIcon: HICON::default(),
            hCursor: HCURSOR::default(),
            hbrBackground: HBRUSH::default(),
            lpszMenuName: windows::core::PCWSTR::null(),
            lpszClassName: windows::core::PCWSTR(class_name.as_ptr()),
            hIconSm: HICON::default(),
        };
        if RegisterClassExW(&wc) == 0 {
            // Two of these tests each build a probe window; the second
            // registration of an identical class is fine to ignore.
            let error = GetLastError();
            if error != ERROR_CLASS_ALREADY_EXISTS {
                return Err(format!("RegisterClassExW: {error}"));
            }
        }
        let (screen_w, screen_h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let (width, height) = (400i32, 300i32);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            windows::core::PCWSTR(class_name.as_ptr()),
            windows::core::PCWSTR::null(),
            WS_POPUP | WS_VISIBLE | WS_CAPTION,
            (screen_w - width) / 2,
            (screen_h - height) / 2,
            width,
            height,
            None,
            None,
            Some(HINSTANCE(hmodule.0)),
            None,
        )
        .map_err(|e| format!("CreateWindowExW: {e}"))?;
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
        .map_err(|e| format!("SetWindowPos: {e}"))?;
        let _ = SetForegroundWindow(hwnd);
        pump(200);
        if GetForegroundWindow() != hwnd {
            let _ = DestroyWindow(hwnd);
            return Err("the probe window could not become the foreground window".into());
        }
        Ok(hwnd)
    }
}

/// A pixel on the primary screen as the injector's absolute axis (0..65535
/// maps to 0..length-1).
fn axis(pixel: i32, size: i32) -> u16 {
    (f64::from(pixel) / f64::from(size - 1) * 65535.0)
        .round()
        .clamp(0.0, 65535.0) as u16
}

fn pump(ms: u64) {
    let until = Instant::now() + Duration::from_millis(ms);
    let mut msg = MSG::default();
    loop {
        // SAFETY: `msg` is a valid out-pointer; the probe window belongs to this thread.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() } {
            // SAFETY: as above; the message was just taken off this queue.
            unsafe {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        }
        if Instant::now() >= until {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn cursor_pos() -> POINT {
    let mut point = POINT::default();
    // SAFETY: writes through the valid pointer given.
    unsafe { GetCursorPos(&mut point).expect("GetCursorPos") };
    point
}

/// Injected events carry the tag where the low-level hooks see it, and the
/// hooks keep them from every window.
#[test]
#[ignore = "需要桌面会话，且用户不能在操作（会注入输入）"]
fn tagged_injection_is_swallowed_and_never_reaches_a_window() {
    let _serial = support::serial();
    let shield = support::Shield::install().expect("low-level hooks");
    let mut injector = SendInputInjector::new();
    // One pair of side-button events first (harmless on any window): the
    // hooks must prove they see the tag before anything else is injected.
    for down in [true, false] {
        injector
            .inject(&InputKind::MouseButton {
                button: MouseButton::X1,
                down,
                x: 0,
                y: 0,
            })
            .unwrap();
    }
    support::pump(300);
    assert_eq!(
        support::swallowed(),
        (2, 0),
        "the hooks did not see the tag on the first pair; nothing else was injected"
    );
    // The tag is visible to the hooks: now the rest — a move to the primary
    // screen's top-left corner and F15 (scan 0x66), which no program uses.
    injector
        .inject(&InputKind::MouseMove { x: 0, y: 0 })
        .unwrap();
    injector
        .inject(&InputKind::KeyDown {
            scan: 0x66,
            extended: false,
        })
        .unwrap();
    injector
        .inject(&InputKind::KeyUp {
            scan: 0x66,
            extended: false,
        })
        .unwrap();
    support::pump(300);
    assert_eq!(support::swallowed(), (3, 2));
    drop(shield);
}

/// A window with the filter never receives tagged input; untagged input
/// still reaches it.
#[test]
#[ignore = "需要桌面会话，且用户不能在操作（会注入输入）"]
fn the_window_filter_drops_tagged_input_and_passes_untagged() {
    let _serial = support::serial();
    let saved = cursor_pos();
    {
        let hwnd = probe_window().expect("probe window");
        let filter = InjectedInputFilter::install(hwnd).expect("subclass");
        // SAFETY: two argument-only queries.
        let screen = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        let center = (axis(screen.0 / 2, screen.0), axis(screen.1 / 2, screen.1));
        let mut injector = SendInputInjector::new();
        injector
            .inject(&InputKind::MouseMove {
                x: center.0,
                y: center.1,
            })
            .unwrap();
        for down in [true, false] {
            injector
                .inject(&InputKind::MouseButton {
                    button: MouseButton::X1,
                    down,
                    x: center.0,
                    y: center.1,
                })
                .unwrap();
        }
        injector
            .inject(&InputKind::KeyDown {
                scan: 0x66,
                extended: false,
            })
            .unwrap();
        injector
            .inject(&InputKind::KeyUp {
                scan: 0x66,
                extended: false,
            })
            .unwrap();
        pump(400);
        assert_eq!(
            SEEN_MOUSE.load(Ordering::SeqCst),
            0,
            "tagged mouse input reached the filtered window"
        );
        assert_eq!(
            SEEN_KEYS.load(Ordering::SeqCst),
            0,
            "tagged key input reached the filtered window"
        );
        // The injection did happen: the cursor sits at the window's centre.
        let now = cursor_pos();
        assert!(
            (now.x - screen.0 / 2).abs() <= 2 && (now.y - screen.1 / 2).abs() <= 2,
            "the cursor is at {}, {} instead of {}, {}",
            now.x,
            now.y,
            screen.0 / 2,
            screen.1 / 2
        );
        // The control: an untagged one-pixel move (built by hand; the
        // injector always tags) must reach the window.
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 1,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        // SAFETY: one `INPUT` of the type's own size.
        assert_eq!(
            unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) },
            1
        );
        pump(300);
        assert!(
            SEEN_MOUSE.load(Ordering::SeqCst) >= 1,
            "untagged input did not reach the window: the filter is eating everything"
        );
        drop(filter);
        // SAFETY: the probe window belongs to this thread; two integers.
        unsafe {
            let _ = DestroyWindow(hwnd);
            let _ = SetCursorPos(saved.x, saved.y);
        }
    }
}

/// With the filter, neither a double click nor a click on the window's own
/// title bar reaches it: the tagged double-click and non-client message
/// families are dropped like every other tagged input. The title-bar click
/// is only sent once the client clicks above already proved the filter
/// drops tagged input, because an unfiltered `WM_NCLBUTTONDOWN` would
/// start a system move loop on this window.
#[test]
#[ignore = "需要桌面会话，且用户不能在操作（会注入输入）"]
fn tagged_double_clicks_and_title_bar_clicks_never_reach_the_filtered_window() {
    let _serial = support::serial();
    let saved = cursor_pos();
    {
        let hwnd = probe_window().expect("probe window");
        let filter = InjectedInputFilter::install(hwnd).expect("subclass");
        // SAFETY: three argument-only queries.
        let (screen_w, screen_h, caption_h) = unsafe {
            (
                GetSystemMetrics(SM_CXSCREEN),
                GetSystemMetrics(SM_CYSCREEN),
                GetSystemMetrics(SM_CYCAPTION),
            )
        };
        let centre = (axis(screen_w / 2, screen_w), axis(screen_h / 2, screen_h));
        // The probe is 400x300 over the screen centre; its caption zone
        // sits at the top of the window.
        let caption = (
            centre.0,
            axis((screen_h - 300) / 2 + caption_h / 2, screen_h),
        );
        let mut injector = SendInputInjector::new();
        // Two tagged left clicks in quick succession at the window's
        // centre: on a CS_DBLCLKS class the system turns these into a
        // WM_LBUTTONDBLCLK unless the filter drops it.
        for _ in 0..2 {
            injector
                .inject(&InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: true,
                    x: centre.0,
                    y: centre.1,
                })
                .unwrap();
            injector
                .inject(&InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: false,
                    x: centre.0,
                    y: centre.1,
                })
                .unwrap();
        }
        pump(400);
        // The fail-safe gate: not one tagged press arrived, so none could
        // pair into a double click.
        assert_eq!(
            SEEN_LDOWN.load(Ordering::SeqCst),
            0,
            "tagged left clicks reached the filtered window"
        );
        assert_eq!(
            SEEN_DBLCLK.load(Ordering::SeqCst),
            0,
            "a tagged double click reached the filtered window"
        );
        // A tagged click on the probe's own title bar.
        injector
            .inject(&InputKind::MouseButton {
                button: MouseButton::Left,
                down: true,
                x: caption.0,
                y: caption.1,
            })
            .unwrap();
        injector
            .inject(&InputKind::MouseButton {
                button: MouseButton::Left,
                down: false,
                x: caption.0,
                y: caption.1,
            })
            .unwrap();
        pump(400);
        assert_eq!(
            SEEN_NC_BUTTON.load(Ordering::SeqCst),
            0,
            "a tagged non-client click reached the filtered window"
        );
        drop(filter);
        // SAFETY: the probe window belongs to this thread; two integers.
        unsafe {
            let _ = DestroyWindow(hwnd);
            let _ = SetCursorPos(saved.x, saved.y);
        }
    }
}
