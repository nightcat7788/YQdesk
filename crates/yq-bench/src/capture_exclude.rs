//! Keeps the controller's own window out of the capture so the measured
//! frames only contain the scene window.
//!
//! Why the lookup must wait (probe evidence, two runs): `spawn_ui_thread`
//! sets its `started` flag as soon as the `build` closure returns — 3 ms
//! and 31 ms after `show()` — but winit only creates the native HWND when
//! `slint::run_event_loop()` starts pumping, and the title became findable
//! 90 ms and 283 ms after `show()`. `FindWindowW` right after
//! `wait_started` therefore runs before the window exists, every time.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
};
use windows::core::PCWSTR;

/// Marks the top-level window titled `title` as excluded from screen
/// capture (`WDA_EXCLUDEFROMCAPTURE`), waiting up to `wait` for the window
/// to appear (it is looked up every 10 ms — see the module comment for why
/// the wait is needed). Errors when the window is not there in time or the
/// affinity call fails, with the reason in the message.
pub fn exclude_window_from_capture(title: &str, wait: Duration) -> Result<(), String> {
    let mut wide: Vec<u16> = title.encode_utf16().collect();
    wide.push(0);
    let find = || unsafe { FindWindowW(PCWSTR::null(), PCWSTR(wide.as_ptr())).ok() };
    let hwnd = wait_for_window(find, Duration::from_millis(10), wait).ok_or_else(|| {
        format!("FindWindowW: no top-level window titled {title:?} within {wait:?}")
    })?;
    unsafe {
        SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)
            .map_err(|e| format!("SetWindowDisplayAffinity on {title:?}: {e}"))?;
    }
    Ok(())
}

/// Polls `find` every `poll` until it returns a window or `limit` has
/// passed; `None` when no poll produced a window in time.
fn wait_for_window(
    mut find: impl FnMut() -> Option<HWND>,
    poll: Duration,
    limit: Duration,
) -> Option<HWND> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(hwnd) = find() {
            return Some(hwnd);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(poll);
    }
}

/// Creates a visible top-level window titled `title` (the scene window's
/// creation pattern, without the painting). The class is registered once
/// per process and never unregistered.
#[cfg(test)]
fn create_test_window(title: &str) -> Result<windows::Win32::Foundation::HWND, String> {
    use std::sync::OnceLock;

    use windows::Win32::Foundation::{GetLastError, HINSTANCE};
    use windows::Win32::Graphics::Gdi::HBRUSH;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, HCURSOR, HICON, RegisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE,
        WNDCLASS_STYLES, WNDCLASSW, WS_VISIBLE,
    };

    static CLASS: OnceLock<Result<&'static [u16], String>> = OnceLock::new();
    unsafe {
        let hmodule = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))?;
        let hinstance = HINSTANCE(hmodule.0);
        let class = CLASS
            .get_or_init(|| {
                // 类名有意泄漏：Windows 可能在此后整个进程生命期引用它。
                let wide = "yq_bench_capture_exclude_test"
                    .encode_utf16()
                    .chain(core::iter::once(0))
                    .collect::<Vec<_>>();
                let name: &'static [u16] = Box::leak(wide.into_boxed_slice());
                let wc = WNDCLASSW {
                    style: WNDCLASS_STYLES(0),
                    lpfnWndProc: Some(test_wnd_proc),
                    cbClsExtra: 0,
                    cbWndExtra: 0,
                    hInstance: hinstance,
                    hIcon: HICON::default(),
                    hCursor: HCURSOR::default(),
                    hbrBackground: HBRUSH::default(),
                    lpszMenuName: PCWSTR::null(),
                    lpszClassName: PCWSTR(name.as_ptr()),
                };
                if RegisterClassW(&wc) == 0 {
                    return Err(format!("RegisterClassW: {}", GetLastError()));
                }
                Ok(name)
            })
            .clone()?;
        let title_wide: Vec<u16> = title.encode_utf16().chain(core::iter::once(0)).collect();
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            PCWSTR(title_wide.as_ptr()),
            WINDOW_STYLE(0) | WS_VISIBLE,
            0,
            0,
            320,
            240,
            None,
            None,
            Some(hinstance),
            None,
        )
        .map_err(|e| format!("CreateWindowExW: {e}"))
    }
}

