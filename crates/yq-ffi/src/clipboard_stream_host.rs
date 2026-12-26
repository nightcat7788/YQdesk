//! V4 Phase 2 bidirectional on-demand virtual file clipboard host
//! (`FEATURE_VIRTUAL_CLIPBOARD`):
//! - **Sender**: scans copied files & nested directories via [`std::fs::symlink_metadata`]
//!   (`<= 2,048` flattened entries, skipping symlinks/reparse points, zero 50 MiB
//!   confirmation block), records a strictly bounded read-only whitelist for the
//!   active `batch_id`, and streams `<= 256 KiB` chunks under a `<= 16` chunk
//!   (`4 MiB`) credit window after re-verifying non-reparse metadata with
//!   `FILE_FLAG_OPEN_REPARSE_POINT`.
//! - **Receiver**: validates relative paths, mounts `VirtualClipboardDataObject`
//!   onto the dedicated STA OLE clipboard thread serialized through the single
//!   `ClipboardLocalWrite` writer loop, transitions `ClipboardSyncSnapshot`
//!   `"virtual_ready"` (`primary_path = ""`) -> `"syncing"` -> `"ready"`,
//!   aborts active `IStream::Read` calls immediately on disconnect/disable, and
//!   revokes the OLE clipboard iff still current.

#![cfg(windows)]

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::sync::{Notify, mpsc, oneshot, watch};

use yq_core::clipboard::ClipboardLocalWrite;
use yq_core::file::{is_symlink_or_reparse, validate_archive_component};
use yq_core::protocol::{
    CLIPBOARD_MAX_LEN, CLIPBOARD_VIRTUAL_CHUNK_MAX, CLIPBOARD_VIRTUAL_MAX_ENTRIES,
    CLIPBOARD_VIRTUAL_WINDOW_CHUNKS, ClipboardMessage, ClipboardVirtualEntry, encode_clipboard,
};
use yq_platform_windows::clipboard_stream::{
    DEFAULT_VIRTUAL_CHUNK_TIMEOUT, OleVirtualClipboard, SharedVirtualStreamQueue,
    ValidatedVirtualEntry, VirtualStreamCallbacks, validate_virtual_entries,
};

use crate::clipboard_host::format_byte_size;
use crate::service_ipc::ServiceAgentContext;
use crate::state::{AppState, ClipboardSyncSnapshot};

const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const MAX_FILEDESCRIPTOR_PATH_UNITS: usize = 259;
const MAX_VIRTUAL_OFFER_WIRE_BUDGET: usize = 768 * 1024;
const MAX_SCAN_DEPTH: usize = 64;
const MAX_CONCURRENT_VIRTUAL_STREAMS: usize = 8;
const SENDER_CREDIT_WAIT_TIMEOUT: Duration = Duration::from_secs(60);

/// Read-only whitelisted local file backing one `entry_index` of an active
/// outbound `batch_id`. Directories map to `None` so directory indices can
/// never open file streams.
#[derive(Clone, Debug)]
pub struct WhitelistedVirtualFile {
    pub path: PathBuf,
    pub size: u64,
}

/// Flattened scan result produced when the local user presses `Ctrl+C` on files
/// or directories while connected to a `FEATURE_VIRTUAL_CLIPBOARD` peer.
#[derive(Debug)]
pub struct ScannedVirtualBatch {
    pub entries: Vec<ClipboardVirtualEntry>,
    pub whitelist: Vec<Option<WhitelistedVirtualFile>>,
    pub streamable_files: u32,
    pub non_empty_files: u32,
    pub total_bytes: u64,
}

fn ensure_ancestors_not_reparse(path: &Path) -> Result<(), String> {
    let mut cur_opt = Some(path);
    while let Some(cur) = cur_opt {
        if cur.as_os_str().is_empty() {
            break;
        }
        match std::fs::symlink_metadata(cur) {
            Ok(md) if is_symlink_or_reparse(&md) => {
                return Err(format!(
                    "检测到符号链接或重解析点，已拒绝读取：{}",
                    cur.display()
                ));
            }
            Ok(_) => {}
            Err(e) => {
                return Err(format!("无法校验路径元数据（{}）：{e}", cur.display()));
            }
        }
        let parent = cur.parent();
        if parent == Some(cur) {
            break;
        }
        cur_opt = parent;
    }
    Ok(())
}

/// Recursively flattens `paths` into at most `2,048` safe relative entries using
/// iterative DFS and [`std::fs::symlink_metadata`] (never following symlinks or
/// NTFS junctions), keeping the encoded wire offer strictly under `CLIPBOARD_MAX_LEN`.
pub fn scan_virtual_clipboard_offer(
    paths: &[PathBuf],
    service_ctx: Option<&ServiceAgentContext>,
) -> Result<ScannedVirtualBatch, String> {
    if let Some(svc) = service_ctx {
        svc.resolve_logged_in_user_profile()?;
    }

    let mut entries = Vec::new();
    let mut whitelist = Vec::new();
    let mut streamable_files = 0u32;
    let mut non_empty_files = 0u32;
    let mut total_bytes = 0u64;
    let mut wire_budget = 0usize;
    let mut seen_roots = Vec::new();
    let mut seen_top_names = HashSet::new();

    'roots: for root in paths {
        if root.as_os_str().is_empty() || seen_roots.contains(root) {
            continue;
        }
        if entries.len() >= CLIPBOARD_VIRTUAL_MAX_ENTRIES {
            break;
        }
        if let Some(svc) = service_ctx {
            let raw = root.to_string_lossy();
            svc.check_file_path_allowed(&raw, Path::new(""), true)?;
        }
        let Ok(root_md) = std::fs::symlink_metadata(root) else {
            continue;
        };
        if is_symlink_or_reparse(&root_md) || ensure_ancestors_not_reparse(root).is_err() {
            continue;
        }

        let Some(top_name_os) = root.file_name() else {
            continue;
        };
        let top_name = top_name_os.to_string_lossy().into_owned();
        if validate_archive_component(&top_name).is_err() {
            continue;
        }
        if !seen_top_names.insert(top_name.to_ascii_lowercase()) {
            continue;
        }
        seen_roots.push(root.clone());

        if root_md.is_file() {
            let wide_len = top_name.encode_utf16().count();
            let est_bytes = top_name.len() + 32;
            if wide_len == 0 || wide_len > MAX_FILEDESCRIPTOR_PATH_UNITS {
                continue;
            }
            if wire_budget + est_bytes > MAX_VIRTUAL_OFFER_WIRE_BUDGET {
                break;
            }
            let size = root_md.len();
            wire_budget += est_bytes;
            streamable_files += 1;
            if size > 0 {
                non_empty_files += 1;
            }
            total_bytes = total_bytes.saturating_add(size);
            entries.push(ClipboardVirtualEntry {
                rel_path: top_name,
                size,
                is_dir: false,
            });
            whitelist.push(Some(WhitelistedVirtualFile {
                path: root.clone(),
                size,
            }));
        } else if root_md.is_dir() {
            // Iterative pre-order DFS stack: `(fs_dir_path, wire_rel_prefix, depth)`.
            let mut stack = vec![(root.clone(), top_name, 0usize)];
            while let Some((dir_path, rel_prefix, depth)) = stack.pop() {
                if entries.len() >= CLIPBOARD_VIRTUAL_MAX_ENTRIES {
                    break 'roots;
                }
                let wide_len = rel_prefix.encode_utf16().count();
                let est_bytes = rel_prefix.len() + 32;
                if wide_len == 0 || wide_len > MAX_FILEDESCRIPTOR_PATH_UNITS {
                    continue;
                }
                if wire_budget + est_bytes > MAX_VIRTUAL_OFFER_WIRE_BUDGET {
                    break 'roots;
                }
                wire_budget += est_bytes;
                entries.push(ClipboardVirtualEntry {
                    rel_path: rel_prefix.clone(),
                    size: 0,
                    is_dir: true,
                });
                whitelist.push(None);

                if depth >= MAX_SCAN_DEPTH {
                    continue;
                }
                let Ok(rd) = std::fs::read_dir(&dir_path) else {
                    continue;
                };
                let mut children: Vec<PathBuf> =
                    rd.filter_map(Result::ok).map(|e| e.path()).collect();
                children.sort();

                let mut subdirs_to_push = Vec::new();
                for child in children {
                    if entries.len() >= CLIPBOARD_VIRTUAL_MAX_ENTRIES {
                        break 'roots;
                    }
                    if let Some(svc) = service_ctx {
                        let raw = child.to_string_lossy();
                        if svc
                            .check_file_path_allowed(&raw, Path::new(""), true)
                            .is_err()
                        {
                            continue;
                        }
                    }
                    let Ok(cmd) = std::fs::symlink_metadata(&child) else {
                        continue;
                    };
                    if is_symlink_or_reparse(&cmd) {
                        continue;
                    }
                    let Some(cname_os) = child.file_name() else {
                        continue;
                    };
                    let cname = cname_os.to_string_lossy();
                    if validate_archive_component(&cname).is_err() {
                        continue;
                    }
                    let child_rel = format!("{rel_prefix}/{cname}");
                    let c_wide_len = child_rel.encode_utf16().count();
                    if c_wide_len == 0 || c_wide_len > MAX_FILEDESCRIPTOR_PATH_UNITS {
                        continue;
                    }
                    if cmd.is_file() {
                        let f_est = child_rel.len() + 32;
                        if wire_budget + f_est > MAX_VIRTUAL_OFFER_WIRE_BUDGET {
                            break 'roots;
                        }
                        let size = cmd.len();
                        wire_budget += f_est;
                        streamable_files += 1;
                        if size > 0 {
                            non_empty_files += 1;
                        }
                        total_bytes = total_bytes.saturating_add(size);
                        entries.push(ClipboardVirtualEntry {
                            rel_path: child_rel,
                            size,
                            is_dir: false,
                        });
                        whitelist.push(Some(WhitelistedVirtualFile { path: child, size }));
                    } else if cmd.is_dir() {
                        subdirs_to_push.push((child, child_rel, depth + 1));
                    }
                }
                // Push in reverse so pop() visits subdirectories in sorted order.
                for sub in subdirs_to_push.into_iter().rev() {
                    stack.push(sub);
                }
            }
        }
    }

    Ok(ScannedVirtualBatch {
        entries,
        whitelist,
        streamable_files,
        non_empty_files,
        total_bytes,
    })
}

