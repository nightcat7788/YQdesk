//! Input reliability guards for Windows controlled sessions:
//! 1. [`ClipboardCommitBarrier`]: deterministic `Ctrl+V` paste barrier that waits
//!    up to `250 ms` (+ `8 ms` settle) for any in-flight incoming clipboard commit
//!    so rapid remote `Ctrl+C` -> `Ctrl+V` never pastes stale contents.
//! 2. [`split_text_for_injection`]: splits multiline UTF-8 text on `\r\n` / `\n` / `\r`
//!    so newlines are injected as real Enter scancodes (`0x1C`) rather than
//!    `KEYEVENTF_UNICODE`, preventing chat apps and editors from dropping line breaks.
//! 3. [`LockScreenCapsGuard`]: isolates host `Caps Lock` on `Winlogon` secure
//!    desktops so typing a Windows lock-screen password via scancodes is never
//!    silently inverted by a forgotten host `Caps Lock`.

use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CAPITAL};
use yq_core::protocol::InputKind;

/// Maximum time a remote `Ctrl+V` keystroke waits for an in-flight incoming
/// clipboard write before proceeding unconditionally (never deadlocks input).
pub const CLIPBOARD_BARRIER_MAX_WAIT: Duration = Duration::from_millis(250);

/// Short post-commit settle window after `SetClipboardData` / `CloseClipboard`
/// so target Win32 apps observe the updated clipboard sequence number.
pub const CLIPBOARD_BARRIER_SETTLE: Duration = Duration::from_millis(8);

/// Set-1 scancode for `Enter` (`VK_RETURN`).
pub const SCANCODE_ENTER: u16 = 0x1C;
/// Set-1 scancode for `Caps Lock` (`VK_CAPITAL`).
pub const SCANCODE_CAPS_LOCK: u16 = 0x3A;
/// Set-1 scancode for `V` (`VK_V`).
pub const SCANCODE_V: u16 = 0x2F;
/// Set-1 scancode for `Ctrl` (`LCtrl` / extended `RCtrl`).
pub const SCANCODE_CTRL: u16 = 0x1D;
/// Set-1 scancode for `Alt` (`LAlt` / extended `RAlt`).
pub const SCANCODE_ALT: u16 = 0x38;

#[derive(Default)]
struct BarrierState {
    in_flight: usize,
    last_committed: Option<Instant>,
}

/// Process/session-shared synchronization barrier coordinating incoming
/// clipboard writes with immediately following remote `Ctrl+V` keystrokes.
#[derive(Default)]
pub struct ClipboardCommitBarrier {
    state: Mutex<BarrierState>,
    cv: Condvar,
}

/// RAII token marking one incoming clipboard write in flight; dropping it
/// stamps `last_committed` and wakes any waiting `Ctrl+V` injection.
pub struct ClipboardCommitGuard {
    barrier: Arc<ClipboardCommitBarrier>,
}

impl Drop for ClipboardCommitGuard {
    fn drop(&mut self) {
        let mut st = self
            .barrier
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        st.in_flight = st.in_flight.saturating_sub(1);
        st.last_committed = Some(Instant::now());
        if st.in_flight == 0 {
            self.barrier.cv.notify_all();
        }
    }
}

impl ClipboardCommitBarrier {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Marks an incoming clipboard write as in-flight until the returned guard drops.
    pub fn begin_commit(self: &Arc<Self>) -> ClipboardCommitGuard {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.in_flight = st.in_flight.saturating_add(1);
        ClipboardCommitGuard {
            barrier: Arc::clone(self),
        }
    }

    /// Waits up to `max_wait` for all in-flight incoming clipboard commits to
    /// finish, plus up to `settle` after the most recent commit timestamp.
    /// Returns `true` if no commits remained in flight when returning.
    pub fn await_ready(&self, max_wait: Duration, settle: Duration) -> bool {
        let deadline = Instant::now() + max_wait;
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        while st.in_flight > 0 {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let remain = deadline.saturating_duration_since(now);
            let (next_st, wait_res) = self
                .cv
                .wait_timeout(st, remain)
                .unwrap_or_else(PoisonError::into_inner);
            st = next_st;
            if wait_res.timed_out() && st.in_flight > 0 {
                return false;
            }
        }
        let last = st.last_committed;
        drop(st);

        if let Some(committed_at) = last {
            let elapsed = committed_at.elapsed();
            if elapsed < settle {
                std::thread::sleep(settle - elapsed);
            }
        }
        true
    }
}

static SHARED_CLIPBOARD_BARRIER: OnceLock<Arc<ClipboardCommitBarrier>> = OnceLock::new();

/// Process-wide barrier shared between [`crate::clipboard::WinClipboard`] writes
/// and [`crate::input::SendInputInjector`] `Ctrl+V` injections.
pub fn shared_clipboard_commit_barrier() -> Arc<ClipboardCommitBarrier> {
    Arc::clone(SHARED_CLIPBOARD_BARRIER.get_or_init(ClipboardCommitBarrier::new))
}

/// Segment emitted when splitting multiline text for Win32 keyboard injection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextSegment<'a> {
    Text(&'a str),
    Newline,
}

