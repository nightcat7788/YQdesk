//! Dynamic input-desktop synchronization for Windows `WinSta0` (`Default` vs
//! `Winlogon` secure desktop) and `SYSTEM`-mode Secure Attention Sequence
//! (`Ctrl+Alt+Del`) invocation via `sas.dll!SendSAS`.
//!
//! When running inside a console-session `LocalSystem` agent (`yq-service`),
//! Windows switches the active input desktop between `Default` and `Winlogon`
//! whenever a UAC consent prompt appears or the screen locks. Both DXGI desktop
//! duplication and `SendInput` operate on the calling thread's bound desktop,
//! so calling [`sync_thread_to_input_desktop`] keeps capture and input threads
//! attached to whichever desktop currently owns user input.
//!
//! Safety invariant for `HDESK` ownership:
//! - Never close the handle returned by `GetThreadDesktop` (the OS owns it).
//! - Never close an `OpenInputDesktop` handle while it is still bound to the
//!   calling thread; hold it in a `thread_local!` cell and only call
//!   `CloseDesktop(prev)` **after** a subsequent `SetThreadDesktop(new)`
//!   succeeds.
//! - In unprivileged user-mode GUI runs, `OpenInputDesktop` fails with
//!   `ERROR_ACCESS_DENIED` while on `Winlogon`; this module returns `None`
//!   silently with zero side effects.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::{Mutex, PoisonError};

use windows::Win32::Foundation::{FreeLibrary, HANDLE};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, GetThreadDesktop,
    GetUserObjectInformationW, HDESK, OpenInputDesktop, SetThreadDesktop, UOI_NAME,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::core::{BOOL, s, w};

/// Full desktop access mask (`0x01FF`) covering read/write/enumerate/hooks and
/// `SetThreadDesktop`.
const INPUT_DESKTOP_ACCESS: DESKTOP_ACCESS_FLAGS = DESKTOP_ACCESS_FLAGS(0x01FF);

static LAST_OBSERVED_DESKTOP: Mutex<Option<String>> = Mutex::new(None);

struct ThreadDesktopSlot(Cell<*mut c_void>);

impl ThreadDesktopSlot {
    const fn new() -> Self {
        Self(Cell::new(std::ptr::null_mut()))
    }

    fn replace(&self, next: *mut c_void) -> *mut c_void {
        self.0.replace(next)
    }
}

impl Drop for ThreadDesktopSlot {
    fn drop(&mut self) {
        let raw = self.0.replace(std::ptr::null_mut());
        if !raw.is_null() {
            // SAFETY: Thread is exiting; closing our owned `OpenInputDesktop` handle
            // releases the kernel reference without leaking across 24/7 sessions.
            unsafe {
                let _ = CloseDesktop(HDESK(raw));
            }
        }
    }
}

thread_local! {
    /// Handle previously acquired via `OpenInputDesktop` and bound to this
    /// thread via `SetThreadDesktop`. Closed AFTER a newer `SetThreadDesktop`
    /// replaces it, or automatically on thread exit via `Drop`.
    static ACTIVE_THREAD_HDESK: ThreadDesktopSlot = const { ThreadDesktopSlot::new() };
}

fn record_observed_desktop(name: &str) {
    let mut guard = LAST_OBSERVED_DESKTOP
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    *guard = Some(name.to_owned());
}

/// Returns the most recently observed input desktop name (e.g. `"Default"` or
/// `"Winlogon"`). Defaults to `"Default"` before any observation succeeds.
pub fn last_observed_desktop() -> String {
    LAST_OBSERVED_DESKTOP
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
        .unwrap_or_else(|| "Default".to_owned())
}

/// Reads the UTF-16 `UOI_NAME` of `hdesk` via `GetUserObjectInformationW`.
fn read_desktop_name(hdesk: HDESK) -> Option<String> {
    if hdesk.is_invalid() {
        return None;
    }
    let mut buf = [0u16; 128];
    let mut needed = 0u32;
    let buf_bytes = (buf.len() * std::mem::size_of::<u16>()) as u32;
    // SAFETY: `hdesk` is a valid desktop handle and `buf` is a writable stack
    // buffer of `buf_bytes` bytes.
    let res = unsafe {
        GetUserObjectInformationW(
            HANDLE(hdesk.0),
            UOI_NAME,
            Some(buf.as_mut_ptr().cast()),
            buf_bytes,
            Some(&mut needed),
        )
    };
    if res.is_err() {
        return None;
    }
    let nul_pos = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    if nul_pos == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..nul_pos]))
}

/// Queries the currently active input desktop name without switching the
/// calling thread's desktop. Updates [`last_observed_desktop`] on success.
pub fn query_input_desktop_name() -> Option<String> {
    // SAFETY: `OpenInputDesktop` takes value flags; the handle is closed
    // unconditionally before returning.
    let hdesk =
        unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, INPUT_DESKTOP_ACCESS) }.ok()?;
    let name = read_desktop_name(hdesk);
    // SAFETY: `hdesk` was never bound via `SetThreadDesktop`, so closing it
    // immediately is always safe.
    unsafe {
        let _ = CloseDesktop(hdesk);
    }
    if let Some(ref n) = name {
        record_observed_desktop(n);
    }
    name
}

