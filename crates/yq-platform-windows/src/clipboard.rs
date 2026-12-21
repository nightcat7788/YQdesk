//! The machine's text clipboard: `CF_UNICODETEXT` only — images and file
//! lists are left for later (design 7.7).

use std::mem::size_of;
use std::thread::sleep;
use std::time::Duration;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::CF_UNICODETEXT;

use yq_core::platform::Clipboard;
use yq_core::platform::PlatformError;

/// How many times the clipboard is tried while another program holds it open,
/// and how long between tries (25 ms in total, on a tokio worker thread).
const OPEN_ATTEMPTS: usize = 5;
const OPEN_RETRY: Duration = Duration::from_millis(5);

/// The system clipboard: text only (`CF_UNICODETEXT`).
#[derive(Clone, Copy, Debug, Default)]
pub struct WinClipboard;

impl WinClipboard {
    pub fn new() -> Self {
        Self
    }
}

/// A clipboard opened by this thread, closed on every path.
struct ClipboardOpen;

impl Drop for ClipboardOpen {
    fn drop(&mut self) {
        // SAFETY: pairs with the `OpenClipboard` that built this value.
        let _ = unsafe { CloseClipboard() };
    }
}

fn open_clipboard() -> Result<ClipboardOpen, PlatformError> {
    let mut last = None;
    for attempt in 1..=OPEN_ATTEMPTS {
        // SAFETY: no arguments.
        match unsafe { OpenClipboard(None) } {
            Ok(()) => return Ok(ClipboardOpen),
            Err(error) => {
                last = Some(error);
                if attempt < OPEN_ATTEMPTS {
                    sleep(OPEN_RETRY);
                }
            }
        }
    }
    Err(PlatformError::Other(match last {
        Some(error) => format!("剪贴板被别的程序占用（试了 {OPEN_ATTEMPTS} 次）：{error}"),
        // The loop only reaches this line after every attempt failed, so
        // this arm is the safety net, not a behaviour change.
        None => format!("剪贴板被别的程序占用（试了 {OPEN_ATTEMPTS} 次，没有记录到错误）"),
    }))
}

/// Reads the NUL-terminated UTF-16 text in a locked block of `bytes` bytes.
fn locked_text(units: *const u16, bytes: usize) -> Option<String> {
    let capacity = bytes / size_of::<u16>();
    let mut len = 0usize;
    // SAFETY: every index is inside the `capacity` units the block holds.
    while len < capacity && unsafe { *units.add(len) } != 0 {
        len += 1;
    }
    if len == 0 {
        return None;
    }
    // SAFETY: the first `len` units were just read.
    Some(String::from_utf16_lossy(unsafe {
        std::slice::from_raw_parts(units, len)
    }))
}

/// Copies `text` into a new movable global block, NUL-terminated.
fn alloc_text(text: &str) -> Result<HGLOBAL, PlatformError> {
    let utf16: Vec<u16> = text.encode_utf16().chain(core::iter::once(0)).collect();
    let bytes = utf16.len() * size_of::<u16>();
    // SAFETY: the block is allocated, locked, filled and unlocked right here.
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, bytes)
            .map_err(|error| PlatformError::Other(format!("GlobalAlloc：{error}")))?;
        let pointer = GlobalLock(handle);
        if pointer.is_null() {
            let _ = GlobalFree(Some(handle));
            return Err(PlatformError::Other("GlobalLock 失败".into()));
        }
        pointer
            .cast::<u16>()
            .copy_from_nonoverlapping(utf16.as_ptr(), utf16.len());
        // The return value only says whether anything else still holds a
        // lock: when the count reaches zero (the normal case) it is FALSE with
        // NO_ERROR, which windows-rs wraps as an `Err` whose code is 0.
        let _ = GlobalUnlock(handle);
        Ok(handle)
    }
}

impl Clipboard for WinClipboard {
    fn sequence(&self) -> Result<u64, PlatformError> {
        // SAFETY: no arguments; never fails.
        Ok(u64::from(unsafe { GetClipboardSequenceNumber() }))
    }

    fn text(&self) -> Result<Option<String>, PlatformError> {
        // SAFETY: one argument-only query.
        if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32) }.is_err() {
            return Ok(None);
        }
        let _open = open_clipboard()?;
        // SAFETY: the clipboard is open on this thread for this block.
        unsafe {
            let data = GetClipboardData(CF_UNICODETEXT.0 as u32)
                .map_err(|error| PlatformError::Other(format!("GetClipboardData：{error}")))?;
            let handle = HGLOBAL(data.0);
            let pointer = GlobalLock(handle);
            if pointer.is_null() {
                return Err(PlatformError::Other("GlobalLock 失败".into()));
            }
            let text = locked_text(pointer.cast::<u16>(), GlobalSize(handle));
            let _ = GlobalUnlock(handle);
            Ok(text)
        }
    }

    fn set_text(&self, text: &str) -> Result<(), PlatformError> {
        let _open = open_clipboard()?;
        let handle = alloc_text(text)?;
        // SAFETY: the clipboard is open on this thread; once handed over, the
        // system owns the block.
        unsafe {
            if let Err(error) = EmptyClipboard() {
                // The block is still ours until SetClipboardData accepts it:
                // this path must not leak it either.
                let _ = GlobalFree(Some(handle));
                return Err(PlatformError::Other(format!("EmptyClipboard：{error}")));
            }
            match SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(handle.0))) {
                Ok(_) => Ok(()),
                Err(error) => {
                    let _ = GlobalFree(Some(handle));
                    Err(PlatformError::Other(format!("SetClipboardData：{error}")))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The clipboard is not touched: this only checks the two helpers that
    /// read a block's text and copy text into one.
    #[test]
    fn a_locked_block_reads_back_as_text_and_stops_at_the_nul() {
        let handle = alloc_text("你好 yqdesk").unwrap();
        // SAFETY: the block was made by `alloc_text` and is unlocked here.
        unsafe {
            let pointer = GlobalLock(handle);
            assert!(!pointer.is_null());
            let text = locked_text(pointer.cast::<u16>(), GlobalSize(handle));
            let _ = GlobalUnlock(handle);
            let _ = GlobalFree(Some(handle));
            assert_eq!(text.as_deref(), Some("你好 yqdesk"));
        }
    }

    #[test]
    fn an_empty_block_reads_as_no_text() {
        let handle = alloc_text("").unwrap();
        // SAFETY: as above.
        unsafe {
            let pointer = GlobalLock(handle);
            let text = locked_text(pointer.cast::<u16>(), GlobalSize(handle));
            let _ = GlobalUnlock(handle);
            let _ = GlobalFree(Some(handle));
            assert_eq!(text, None);
        }
    }

    /// `alloc_text` must not treat the unlock that brings the lock count to
    /// zero as an error: that was the copy button's old bug. (`GlobalFree` is
    /// the same story in windows 0.101: on success it answers `Err` with code
    /// 0, so its result is never consulted.)
    #[test]
    fn alloc_text_succeeds_although_global_unlock_reports_an_error() {
        let handle = alloc_text("copied").unwrap();
        // SAFETY: the block came from `alloc_text`; the result is ignored on
        // purpose (see the test's doc).
        let _ = unsafe { GlobalFree(Some(handle)) };
    }
}