fn open_whitelisted_file_strict(
    wf: &WhitelistedVirtualFile,
    service_ctx: Option<&ServiceAgentContext>,
) -> Result<std::fs::File, String> {
    if let Some(svc) = service_ctx {
        svc.resolve_logged_in_user_profile()?;
        let raw = wf.path.to_string_lossy();
        svc.check_file_path_allowed(&raw, Path::new(""), true)?;
    }
    ensure_ancestors_not_reparse(&wf.path)?;
    let pre_md =
        std::fs::symlink_metadata(&wf.path).map_err(|e| format!("无法读取源文件元数据：{e}"))?;
    if is_symlink_or_reparse(&pre_md) || !pre_md.is_file() {
        return Err("源文件为符号链接、重解析点或非普通文件，已拒绝读取".to_owned());
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&wf.path)
        .map_err(|e| format!("打开剪贴板源文件失败：{e}"))?;
    let post_md = file
        .metadata()
        .map_err(|e| format!("校验已打开句柄元数据失败：{e}"))?;
    if is_symlink_or_reparse(&post_md) || !post_md.is_file() {
        return Err("句柄复验发现重解析点或非常规文件，已阻断访问".to_owned());
    }
    Ok(file)
}

// ===========================================================================
// Mounter abstraction (`OleClipboardMounter` in prod, headless in unit tests)
// ===========================================================================

pub trait VirtualClipboardMounter: Send + Sync + 'static {
    fn mount_virtual(
        &self,
        batch_id: u64,
        entries: Arc<Vec<ValidatedVirtualEntry>>,
        chunk_timeout: Duration,
        callbacks: Arc<dyn VirtualStreamCallbacks>,
        local_write_tx: Option<mpsc::Sender<ClipboardLocalWrite>>,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>>;

    fn revoke_if_current(&self);
}

/// Production Windows OLE STA clipboard mounter serialized through the single
/// `run_rich_clipboard_sync` writer loop (`ClipboardLocalWrite::Custom`).
pub struct OleClipboardMounter {
    ole: Arc<Mutex<Option<Arc<OleVirtualClipboard>>>>,
    in_memory_sta: bool,
}

impl Default for OleClipboardMounter {
    fn default() -> Self {
        Self {
            ole: Arc::new(Mutex::new(None)),
            in_memory_sta: false,
        }
    }
}

impl OleClipboardMounter {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    #[cfg(test)]
    pub fn new_in_memory_sta() -> Arc<Self> {
        Arc::new(Self {
            ole: Arc::new(Mutex::new(None)),
            in_memory_sta: true,
        })
    }

    fn get_or_spawn(&self) -> Result<Arc<OleVirtualClipboard>, String> {
        let mut guard = self.ole.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = &*guard {
            return Ok(Arc::clone(existing));
        }
        let inner = if self.in_memory_sta {
            OleVirtualClipboard::spawn_in_memory_sta()?
        } else {
            OleVirtualClipboard::spawn()?
        };
        let spawned = Arc::new(inner);
        *guard = Some(Arc::clone(&spawned));
        Ok(spawned)
    }
}

impl VirtualClipboardMounter for OleClipboardMounter {
    fn mount_virtual(
        &self,
        batch_id: u64,
        entries: Arc<Vec<ValidatedVirtualEntry>>,
        chunk_timeout: Duration,
        callbacks: Arc<dyn VirtualStreamCallbacks>,
        local_write_tx: Option<mpsc::Sender<ClipboardLocalWrite>>,
    ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
        let ole_res = self.get_or_spawn();
        Box::pin(async move {
            let ole = ole_res?;
            let mount_fut =
                async move { ole.mount(batch_id, entries, chunk_timeout, callbacks).await };
            if let Some(lw_tx) = local_write_tx {
                let (ack_tx, ack_rx) = oneshot::channel();
                lw_tx
                    .send(ClipboardLocalWrite::Custom {
                        fut: Box::pin(mount_fut),
                        reply: Some(ack_tx),
                    })
                    .await
                    .map_err(|_| "剪贴板同步写通道已关闭".to_owned())?;
                ack_rx
                    .await
                    .map_err(|_| "剪贴板同步写响应已关闭".to_owned())?
            } else {
                mount_fut.await
            }
        })
    }

    fn revoke_if_current(&self) {
        let maybe_ole = self
            .ole
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(ole) = maybe_ole {
            ole.revoke_if_current_blocking();
        }
    }
}

// ===========================================================================
// Credit tracker & bidirectional `VirtualClipboardHost`
// ===========================================================================

struct OutboundCredits {
    budget: Mutex<u32>,
    notify: Notify,
}

impl OutboundCredits {
    fn new(initial: u32) -> Arc<Self> {
        Arc::new(Self {
            budget: Mutex::new(initial.min(CLIPBOARD_VIRTUAL_WINDOW_CHUNKS)),
            notify: Notify::new(),
        })
    }

    fn grant(&self, add: u32) {
        if add == 0 {
            return;
        }
        let mut guard = self.budget.lock().unwrap_or_else(PoisonError::into_inner);
        *guard = guard
            .saturating_add(add)
            .min(CLIPBOARD_VIRTUAL_WINDOW_CHUNKS);
        drop(guard);
        self.notify.notify_one();
    }

    async fn acquire_one(&self) {
        loop {
            let notified = self.notify.notified();
            {
                let mut guard = self.budget.lock().unwrap_or_else(PoisonError::into_inner);
                if *guard > 0 {
                    *guard -= 1;
                    return;
                }
            }
            notified.await;
        }
    }
}

struct OutboundStreamControl {
    credits: Arc<OutboundCredits>,
    cancel_tx: watch::Sender<bool>,
}

