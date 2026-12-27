//! Windows COM `IDataObject` + `IStream` zero-prestage virtual file clipboard
//! (`FEATURE_VIRTUAL_CLIPBOARD`), dedicated STA OLE message-pumping host, and
//! private `"YQdeskVirtualClipboardMarker"` echo-suppression format.
//!
//! Safety & anti-deadlock invariants:
//! - Every `STGMEDIUM` returned by [`VirtualClipboardDataObject`] uses standard
//!   COM ownership (`pUnkForRelease = None`): `TYMED_HGLOBAL` allocations free
//!   cleanly on `GlobalAlloc`/`GlobalLock` failure and transfer to the caller
//!   for `ReleaseStgMedium`; `TYMED_ISTREAM` hands a `+1` COM reference in
//!   `ManuallyDrop::new(Some(stream))`.
//! - `IStream::Read` waits on a condition-variable bounded chunk queue
//!   (`<= 18` chunks) with an immediate session-disconnect wakeup and a
//!   configurable per-chunk stall timeout (`15s` in production), returning
//!   `E_FAIL` immediately instead of hanging `explorer.exe`.
//! - Dropping `IStream` before remote EOF automatically fires
//!   `on_stream_dropped(..., notify_peer_cancel = true)` so the sender sends
//!   `VirtualStreamCancel` and closes its local file handle immediately.
//! - [`OleVirtualClipboard`] runs `OleInitialize` / `OleSetClipboard` on a
//!   dedicated STA thread with a real Win32 `MsgWaitForMultipleObjects` +
//!   `PeekMessageW` loop, and checks raw `OleIsCurrentClipboard(prev) == S_OK`
//!   (NOT `HRESULT::is_ok`, which treats `S_FALSE` as success!) before revoking
//!   so a user's newer clipboard copy is never accidentally cleared.

use std::collections::{HashSet, VecDeque};
use std::ffi::c_void;
use std::mem::{ManuallyDrop, offset_of, size_of};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::oneshot;
use windows::Win32::Foundation::{
    CLIPBRD_E_CANT_OPEN, CloseHandle, DATA_S_SAMEFORMATETC, DV_E_DVASPECT, DV_E_FORMATETC,
    DV_E_LINDEX, DV_E_TYMED, E_FAIL, E_INVALIDARG, E_NOTIMPL, E_OUTOFMEMORY, E_POINTER, GlobalFree,
    HANDLE, HGLOBAL, OLE_E_ADVISENOTSUPPORTED, S_FALSE, S_OK, STG_E_ACCESSDENIED,
    STG_E_INVALIDFUNCTION, STG_E_INVALIDPOINTER,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::{
    CoTaskMemAlloc, DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IDataObject,
    IDataObject_Impl, IEnumFORMATETC, IEnumSTATDATA, ISequentialStream_Impl, IStream, IStream_Impl,
    LOCKTYPE, STATFLAG, STATFLAG_NONAME, STATSTG, STGC, STGMEDIUM, STGMEDIUM_0, STGTY_STREAM,
    STREAM_SEEK, STREAM_SEEK_CUR, STREAM_SEEK_SET, TYMED_HGLOBAL, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::{IsClipboardFormatAvailable, RegisterClipboardFormatW};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{
    DROPEFFECT_COPY, OleInitialize, OleSetClipboard, OleUninitialize, ReleaseStgMedium,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent};
use windows::Win32::UI::Shell::{
    CFSTR_FILECONTENTS, CFSTR_FILEDESCRIPTORW, FD_ATTRIBUTES, FD_FILESIZE, FD_PROGRESSUI,
    FD_UNICODE, FILEDESCRIPTORW, FILEGROUPDESCRIPTORW, SHCreateStdEnumFmtEtc,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
    TranslateMessage,
};
use windows_core::{BOOL, HRESULT, Interface, PWSTR, Ref, implement, w};

use yq_core::file::validate_archive_component;
use yq_core::protocol::{
    CLIPBOARD_VIRTUAL_CHUNK_MAX, CLIPBOARD_VIRTUAL_MAX_ENTRIES, CLIPBOARD_VIRTUAL_WINDOW_CHUNKS,
    ClipboardVirtualEntry, FILE_MAX_SIZE,
};

/// Private clipboard marker format advertised alongside virtual file formats so
/// `WinClipboard` polling skips self-mounted virtual clipboards without echoing
/// or triggering any stream read.
pub const VIRTUAL_CLIPBOARD_MARKER_FORMAT: &str = "YQdeskVirtualClipboardMarker";

/// Production single-chunk stall bound in `IStream::Read` (`15s`).
pub const DEFAULT_VIRTUAL_CHUNK_TIMEOUT: Duration = Duration::from_secs(15);

/// Maximum `MAX_PATH` UTF-16 code units excluding the trailing NUL in `FILEDESCRIPTORW::cFileName`.
const MAX_FILEDESCRIPTOR_PATH_UNITS: usize = 259;

/// Maximum sideband formats accepted via `IDataObject::SetData` (e.g. `Performed DropEffect`).
const MAX_SIDEBAND_FORMATS: usize = 16;
const MAX_SIDEBAND_BYTES: usize = 4096;

/// Hard upper bound on queued unread chunks per stream (`16` credit window + `2` slack).
const MAX_QUEUED_STREAM_CHUNKS: usize = (CLIPBOARD_VIRTUAL_WINDOW_CHUNKS as usize) + 2;

/// Copy-Batch buffer used when implementing `IStream::CopyTo`.
const COPY_TO_BUF_LEN: usize = 64 * 1024;

/// Returns the process-global registered clipboard format ID for
/// `"YQdeskVirtualClipboardMarker"`.
pub fn virtual_clipboard_marker_cf() -> u32 {
    static CF: OnceLock<u32> = OnceLock::new();
    *CF.get_or_init(|| unsafe { RegisterClipboardFormatW(w!("YQdeskVirtualClipboardMarker")) })
}

/// Returns `true` if the current Windows system clipboard carries YQdesk's
/// virtual `IDataObject` marker format.
pub fn is_virtual_clipboard_marker_available() -> bool {
    let cf = virtual_clipboard_marker_cf();
    cf != 0 && unsafe { IsClipboardFormatAvailable(cf) }.is_ok()
}

/// Registered clipboard format ID for `CFSTR_FILEDESCRIPTORW`.
pub fn cf_file_descriptor_w() -> u16 {
    static CF: OnceLock<u16> = OnceLock::new();
    *CF.get_or_init(|| unsafe { RegisterClipboardFormatW(CFSTR_FILEDESCRIPTORW) as u16 })
}

/// Registered clipboard format ID for `CFSTR_FILECONTENTS`.
pub fn cf_file_contents() -> u16 {
    static CF: OnceLock<u16> = OnceLock::new();
    *CF.get_or_init(|| unsafe { RegisterClipboardFormatW(CFSTR_FILECONTENTS) as u16 })
}

/// Registered clipboard format ID for `"Preferred DropEffect"`.
pub fn cf_preferred_drop_effect() -> u16 {
    static CF: OnceLock<u16> = OnceLock::new();
    *CF.get_or_init(|| unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) as u16 })
}

/// Validated, normalized virtual clipboard entry ready for `FILEDESCRIPTORW`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedVirtualEntry {
    /// Windows backslash-separated relative path (e.g. `"Docs\\sub\\a.txt"`).
    pub win_rel_path: String,
    /// UTF-16 code units of `win_rel_path` (without trailing NUL; `len <= 259`).
    pub wide_path: Vec<u16>,
    /// NUL-terminated UTF-16 leaf name used for `IStream::Stat`.
    pub leaf_name_wide_nul: Vec<u16>,
    /// Declared file byte length (`0` for directories).
    pub size: u64,
    /// Whether this item represents a directory (`FILE_ATTRIBUTE_DIRECTORY`).
    pub is_dir: bool,
}

