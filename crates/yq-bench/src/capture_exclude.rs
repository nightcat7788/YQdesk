//! Keeps the controller's own window out of the capture so the measured
//! frames only contain the scene window.

use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE,
};
use windows::core::PCWSTR;

/// Marks the top-level window titled `title` as excluded from screen
/// capture (`WDA_EXCLUDEFROMCAPTURE`). Errors when the window cannot be
/// found or the affinity call fails, with the reason in the message.
pub fn exclude_window_from_capture(title: &str) -> Result<(), String> {
    let mut wide: Vec<u16> = title.encode_utf16().collect();
    wide.push(0);
    unsafe {
        let hwnd = FindWindowW(PCWSTR::null(), PCWSTR(wide.as_ptr()))
            .map_err(|_| format!("FindWindowW: no top-level window titled {title:?}"))?;
        SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)
            .map_err(|e| format!("SetWindowDisplayAffinity on {title:?}: {e}"))?;
    }
    Ok(())
}