/// The test window's proc: everything to the default handling.
#[cfg(test)]
unsafe extern "system" fn test_wnd_proc(
    hwnd: windows::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::UI::WindowsAndMessaging::DefWindowProcW;
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, DispatchMessageW, IsWindow, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
    };

    use super::exclude_window_from_capture;
    use super::wait_for_window;

    /// A finder that starts returning the window on its third poll: the
    /// wait must return exactly that window.
    #[test]
    fn window_found_on_the_third_poll_is_returned() {
        let calls = AtomicUsize::new(0);
        let find = || {
            let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
            if n >= 3 {
                Some(HWND(0x1234 as *mut _))
            } else {
                None
            }
        };
        let hwnd = wait_for_window(find, Duration::from_millis(1), Duration::from_secs(2));
        assert_eq!(hwnd, Some(HWND(0x1234 as *mut _)));
        assert_eq!(calls.load(Ordering::SeqCst), 3, "exactly three polls");
    }

    /// A finder that never finds anything: `None` after the limit, with
    /// the polling loop actually bounded by it (no unbounded spinning).
    #[test]
    fn never_found_returns_none_within_the_limit() {
        let calls = AtomicUsize::new(0);
        let find = || {
            calls.fetch_add(1, Ordering::SeqCst);
            None
        };
        let started = std::time::Instant::now();
        let hwnd = wait_for_window(find, Duration::from_millis(2), Duration::from_millis(30));
        assert_eq!(hwnd, None, "no window appeared, so None");
        assert!(
            calls.load(Ordering::SeqCst) > 0,
            "the finder must have been polled"
        );
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(30),
            "the wait must not return before the limit passed: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_millis(2000),
            "the wait must stay bounded by the limit + one poll: {elapsed:?}"
        );
    }

    /// The real lookup against a real top-level window: `wait` finds the
    /// window once it exists and the affinity call succeeds; a wrong title
    /// with a short wait fails with the "no top-level window" error.
    /// Needs a desktop session and a window station, hence ignored.
    #[test]
    #[ignore = "需要桌面会话和显卡"]
    fn a_real_top_level_window_is_excluded_and_a_wrong_title_fails() {
        use std::sync::mpsc;

        // 标题带进程号：别的进程（其他工位上的其他 lane）可能有同名的
        // 基准窗口，绝不碰它们。
        let title = format!("YQbench capture-exclude test {}", std::process::id());
        let wrong = format!("{title} does not exist");

        // 窗口在它自己的线程上创建和销毁（窗口消息有线程亲和性，见
        // `controlled.rs` 如何持有 `SceneWindow`）；就绪和退场都有界。
        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let title_for_thread = title.clone();
        let window_thread = std::thread::Builder::new()
            .name("capture-exclude-test-window".to_string())
            .spawn(move || -> Result<(), String> {
                let hwnd = super::create_test_window(&title_for_thread)?;
                let _ = ready_tx.send(());
                // 泵消息直到收到停止信号（有界）：FindWindowW 不需要泵，
                // 但窗口活着期间做个有礼貌的邻居。
                let _ = stop_rx.recv_timeout(Duration::from_secs(30));
                let mut msg = MSG::default();
                unsafe {
                    while PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    if IsWindow(Some(hwnd)).as_bool() {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                Ok(())
            })
            .expect("spawning the window thread");
        ready_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the test window never appeared");

        let excluded = exclude_window_from_capture(&title, Duration::from_secs(1));
        assert!(
            excluded.is_ok(),
            "the window exists, so the exclusion must succeed: {excluded:?}"
        );
        let missing = exclude_window_from_capture(&wrong, Duration::from_millis(50));
        let error = missing.expect_err("a wrong title must not find a window");
        assert!(
            error.contains("no top-level window"),
            "the error must say the window was not found: {error}"
        );

        let _ = stop_tx.send(());
        // 有界 join：窗口线程卡住也不能拖死测试进程。
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !window_thread.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            window_thread.is_finished(),
            "the window thread did not stop in time"
        );
        window_thread
            .join()
            .expect("window thread panicked")
            .expect("window thread failed");
    }
}
