//! Keeps the controller's own window out of the measurement, twice over:
//! excluded from the capture, so the measured frames only contain the scene
//! window, and cloaked (`DWMWA_CLOAK`), so that DWM does not compose it —
//! which, on this machine, kept the window's presents from feeding the
//! capture.
//!
//! Why the lookup must wait (probe evidence, two runs): `spawn_ui_thread`
//! sets its `started` flag as soon as the `build` closure returns — 3 ms
//! and 31 ms after `show()` — but winit only creates the native HWND when
//! `slint::run_event_loop()` starts pumping, and the title became findable
//! 90 ms and 283 ms after `show()`. `FindWindowW` right after
//! `wait_started` therefore runs before the window exists, every time.
//!
//! Why the cloak. The exclusion takes the window's pixels out of the
//! capture but leaves its presents: the controller still presents every
//! rendered frame, and a present of a visible window is work for the
//! compositor. Every composition is a new desktop frame for the
//! duplication, and that frame is captured, encoded and sent back — on a
//! same-machine run the window can film the result of its own output.
//!
//! Two sets of observations, not to be mixed:
//!
//! - Earlier the same day, the user idle for minutes and the display's
//!   state not known, the window visible: 89 and 108 traced frames a second
//!   in two runs — before the report counted compositions — and 121
//!   compositions in one second in a third, all on a 60 Hz display (see
//!   `display`).
//! - The experiment of 2026-12-19 (scene source, `Immediate`, 1080p, ten
//!   seconds, the machine about a third busy), the window visible against
//!   cloaked, five runs each. Compositions in the busiest second: visible
//!   63, 74, 92 (over the refresh) and 55, 56; cloaked 60, 61, 61, 61, 61.
//!   Frames a second, by the median frame interval and by the trace count:
//!   visible 30.3–66.5 and 21.5–48.8, cloaked 56.3–57.6 and 36.9–48.9. In
//!   the cloaked runs every traced frame was confirmed rendered within
//!   200 ms (three to seven frames a run were dropped as stale before
//!   rendering).
//!
//! So on this machine the cloak stopped the loop without losing a render
//! confirmation. That is an observation about this Windows build and GPU,
//! not a promise
//! of the API — Win32 describes a cloaked window as "still composed by
//! DWM" — and the report keeps the compositor's count as the second net.
//! Slint and winit never read the cloak state, and the render
//! confirmation is a callback after the submit, before the present, so
//! neither depends on the window being composed. `DWMWA_CLOAK` is set
//! after the first render, whose cost the first-frame breakdown reports;
//! that render is the window's own.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, TRUE};
use windows::Win32::Graphics::Dwm::{
    DWM_CLOAKED_APP, DWMWA_CLOAK, DWMWA_CLOAKED, DwmGetWindowAttribute, DwmSetWindowAttribute,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
};
use windows::core::{BOOL, PCWSTR};

/// The report note when the controller's window could not be cloaked. The
/// report's `--check` fails a run on it (see `crate::report`): a window
/// that is not cloaked can feed the capture with its own frames, and the
/// compositor's count catches that only when the loop runs faster than
/// the display refreshes.
pub const NOT_CLOAKED_NOTE: &str = "controller window: NOT cloaked";

/// The report note when both steps took: what the two calls and the
/// readback established, no more (the note is written before the first
/// video frame exists).
pub const ISOLATED_NOTE: &str = "controller window excluded from capture and cloaked \
     (DWMWA_CLOAK set and read back; the cloak is meant to keep the window's own \
     presents out of the filmed desktop's composition)";

/// How [`NOT_CLOAKED_NOTE`] ends, whatever went wrong.
const NOT_CLOAKED_TAIL: &str = "; the window's own frames can reach the compositor and feed the \
     capture, so the numbers do not count";

/// Excludes the controller's window from the capture and cloaks it,
/// waiting up to `wait` for the window to appear (it is looked up every
/// 10 ms — see the module comment for why the wait is needed). The note
/// says what was achieved: [`ISOLATED_NOTE`] when both calls took and the
/// window reports itself cloaked by this app; otherwise a line beginning
/// with [`NOT_CLOAKED_NOTE`] and the reason.
pub fn isolate_window(title: &str, wait: Duration) -> Result<String, String> {
    let exclusion = exclude_window_from_capture(title, wait);
    // 没排除成就不谈隐匿（窗口没找到，或亲和性调用失败）；空串不会被读到，
    // 见 isolation_note。
    let cloak = if exclusion.is_ok() {
        cloak_window(title)
    } else {
        Err(String::new())
    };
    isolation_note(&exclusion, &cloak)
}