/// Splits `text` into literal text runs and logical newlines (`\r\n`, `\n`, `\r`),
/// collapsing CRLF into a single [`TextSegment::Newline`].
pub fn split_text_for_injection(text: &str) -> Vec<TextSegment<'_>> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\r' || b == b'\n' {
            if i > start {
                out.push(TextSegment::Text(&text[start..i]));
            }
            out.push(TextSegment::Newline);
            if b == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
            start = i;
        } else {
            i += 1;
        }
    }
    if start < bytes.len() {
        out.push(TextSegment::Text(&text[start..]));
    }
    out
}

/// Returns `true` when `scan` (non-extended Set-1) is an alphabetic key (`A`–`Z`)
/// affected by Windows `Caps Lock` on a lock-screen password box.
pub const fn is_alpha_scancode(scan: u16, extended: bool) -> bool {
    if extended {
        return false;
    }
    matches!(scan, 0x10..=0x19 | 0x1E..=0x26 | 0x2C..=0x32)
}

/// Queries the current Windows `Caps Lock` toggle state (`GetKeyState(VK_CAPITAL) & 1 != 0`).
pub fn is_caps_lock_toggled() -> bool {
    // SAFETY: `GetKeyState` is a pure read-only Win32 query taking a value VK code.
    unsafe { (GetKeyState(i32::from(VK_CAPITAL.0)) & 1) != 0 }
}

/// Pure state machine deciding whether to clear a latched host `Caps Lock`
/// before injecting alphabetic password keystrokes on the `Winlogon` desktop.
#[derive(Default)]
pub struct LockScreenCapsGuard {
    user_toggled_on_winlogon: bool,
}

impl LockScreenCapsGuard {
    /// Returns `true` when `SendInputInjector` should tap `Caps Lock` once to
    /// clear it before injecting `event`.
    pub fn should_clear_caps_lock(
        &mut self,
        is_winlogon: bool,
        event: &InputKind,
        caps_currently_on: bool,
    ) -> bool {
        if !is_winlogon {
            self.user_toggled_on_winlogon = false;
            return false;
        }
        match event {
            InputKind::KeyDown {
                scan: SCANCODE_CAPS_LOCK,
                extended: false,
            } => {
                // Respect explicit user Caps Lock toggles on the lock screen.
                self.user_toggled_on_winlogon = true;
                false
            }
            InputKind::KeyDown { scan, extended } if is_alpha_scancode(*scan, *extended) => {
                !self.user_toggled_on_winlogon && caps_currently_on
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_barrier_waits_for_in_flight_commit_and_bounds_timeout() {
        let barrier = ClipboardCommitBarrier::new();
        let guard = barrier.begin_commit();

        let barrier_bg = Arc::clone(&barrier);
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(35));
            drop(guard);
        });

        let started = Instant::now();
        let drained = barrier_bg.await_ready(Duration::from_millis(250), Duration::from_millis(8));
        let elapsed = started.elapsed();
        release.join().unwrap();

        assert!(drained, "barrier must complete once guard drops");
        assert!(
            elapsed >= Duration::from_millis(30),
            "must wait until in-flight clipboard write drops (elapsed={elapsed:?})"
        );
        assert!(elapsed < Duration::from_millis(220));

        // Verify timeout bound prevents deadlock when a commit stalls.
        let _stuck = barrier.begin_commit();
        let t0 = Instant::now();
        let ok = barrier.await_ready(Duration::from_millis(30), Duration::from_millis(4));
        assert!(!ok, "stalled commit must time out cleanly");
        assert!(t0.elapsed() >= Duration::from_millis(25));
    }

    #[test]
    fn splits_crlf_lf_and_cr_into_clean_text_and_newline_segments() {
        assert_eq!(
            split_text_for_injection("第一行\r\n第二行\n第三行\r"),
            vec![
                TextSegment::Text("第一行"),
                TextSegment::Newline,
                TextSegment::Text("第二行"),
                TextSegment::Newline,
                TextSegment::Text("第三行"),
                TextSegment::Newline,
            ]
        );
        assert_eq!(
            split_text_for_injection("纯文本"),
            vec![TextSegment::Text("纯文本")]
        );
        assert!(split_text_for_injection("").is_empty());
    }

    #[test]
    fn winlogon_caps_guard_clears_forgotten_caps_until_user_explicitly_toggles() {
        let mut guard = LockScreenCapsGuard::default();
        let key_a = InputKind::KeyDown {
            scan: 0x1E,
            extended: false,
        };
        let key_caps = InputKind::KeyDown {
            scan: SCANCODE_CAPS_LOCK,
            extended: false,
        };
        let key_1 = InputKind::KeyDown {
            scan: 0x02,
            extended: false,
        };

        // Normal desktop: never touches Caps Lock.
        assert!(!guard.should_clear_caps_lock(false, &key_a, true));
        // Winlogon + non-alpha key: no toggle.
        assert!(!guard.should_clear_caps_lock(true, &key_1, true));
        // Winlogon + Caps Lock already off: no toggle.
        assert!(!guard.should_clear_caps_lock(true, &key_a, false));
        // Winlogon + forgotten Caps Lock ON + typing 'a': clear it!
        assert!(guard.should_clear_caps_lock(true, &key_a, true));
        // User explicitly presses Caps Lock on Winlogon: respect their choice.
        assert!(!guard.should_clear_caps_lock(true, &key_caps, false));
        assert!(!guard.should_clear_caps_lock(true, &key_a, true));
        // Returning to Default desktop resets the session override.
        assert!(!guard.should_clear_caps_lock(false, &key_a, true));
        assert!(guard.should_clear_caps_lock(true, &key_a, true));
    }
}
