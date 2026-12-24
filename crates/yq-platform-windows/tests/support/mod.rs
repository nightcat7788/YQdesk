//! Test support for the desktop tests that inject input: low-level hooks
//! that swallow every tagged event, so an injected event reaches no window
//! at all — not even the foreground program.
#![allow(dead_code)]

pub mod anim_window;
pub mod imgutil;
pub mod synth;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, HHOOK, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, PM_REMOVE,
    PeekMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WH_MOUSE_LL,
};

use yq_platform_windows::input::is_injected;

static SWALLOWED_KEYS: AtomicUsize = AtomicUsize::new(0);
static SWALLOWED_MOUSE: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: a WH_KEYBOARD_LL hook is handed a pointer to a KBDLLHOOKSTRUCT.
    unsafe {
        if code >= 0 && is_injected((&*(lparam.0 as *const KBDLLHOOKSTRUCT)).dwExtraInfo) {
            SWALLOWED_KEYS.fetch_add(1, Ordering::SeqCst);
            return LRESULT(1);
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: a WH_MOUSE_LL hook is handed a pointer to an MSLLHOOKSTRUCT.
    unsafe {
        if code >= 0 && is_injected((&*(lparam.0 as *const MSLLHOOKSTRUCT)).dwExtraInfo) {
            SWALLOWED_MOUSE.fetch_add(1, Ordering::SeqCst);
            return LRESULT(1);
        }
        CallNextHookEx(None, code, wparam, lparam)
    }
}

/// Both low-level hooks; dropped, they are removed. The hook procedures run
/// only while the installing thread pumps messages, so a test that injects
/// must call [`pump`] afterwards.
pub struct Shield {
    keyboard: HHOOK,
    mouse: HHOOK,
}

impl Shield {
    pub fn install() -> Result<Self, String> {
        // SAFETY: both procedures are `extern "system"` and never unwind.
        unsafe {
            let keyboard = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), None, 0)
                .map_err(|e| format!("WH_KEYBOARD_LL: {e}"))?;
            let mouse = match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), None, 0) {
                Ok(mouse) => mouse,
                Err(e) => {
                    let _ = UnhookWindowsHookEx(keyboard);
                    return Err(format!("WH_MOUSE_LL: {e}"));
                }
            };
            Ok(Self { keyboard, mouse })
        }
    }
}

impl Drop for Shield {
    fn drop(&mut self) {
        // SAFETY: both handles came from SetWindowsHookExW and are removed once.
        unsafe {
            let _ = UnhookWindowsHookEx(self.keyboard);
            let _ = UnhookWindowsHookEx(self.mouse);
        }
    }
}

/// How many events each hook has swallowed so far: (mouse, keys).
pub fn swallowed() -> (usize, usize) {
    (
        SWALLOWED_MOUSE.load(Ordering::SeqCst),
        SWALLOWED_KEYS.load(Ordering::SeqCst),
    )
}

/// Tests that inject input run one at a time: with two at once, the first
/// one's hooks would swallow the second one's events and its assertions
/// would pass over nothing.
pub fn serial() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Pumps this thread's messages for `ms` milliseconds (a round every 5 ms).
pub fn pump(ms: u64) {
    let until = Instant::now() + Duration::from_millis(ms);
    let mut msg = MSG::default();
    loop {
        // SAFETY: `msg` is a valid out-pointer and this runs on the hooks' thread.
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