struct OutboundBatch {
    batch_id: u64,
    whitelist: Arc<Vec<Option<WhitelistedVirtualFile>>>,
    display_count: u32,
    non_empty_files: u32,
    total_bytes: u64,
    sent_bytes: u64,
    completed_non_empty: HashSet<u32>,
    completed_any: HashSet<u32>,
}

impl OutboundBatch {
    fn is_completed(&self) -> bool {
        if self.non_empty_files > 0 {
            self.completed_non_empty.len() as u32 >= self.non_empty_files
        } else {
            self.display_count > 0 && self.completed_any.len() as u32 >= self.display_count
        }
    }
}

#[derive(Default)]
struct OutboundState {
    active_batch: Option<OutboundBatch>,
    streams: HashMap<u64, OutboundStreamControl>,
}

struct InboundStreamSlot {
    batch_id: u64,
    queue: Arc<SharedVirtualStreamQueue>,
}

struct InboundOfferState {
    batch_id: u64,
    entry_sizes: Arc<Vec<u64>>,
    display_count: u32,
    non_empty_files: u32,
    total_bytes: u64,
    read_bytes: u64,
    completed_non_empty: HashSet<u32>,
    completed_any: HashSet<u32>,
    open_streams: usize,
}

impl InboundOfferState {
    fn is_completed(&self) -> bool {
        if self.non_empty_files > 0 {
            self.completed_non_empty.len() as u32 >= self.non_empty_files
        } else {
            !self.completed_any.is_empty()
                && (self.completed_any.len() as u32 >= self.display_count || self.open_streams <= 1)
        }
    }
}

/// Weak adapter breaking the `VirtualClipboardHost -> OleClipboardMounter ->
/// OleVirtualClipboard -> IDataObject/IStream -> VirtualClipboardHost` cycle.
struct WeakVirtualCallbacks(std::sync::Weak<VirtualClipboardHost>);

impl VirtualStreamCallbacks for WeakVirtualCallbacks {
    fn open_stream(
        &self,
        batch_id: u64,
        entry_index: u32,
        expected_size: u64,
    ) -> Result<(u64, Arc<SharedVirtualStreamQueue>), String> {
        let host = self
            .0
            .upgrade()
            .ok_or_else(|| "远控剪贴板会话已关闭".to_owned())?;
        host.open_stream(batch_id, entry_index, expected_size)
    }

    fn on_chunk_consumed(&self, stream_id: u64, credits: u32) {
        if let Some(host) = self.0.upgrade() {
            host.on_chunk_consumed(stream_id, credits);
        }
    }

    fn on_bytes_read(
        &self,
        batch_id: u64,
        entry_index: u32,
        delta_bytes: u64,
        eof_completed: bool,
    ) {
        if let Some(host) = self.0.upgrade() {
            host.on_bytes_read(batch_id, entry_index, delta_bytes, eof_completed);
        }
    }

    fn on_stream_dropped(
        &self,
        batch_id: u64,
        entry_index: u32,
        stream_id: u64,
        notify_peer_cancel: bool,
    ) {
        if let Some(host) = self.0.upgrade() {
            host.on_stream_dropped(batch_id, entry_index, stream_id, notify_peer_cancel);
        }
    }
}

#[derive(Default)]
struct InboundState {
    active_offer: Option<InboundOfferState>,
    streams: HashMap<u64, InboundStreamSlot>,
}

enum HostRole {
    Controller {
        state: Arc<AppState>,
        on_virtual_takeover: Option<Arc<dyn Fn() + Send + Sync>>,
    },
    Controlled {
        service_ctx: Option<ServiceAgentContext>,
    },
}

/// Bidirectional virtual file clipboard engine shared by `ControllerClipboardHost`
/// and `spawn_controlled_rich_clipboard_windows`.
pub struct VirtualClipboardHost {
    role: HostRole,
    out_tx: mpsc::Sender<ClipboardMessage>,
    wire_cmd_tx: mpsc::UnboundedSender<ClipboardMessage>,
    local_write_tx: Option<mpsc::Sender<ClipboardLocalWrite>>,
    enabled_rx: watch::Receiver<bool>,
    mounter: Arc<dyn VirtualClipboardMounter>,
    chunk_timeout: Duration,
    scan_gen: AtomicU64,
    next_batch_id: AtomicU64,
    next_stream_id: AtomicU64,
    outbound: Mutex<OutboundState>,
    inbound: Mutex<InboundState>,
}