/// Validates and normalizes wire [`ClipboardVirtualEntry`] records into safe
/// Windows relative paths:
/// - Enforces `1..=2048` entries.
/// - Rejects leading/trailing slashes, drive colons (`:`), empty components,
///   `.` / `..` traversal, control characters, and Windows reserved device
///   names (`CON`, `NUL`, `AUX`, `PRN`, `COM*`, `LPT*`, `CONIN$`, `CONOUT$`).
/// - Converts `/` to Windows `\` and enforces `< 260` UTF-16 code units so
///   every path fits cleanly inside `FILEDESCRIPTORW::cFileName`.
/// - Rejects duplicate case-insensitive relative paths.
pub fn validate_virtual_entries(
    entries: &[ClipboardVirtualEntry],
) -> Result<Vec<ValidatedVirtualEntry>, String> {
    if entries.is_empty() {
        return Err("虚拟剪贴板条目列表为空".to_owned());
    }
    if entries.len() > CLIPBOARD_VIRTUAL_MAX_ENTRIES {
        return Err(format!(
            "虚拟剪贴板条目数 {} 超出上限 {}",
            entries.len(),
            CLIPBOARD_VIRTUAL_MAX_ENTRIES
        ));
    }

    let mut seen_lower = HashSet::with_capacity(entries.len());
    let mut out = Vec::with_capacity(entries.len());

    for raw in entries {
        let path_str = &raw.rel_path;
        if path_str.is_empty()
            || path_str.starts_with('/')
            || path_str.starts_with('\\')
            || path_str.ends_with('/')
            || path_str.ends_with('\\')
            || path_str.contains(':')
        {
            return Err(format!("非法虚拟剪贴板相对路径：{path_str}"));
        }

        let mut segments = Vec::new();
        for seg in path_str.split(['/', '\\']) {
            if seg.is_empty() {
                return Err(format!("虚拟剪贴板路径包含空组件：{path_str}"));
            }
            validate_archive_component(seg)
                .map_err(|_| format!("虚拟剪贴板包含不安全路径组件：{seg}"))?;
            segments.push(seg);
        }

        let win_rel_path = segments.join("\\");
        let dedup_key = win_rel_path.to_ascii_lowercase();
        if !seen_lower.insert(dedup_key) {
            return Err(format!("虚拟剪贴板包含重复路径：{win_rel_path}"));
        }

        let wide_path: Vec<u16> = win_rel_path.encode_utf16().collect();
        if wide_path.is_empty() || wide_path.len() > MAX_FILEDESCRIPTOR_PATH_UNITS {
            return Err(format!(
                "虚拟剪贴板相对路径超出 MAX_PATH 限制：{win_rel_path}"
            ));
        }

        let leaf = segments.last().copied().unwrap_or(&win_rel_path);
        let leaf_name_wide_nul: Vec<u16> = leaf.encode_utf16().chain(core::iter::once(0)).collect();
        let size = if raw.is_dir { 0 } else { raw.size };
        if size > FILE_MAX_SIZE {
            return Err(format!("虚拟剪贴板文件大小超出上限：{win_rel_path}"));
        }

        out.push(ValidatedVirtualEntry {
            win_rel_path,
            wide_path,
            leaf_name_wide_nul,
            size,
            is_dir: raw.is_dir,
        });
    }

    Ok(out)
}

/// Serializes validated entries into a binary `FILEGROUPDESCRIPTORW` blob ready
/// for `CFSTR_FILEDESCRIPTORW` (`TYMED_HGLOBAL`).
pub fn build_file_group_descriptor_bytes(entries: &[ValidatedVirtualEntry]) -> Vec<u8> {
    let fgd_offset = offset_of!(FILEGROUPDESCRIPTORW, fgd);
    let fd_size = size_of::<FILEDESCRIPTORW>();
    let total_len = fgd_offset + entries.len() * fd_size;
    let mut out = vec![0u8; total_len];

    let count = entries.len() as u32;
    out[..4].copy_from_slice(&count.to_le_bytes());

    let flags = (FD_FILESIZE.0 | FD_ATTRIBUTES.0 | FD_PROGRESSUI.0 | FD_UNICODE.0) as u32;
    for (idx, item) in entries.iter().enumerate() {
        let mut fd = FILEDESCRIPTORW {
            dwFlags: flags,
            dwFileAttributes: if item.is_dir {
                FILE_ATTRIBUTE_DIRECTORY.0
            } else {
                FILE_ATTRIBUTE_NORMAL.0
            },
            nFileSizeHigh: (item.size >> 32) as u32,
            nFileSizeLow: (item.size & 0xFFFF_FFFF) as u32,
            ..Default::default()
        };
        let mut c_name = [0u16; 260];
        c_name[..item.wide_path.len()].copy_from_slice(&item.wide_path);
        fd.cFileName = c_name;

        let start = fgd_offset + idx * fd_size;
        // SAFETY: `fd` is fully initialized on stack with size `fd_size`.
        let raw_bytes =
            unsafe { core::slice::from_raw_parts((&raw const fd).cast::<u8>(), fd_size) };
        out[start..start + fd_size].copy_from_slice(raw_bytes);
    }

    out
}

fn alloc_hglobal_copy(bytes: &[u8]) -> windows_core::Result<HGLOBAL> {
    if bytes.is_empty() {
        return Err(E_INVALIDARG.into());
    }
    // SAFETY: movable block is allocated, locked, populated, and unlocked; any
    // failure frees `handle` before returning.
    unsafe {
        let handle =
            GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len()).map_err(|_| E_OUTOFMEMORY)?;
        let ptr = GlobalLock(handle);
        if ptr.is_null() {
            let _ = GlobalFree(Some(handle));
            return Err(E_OUTOFMEMORY.into());
        }
        ptr.cast::<u8>()
            .copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
        let _ = GlobalUnlock(handle);
        Ok(handle)
    }
}

// ===========================================================================
// Condition-variable bounded chunk queue & stream callbacks
// ===========================================================================

#[derive(Default)]
struct StreamQueueInner {
    chunks: VecDeque<Vec<u8>>,
    received_bytes: u64,
    remote_eof: bool,
    error: Option<String>,
    disconnected: bool,
}

enum PopOutcome {
    Chunk { data: Vec<u8>, more_expected: bool },
    Eof,
    Aborted,
    TimedOut,
}

/// Thread-safe, condition-variable synchronized bounded stream buffer bridging
/// async QUIC clipboard tasks to synchronous COM `IStream::Read` calls.
#[derive(Default)]
pub struct SharedVirtualStreamQueue {
    inner: Mutex<StreamQueueInner>,
    cv: Condvar,
}

impl SharedVirtualStreamQueue {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, StreamQueueInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Pushes one incoming `VirtualStreamChunk` (`<= 256 KiB`) into the queue.
    /// Rejects oversized chunks, post-EOF trailing chunks, or uncredited floods.
    pub fn push_chunk(&self, data: Vec<u8>, eof: bool) -> Result<(), String> {
        if data.len() > CLIPBOARD_VIRTUAL_CHUNK_MAX {
            self.fail("远端虚拟剪贴板分片超出 256 KiB 上限".to_owned());
            return Err("chunk exceeded 256 KiB".to_owned());
        }
        let mut guard = self.lock();
        if guard.disconnected || guard.error.is_some() {
            return Ok(());
        }
        if guard.remote_eof {
            guard.chunks.clear();
            guard.error = Some("远端在 EOF 后继续发送非法数据块".to_owned());
            self.cv.notify_all();
            return Err("chunk after eof".to_owned());
        }
        if guard.chunks.len() >= MAX_QUEUED_STREAM_CHUNKS {
            guard.chunks.clear();
            guard.error = Some("远端超出信用窗口上限发送分片，已断开流".to_owned());
            self.cv.notify_all();
            return Err("credit window overflow".to_owned());
        }
        let next_total = guard
            .received_bytes
            .checked_add(data.len() as u64)
            .filter(|&tot| tot <= FILE_MAX_SIZE);
        let Some(next_total) = next_total else {
            guard.chunks.clear();
            guard.error = Some("远端虚拟文件流累计体积超出上限".to_owned());
            self.cv.notify_all();
            return Err("stream total exceeded FILE_MAX_SIZE".to_owned());
        };
        guard.received_bytes = next_total;
        if !data.is_empty() {
            guard.chunks.push_back(data);
        }
        if eof {
            guard.remote_eof = true;
        }
        self.cv.notify_all();
        Ok(())
    }