/// The note for the two steps' outcomes (pure). A failed exclusion is only
/// reported through its own error; the cloak's error is read when the
/// exclusion took.
fn isolation_note(
    exclusion: &Result<(), String>,
    cloak: &Result<(), String>,
) -> Result<String, String> {
    match (exclusion, cloak) {
        (Ok(()), Ok(())) => Ok(ISOLATED_NOTE.to_string()),
        (Err(e), _) => Err(format!(
            "{NOT_CLOAKED_NOTE}: the capture exclusion failed, so the window was not \
             cloaked either — {e}{NOT_CLOAKED_TAIL}"
        )),
        (Ok(()), Err(e)) => Err(format!(
            "{NOT_CLOAKED_NOTE}: excluded from capture, but {e}{NOT_CLOAKED_TAIL}"
        )),
    }
}

/// Cloaks the top-level window titled `title` (`DWMWA_CLOAK`) and reads the
/// state back; errors when the window is not found, the call fails, or the
/// window does not report itself cloaked afterwards.
fn cloak_window(title: &str) -> Result<(), String> {
    let mut wide: Vec<u16> = title.encode_utf16().collect();
    wide.push(0);
    let find = || unsafe { FindWindowW(PCWSTR::null(), PCWSTR(wide.as_ptr())).ok() };
    // 刚被排除过的窗口：查一次就该在，不再等。
    let Some(hwnd) = wait_for_window(find, Duration::from_millis(10), Duration::ZERO) else {
        return Err(format!(
            "the window titled {title:?} was not found for the cloak (FindWindowW)"
        ));
    };
    let set = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK,
            &TRUE as *const BOOL as *const _,
            std::mem::size_of::<BOOL>() as u32,
        )
    };
    set.map_err(|e| format!("DwmSetWindowAttribute(DWMWA_CLOAK) on {title:?} failed: {e}"))?;
    // 读回要看应用隐匿那一位：其余位（外壳、所属窗口）非零也说明窗口此刻
    // 没被合成，但那不是这里设下的、会随窗口活到结束的隐匿。
    let state = cloaked_state(hwnd)?;
    if state & DWM_CLOAKED_APP == 0 {
        return Err(format!(
            "DWMWA_CLOAKED reported {state:#x} after DwmSetWindowAttribute succeeded, without \
             DWM_CLOAKED_APP"
        ));
    }
    Ok(())
}