impl VirtualClipboardHost {
    pub fn new_controller(
        state: Arc<AppState>,
        out_tx: mpsc::Sender<ClipboardMessage>,
        local_write_tx: Option<mpsc::Sender<ClipboardLocalWrite>>,
        enabled_rx: watch::Receiver<bool>,
        mounter: Arc<dyn VirtualClipboardMounter>,
        on_virtual_takeover: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> (Arc<Self>, tokio::task::JoinHandle<()>) {
        Self::build(
            HostRole::Controller {
                state,
                on_virtual_takeover,
            },
            out_tx,
            local_write_tx,
            enabled_rx,
            mounter,
            DEFAULT_VIRTUAL_CHUNK_TIMEOUT,
        )
    }

    pub fn new_controlled(
        service_ctx: Option<ServiceAgentContext>,
        out_tx: mpsc::Sender<ClipboardMessage>,
        local_write_tx: Option<mpsc::Sender<ClipboardLocalWrite>>,
        enabled_rx: watch::Receiver<bool>,
        mounter: Arc<dyn VirtualClipboardMounter>,
    ) -> (Arc<Self>, tokio::task::JoinHandle<()>) {
        Self::build(
            HostRole::Controlled { service_ctx },
            out_tx,
            local_write_tx,
            enabled_rx,
            mounter,
            DEFAULT_VIRTUAL_CHUNK_TIMEOUT,
        )
    }

    fn build(
        role: HostRole,
        out_tx: mpsc::Sender<ClipboardMessage>,
        local_write_tx: Option<mpsc::Sender<ClipboardLocalWrite>>,
        enabled_rx: watch::Receiver<bool>,
        mounter: Arc<dyn VirtualClipboardMounter>,
        chunk_timeout: Duration,
    ) -> (Arc<Self>, tokio::task::JoinHandle<()>) {
        let (wire_cmd_tx, mut wire_cmd_rx) = mpsc::unbounded_channel::<ClipboardMessage>();
        let host = Arc::new(Self {
            role,
            out_tx: out_tx.clone(),
            wire_cmd_tx,
            local_write_tx,
            enabled_rx: enabled_rx.clone(),
            mounter,
            chunk_timeout,
            scan_gen: AtomicU64::new(0),
            next_batch_id: AtomicU64::new(1),
            next_stream_id: AtomicU64::new(1),
            outbound: Mutex::new(OutboundState::default()),
            inbound: Mutex::new(InboundState::default()),
        });

        let weak_host = Arc::downgrade(&host);
        let mut watch_en = enabled_rx;
        let pump = tokio::spawn(async move {
            let mut watch_alive = true;
            loop {
                tokio::select! {
                    maybe_msg = wire_cmd_rx.recv() => match maybe_msg {
                        Some(msg) => {
                            if out_tx.send(msg).await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    },
                    changed = watch_en.changed(), if watch_alive => match changed {
                        Ok(()) => {
                            if !*watch_en.borrow()
                                && let Some(h) = weak_host.upgrade()
                            {
                                h.abort_all_and_revoke();
                            }
                        }
                        Err(_) => {
                            watch_alive = false;
                            if let Some(h) = weak_host.upgrade() {
                                h.abort_all_and_revoke();
                            }
                        }
                    }
                }
            }
            if let Some(h) = weak_host.upgrade() {
                h.abort_all_and_revoke();
            }
        });

        (host, pump)
    }

    #[cfg(test)]
    fn set_chunk_timeout_for_test(self: &mut Arc<Self>, timeout: Duration) {
        if let Some(inner) = Arc::get_mut(self) {
            inner.chunk_timeout = timeout;
        }
    }

    fn lock_out(&self) -> std::sync::MutexGuard<'_, OutboundState> {
        self.outbound.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_in(&self) -> std::sync::MutexGuard<'_, InboundState> {
        self.inbound.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_enabled(&self) -> bool {
        *self.enabled_rx.borrow()
    }

    fn service_ctx(&self) -> Option<ServiceAgentContext> {
        match &self.role {
            HostRole::Controlled { service_ctx } => service_ctx.clone(),
            HostRole::Controller { .. } => None,
        }
    }

    fn notify_controller_takeover(&self) {
        if let HostRole::Controller {
            on_virtual_takeover: Some(cb),
            ..
        } = &self.role
        {
            cb();
        }
    }

    fn update_controller_snapshot(&self, snap: ClipboardSyncSnapshot) {
        if let HostRole::Controller { state, .. } = &self.role {
            state.update(|s| s.session.clipboard_sync = snap);
        }
    }

    /// Aborts all active inbound/outbound streams and revokes any mounted OLE
    /// `IDataObject` (called on disconnect, sync disable, or user cancel).
    pub fn abort_all_and_revoke(&self) {
        self.scan_gen.fetch_add(1, Ordering::AcqRel);
        {
            let mut out = self.lock_out();
            out.active_batch = None;
            for (_, ctrl) in out.streams.drain() {
                let _ = ctrl.cancel_tx.send(true);
            }
        }
        {
            let mut inb = self.lock_in();
            inb.active_offer = None;
            for (_, slot) in inb.streams.drain() {
                slot.queue.abort_disconnected();
            }
        }
        self.mounter.revoke_if_current();
    }

    /// Handles UI "Cancel" on the controller capsule during a virtual session.
    pub fn cancel_active_virtual(&self) {
        let inbound_cancels: Vec<u64> = {
            let mut inb = self.lock_in();
            inb.active_offer = None;
            inb.streams
                .drain()
                .map(|(sid, slot)| {
                    slot.queue.abort_disconnected();
                    sid
                })
                .collect()
        };
        for sid in inbound_cancels {
            let _ = self
                .wire_cmd_tx
                .send(ClipboardMessage::VirtualStreamCancel { stream_id: sid });
        }
        self.abort_all_and_revoke();
    }

    /// Returns `true` if a virtual clipboard capsule state (`"virtual_ready"` /
    /// `"ready"` / `"error"`) can be dismissed without interrupting an active paste.
    pub fn can_dismiss_capsule(&self) -> bool {
        let inb = self.lock_in();
        let out = self.lock_out();
        inb.streams.is_empty()
            && out.streams.is_empty()
            && inb
                .active_offer
                .as_ref()
                .is_none_or(|o| o.open_streams == 0)
    }

    /// Scans local `Ctrl+C` copied paths asynchronously (zero 50 MiB confirm
    /// gate!), installs the active `batch_id` whitelist, and sends
    /// `ClipboardMessage::VirtualEntriesOffer`.
    pub fn on_local_files_copied(self: &Arc<Self>, paths: Vec<PathBuf>) {
        if !self.is_enabled() || paths.is_empty() {
            return;
        }
        let scan_id = self.scan_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let svc = self.service_ctx();
        let host = Arc::clone(self);

        tokio::spawn(async move {
            let res = tokio::task::spawn_blocking(move || {
                scan_virtual_clipboard_offer(&paths, svc.as_ref())
            })
            .await;
            let Ok(scanned_res) = res else {
                return;
            };
            if host.scan_gen.load(Ordering::Acquire) != scan_id || !host.is_enabled() {
                return;
            }
            let scanned = match scanned_res {
                Ok(s) => s,
                Err(err) => {
                    let bid = host.next_batch_id.fetch_add(1, Ordering::Relaxed);
                    host.notify_controller_takeover();
                    host.update_controller_snapshot(virtual_snap(
                        "error",
                        "local_to_remote",
                        bid,
                        (0, 0),
                        (0, 0),
                        err,
                    ));
                    return;
                }
            };
            if scanned.entries.is_empty() {
                return;
            }

            let batch_id = host.next_batch_id.fetch_add(1, Ordering::Relaxed);
            let display_count = if scanned.streamable_files > 0 {
                scanned.streamable_files
            } else {
                scanned.entries.len() as u32
            };
            let msg = ClipboardMessage::VirtualEntriesOffer {
                batch_id,
                entries: scanned.entries,
            };
            let Ok(encoded) = encode_clipboard(&msg) else {
                return;
            };
            if encoded.len() > CLIPBOARD_MAX_LEN + 4 {
                return;
            }

            {
                let mut out = host.lock_out();
                for (_, ctrl) in out.streams.drain() {
                    let _ = ctrl.cancel_tx.send(true);
                }
                out.active_batch = Some(OutboundBatch {
                    batch_id,
                    whitelist: Arc::new(scanned.whitelist),
                    display_count,
                    non_empty_files: scanned.non_empty_files,
                    total_bytes: scanned.total_bytes,
                    sent_bytes: 0,
                    completed_non_empty: HashSet::new(),
                    completed_any: HashSet::new(),
                });
            }

            if host.out_tx.send(msg).await.is_ok() {
                host.notify_controller_takeover();
                host.update_controller_snapshot(virtual_snap(
                    "virtual_ready",
                    "local_to_remote",
                    batch_id,
                    (0, display_count),
                    (0, scanned.total_bytes),
                    format!(
                        "本机文件已就绪（{}），在远端按 Ctrl+V 即可按需流式粘贴",
                        format_byte_size(scanned.total_bytes)
                    ),
                ));
            }
        });
    }

    /// Returns `true` when `msg` is one of the 6 `FEATURE_VIRTUAL_CLIPBOARD`
    /// wire messages (handled directly by [`Self::handle_wire_message`]).
    pub fn is_virtual_message(msg: &ClipboardMessage) -> bool {
        matches!(
            msg,
            ClipboardMessage::VirtualEntriesOffer { .. }
                | ClipboardMessage::VirtualStreamRequest { .. }
                | ClipboardMessage::VirtualStreamCredit { .. }
                | ClipboardMessage::VirtualStreamChunk { .. }
                | ClipboardMessage::VirtualStreamCancel { .. }
                | ClipboardMessage::VirtualStreamError { .. }
        )
    }

    /// Processes one incoming `Virtual*` wire message.
    pub async fn handle_wire_message(self: &Arc<Self>, msg: ClipboardMessage) {
        match msg {
            ClipboardMessage::VirtualEntriesOffer { batch_id, entries } => {
                if !self.is_enabled() {
                    return;
                }
                let validated = match validate_virtual_entries(&entries) {
                    Ok(v) => Arc::new(v),
                    Err(err) => {
                        self.notify_controller_takeover();
                        self.update_controller_snapshot(virtual_snap(
                            "error",
                            "remote_to_local",
                            batch_id,
                            (0, 0),
                            (0, 0),
                            err,
                        ));
                        return;
                    }
                };
                let streamable_files = validated.iter().filter(|e| !e.is_dir).count() as u32;
                let non_empty_files =
                    validated.iter().filter(|e| !e.is_dir && e.size > 0).count() as u32;
                let display_count = if streamable_files > 0 {
                    streamable_files
                } else {
                    validated.len() as u32
                };
                let total_bytes = validated
                    .iter()
                    .fold(0u64, |acc, e| acc.saturating_add(e.size));
                let entry_sizes = Arc::new(validated.iter().map(|e| e.size).collect());

                {
                    let mut inb = self.lock_in();
                    for (_, slot) in inb.streams.drain() {
                        slot.queue.abort_disconnected();
                    }
                    inb.active_offer = Some(InboundOfferState {
                        batch_id,
                        entry_sizes,
                        display_count,
                        non_empty_files,
                        total_bytes,
                        read_bytes: 0,
                        completed_non_empty: HashSet::new(),
                        completed_any: HashSet::new(),
                        open_streams: 0,
                    });
                }

                let callbacks: Arc<dyn VirtualStreamCallbacks> =
                    Arc::new(WeakVirtualCallbacks(Arc::downgrade(self)));
                let mount_res = self
                    .mounter
                    .mount_virtual(
                        batch_id,
                        validated,
                        self.chunk_timeout,
                        callbacks,
                        self.local_write_tx.clone(),
                    )
                    .await;

                self.notify_controller_takeover();
                match mount_res {
                    Ok(()) => {
                        self.update_controller_snapshot(virtual_snap(
                            "virtual_ready",
                            "remote_to_local",
                            batch_id,
                            (0, display_count),
                            (0, total_bytes),
                            format!(
                                "按 Ctrl+V 即可按需流式粘贴（{}），零预占本地空间",
                                format_byte_size(total_bytes)
                            ),
                        ));
                    }
                    Err(err) => {
                        self.lock_in().active_offer = None;
                        self.update_controller_snapshot(virtual_snap(
                            "error",
                            "remote_to_local",
                            batch_id,
                            (0, display_count),
                            (0, total_bytes),
                            format!("挂载虚拟文件剪贴板失败：{err}"),
                        ));
                    }
                }
            }

            ClipboardMessage::VirtualStreamRequest {
                stream_id,
                batch_id,
                entry_index,
                credits,
            } => {
                self.on_stream_request(stream_id, batch_id, entry_index, credits)
                    .await;
            }

            ClipboardMessage::VirtualStreamCredit { stream_id, credits } => {
                if let Some(ctrl) = self.lock_out().streams.get(&stream_id) {
                    ctrl.credits.grant(credits);
                }
            }

            ClipboardMessage::VirtualStreamChunk {
                stream_id,
                data,
                eof,
            } => {
                let maybe_queue = {
                    let mut inb = self.lock_in();
                    if eof {
                        inb.streams.remove(&stream_id).map(|s| s.queue)
                    } else {
                        inb.streams.get(&stream_id).map(|s| Arc::clone(&s.queue))
                    }
                };
                if let Some(queue) = maybe_queue
                    && queue.push_chunk(data, eof).is_err()
                {
                    self.lock_in().streams.remove(&stream_id);
                    let _ = self
                        .wire_cmd_tx
                        .send(ClipboardMessage::VirtualStreamCancel { stream_id });
                }
            }

            ClipboardMessage::VirtualStreamCancel { stream_id } => {
                if let Some(ctrl) = self.lock_out().streams.remove(&stream_id) {
                    let _ = ctrl.cancel_tx.send(true);
                }
            }

            ClipboardMessage::VirtualStreamError { stream_id, message } => {
                let removed = self.lock_in().streams.remove(&stream_id);
                if let Some(slot) = removed {
                    slot.queue.fail(message.clone());
                    let snap_opt = {
                        let inb = self.lock_in();
                        inb.active_offer
                            .as_ref()
                            .filter(|o| o.batch_id == slot.batch_id)
                            .map(|o| {
                                virtual_snap(
                                    "error",
                                    "remote_to_local",
                                    o.batch_id,
                                    (o.completed_any.len() as u32, o.display_count),
                                    (o.read_bytes.min(o.total_bytes), o.total_bytes),
                                    format!("按需流式粘贴失败：{message}"),
                                )
                            })
                    };
                    if let Some(snap) = snap_opt {
                        self.update_controller_snapshot(snap);
                    }
                }
            }

            _ => {}
        }
    }

    async fn on_stream_request(
        self: &Arc<Self>,
        stream_id: u64,
        batch_id: u64,
        entry_index: u32,
        initial_credits: u32,
    ) {
        if !self.is_enabled() {
            let _ = self.wire_cmd_tx.send(ClipboardMessage::VirtualStreamError {
                stream_id,
                message: "剪贴板同步已关闭".to_owned(),
            });
            return;
        }

        let lookup = {
            let mut out = self.lock_out();
            if out.streams.contains_key(&stream_id)
                || out.streams.len() >= MAX_CONCURRENT_VIRTUAL_STREAMS
            {
                Err("并发虚拟剪贴板文件流已达上限或流 ID 冲突".to_owned())
            } else if let Some(batch) = &mut out.active_batch
                && batch.batch_id == batch_id
            {
                match batch
                    .whitelist
                    .get(entry_index as usize)
                    .and_then(Clone::clone)
                {
                    Some(wf) => {
                        let streams_empty = out.streams.is_empty();
                        if let Some(batch) = &mut out.active_batch
                            && batch.batch_id == batch_id
                            && streams_empty
                            && batch.is_completed()
                        {
                            batch.completed_non_empty.clear();
                            batch.completed_any.clear();
                            batch.sent_bytes = 0;
                        }
                        let credits = OutboundCredits::new(initial_credits);
                        let (cancel_tx, cancel_rx) = watch::channel(false);
                        out.streams.insert(
                            stream_id,
                            OutboundStreamControl {
                                credits: Arc::clone(&credits),
                                cancel_tx,
                            },
                        );
                        Ok((wf, credits, cancel_rx))
                    }
                    None => Err("请求的文件索引不在当前剪贴板白名单内".to_owned()),
                }
            } else {
                Err("请求的剪贴板文件批次已过期或未授权".to_owned())
            }
        };

        let (wf, credits, mut cancel_rx) = match lookup {
            Ok(tuple) => tuple,
            Err(err) => {
                let _ = self.wire_cmd_tx.send(ClipboardMessage::VirtualStreamError {
                    stream_id,
                    message: err,
                });
                return;
            }
        };

        let file_size = wf.size;
        let svc = self.service_ctx();
        let host = Arc::clone(self);
        tokio::spawn(async move {
            let wf_open = wf.clone();
            let open_res = tokio::task::spawn_blocking(move || {
                open_whitelisted_file_strict(&wf_open, svc.as_ref())
            })
            .await;
            let std_file = match open_res {
                Ok(Ok(f)) => f,
                Ok(Err(err)) => {
                    host.lock_out().streams.remove(&stream_id);
                    let _ = host.wire_cmd_tx.send(ClipboardMessage::VirtualStreamError {
                        stream_id,
                        message: err,
                    });
                    return;
                }
                Err(_) => {
                    host.lock_out().streams.remove(&stream_id);
                    return;
                }
            };

            let mut file = tokio::fs::File::from_std(std_file);
            let mut buf = vec![0u8; CLIPBOARD_VIRTUAL_CHUNK_MAX];
            loop {
                if *cancel_rx.borrow() || !host.is_enabled() {
                    break;
                }
                let credit_acquired = tokio::select! {
                    _ = cancel_rx.changed() => false,
                    res = tokio::time::timeout(SENDER_CREDIT_WAIT_TIMEOUT, credits.acquire_one()) => res.is_ok(),
                };
                if !credit_acquired || *cancel_rx.borrow() || !host.is_enabled() {
                    break;
                }

                match file.read(&mut buf).await {
                    Ok(0) => {
                        let _ = host
                            .out_tx
                            .send(ClipboardMessage::VirtualStreamChunk {
                                stream_id,
                                data: Vec::new(),
                                eof: true,
                            })
                            .await;
                        host.record_outbound_progress(batch_id, entry_index, file_size, 0, true);
                        break;
                    }
                    Ok(n) => {
                        let chunk = buf[..n].to_vec();
                        if host
                            .out_tx
                            .send(ClipboardMessage::VirtualStreamChunk {
                                stream_id,
                                data: chunk,
                                eof: false,
                            })
                            .await
                            .is_err()
                        {
                            break;
                        }
                        host.record_outbound_progress(
                            batch_id,
                            entry_index,
                            file_size,
                            n as u64,
                            false,
                        );
                    }
                    Err(err) => {
                        let _ = host.wire_cmd_tx.send(ClipboardMessage::VirtualStreamError {
                            stream_id,
                            message: format!("读取剪贴板文件中断：{err}"),
                        });
                        break;
                    }
                }
            }
            host.lock_out().streams.remove(&stream_id);
        });
    }

    fn record_outbound_progress(
        &self,
        batch_id: u64,
        entry_index: u32,
        file_size: u64,
        delta_bytes: u64,
        hit_eof: bool,
    ) {
        let snap_opt = {
            let mut out = self.lock_out();
            let other_streams_idle = out.streams.len() <= 1;
            let Some(batch) = out.active_batch.as_mut().filter(|b| b.batch_id == batch_id) else {
                return;
            };
            batch.sent_bytes = batch.sent_bytes.saturating_add(delta_bytes);
            if hit_eof {
                batch.completed_any.insert(entry_index);
                if file_size > 0 {
                    batch.completed_non_empty.insert(entry_index);
                }
            }
            let count = batch.display_count;
            let done = (batch.completed_any.len() as u32).min(count);
            let total = batch.total_bytes;
            let transferred = batch.sent_bytes.min(total);
            let all_done = batch.is_completed()
                || (batch.non_empty_files == 0 && hit_eof && other_streams_idle);
            if all_done {
                Some(virtual_snap(
                    "ready",
                    "local_to_remote",
                    batch_id,
                    (count, count),
                    (total, total),
                    format!("已完成 {count} 个本机文件向远端按需流式粘贴"),
                ))
            } else {
                Some(virtual_snap(
                    "syncing",
                    "local_to_remote",
                    batch_id,
                    (done, count),
                    (transferred, total),
                    format!("远端正在按需流式粘贴本机文件（{done}/{count}）…"),
                ))
            }
        };
        if let Some(snap) = snap_opt {
            self.update_controller_snapshot(snap);
        }
    }
}

impl Drop for VirtualClipboardHost {
    fn drop(&mut self) {
        self.abort_all_and_revoke();
    }
}

impl VirtualStreamCallbacks for VirtualClipboardHost {
    fn open_stream(
        &self,
        batch_id: u64,
        entry_index: u32,
        _expected_size: u64,
    ) -> Result<(u64, Arc<SharedVirtualStreamQueue>), String> {
        if !self.is_enabled() {
            return Err("剪贴板同步已关闭".to_owned());
        }
        let stream_id = self.next_stream_id.fetch_add(1, Ordering::Relaxed);
        let queue = SharedVirtualStreamQueue::new();

        let snap_opt = {
            let mut inb = self.lock_in();
            let Some(offer) = inb.active_offer.as_mut().filter(|o| o.batch_id == batch_id) else {
                return Err("剪贴板虚拟文件批次已失效".to_owned());
            };
            if offer.open_streams == 0 && offer.is_completed() {
                offer.completed_non_empty.clear();
                offer.completed_any.clear();
                offer.read_bytes = 0;
            }
            offer.open_streams += 1;
            let count = offer.display_count;
            let done = (offer.completed_any.len() as u32).min(count);
            let total = offer.total_bytes;
            let read = offer.read_bytes.min(total);
            inb.streams.insert(
                stream_id,
                InboundStreamSlot {
                    batch_id,
                    queue: Arc::clone(&queue),
                },
            );
            Some(virtual_snap(
                "syncing",
                "remote_to_local",
                batch_id,
                (done, count),
                (read, total),
                format!("正在按需流式粘贴远端文件（{done}/{count}）…"),
            ))
        };

        if self
            .wire_cmd_tx
            .send(ClipboardMessage::VirtualStreamRequest {
                stream_id,
                batch_id,
                entry_index,
                credits: CLIPBOARD_VIRTUAL_WINDOW_CHUNKS,
            })
            .is_err()
        {
            self.lock_in().streams.remove(&stream_id);
            return Err("远控会话剪贴板通道已断开".to_owned());
        }

        if let Some(snap) = snap_opt {
            self.update_controller_snapshot(snap);
        }
        Ok((stream_id, queue))
    }

    fn on_chunk_consumed(&self, stream_id: u64, credits: u32) {
        if credits > 0 {
            let _ = self
                .wire_cmd_tx
                .send(ClipboardMessage::VirtualStreamCredit { stream_id, credits });
        }
    }

    fn on_bytes_read(
        &self,
        batch_id: u64,
        entry_index: u32,
        delta_bytes: u64,
        eof_completed: bool,
    ) {
        let snap_opt = {
            let mut inb = self.lock_in();
            let Some(offer) = inb.active_offer.as_mut().filter(|o| o.batch_id == batch_id) else {
                return;
            };
            let entry_size = offer
                .entry_sizes
                .get(entry_index as usize)
                .copied()
                .unwrap_or(0);
            offer.read_bytes = offer.read_bytes.saturating_add(delta_bytes);
            if eof_completed {
                offer.completed_any.insert(entry_index);
                if entry_size > 0 {
                    offer.completed_non_empty.insert(entry_index);
                }
            }
            let count = offer.display_count;
            let done = (offer.completed_any.len() as u32).min(count);
            let total = offer.total_bytes;
            let read = offer.read_bytes.min(total);
            if offer.is_completed() {
                Some(virtual_snap(
                    "ready",
                    "remote_to_local",
                    batch_id,
                    (count, count),
                    (total, total),
                    format!("已完成 {count} 个远端文件按需流式粘贴"),
                ))
            } else {
                Some(virtual_snap(
                    "syncing",
                    "remote_to_local",
                    batch_id,
                    (done, count),
                    (read, total),
                    format!("正在按需流式粘贴远端文件（{done}/{count}）…"),
                ))
            }
        };
        if let Some(snap) = snap_opt {
            self.update_controller_snapshot(snap);
        }
    }

    fn on_stream_dropped(
        &self,
        batch_id: u64,
        _entry_index: u32,
        stream_id: u64,
        notify_peer_cancel: bool,
    ) {
        let revert_snap = {
            let mut inb = self.lock_in();
            inb.streams.remove(&stream_id);
            if let Some(offer) = inb.active_offer.as_mut().filter(|o| o.batch_id == batch_id) {
                offer.open_streams = offer.open_streams.saturating_sub(1);
                if notify_peer_cancel && offer.open_streams == 0 && !offer.is_completed() {
                    offer.completed_non_empty.clear();
                    offer.completed_any.clear();
                    offer.read_bytes = 0;
                    Some(virtual_snap(
                        "virtual_ready",
                        "remote_to_local",
                        batch_id,
                        (0, offer.display_count),
                        (0, offer.total_bytes),
                        format!(
                            "已取消本次粘贴，仍可随时按 Ctrl+V 重新流式粘贴（{}）",
                            format_byte_size(offer.total_bytes)
                        ),
                    ))
                } else if !notify_peer_cancel
                    && offer.non_empty_files == 0
                    && offer.open_streams == 0
                    && !offer.completed_any.is_empty()
                {
                    let count = offer.display_count;
                    Some(virtual_snap(
                        "ready",
                        "remote_to_local",
                        batch_id,
                        (count, count),
                        (0, 0),
                        format!("已完成 {count} 个远端文件按需流式粘贴"),
                    ))
                } else {
                    None
                }
            } else {
                None
            }
        };

        if notify_peer_cancel {
            let _ = self
                .wire_cmd_tx
                .send(ClipboardMessage::VirtualStreamCancel { stream_id });
        }
        if let Some(snap) = revert_snap {
            self.update_controller_snapshot(snap);
        }
    }
}

/// Demultiplexes incoming wire [`ClipboardMessage`] frames: `Virtual*` messages
/// route directly into [`VirtualClipboardHost`], while `Text`, `ImageChunk`,
/// `Files`, and `Entries` forward unchanged into `base_in_tx`.
pub async fn route_incoming_clipboard(
    mut wire_rx: mpsc::Receiver<ClipboardMessage>,
    base_in_tx: mpsc::Sender<ClipboardMessage>,
    virtual_host: Arc<VirtualClipboardHost>,
) {
    while let Some(msg) = wire_rx.recv().await {
        if VirtualClipboardHost::is_virtual_message(&msg) {
            virtual_host.handle_wire_message(msg).await;
        } else if base_in_tx.send(msg).await.is_err() {
            break;
        }
    }
    virtual_host.abort_all_and_revoke();
}

fn virtual_snap(
    phase: &str,
    direction: &str,
    batch_id: u64,
    (done_count, file_count): (u32, u32),
    (transferred_bytes, total_bytes): (u64, u64),
    message: String,
) -> ClipboardSyncSnapshot {
    ClipboardSyncSnapshot {
        phase: phase.to_owned(),
        direction: direction.to_owned(),
        kind: "files".to_owned(),
        batch_id,
        file_count,
        done_count,
        total_bytes,
        transferred_bytes,
        message,
        primary_path: String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;
    use std::time::Instant;
    use windows::Win32::Foundation::E_FAIL;
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
    use windows::Win32::System::Com::{
        DVASPECT_CONTENT, FORMATETC, IStream, TYMED_HGLOBAL, TYMED_ISTREAM,
    };
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    use windows::Win32::System::Ole::ReleaseStgMedium;
    use windows::Win32::UI::Shell::{FILEDESCRIPTORW, FILEGROUPDESCRIPTORW};
    use yq_platform_windows::clipboard_stream::{
        VirtualClipboardDataObject, cf_file_contents, cf_file_descriptor_w,
    };

    #[derive(Clone)]
    struct CapturedMount {
        batch_id: u64,
        entries: Arc<Vec<ValidatedVirtualEntry>>,
        chunk_timeout: Duration,
        callbacks: Arc<dyn VirtualStreamCallbacks>,
    }

    #[derive(Default)]
    struct InMemoryTestMounter {
        latest: Mutex<Option<CapturedMount>>,
    }

    impl InMemoryTestMounter {
        fn instantiate_com(&self) -> Option<windows::Win32::System::Com::IDataObject> {
            let m = self.latest.lock().unwrap().clone()?;
            Some(VirtualClipboardDataObject::create_com_object(
                m.batch_id,
                m.entries,
                m.chunk_timeout,
                m.callbacks,
            ))
        }
    }

    impl VirtualClipboardMounter for InMemoryTestMounter {
        fn mount_virtual(
            &self,
            batch_id: u64,
            entries: Arc<Vec<ValidatedVirtualEntry>>,
            chunk_timeout: Duration,
            callbacks: Arc<dyn VirtualStreamCallbacks>,
            _local_write_tx: Option<mpsc::Sender<ClipboardLocalWrite>>,
        ) -> Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
            *self.latest.lock().unwrap() = Some(CapturedMount {
                batch_id,
                entries,
                chunk_timeout,
                callbacks,
            });
            Box::pin(async { Ok(()) })
        }

        fn revoke_if_current(&self) {
            *self.latest.lock().unwrap() = None;
        }
    }

    async fn wait_for_phase(state: &AppState, want: &str) -> ClipboardSyncSnapshot {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let snap = state.snapshot().session.clipboard_sync;
            if snap.phase == want {
                return snap;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for phase {want:?}, got {snap:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bidirectional_virtual_clipboard_streams_multichunk_tree_via_com_and_blocks_reparse_or_arbitrary_read()
     {
        let tmp = tempfile::tempdir().unwrap();
        let src_root = tmp.path().join("SrcBundle");
        std::fs::create_dir_all(src_root.join("sub")).unwrap();
        // 0-byte empty file inside directory tree: Explorer reads FILEDESCRIPTORW and skips
        // calling GetData(CFSTR_FILECONTENTS) for 0-byte files!
        let empty_keep = src_root.join("sub").join(".gitkeep");
        std::fs::write(&empty_keep, b"").unwrap();
        // 600 KiB payload -> spans 3 chunks (`256 KiB + 256 KiB + 88 KiB`), testing credit flow!
        let big_payload: Vec<u8> = (0..(600 * 1024))
            .map(|i| ((i * 7 + 3) % 251) as u8)
            .collect();
        let big_file = src_root.join("sub").join("dataset.bin");
        std::fs::write(&big_file, &big_payload).unwrap();
        let small_file = tmp.path().join("note.txt");
        std::fs::write(&small_file, b"zero-prestage-ok").unwrap();

        // Also plant an NTFS directory junction inside `SrcBundle` pointing outside -> must be skipped!
        let secret_outside = tmp.path().join("outside_secret");
        std::fs::create_dir_all(&secret_outside).unwrap();
        std::fs::write(secret_outside.join("secret.key"), b"TOP_SECRET").unwrap();
        let junc = src_root.join("junction_escape");
        assert!(
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&junc)
                .arg(&secret_outside)
                .output()
                .unwrap()
                .status
                .success()
        );

        let state = Arc::new(AppState::default());
        let (ctrl_en_tx, ctrl_en_rx) = watch::channel(true);
        let (_rem_en_tx, rem_en_rx) = watch::channel(true);
        let (c2r_tx, c2r_rx) = mpsc::channel(64);
        let (r2c_tx, r2c_rx) = mpsc::channel(64);
        let (ctrl_base_tx, _ctrl_base_rx) = mpsc::channel(16);
        let (rem_base_tx, _rem_base_rx) = mpsc::channel(16);

        let ctrl_mounter = Arc::new(InMemoryTestMounter::default());
        let rem_mounter = Arc::new(InMemoryTestMounter::default());

        let (mut ctrl_host, ctrl_pump) = VirtualClipboardHost::new_controller(
            Arc::clone(&state),
            c2r_tx,
            None,
            ctrl_en_rx,
            ctrl_mounter.clone(),
            None,
        );
        ctrl_host.set_chunk_timeout_for_test(Duration::from_millis(400));

        let (rem_host, rem_pump) =
            VirtualClipboardHost::new_controlled(None, r2c_tx, None, rem_en_rx, rem_mounter);

        let r1 = tokio::spawn(route_incoming_clipboard(
            r2c_rx,
            ctrl_base_tx,
            Arc::clone(&ctrl_host),
        ));
        let r2 = tokio::spawn(route_incoming_clipboard(
            c2r_rx,
            rem_base_tx.clone(),
            Arc::clone(&rem_host),
        ));

        // 1. Controlled user copies `SrcBundle` + `note.txt` -> Controller immediately enters `virtual_ready`!
        rem_host.on_local_files_copied(vec![src_root.clone(), small_file.clone()]);
        let vready = wait_for_phase(&state, "virtual_ready").await;
        assert_eq!(vready.direction, "remote_to_local");
        assert_eq!(vready.primary_path, "");
        assert_eq!(vready.file_count, 3);
        assert_eq!(vready.total_bytes, (big_payload.len() + 16) as u64);

        let data_obj = ctrl_mounter
            .instantiate_com()
            .expect("mounted COM IDataObject");

        // 2. Inspect `CFSTR_FILEDESCRIPTORW`: must have `SrcBundle` (dir), `SrcBundle\sub` (dir),
        //    `SrcBundle\sub\.gitkeep` (0 B file), `SrcBundle\sub\dataset.bin` (file), `note.txt` (file) — and NO `junction_escape`!
        let fgd_fmt = FORMATETC {
            cfFormat: cf_file_descriptor_w(),
            ptd: core::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        let mut fgd_med = unsafe { data_obj.GetData(&fgd_fmt) }.unwrap();
        let mut desc_names = Vec::new();
        unsafe {
            let ptr = GlobalLock(fgd_med.u.hGlobal).cast::<u8>();
            let count = u32::from_le_bytes(*ptr.cast::<[u8; 4]>()) as usize;
            let fds = ptr
                .add(offset_of!(FILEGROUPDESCRIPTORW, fgd))
                .cast::<FILEDESCRIPTORW>();
            for i in 0..count {
                let fd = core::ptr::read_unaligned(fds.add(i));
                let cname = fd.cFileName;
                let end = cname.iter().position(|&u| u == 0).unwrap();
                let s = String::from_utf16_lossy(&cname[..end]);
                let is_dir = (fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                desc_names.push((s, is_dir));
            }
            let _ = GlobalUnlock(fgd_med.u.hGlobal);
            ReleaseStgMedium(&mut fgd_med);
        }
        assert_eq!(
            desc_names,
            vec![
                ("SrcBundle".into(), true),
                (r"SrcBundle\sub".into(), true),
                (r"SrcBundle\sub\.gitkeep".into(), false),
                (r"SrcBundle\sub\dataset.bin".into(), false),
                ("note.txt".into(), false),
            ]
        );

        // 3. Simulate Explorer skipping `0 B` `.gitkeep` (`lindex = 2`) and ONLY streaming non-empty
        //    `dataset.bin` (`lindex = 3`) and `note.txt` (`lindex = 4`) through COM `IStream::Read`!
        let host_read_handle = tokio::task::spawn_blocking({
            let data_obj_raw = windows_core::Interface::as_raw(&data_obj) as usize;
            move || {
                // Re-borrow on blocking worker for synchronous COM `IStream::Read` calls.
                let borrowed: &windows::Win32::System::Com::IDataObject = unsafe {
                    &*((&raw const data_obj_raw).cast::<windows::Win32::System::Com::IDataObject>())
                };
                let pull = |idx: i32| -> Result<Vec<u8>, windows_core::HRESULT> {
                    let fmt = FORMATETC {
                        cfFormat: cf_file_contents(),
                        ptd: core::ptr::null_mut(),
                        dwAspect: DVASPECT_CONTENT.0,
                        lindex: idx,
                        tymed: TYMED_ISTREAM.0 as u32,
                    };
                    let mut med = unsafe { borrowed.GetData(&fmt) }.map_err(|e| e.code())?;
                    unsafe {
                        let stream: &IStream = med.u.pstm.as_ref().unwrap();
                        let mut acc = Vec::new();
                        let mut buf = vec![0u8; 65_536];
                        loop {
                            let mut got = 0u32;
                            let hr = stream.Read(
                                buf.as_mut_ptr().cast(),
                                buf.len() as u32,
                                Some(&mut got),
                            );
                            if hr.is_err() {
                                ReleaseStgMedium(&mut med);
                                return Err(hr);
                            }
                            if got == 0 {
                                break;
                            }
                            acc.extend_from_slice(&buf[..got as usize]);
                        }
                        ReleaseStgMedium(&mut med);
                        Ok(acc)
                    }
                };
                let b1 = pull(3)?;
                let b2 = pull(4)?;
                Ok::<_, windows_core::HRESULT>((b1, b2))
            }
        });
        let (pulled_big, pulled_small) = host_read_handle.await.unwrap().unwrap();
        assert_eq!(pulled_big, big_payload);
        assert_eq!(pulled_small, b"zero-prestage-ok");

        // Capsule MUST transition to `ready` with `(3, 3)` even though `.gitkeep` was skipped!
        let done_snap = wait_for_phase(&state, "ready").await;
        assert_eq!(done_snap.primary_path, "");
        assert_eq!((done_snap.done_count, done_snap.file_count), (3, 3));
        assert_eq!(done_snap.transferred_bytes, done_snap.total_bytes);

        // Also verify opening & immediately dropping `0 B` `.gitkeep` (`lindex = 2`) without calling `Read`
        // does NOT falsely flash `"已取消本次粘贴"`.
        {
            let fmt_zero = FORMATETC {
                cfFormat: cf_file_contents(),
                ptd: core::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: 2,
                tymed: TYMED_ISTREAM.0 as u32,
            };
            let mut med_zero = unsafe { data_obj.GetData(&fmt_zero) }.unwrap();
            unsafe {
                ReleaseStgMedium(&mut med_zero);
            }
            assert!(
                !state
                    .snapshot()
                    .session
                    .clipboard_sync
                    .message
                    .contains("已取消")
            );
        }

        // 4. Red-team TOCTOU check: replace `note.txt` (`lindex = 4`) on sender disk with a symlink/reparse
        //    after `VirtualEntriesOffer` was already issued -> next `IStream::Read` MUST fail with `E_FAIL`!
        std::fs::remove_file(&small_file).unwrap();
        assert!(
            std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&small_file)
                .arg(&secret_outside)
                .output()
                .unwrap()
                .status
                .success()
        );
        let toctou_handle = tokio::task::spawn_blocking({
            let data_obj_raw = windows_core::Interface::as_raw(&data_obj) as usize;
            move || {
                let borrowed: &windows::Win32::System::Com::IDataObject = unsafe {
                    &*((&raw const data_obj_raw).cast::<windows::Win32::System::Com::IDataObject>())
                };
                let fmt = FORMATETC {
                    cfFormat: cf_file_contents(),
                    ptd: core::ptr::null_mut(),
                    dwAspect: DVASPECT_CONTENT.0,
                    lindex: 4,
                    tymed: TYMED_ISTREAM.0 as u32,
                };
                let mut med = unsafe { borrowed.GetData(&fmt) }.unwrap();
                unsafe {
                    let stream: &IStream = med.u.pstm.as_ref().unwrap();
                    let mut buf = [0u8; 32];
                    let mut got = 0u32;
                    let hr = stream.Read(buf.as_mut_ptr().cast(), 32, Some(&mut got));
                    ReleaseStgMedium(&mut med);
                    hr
                }
            }
        });
        let toctou_hr = toctou_handle.await.unwrap();
        assert_eq!(toctou_hr, E_FAIL);

        // Disabling sync revokes mounter cleanly.
        let _ = ctrl_en_tx.send(false);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(ctrl_mounter.instantiate_com().is_none());

        drop(data_obj);
        let _ = std::fs::remove_dir(&junc);
        let _ = std::fs::remove_dir(&small_file);
        ctrl_pump.abort();
        rem_pump.abort();
        r1.abort();
        r2.abort();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ole_clipboard_mounter_and_weak_callbacks_teardown_cleanly_under_500ms_without_cycle_or_self_join()
     {
        let start = Instant::now();
        let state = Arc::new(AppState::default());
        let (_en_tx, en_rx) = watch::channel(true);
        let (out_tx, _out_rx) = mpsc::channel(16);

        // 1. Test `OleClipboardMounter` backed by real `yq-ole-vclip` STA apartment (`OleInitialize` +
        //    live STA `mounted: Some(IDataObject)` retention) & full drop teardown without self-join!
        let ole_mounter = OleClipboardMounter::new_in_memory_sta();
        let (host, pump) = VirtualClipboardHost::new_controller(
            Arc::clone(&state),
            out_tx,
            None,
            en_rx,
            ole_mounter,
            None,
        );
        let weak_host = Arc::downgrade(&host);

        host.handle_wire_message(ClipboardMessage::VirtualEntriesOffer {
            batch_id: 901,
            entries: vec![ClipboardVirtualEntry {
                rel_path: "sta_lifecycle.txt".into(),
                size: 32,
                is_dir: false,
            }],
        })
        .await;
        let snap_after = state.snapshot().session.clipboard_sync;
        assert_eq!(
            snap_after.phase, "virtual_ready",
            "unexpected mount snapshot: {snap_after:?}"
        );

        // Also hold an external COM `IDataObject` constructed with `WeakVirtualCallbacks` across `host` drop
        // (simulating `explorer.exe` / `cbdhsvc` holding a live COM proxy after session disconnect).
        let validated = Arc::new(
            validate_virtual_entries(&[ClipboardVirtualEntry {
                rel_path: "sta_lifecycle.txt".into(),
                size: 32,
                is_dir: false,
            }])
            .unwrap(),
        );
        let lingering_com = VirtualClipboardDataObject::create_com_object(
            901,
            validated,
            Duration::from_millis(50),
            Arc::new(WeakVirtualCallbacks(Arc::downgrade(&host))),
        );

        // Simulate session teardown where `abort_all_and_revoke()` fires async revoke and drops `host`
        // BEFORE `yq-ole-vclip` finishes processing or while `lingering_com` is still alive!
        host.abort_all_and_revoke();
        drop(host);
        let _ = tokio::time::timeout(Duration::from_millis(450), pump)
            .await
            .expect(
                "pump & OleVirtualClipboard teardown must finish within < 500ms without deadlock",
            );

        assert!(
            weak_host.upgrade().is_none(),
            "COM IDataObject must NOT keep VirtualClipboardHost alive via strong cycle"
        );

        // Accessing `CFSTR_FILECONTENTS` on the lingering COM object after session drop fails fast with `E_FAIL`.
        let fmt = FORMATETC {
            cfFormat: cf_file_contents(),
            ptd: core::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: 0,
            tymed: TYMED_ISTREAM.0 as u32,
        };
        let err = match unsafe { lingering_com.GetData(&fmt) } {
            Ok(mut med) => {
                unsafe { ReleaseStgMedium(&mut med) };
                panic!("expected GetData on dropped host to fail with E_FAIL");
            }
            Err(e) => e,
        };
        assert_eq!(err.code(), E_FAIL);
        drop(lingering_com);

        assert!(
            start.elapsed() < Duration::from_millis(500),
            "teardown took {:?}, expected < 500ms",
            start.elapsed()
        );
    }
}
