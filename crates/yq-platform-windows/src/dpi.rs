//! Per-monitor DPI awareness for the streaming window.
//!
//! [`enable_per_monitor_v2`] must run before any window is created: Slint
//! only learns the real scale factor of a DPI-aware process, and the
//! stream's window is sized in physical pixels (see `slint_ui`), so a
//! DPI-unaware process would render a 1920x1080 logical window oversized on
//! a high-DPI screen.

use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use yq_core::platform::PlatformError;

/// Switches the process to per-monitor-v2 DPI awareness. Only the first
/// call in the process takes effect; a later call fails with
/// `E_ACCESSDENIED`, which is reported as success because in this process
/// only this function ever sets DPI awareness - the setting in place is
/// already the one asked for.
pub fn enable_per_monitor_v2() -> Result<(), PlatformError> {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).or_else(|e| {
            if e.code() == E_ACCESSDENIED {
                Ok(())
            } else {
                Err(PlatformError::Other(format!(
                    "SetProcessDpiAwarenessContext: {e}"
                )))
            }
        })
    }
}