    /// Marks the stream failed with `message` and immediately wakes any blocked
    /// `IStream::Read` thread.
    pub fn fail(&self, message: String) {
        let mut guard = self.lock();
        guard.chunks.clear();
        if guard.error.is_none() {
            guard.error = Some(message);
        }
        self.cv.notify_all();
    }

    /// Marks the underlying remote session disconnected and immediately wakes
    /// any blocked `IStream::Read` thread so `explorer.exe` never hangs.
    pub fn abort_disconnected(&self) {
        let mut guard = self.lock();
        guard.chunks.clear();
        guard.disconnected = true;
        self.cv.notify_all();
    }

    /// Whether the peer already finished sending (`eof`) or aborted/disconnected.
    pub fn finished_remotely(&self) -> bool {
        let guard = self.lock();
        guard.remote_eof || guard.disconnected || guard.error.is_some()
    }

    fn pop_next_within(&self, timeout: Duration) -> PopOutcome {
        let deadline = Instant::now() + timeout;
        let mut guard = self.lock();
        loop {
            if guard.disconnected || guard.error.is_some() {
                return PopOutcome::Aborted;
            }
            if let Some(chunk) = guard.chunks.pop_front() {
                let more_expected = !guard.remote_eof;
                return PopOutcome::Chunk {
                    data: chunk,
                    more_expected,
                };
            }
            if guard.remote_eof {
                return PopOutcome::Eof;
            }
            let now = Instant::now();
            if now >= deadline {
                guard.error = Some("等待远端虚拟剪贴板数据块超时".to_owned());
                return PopOutcome::TimedOut;
            }
            let wait_for = deadline.saturating_duration_since(now);
            let (next_guard, wait_res) = self
                .cv
                .wait_timeout(guard, wait_for)
                .unwrap_or_else(PoisonError::into_inner);
            guard = next_guard;
            if wait_res.timed_out()
                && guard.chunks.is_empty()
                && !guard.remote_eof
                && !guard.disconnected
                && guard.error.is_none()
            {
                guard.error = Some("等待远端虚拟剪贴板数据块超时".to_owned());
                return PopOutcome::TimedOut;
            }
        }
    }
}

/// Bridge implemented by `yq-ffi` (and unit-test harnesses) to drive wire
/// `VirtualStreamRequest` / `VirtualStreamCredit` / `VirtualStreamCancel` frames
/// and UI progress updates.
pub trait VirtualStreamCallbacks: Send + Sync + 'static {
    /// Allocates a new `stream_id`, registers a [`SharedVirtualStreamQueue`],
    /// and dispatches `VirtualStreamRequest` with initial credits.
    fn open_stream(
        &self,
        batch_id: u64,
        entry_index: u32,
        expected_size: u64,
    ) -> Result<(u64, Arc<SharedVirtualStreamQueue>), String>;

    /// Replenishes `credits` after `IStream::Read` drains queued chunk(s).
    fn on_chunk_consumed(&self, stream_id: u64, credits: u32);

    /// Reports bytes copied out to Explorer and whether this stream hit clean EOF.
    fn on_bytes_read(&self, batch_id: u64, entry_index: u32, delta_bytes: u64, eof_completed: bool);

    /// Invoked once when `IStream` drops (or aborts on timeout). When
    /// `notify_peer_cancel == true`, sends `VirtualStreamCancel { stream_id }`.
    fn on_stream_dropped(
        &self,
        batch_id: u64,
        entry_index: u32,
        stream_id: u64,
        notify_peer_cancel: bool,
    );
}

// ===========================================================================
// COM `IStream` implementation (`VirtualFileStream`)
// ===========================================================================

#[derive(Default)]
struct ReaderCursor {
    current: Vec<u8>,
    offset: usize,
    position: u64,
    eof_delivered: bool,
    failed: bool,
    drop_reported: bool,
}

#[implement(IStream)]
pub struct VirtualFileStream {
    batch_id: u64,
    entry_index: u32,
    stream_id: u64,
    expected_size: u64,
    leaf_name_wide_nul: Vec<u16>,
    chunk_timeout: Duration,
    queue: Arc<SharedVirtualStreamQueue>,
    callbacks: Arc<dyn VirtualStreamCallbacks>,
    cursor: Mutex<ReaderCursor>,
}

pub struct VirtualFileStreamConfig {
    pub batch_id: u64,
    pub entry_index: u32,
    pub stream_id: u64,
    pub expected_size: u64,
    pub leaf_name_wide_nul: Vec<u16>,
    pub chunk_timeout: Duration,
    pub queue: Arc<SharedVirtualStreamQueue>,
    pub callbacks: Arc<dyn VirtualStreamCallbacks>,
}

impl VirtualFileStream {
    pub fn new(cfg: VirtualFileStreamConfig) -> Self {
        Self {
            batch_id: cfg.batch_id,
            entry_index: cfg.entry_index,
            stream_id: cfg.stream_id,
            expected_size: cfg.expected_size,
            leaf_name_wide_nul: cfg.leaf_name_wide_nul,
            chunk_timeout: cfg.chunk_timeout,
            queue: cfg.queue,
            callbacks: cfg.callbacks,
            cursor: Mutex::new(ReaderCursor::default()),
        }
    }

    fn lock_cursor(&self) -> std::sync::MutexGuard<'_, ReaderCursor> {
        self.cursor.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn report_close_once(&self, cursor: &mut ReaderCursor, force_cancel: bool) {
        if !cursor.drop_reported {
            cursor.drop_reported = true;
            let is_benign_empty = self.expected_size == 0 && !cursor.failed && !force_cancel;
            if is_benign_empty && !cursor.eof_delivered {
                cursor.eof_delivered = true;
                self.callbacks
                    .on_bytes_read(self.batch_id, self.entry_index, 0, true);
            }
            let notify = if is_benign_empty {
                false
            } else {
                force_cancel || !self.queue.finished_remotely()
            };
            self.callbacks.on_stream_dropped(
                self.batch_id,
                self.entry_index,
                self.stream_id,
                notify,
            );
        }
    }
}