/// The window's cloak state as DWM reports it (`DWMWA_CLOAKED`): zero is
/// not cloaked; the bits say who cloaked it (the app, the shell, or an
/// owner).
fn cloaked_state(hwnd: HWND) -> Result<u32, String> {
    let mut cloaked: u32 = 0;
    let read = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        )
    };
    read.map_err(|e| format!("DwmGetWindowAttribute(DWMWA_CLOAKED) failed: {e}"))?;
    Ok(cloaked)
}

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

    use super::wait_for_window;
    use super::{ISOLATED_NOTE, NOT_CLOAKED_NOTE, exclude_window_from_capture, isolation_note};

    /// The note names what the two steps achieved. Both took: the isolated
    /// note. A failed exclusion means no cloak was tried, and the note says
    /// so; a failed cloak after a good exclusion says that instead. Every
    /// failure begins with `NOT_CLOAKED_NOTE` — what the report's check
    /// matches — and ends with the reason the numbers do not count.
    #[test]
    fn the_note_names_what_the_two_steps_achieved() {
        let both = isolation_note(&Ok(()), &Ok(()));
        assert_eq!(both.as_deref(), Ok(ISOLATED_NOTE));
        assert!(
            both.unwrap()
                .starts_with("controller window excluded from capture"),
            "{ISOLATED_NOTE}"
        );

        let no_exclusion = isolation_note(
            &Err("no top-level window".to_string()),
            &Err("unused".to_string()),
        );
        let no_exclusion = no_exclusion.expect_err("a failed exclusion is a failure note");
        assert!(no_exclusion.starts_with(NOT_CLOAKED_NOTE), "{no_exclusion}");
        assert!(
            no_exclusion.contains("was not cloaked either"),
            "{no_exclusion}"
        );
        assert!(
            no_exclusion.contains("no top-level window"),
            "{no_exclusion}"
        );
        assert!(
            no_exclusion.ends_with("the numbers do not count"),
            "{no_exclusion}"
        );

        let no_cloak = isolation_note(&Ok(()), &Err("DwmSetWindowAttribute failed".to_string()));
        let no_cloak = no_cloak.expect_err("a failed cloak is a failure note");
        assert!(no_cloak.starts_with(NOT_CLOAKED_NOTE), "{no_cloak}");
        assert!(
            no_cloak.contains("excluded from capture, but DwmSetWindowAttribute failed"),
            "{no_cloak}"
        );
        assert!(no_cloak.ends_with("the numbers do not count"), "{no_cloak}");
    }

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
    /// with a short wait fails with the "no top-level window" error; the
    /// isolation cloaks the window (read back from DWM), and a window whose
    /// cloak is taken off again reports that too. Needs a desktop session
    /// and a window station, hence ignored.
    #[test]
    #[ignore = "需要桌面会话和显卡"]
    fn a_real_top_level_window_is_excluded_cloaked_and_a_wrong_title_fails() {
        use std::sync::mpsc;

        use windows::Win32::Foundation::FALSE;
        use windows::Win32::Graphics::Dwm::{DWM_CLOAKED_APP, DWMWA_CLOAK, DwmSetWindowAttribute};
        use windows::core::BOOL;

        // 标题带进程号：别的进程（其他工位上的其他 lane）可能有同名的
        // 基准窗口，绝不碰它们。
        let title = format!("YQbench capture-exclude test {}", std::process::id());
        let wrong = format!("{title} does not exist");

        // 窗口在它自己的线程上创建和销毁（窗口消息有线程亲和性，见
        // `controlled.rs` 如何持有 `SceneWindow`）；就绪和退场都有界。
        let (ready_tx, ready_rx) = mpsc::channel::<usize>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let title_for_thread = title.clone();
        let window_thread = std::thread::Builder::new()
            .name("capture-exclude-test-window".to_string())
            .spawn(move || -> Result<(), String> {
                let hwnd = super::create_test_window(&title_for_thread)?;
                // HWND 里是裸指针，不能跨线程交回：按整数传。
                let _ = ready_tx.send(hwnd.0 as usize);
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
        let hwnd = HWND(
            ready_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("the test window never appeared") as *mut _,
        );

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

        assert_eq!(
            super::cloaked_state(hwnd).expect("DWMWA_CLOAKED is readable"),
            0,
            "a fresh window is not cloaked — otherwise the readback below proves nothing"
        );
        let isolated = super::isolate_window(&title, Duration::from_secs(1));
        assert_eq!(
            isolated.as_deref(),
            Ok(ISOLATED_NOTE),
            "both steps on a real window"
        );
        let cloaked = super::cloaked_state(hwnd).expect("DWMWA_CLOAKED is readable");
        assert_ne!(
            cloaked & DWM_CLOAKED_APP,
            0,
            "DWM must report the window cloaked by this app (state {cloaked:#x})"
        );

        // 隐匿可以撤销，撤销后读回必须说“未隐匿”——否则上面的读回证明不了什么。
        let cleared = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_CLOAK,
                &FALSE as *const BOOL as *const _,
                std::mem::size_of::<BOOL>() as u32,
            )
        };
        cleared.expect("taking the cloak off");
        assert_eq!(
            super::cloaked_state(hwnd).expect("DWMWA_CLOAKED is readable"),
            0,
            "DWM must report the window uncloaked again"
        );

        let not_found = super::isolate_window(&wrong, Duration::from_millis(50));
        let not_found = not_found.expect_err("a wrong title is a failure note");
        assert!(not_found.starts_with(NOT_CLOAKED_NOTE), "{not_found}");
        assert!(not_found.contains("no top-level window"), "{not_found}");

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