/// Synchronizes the calling thread's desktop with the active input desktop
/// (`Default` or `Winlogon`).
///
/// Returns `Some(desktop_name)` when the calling thread is now bound to the
/// observed input desktop (either already matched or switched cleanly), and
/// `None` when `OpenInputDesktop` / `SetThreadDesktop` is unavailable or
/// denied (silent no-op in unprivileged GUI mode).
pub fn sync_thread_to_input_desktop() -> Option<String> {
    // SAFETY: value-only Win32 call; handle ownership is transferred to
    // `ACTIVE_THREAD_HDESK` on successful switch or closed on all other paths.
    let input_hdesk =
        unsafe { OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, INPUT_DESKTOP_ACCESS) }.ok()?;

    let Some(input_name) = read_desktop_name(input_hdesk) else {
        // SAFETY: `input_hdesk` was never bound to any thread.
        unsafe {
            let _ = CloseDesktop(input_hdesk);
        }
        return None;
    };
    record_observed_desktop(&input_name);

    // SAFETY: `GetThreadDesktop` returns a borrowed OS-owned handle for the
    // current thread; we NEVER pass it to `CloseDesktop`.
    let current_name = unsafe {
        GetThreadDesktop(GetCurrentThreadId())
            .ok()
            .and_then(read_desktop_name)
    };

    if current_name
        .as_deref()
        .is_some_and(|cur| cur.eq_ignore_ascii_case(&input_name))
    {
        // Already bound to this desktop; close the newly opened handle.
        // SAFETY: `input_hdesk` was not bound to the thread.
        unsafe {
            let _ = CloseDesktop(input_hdesk);
        }
        return Some(input_name);
    }

    // SAFETY: switching this thread to the freshly opened input desktop.
    match unsafe { SetThreadDesktop(input_hdesk) } {
        Ok(()) => {
            let prev_raw = ACTIVE_THREAD_HDESK.with(|cell| cell.replace(input_hdesk.0));
            if !prev_raw.is_null() {
                // SAFETY: `prev_raw` came from an earlier `OpenInputDesktop`
                // and is no longer the thread's active desktop because
                // `SetThreadDesktop(input_hdesk)` just succeeded.
                unsafe {
                    let _ = CloseDesktop(HDESK(prev_raw));
                }
            }
            tracing::info!(
                from = current_name.as_deref().unwrap_or("<unknown>"),
                to = %input_name,
                "switched thread to active input desktop"
            );
            Some(input_name)
        }
        Err(err) => {
            tracing::debug!(
                error = %err,
                target = %input_name,
                "SetThreadDesktop failed (thread may own windows or hooks)"
            );
            // SAFETY: `SetThreadDesktop` failed, so `input_hdesk` is unbound.
            unsafe {
                let _ = CloseDesktop(input_hdesk);
            }
            None
        }
    }
}

/// Dynamically resolves `sas.dll!SendSAS` and invokes `SendSAS(FALSE)` to
/// synthesize `Ctrl+Alt+Del` (Secure Attention Sequence) when running as a
/// `LocalSystem` service agent.
///
/// Returns `true` if `sas.dll!SendSAS` was resolved and invoked, or `false`
/// if `sas.dll` / `SendSAS` is unavailable.
pub fn try_send_sas() -> bool {
    type SendSasFn = unsafe extern "system" fn(BOOL);

    // SAFETY: dynamically loading standard Windows `sas.dll` and resolving the
    // documented `VOID WINAPI SendSAS(BOOL AsUser)` export.
    unsafe {
        let Ok(module) = LoadLibraryExW(w!("sas.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else {
            tracing::debug!("LoadLibraryExW(sas.dll, SYSTEM32) failed");
            return false;
        };
        let proc = GetProcAddress(module, s!("SendSAS"));
        let invoked = if let Some(raw_fn) = proc {
            let send_sas: SendSasFn = std::mem::transmute(raw_fn);
            // `FALSE` tells Windows the caller is a LocalSystem service.
            send_sas(BOOL(0));
            true
        } else {
            tracing::debug!("GetProcAddress(sas.dll, SendSAS) returned null");
            false
        };
        let _ = FreeLibrary(module);
        invoked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_and_query_input_desktop_are_safe_in_interactive_or_headless_sessions() {
        // Must never panic or fail catastrophically whether run interactively
        // (returns Some("Default")) or in a headless CI session (returns None).
        let queried = query_input_desktop_name();
        let synced = sync_thread_to_input_desktop();
        if let Some(name) = synced {
            assert!(!name.is_empty());
            assert_eq!(last_observed_desktop(), name);
            if let Some(q) = queried {
                assert!(q.eq_ignore_ascii_case(&name));
            }
        } else {
            assert!(!last_observed_desktop().is_empty());
        }
    }

    #[test]
    fn repeated_sync_on_same_desktop_is_idempotent() {
        let first = sync_thread_to_input_desktop();
        let second = sync_thread_to_input_desktop();
        assert_eq!(first, second);
    }
}