impl Drop for VirtualFileStream {
    fn drop(&mut self) {
        let mut cursor = self.lock_cursor();
        self.report_close_once(&mut cursor, false);
    }
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
impl ISequentialStream_Impl for VirtualFileStream_Impl {
    fn Read(&self, pv: *mut c_void, cb: u32, pcbread: *mut u32) -> HRESULT {
        if !pcbread.is_null() {
            // SAFETY: caller supplied writable `pcbread`.
            unsafe {
                *pcbread = 0;
            }
        }
        if pv.is_null() {
            return STG_E_INVALIDPOINTER;
        }
        if cb == 0 {
            return S_OK;
        }

        let mut cursor = self.lock_cursor();
        if cursor.failed {
            return E_FAIL;
        }
        if cursor.eof_delivered {
            return S_FALSE;
        }

        // SAFETY: `pv` points to a caller buffer of at least `cb` writable bytes.
        let out_buf = unsafe { core::slice::from_raw_parts_mut(pv.cast::<u8>(), cb as usize) };
        let mut filled = 0usize;
        let mut hit_eof_now = false;

        while filled < out_buf.len() {
            if cursor.offset < cursor.current.len() {
                let avail = cursor.current.len() - cursor.offset;
                let take = avail.min(out_buf.len() - filled);
                out_buf[filled..filled + take]
                    .copy_from_slice(&cursor.current[cursor.offset..cursor.offset + take]);
                cursor.offset += take;
                cursor.position = cursor.position.saturating_add(take as u64);
                filled += take;
                if cursor.offset >= cursor.current.len() {
                    cursor.current.clear();
                    cursor.offset = 0;
                }
                continue;
            }

            match self.queue.pop_next_within(self.chunk_timeout) {
                PopOutcome::Chunk {
                    data,
                    more_expected,
                } => {
                    if more_expected {
                        self.callbacks.on_chunk_consumed(self.stream_id, 1);
                    }
                    cursor.current = data;
                    cursor.offset = 0;
                }
                PopOutcome::Eof => {
                    cursor.eof_delivered = true;
                    hit_eof_now = true;
                    break;
                }
                PopOutcome::Aborted => {
                    cursor.failed = true;
                    self.report_close_once(&mut cursor, false);
                    return E_FAIL;
                }
                PopOutcome::TimedOut => {
                    cursor.failed = true;
                    self.report_close_once(&mut cursor, true);
                    return E_FAIL;
                }
            }
        }

        // If the buffer filled to `cb` AND no bytes remain buffered locally nor
        // in the closed remote queue, mark EOF completed eagerly so single-read
        // exact-size consumers still report completion immediately.
        if !hit_eof_now
            && cursor.current.is_empty()
            && filled > 0
            && matches!(self.queue.pop_nonblocking_eof(), Some(true))
        {
            cursor.eof_delivered = true;
            hit_eof_now = true;
        }

        if filled > 0 || hit_eof_now {
            self.callbacks.on_bytes_read(
                self.batch_id,
                self.entry_index,
                filled as u64,
                hit_eof_now,
            );
        }

        if !pcbread.is_null() {
            // SAFETY: caller supplied writable `pcbread`.
            unsafe {
                *pcbread = filled as u32;
            }
        }
        if filled > 0 { S_OK } else { S_FALSE }
    }

    fn Write(&self, _pv: *const c_void, _cb: u32, pcbwritten: *mut u32) -> HRESULT {
        if !pcbwritten.is_null() {
            // SAFETY: caller supplied writable `pcbwritten`.
            unsafe {
                *pcbwritten = 0;
            }
        }
        STG_E_ACCESSDENIED
    }
}

impl SharedVirtualStreamQueue {
    fn pop_nonblocking_eof(&self) -> Option<bool> {
        let guard = self.lock();
        if guard.disconnected || guard.error.is_some() {
            None
        } else {
            Some(guard.remote_eof && guard.chunks.is_empty())
        }
    }
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
impl IStream_Impl for VirtualFileStream_Impl {
    fn Seek(
        &self,
        dlibmove: i64,
        dworigin: STREAM_SEEK,
        plibnewposition: *mut u64,
    ) -> windows_core::Result<()> {
        let pos = self.lock_cursor().position;
        let ok = (dworigin == STREAM_SEEK_CUR && dlibmove == 0)
            || (dworigin == STREAM_SEEK_SET && dlibmove >= 0 && (dlibmove as u64) == pos);
        if !ok {
            return Err(E_NOTIMPL.into());
        }
        if !plibnewposition.is_null() {
            // SAFETY: caller supplied writable `plibnewposition`.
            unsafe {
                *plibnewposition = pos;
            }
        }
        Ok(())
    }

    fn SetSize(&self, _libnewsize: u64) -> windows_core::Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn CopyTo(
        &self,
        pstm: Ref<IStream>,
        cb: u64,
        pcbread: *mut u64,
        pcbwritten: *mut u64,
    ) -> windows_core::Result<()> {
        if !pcbread.is_null() {
            unsafe {
                *pcbread = 0;
            }
        }
        if !pcbwritten.is_null() {
            unsafe {
                *pcbwritten = 0;
            }
        }
        let Some(dest) = pstm.as_ref() else {
            return Err(STG_E_INVALIDPOINTER.into());
        };

        let mut buf = vec![0u8; COPY_TO_BUF_LEN];
        let mut total_read = 0u64;
        let mut total_written = 0u64;

        while total_read < cb {
            let want = (cb - total_read).min(buf.len() as u64) as u32;
            let mut got = 0u32;
            let hr = self.Read(buf.as_mut_ptr().cast::<c_void>(), want, &mut got);
            if hr.is_err() {
                return Err(hr.into());
            }
            if got == 0 {
                break;
            }
            total_read = total_read.saturating_add(u64::from(got));
            let mut wrote = 0u32;
            // SAFETY: `buf[..got]` is valid initialized memory and `dest` is a live `IStream`.
            let whr = unsafe { dest.Write(buf.as_ptr().cast::<c_void>(), got, Some(&mut wrote)) };
            if whr.is_err() {
                return Err(whr.into());
            }
            total_written = total_written.saturating_add(u64::from(wrote));
            if wrote < got {
                break;
            }
        }

        if !pcbread.is_null() {
            unsafe {
                *pcbread = total_read;
            }
        }
        if !pcbwritten.is_null() {
            unsafe {
                *pcbwritten = total_written;
            }
        }
        Ok(())
    }

    fn Commit(&self, _grfcommitflags: &STGC) -> windows_core::Result<()> {
        Ok(())
    }

    fn Revert(&self) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn LockRegion(
        &self,
        _liboffset: u64,
        _cb: u64,
        _dwlocktype: &LOCKTYPE,
    ) -> windows_core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(
        &self,
        _liboffset: u64,
        _cb: u64,
        _dwlocktype: u32,
    ) -> windows_core::Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Stat(&self, pstatstg: *mut STATSTG, grfstatflag: &STATFLAG) -> windows_core::Result<()> {
        if pstatstg.is_null() {
            return Err(E_POINTER.into());
        }
        let mut st = STATSTG {
            r#type: STGTY_STREAM.0 as u32,
            cbSize: self.expected_size,
            ..Default::default()
        };
        if (grfstatflag.0 & STATFLAG_NONAME.0) == 0 && !self.leaf_name_wide_nul.is_empty() {
            let byte_len = self.leaf_name_wide_nul.len() * size_of::<u16>();
            // SAFETY: `CoTaskMemAlloc` allocates COM task memory freed by the caller via `CoTaskMemFree`.
            unsafe {
                let mem = CoTaskMemAlloc(byte_len);
                if mem.is_null() {
                    return Err(E_OUTOFMEMORY.into());
                }
                mem.cast::<u16>().copy_from_nonoverlapping(
                    self.leaf_name_wide_nul.as_ptr(),
                    self.leaf_name_wide_nul.len(),
                );
                st.pwcsName = PWSTR(mem.cast::<u16>());
            }
        }
        // SAFETY: `pstatstg` was checked non-null.
        unsafe {
            *pstatstg = st;
        }
        Ok(())
    }

    fn Clone(&self) -> windows_core::Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}

// ===========================================================================
// COM `IDataObject` implementation (`VirtualClipboardDataObject`)
// ===========================================================================

#[implement(IDataObject)]
pub struct VirtualClipboardDataObject {
    batch_id: u64,
    entries: Arc<Vec<ValidatedVirtualEntry>>,
    fgd_bytes: Arc<Vec<u8>>,
    chunk_timeout: Duration,
    callbacks: Arc<dyn VirtualStreamCallbacks>,
    cf_fgd: u16,
    cf_contents: u16,
    cf_drop_effect: u16,
    cf_marker: u16,
    sideband: Mutex<Vec<(u16, Vec<u8>)>>,
}

impl VirtualClipboardDataObject {
    pub fn new(
        batch_id: u64,
        entries: Arc<Vec<ValidatedVirtualEntry>>,
        chunk_timeout: Duration,
        callbacks: Arc<dyn VirtualStreamCallbacks>,
    ) -> Self {
        let fgd_bytes = Arc::new(build_file_group_descriptor_bytes(&entries));
        Self {
            batch_id,
            entries,
            fgd_bytes,
            chunk_timeout,
            callbacks,
            cf_fgd: cf_file_descriptor_w(),
            cf_contents: cf_file_contents(),
            cf_drop_effect: cf_preferred_drop_effect(),
            cf_marker: virtual_clipboard_marker_cf() as u16,
            sideband: Mutex::new(Vec::new()),
        }
    }

    /// Instantiates a live COM [`IDataObject`] from validated virtual entries.
    pub fn create_com_object(
        batch_id: u64,
        entries: Arc<Vec<ValidatedVirtualEntry>>,
        chunk_timeout: Duration,
        callbacks: Arc<dyn VirtualStreamCallbacks>,
    ) -> IDataObject {
        Self::new(batch_id, entries, chunk_timeout, callbacks).into()
    }

    fn lock_sideband(&self) -> std::sync::MutexGuard<'_, Vec<(u16, Vec<u8>)>> {
        self.sideband.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn hglobal_medium(bytes: &[u8]) -> windows_core::Result<STGMEDIUM> {
        let hglobal = alloc_hglobal_copy(bytes)?;
        Ok(STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: hglobal },
            pUnkForRelease: ManuallyDrop::new(None),
        })
    }
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
impl IDataObject_Impl for VirtualClipboardDataObject_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> windows_core::Result<STGMEDIUM> {
        if pformatetcin.is_null() {
            return Err(E_INVALIDARG.into());
        }
        // SAFETY: `pformatetcin` was checked non-null.
        let fmt = unsafe { *pformatetcin };
        if fmt.dwAspect != DVASPECT_CONTENT.0 {
            return Err(DV_E_DVASPECT.into());
        }

        if fmt.cfFormat == self.cf_fgd {
            if fmt.lindex != -1 {
                return Err(DV_E_LINDEX.into());
            }
            if (fmt.tymed & (TYMED_HGLOBAL.0 as u32)) == 0 {
                return Err(DV_E_TYMED.into());
            }
            return VirtualClipboardDataObject::hglobal_medium(&self.fgd_bytes);
        }

        if fmt.cfFormat == self.cf_drop_effect {
            if fmt.lindex != -1 {
                return Err(DV_E_LINDEX.into());
            }
            if (fmt.tymed & (TYMED_HGLOBAL.0 as u32)) == 0 {
                return Err(DV_E_TYMED.into());
            }
            return VirtualClipboardDataObject::hglobal_medium(&DROPEFFECT_COPY.0.to_le_bytes());
        }

        if fmt.cfFormat == self.cf_marker {
            if fmt.lindex != -1 {
                return Err(DV_E_LINDEX.into());
            }
            if (fmt.tymed & (TYMED_HGLOBAL.0 as u32)) == 0 {
                return Err(DV_E_TYMED.into());
            }
            return VirtualClipboardDataObject::hglobal_medium(b"YQVC");
        }

        if fmt.cfFormat == self.cf_contents {
            if fmt.lindex < 0 || (fmt.lindex as usize) >= self.entries.len() {
                return Err(DV_E_LINDEX.into());
            }
            let idx = fmt.lindex as usize;
            let entry = &self.entries[idx];
            if entry.is_dir {
                return Err(DV_E_LINDEX.into());
            }
            if (fmt.tymed & (TYMED_ISTREAM.0 as u32)) == 0 {
                return Err(DV_E_TYMED.into());
            }
            let (stream_id, queue) = self
                .callbacks
                .open_stream(self.batch_id, idx as u32, entry.size)
                .map_err(|_| E_FAIL)?;
            let stream: IStream = VirtualFileStream::new(VirtualFileStreamConfig {
                batch_id: self.batch_id,
                entry_index: idx as u32,
                stream_id,
                expected_size: entry.size,
                leaf_name_wide_nul: entry.leaf_name_wide_nul.clone(),
                chunk_timeout: self.chunk_timeout,
                queue,
                callbacks: Arc::clone(&self.callbacks),
            })
            .into();
            return Ok(STGMEDIUM {
                tymed: TYMED_ISTREAM.0 as u32,
                u: STGMEDIUM_0 {
                    pstm: ManuallyDrop::new(Some(stream)),
                },
                pUnkForRelease: ManuallyDrop::new(None),
            });
        }

        let maybe_sideband = self
            .lock_sideband()
            .iter()
            .find(|(cf, _)| *cf == fmt.cfFormat)
            .map(|(_, data)| data.clone());
        if let Some(bytes) = maybe_sideband {
            if (fmt.tymed & (TYMED_HGLOBAL.0 as u32)) == 0 {
                return Err(DV_E_TYMED.into());
            }
            return VirtualClipboardDataObject::hglobal_medium(&bytes);
        }

        Err(DV_E_FORMATETC.into())
    }

    fn GetDataHere(
        &self,
        pformatetc: *const FORMATETC,
        pmedium: *mut STGMEDIUM,
    ) -> windows_core::Result<()> {
        if pformatetc.is_null() || pmedium.is_null() {
            return Err(E_POINTER.into());
        }
        Err(DV_E_TYMED.into())
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        if pformatetc.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: `pformatetc` was checked non-null.
        let fmt = unsafe { *pformatetc };
        if fmt.dwAspect != DVASPECT_CONTENT.0 {
            return DV_E_DVASPECT;
        }

        if fmt.cfFormat == self.cf_fgd
            || fmt.cfFormat == self.cf_drop_effect
            || fmt.cfFormat == self.cf_marker
        {
            if fmt.lindex != -1 {
                return DV_E_LINDEX;
            }
            if (fmt.tymed & (TYMED_HGLOBAL.0 as u32)) == 0 {
                return DV_E_TYMED;
            }
            return S_OK;
        }

        if fmt.cfFormat == self.cf_contents {
            let index_ok = fmt.lindex == -1
                || (fmt.lindex >= 0
                    && (fmt.lindex as usize) < self.entries.len()
                    && !self.entries[fmt.lindex as usize].is_dir);
            if !index_ok {
                return DV_E_LINDEX;
            }
            if (fmt.tymed & (TYMED_ISTREAM.0 as u32)) == 0 {
                return DV_E_TYMED;
            }
            return S_OK;
        }

        if self
            .lock_sideband()
            .iter()
            .any(|(cf, _)| *cf == fmt.cfFormat)
        {
            if (fmt.tymed & (TYMED_HGLOBAL.0 as u32)) == 0 {
                return DV_E_TYMED;
            }
            return S_OK;
        }

        DV_E_FORMATETC
    }

    fn GetCanonicalFormatEtc(
        &self,
        pformatectin: *const FORMATETC,
        pformatetcout: *mut FORMATETC,
    ) -> HRESULT {
        if pformatetcout.is_null() {
            return E_POINTER;
        }
        // SAFETY: `pformatetcout` was checked non-null; `ptd` is cleared per COM contract.
        unsafe {
            let mut out = if pformatectin.is_null() {
                FORMATETC::default()
            } else {
                *pformatectin
            };
            out.ptd = core::ptr::null_mut();
            *pformatetcout = out;
        }
        DATA_S_SAMEFORMATETC
    }

    fn SetData(
        &self,
        pformatetc: *const FORMATETC,
        pmedium: *const STGMEDIUM,
        frelease: BOOL,
    ) -> windows_core::Result<()> {
        if pformatetc.is_null() || pmedium.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: pointers were checked non-null above. Also per COM rules, if
        // `SetData` returns `Err(...)`, the caller retains ownership of `pmedium`
        // and frees it; only when returning `Ok(())` with `frelease == TRUE`
        // do we call `ReleaseStgMedium`.
        unsafe {
            let fmt = *pformatetc;
            let med = &*pmedium;
            if med.tymed != (TYMED_HGLOBAL.0 as u32) || med.u.hGlobal.is_invalid() {
                return Err(DV_E_TYMED.into());
            }
            let size = GlobalSize(med.u.hGlobal);
            if size == 0 || size > MAX_SIDEBAND_BYTES {
                return Err(E_NOTIMPL.into());
            }
            let ptr = GlobalLock(med.u.hGlobal);
            if ptr.is_null() {
                return Err(E_OUTOFMEMORY.into());
            }
            let copied = core::slice::from_raw_parts(ptr.cast::<u8>(), size).to_vec();
            let _ = GlobalUnlock(med.u.hGlobal);

            let mut guard = self.lock_sideband();
            if let Some(existing) = guard.iter_mut().find(|(cf, _)| *cf == fmt.cfFormat) {
                existing.1 = copied;
            } else if guard.len() < MAX_SIDEBAND_FORMATS {
                guard.push((fmt.cfFormat, copied));
            } else {
                return Err(E_OUTOFMEMORY.into());
            }
            drop(guard);

            if frelease.as_bool() {
                ReleaseStgMedium(pmedium.cast_mut());
            }
        }
        Ok(())
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> windows_core::Result<IEnumFORMATETC> {
        if dwdirection != (DATADIR_GET.0 as u32) {
            return Err(E_NOTIMPL.into());
        }
        let formats = [
            FORMATETC {
                cfFormat: self.cf_fgd,
                ptd: core::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            },
            FORMATETC {
                cfFormat: self.cf_contents,
                ptd: core::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_ISTREAM.0 as u32,
            },
            FORMATETC {
                cfFormat: self.cf_drop_effect,
                ptd: core::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            },
            FORMATETC {
                cfFormat: self.cf_marker,
                ptd: core::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            },
        ];
        // SAFETY: `SHCreateStdEnumFmtEtc` copies the `FORMATETC` slice into a COM enumerator.
        unsafe { SHCreateStdEnumFmtEtc(&formats) }
    }

    fn DAdvise(
        &self,
        _pformatetc: *const FORMATETC,
        _advf: u32,
        _padvsink: Ref<IAdviseSink>,
    ) -> windows_core::Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _dwconnection: u32) -> windows_core::Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> windows_core::Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

// ===========================================================================
// Dedicated STA OLE Clipboard Thread (`OleVirtualClipboard`)
// ===========================================================================

/// Direct FFI call to `ole32.dll!OleIsCurrentClipboard` checking exact `S_OK` (`0`).
///
/// NOTE: `windows::Win32::System::Ole::OleIsCurrentClipboard` wraps `.ok()`,
/// which returns `Ok(())` for **both** `S_OK` (`0`) and `S_FALSE` (`1`)!
/// Checking exact `hr == S_OK` prevents clearing a user's newer clipboard copy.
fn is_exact_current_ole_clipboard(obj: &IDataObject) -> bool {
    windows_core::link!("ole32.dll" "system" fn OleIsCurrentClipboard(pdataobj: *mut c_void) -> HRESULT);
    // SAFETY: `obj.as_raw()` is a live STA `IDataObject` pointer on this STA thread.
    unsafe { OleIsCurrentClipboard(obj.as_raw()) == S_OK }
}

enum OleCmd {
    Mount {
        batch_id: u64,
        entries: Arc<Vec<ValidatedVirtualEntry>>,
        chunk_timeout: Duration,
        callbacks: Arc<dyn VirtualStreamCallbacks>,
        reply: oneshot::Sender<Result<(), String>>,
    },
    RevokeIfCurrent {
        reply: Option<oneshot::Sender<()>>,
    },
    Shutdown,
}

#[derive(Clone, Copy)]
struct SendWakeHandle(HANDLE);
// SAFETY: Win32 Event `HANDLE` created by `CreateEventW` is kernel-synchronized
// and thread-safe for `SetEvent` / `CloseHandle`.
unsafe impl Send for SendWakeHandle {}
unsafe impl Sync for SendWakeHandle {}

#[derive(Clone, Copy)]
struct StaClipboardOps {
    set_fn: fn(&IDataObject) -> Result<(), String>,
    revoke_fn: fn(&IDataObject),
}

fn prod_ole_set(obj: &IDataObject) -> Result<(), String> {
    let _commit_guard = crate::input_guard::shared_clipboard_commit_barrier().begin_commit();
    const ATTEMPTS: usize = 5;
    let mut last_err = None;
    for attempt in 1..=ATTEMPTS {
        // SAFETY: called on the STA thread after `OleInitialize`.
        match unsafe { OleSetClipboard(obj) } {
            Ok(()) => return Ok(()),
            Err(err) => {
                let cant_open = err.code() == CLIPBRD_E_CANT_OPEN;
                last_err = Some(err);
                if cant_open && attempt < ATTEMPTS {
                    std::thread::sleep(Duration::from_millis(8));
                    continue;
                }
                break;
            }
        }
    }
    Err(format!(
        "OleSetClipboard failed: {}",
        last_err.map_or_else(|| "unknown".to_owned(), |e| e.to_string())
    ))
}

fn prod_ole_revoke(prev: &IDataObject) {
    if is_exact_current_ole_clipboard(prev) {
        // SAFETY: `prev` is still the active OLE clipboard owner; passing `None`
        // revokes our virtual `IDataObject` without touching user-copied data.
        unsafe {
            let _ = OleSetClipboard(None);
        }
    }
}

fn noop_sta_set(_obj: &IDataObject) -> Result<(), String> {
    Ok(())
}

fn noop_sta_revoke(_prev: &IDataObject) {}

/// Manages a dedicated STA apartment thread hosting `OleInitialize` +
/// `OleSetClipboard` with a live Win32 message pump for cross-process Explorer
/// `IDataObject` / `IStream` marshaling.
pub struct OleVirtualClipboard {
    cmd_tx: std::sync::mpsc::Sender<OleCmd>,
    wake_event: SendWakeHandle,
    join_handle: Option<std::thread::JoinHandle<()>>,
}

impl OleVirtualClipboard {
    pub fn spawn() -> Result<Self, String> {
        Self::spawn_with_ops(StaClipboardOps {
            set_fn: prod_ole_set,
            revoke_fn: prod_ole_revoke,
        })
    }

    /// Spawns the real `yq-ole-vclip` STA apartment thread (`OleInitialize` +
    /// Win32 message loop + `mounted: Option<IDataObject>` ownership) without
    /// opening the global `WinSta0` clipboard so non-interactive sandbox tests
    /// deterministically exercise STA `IDataObject` retention and teardown.
    pub fn spawn_in_memory_sta() -> Result<Self, String> {
        Self::spawn_with_ops(StaClipboardOps {
            set_fn: noop_sta_set,
            revoke_fn: noop_sta_revoke,
        })
    }

    fn spawn_with_ops(ops: StaClipboardOps) -> Result<Self, String> {
        // SAFETY: anonymous auto-reset Win32 event handle.
        let event = unsafe { CreateEventW(None, false, false, None) }
            .map_err(|e| format!("CreateEventW failed: {e}"))?;
        let wake = SendWakeHandle(event);
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<OleCmd>();
        let (init_tx, init_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);

        let thread_wake = wake;
        let handle = std::thread::Builder::new()
            .name("yq-ole-vclip".into())
            .spawn(move || run_ole_sta_loop(thread_wake, cmd_rx, init_tx, ops))
            .map_err(|e| {
                unsafe {
                    let _ = CloseHandle(wake.0);
                }
                format!("failed to spawn STA OLE clipboard thread: {e}")
            })?;

        match init_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                cmd_tx,
                wake_event: wake,
                join_handle: Some(handle),
            }),
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = handle.join();
                Err("STA OLE clipboard thread exited during initialization".to_owned())
            }
        }
    }

    pub async fn mount(
        &self,
        batch_id: u64,
        entries: Arc<Vec<ValidatedVirtualEntry>>,
        chunk_timeout: Duration,
        callbacks: Arc<dyn VirtualStreamCallbacks>,
    ) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(OleCmd::Mount {
                batch_id,
                entries,
                chunk_timeout,
                callbacks,
                reply: tx,
            })
            .map_err(|_| "OLE 虚拟剪贴板线程已退出".to_owned())?;
        unsafe {
            let _ = SetEvent(self.wake_event.0);
        }
        rx.await
            .map_err(|_| "OLE 虚拟剪贴板挂载响应中断".to_owned())?
    }

    pub fn revoke_if_current_blocking(&self) {
        let _ = self.cmd_tx.send(OleCmd::RevokeIfCurrent { reply: None });
        unsafe {
            let _ = SetEvent(self.wake_event.0);
        }
    }

    pub async fn revoke_if_current(&self) {
        let (tx, rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(OleCmd::RevokeIfCurrent { reply: Some(tx) })
            .is_ok()
        {
            unsafe {
                let _ = SetEvent(self.wake_event.0);
            }
            let _ = rx.await;
        }
    }
}

impl Drop for OleVirtualClipboard {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(OleCmd::Shutdown);
        unsafe {
            let _ = SetEvent(self.wake_event.0);
        }
        if let Some(handle) = self.join_handle.take()
            && handle.thread().id() != std::thread::current().id()
        {
            let _ = handle.join();
        }
    }
}

fn revoke_mounted_if_current(mounted: &mut Option<IDataObject>, ops: StaClipboardOps) {
    if let Some(prev) = mounted.take() {
        (ops.revoke_fn)(&prev);
    }
}

fn run_ole_sta_loop(
    wake: SendWakeHandle,
    cmd_rx: std::sync::mpsc::Receiver<OleCmd>,
    init_tx: std::sync::mpsc::SyncSender<Result<(), String>>,
    ops: StaClipboardOps,
) {
    // SAFETY: fresh thread dedicated exclusively to STA OLE clipboard duties.
    let ole_res = unsafe { OleInitialize(None) };
    if let Err(err) = ole_res {
        let _ = init_tx.send(Err(format!("OleInitialize failed: {err}")));
        unsafe {
            let _ = CloseHandle(wake.0);
        }
        return;
    }
    let _ = init_tx.send(Ok(()));

    let mut mounted: Option<IDataObject> = None;
    let handles = [wake.0];

    'pump: loop {
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                OleCmd::Mount {
                    batch_id,
                    entries,
                    chunk_timeout,
                    callbacks,
                    reply,
                } => {
                    let obj = VirtualClipboardDataObject::create_com_object(
                        batch_id,
                        entries,
                        chunk_timeout,
                        callbacks,
                    );
                    let res = (ops.set_fn)(&obj);
                    if res.is_ok() {
                        mounted = Some(obj);
                    }
                    let _ = reply.send(res);
                }
                OleCmd::RevokeIfCurrent { reply } => {
                    revoke_mounted_if_current(&mut mounted, ops);
                    if let Some(tx) = reply {
                        let _ = tx.send(());
                    }
                }
                OleCmd::Shutdown => break 'pump,
            }
        }

        // Pump STA window messages so cross-process COM calls from Explorer are dispatched.
        let mut msg = MSG::default();
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = MsgWaitForMultipleObjects(Some(&handles), false, INFINITE, QS_ALLINPUT);
        }
    }

    revoke_mounted_if_current(&mut mounted, ops);
    // SAFETY: pairs 1-to-1 with `OleInitialize` above, and closes the wake
    // event owned for the STA thread's full lifetime after exiting `'pump`.
    unsafe {
        OleUninitialize();
        let _ = CloseHandle(wake.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use windows::Win32::System::Com::CoTaskMemFree;

    struct OpenedStreamRecord {
        batch_id: u64,
        entry_index: u32,
        expected_size: u64,
        stream_id: u64,
        queue: Arc<SharedVirtualStreamQueue>,
    }

    struct MockCallbacks {
        next_sid: AtomicU64,
        opened: Mutex<Vec<OpenedStreamRecord>>,
        credits_granted: Mutex<Vec<(u64, u32)>>,
        cancels: Mutex<Vec<u64>>,
        reads: Mutex<Vec<(u32, u64, bool)>>,
        completed_count: AtomicUsize,
    }

    impl Default for MockCallbacks {
        fn default() -> Self {
            Self {
                next_sid: AtomicU64::new(100),
                opened: Mutex::new(Vec::new()),
                credits_granted: Mutex::new(Vec::new()),
                cancels: Mutex::new(Vec::new()),
                reads: Mutex::new(Vec::new()),
                completed_count: AtomicUsize::new(0),
            }
        }
    }

    impl VirtualStreamCallbacks for MockCallbacks {
        fn open_stream(
            &self,
            batch_id: u64,
            entry_index: u32,
            expected_size: u64,
        ) -> Result<(u64, Arc<SharedVirtualStreamQueue>), String> {
            let sid = self.next_sid.fetch_add(1, Ordering::Relaxed);
            let q = SharedVirtualStreamQueue::new();
            self.opened.lock().unwrap().push(OpenedStreamRecord {
                batch_id,
                entry_index,
                expected_size,
                stream_id: sid,
                queue: Arc::clone(&q),
            });
            Ok((sid, q))
        }

        fn on_chunk_consumed(&self, stream_id: u64, credits: u32) {
            self.credits_granted
                .lock()
                .unwrap()
                .push((stream_id, credits));
        }

        fn on_bytes_read(
            &self,
            _batch_id: u64,
            entry_index: u32,
            delta_bytes: u64,
            eof_completed: bool,
        ) {
            self.reads
                .lock()
                .unwrap()
                .push((entry_index, delta_bytes, eof_completed));
            if eof_completed {
                self.completed_count.fetch_add(1, Ordering::Relaxed);
            }
        }

        fn on_stream_dropped(
            &self,
            _batch_id: u64,
            _entry_index: u32,
            stream_id: u64,
            notify_peer_cancel: bool,
        ) {
            if notify_peer_cancel {
                self.cancels.lock().unwrap().push(stream_id);
            }
        }
    }

    #[test]
    fn validate_virtual_entries_normalizes_slashes_and_blocks_traversal_reserved_and_overflow() {
        let valid = validate_virtual_entries(&[
            ClipboardVirtualEntry {
                rel_path: "Project".into(),
                size: 999,
                is_dir: true,
            },
            ClipboardVirtualEntry {
                rel_path: "Project/src/main.rs".into(),
                size: 4096,
                is_dir: false,
            },
        ])
        .unwrap();
        assert_eq!(valid.len(), 2);
        assert_eq!(valid[0].win_rel_path, "Project");
        assert_eq!(valid[0].size, 0);
        assert!(valid[0].is_dir);
        assert_eq!(valid[1].win_rel_path, r"Project\src\main.rs");
        assert_eq!(valid[1].size, 4096);

        for bad in [
            "../evil.exe",
            "Project/../evil.exe",
            r"C:\Windows\win.ini",
            "/abs/file.txt",
            "Project//double.txt",
            "Project/CON.txt",
            "NUL",
            "LPT1.inf",
        ] {
            assert!(
                validate_virtual_entries(&[ClipboardVirtualEntry {
                    rel_path: bad.into(),
                    size: 1,
                    is_dir: false,
                }])
                .is_err(),
                "must reject unsafe virtual path: {bad}"
            );
        }

        // Duplicate case-insensitive paths rejected.
        assert!(
            validate_virtual_entries(&[
                ClipboardVirtualEntry {
                    rel_path: "Docs/Readme.md".into(),
                    size: 1,
                    is_dir: false,
                },
                ClipboardVirtualEntry {
                    rel_path: "docs\\readme.md".into(),
                    size: 2,
                    is_dir: false,
                },
            ])
            .is_err()
        );
    }

    #[test]
    fn com_idataobject_exposes_filedescriptor_and_streams_chunks_with_credits_cancel_and_disconnect()
     {
        let raw_entries = vec![
            ClipboardVirtualEntry {
                rel_path: "FolderA".into(),
                size: 0,
                is_dir: true,
            },
            ClipboardVirtualEntry {
                rel_path: "FolderA/video.bin".into(),
                size: 5_000_000_000, // > 4 GiB tests 64-bit nFileSizeHigh/Low!
                is_dir: false,
            },
            ClipboardVirtualEntry {
                rel_path: "FolderA/hello.txt".into(),
                size: 11,
                is_dir: false,
            },
        ];
        let validated = Arc::new(validate_virtual_entries(&raw_entries).unwrap());
        let cb = Arc::new(MockCallbacks::default());
        let data_obj = VirtualClipboardDataObject::create_com_object(
            77,
            Arc::clone(&validated),
            Duration::from_millis(80),
            cb.clone(),
        );

        // 1. EnumFormatEtc advertises FILEDESCRIPTORW, FILECONTENTS, DropEffect, and Marker.
        let enumerator = unsafe { data_obj.EnumFormatEtc(DATADIR_GET.0 as u32) }.unwrap();
        let mut fetched = [FORMATETC::default(); 4];
        let mut count = 0u32;
        unsafe { enumerator.Next(&mut fetched, Some(&mut count)).ok() }.unwrap();
        assert_eq!(count, 4);
        assert!(
            fetched
                .iter()
                .any(|f| f.cfFormat == virtual_clipboard_marker_cf() as u16)
        );

        // 2. GetData(CFSTR_FILEDESCRIPTORW) returns valid packed FILEGROUPDESCRIPTORW.
        let fgd_fmt = FORMATETC {
            cfFormat: cf_file_descriptor_w(),
            ptd: core::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        assert_eq!(unsafe { data_obj.QueryGetData(&fgd_fmt) }, S_OK);
        let mut fgd_med = unsafe { data_obj.GetData(&fgd_fmt) }.unwrap();
        unsafe {
            let ptr = GlobalLock(fgd_med.u.hGlobal).cast::<u8>();
            assert!(!ptr.is_null());
            let c_items = u32::from_le_bytes(*ptr.cast::<[u8; 4]>());
            assert_eq!(c_items, 3);
            let fds_ptr = ptr
                .add(offset_of!(FILEGROUPDESCRIPTORW, fgd))
                .cast::<FILEDESCRIPTORW>();
            let fd0 = core::ptr::read_unaligned(fds_ptr);
            let fd1 = core::ptr::read_unaligned(fds_ptr.add(1));
            assert_ne!(fd0.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0, 0);
            assert_eq!(
                fd1.dwFlags & ((FD_FILESIZE.0 | FD_ATTRIBUTES.0) as u32),
                (FD_FILESIZE.0 | FD_ATTRIBUTES.0) as u32
            );
            let size64 = (u64::from(fd1.nFileSizeHigh) << 32) | u64::from(fd1.nFileSizeLow);
            assert_eq!(size64, 5_000_000_000);
            let name1 = fd1.cFileName;
            let nul = name1.iter().position(|&c| c == 0).unwrap();
            assert_eq!(
                String::from_utf16_lossy(&name1[..nul]),
                r"FolderA\video.bin"
            );
            let _ = GlobalUnlock(fgd_med.u.hGlobal);
            ReleaseStgMedium(&mut fgd_med);
        }

        // Directory index 0 cannot open a CFSTR_FILECONTENTS stream.
        let dir_contents_fmt = FORMATETC {
            cfFormat: cf_file_contents(),
            ptd: core::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: 0,
            tymed: TYMED_ISTREAM.0 as u32,
        };
        assert_eq!(
            unsafe { data_obj.QueryGetData(&dir_contents_fmt) },
            DV_E_LINDEX
        );

        // 3. Stream file index 2 ("FolderA/hello.txt", 11 bytes) across 2 chunks via credit flow.
        let file2_fmt = FORMATETC {
            cfFormat: cf_file_contents(),
            ptd: core::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: 2,
            tymed: TYMED_ISTREAM.0 as u32,
        };
        let mut med2 = unsafe { data_obj.GetData(&file2_fmt) }.unwrap();
        let (sid2, q2) = {
            let guard = cb.opened.lock().unwrap();
            let last = guard.last().unwrap();
            assert_eq!(
                (last.batch_id, last.entry_index, last.expected_size),
                (77, 2, 11)
            );
            (last.stream_id, Arc::clone(&last.queue))
        };

        let producer = std::thread::spawn(move || {
            q2.push_chunk(b"hello ".to_vec(), false).unwrap();
            std::thread::sleep(Duration::from_millis(10));
            q2.push_chunk(b"world".to_vec(), true).unwrap();
        });

        unsafe {
            let stream: &IStream = med2.u.pstm.as_ref().unwrap();
            let mut stat = STATSTG::default();
            stream.Stat(&mut stat, Default::default()).unwrap();
            let stat_size = stat.cbSize;
            assert_eq!(stat_size, 11);
            if !stat.pwcsName.is_null() {
                CoTaskMemFree(Some(stat.pwcsName.0.cast()));
            }
            let mut pos = 99u64;
            stream.Seek(0, STREAM_SEEK_SET, Some(&mut pos)).unwrap();
            assert_eq!(pos, 0);

            let mut buf = [0u8; 32];
            let mut read1 = 0u32;
            let hr1 = stream.Read(buf.as_mut_ptr().cast(), 32, Some(&mut read1));
            assert!(hr1.is_ok());
            assert_eq!(read1, 11);
            assert_eq!(&buf[..11], b"hello world");

            let mut read2 = 99u32;
            let hr2 = stream.Read(buf.as_mut_ptr().cast(), 32, Some(&mut read2));
            assert_eq!(hr2, S_FALSE);
            assert_eq!(read2, 0);
            ReleaseStgMedium(&mut med2);
        }
        producer.join().unwrap();
        assert_eq!(cb.credits_granted.lock().unwrap().as_slice(), &[(sid2, 1)]);
        assert_eq!(cb.completed_count.load(Ordering::Relaxed), 1);
        assert!(
            cb.cancels.lock().unwrap().is_empty(),
            "clean EOF must not emit cancel"
        );

        // 4. Mid-paste Explorer cancel (dropping STGMEDIUM/IStream before EOF) fires VirtualStreamCancel!
        let file1_fmt = FORMATETC {
            cfFormat: cf_file_contents(),
            ptd: core::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: 1,
            tymed: TYMED_ISTREAM.0 as u32,
        };
        let mut med_cancel = unsafe { data_obj.GetData(&file1_fmt) }.unwrap();
        let sid_cancel = cb.opened.lock().unwrap().last().unwrap().stream_id;
        unsafe {
            ReleaseStgMedium(&mut med_cancel);
        }
        assert_eq!(cb.cancels.lock().unwrap().as_slice(), &[sid_cancel]);

        // 5. Session disconnect immediately fails blocked IStream::Read with E_FAIL (zero hang).
        let mut med_disc = unsafe { data_obj.GetData(&file1_fmt) }.unwrap();
        let q_disc = Arc::clone(&cb.opened.lock().unwrap().last().unwrap().queue);
        let disc_trigger = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            q_disc.abort_disconnected();
        });
        unsafe {
            let stream: &IStream = med_disc.u.pstm.as_ref().unwrap();
            let mut buf = [0u8; 16];
            let mut read = 7u32;
            let hr = stream.Read(buf.as_mut_ptr().cast(), 16, Some(&mut read));
            assert_eq!(hr, E_FAIL);
            assert_eq!(read, 0);
            ReleaseStgMedium(&mut med_disc);
        }
        disc_trigger.join().unwrap();

        // 6. Per-chunk stall timeout returns E_FAIL quickly without hanging.
        let mut med_timeout = unsafe { data_obj.GetData(&file1_fmt) }.unwrap();
        unsafe {
            let stream: &IStream = med_timeout.u.pstm.as_ref().unwrap();
            let mut buf = [0u8; 16];
            let mut read = 0u32;
            let hr = stream.Read(buf.as_mut_ptr().cast(), 16, Some(&mut read));
            assert_eq!(hr, E_FAIL);
            ReleaseStgMedium(&mut med_timeout);
        }
    }
}
