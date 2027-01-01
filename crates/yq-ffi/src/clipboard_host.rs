//! Rich clipboard & file-staging coordinator (`yq-ffi`):
//! - Bridges `yq_core::clipboard::run_rich_clipboard_sync` with `FileEngine`
//!   for 50 MiB smart triage (`confirm` vs automatic `syncing`), drag-and-drop
//!   `file_send(mountClipboard: true)`, real-time batch progress aggregation,
//!   cancellation, and race-free zero-echo `CF_HDROP` mounting on both ends.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, watch};
use yq_core::clipboard::{
    ClipboardLocalWrite, RichClipboardDirection, RichClipboardEndpoints, RichClipboardEvent,
    receive_controller_clipboard, run_rich_clipboard_sync, send_controller_clipboard,
};
use yq_core::file::{Direction, FileEngine, FileTransport, TransferState, TransferView};
use yq_core::protocol::{
    CLIPBOARD_FILES_MAX_ITEMS, ClipboardFileItem, ClipboardFsEntry, ControlMessage,
    FEATURE_FOLDER_TRANSFER, FEATURE_RICH_CLIPBOARD, FEATURE_ULTRA_FILE_TRANSFER,
    FEATURE_VIRTUAL_CLIPBOARD, TransferId, permission,
};
use yq_core::transport::controller::ControllerSession;

#[cfg(windows)]
use yq_platform_windows::clipboard::WinClipboard;

use crate::file_host::encode_transfer_id;
pub use crate::folder_stage::ControlledClipboardStageCoordinator;
#[cfg(test)]
use crate::folder_stage::{ControlledStageTracker, StageOutcome};
use crate::folder_stage::{
    LocalClipboardItem, LocalScanOutcome, expected_offer_name, files_to_fs_entries,
    mount_files_via_loop, offer_local_clipboard_item, paths_contain_real_directory,
    scan_local_clipboard_items,
};
use crate::state::{AppState, ClipboardSyncSnapshot};

/// Files up to `50 MiB` (`52_428_800` B) sync automatically; larger batches
/// wait in `phase = "confirm"` until the user confirms.
pub const CLIPBOARD_AUTO_SYNC_MAX_BYTES: u64 = 50 * 1024 * 1024;

/// Error message displayed when the user copies only folders (`CF_HDROP` with
/// zero regular files).
pub const CLIPBOARD_DIR_ONLY_ERROR: &str = "暂不支持直接复制文件夹，请选择文件";

const CLIPBOARD_CHANNEL_CAP: usize = 64;
const LOCAL_WRITE_CAP: usize = 16;
const MOUNT_ACK_TIMEOUT: Duration = Duration::from_secs(8);

/// Formats a byte size into a concise human-readable label (`KB` / `MB` / `GB` / `TB`).
pub fn format_byte_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else if b < TB {
        format!("{:.2} GB", b / GB)
    } else {
        format!("{:.2} TB", b / TB)
    }
}

fn files_snap(
    phase: &str,
    dir: &str,
    batch_id: u64,
    (done_count, file_count): (u32, u32),
    (transferred_bytes, total_bytes): (u64, u64),
    msg: impl Into<String>,
) -> ClipboardSyncSnapshot {
    ClipboardSyncSnapshot {
        phase: phase.to_owned(),
        direction: dir.to_owned(),
        kind: "files".to_owned(),
        batch_id,
        transfer_ids: Vec::new(),
        file_count,
        done_count,
        total_bytes,
        transferred_bytes,
        message: msg.into(),
        primary_path: String::new(),
        can_pull_resumable: false,
        truncated: false,
    }
}

fn image_snap(
    phase: &str,
    dir: &str,
    batch_id: u64,
    done_count: u32,
    (transferred_bytes, total_bytes): (u64, u64),
    msg: impl Into<String>,
) -> ClipboardSyncSnapshot {
    ClipboardSyncSnapshot {
        kind: "image".to_owned(),
        ..files_snap(
            phase,
            dir,
            batch_id,
            (done_count, 1),
            (transferred_bytes, total_bytes),
            msg,
        )
    }
}

fn error_snap(
    dir: &str,
    kind: &str,
    batch_id: u64,
    file_count: u32,
    total_bytes: u64,
    msg: impl Into<String>,
) -> ClipboardSyncSnapshot {
    ClipboardSyncSnapshot {
        kind: kind.to_owned(),
        ..files_snap(
            "error",
            dir,
            batch_id,
            (0, file_count),
            (0, total_bytes),
            msg,
        )
    }
}

fn tally_views(
    ids: impl Iterator<Item = (Option<TransferId>, u64)>,
    view_map: &HashMap<TransferId, &TransferView>,
    total_cap: u64,
) -> (u32, u64, Option<String>, Vec<PathBuf>) {
    let mut done_count = 0u32;
    let mut transferred = 0u64;
    let mut first_err = None;
    let mut landed = Vec::new();
    for (tid_opt, hint_size) in ids {
        if let Some(tid) = tid_opt
            && let Some(v) = view_map.get(&tid)
        {
            match v.state {
                TransferState::Done => {
                    done_count += 1;
                    transferred = transferred.saturating_add(hint_size.max(v.size));
                    if let Some(lp) = &v.local_path {
                        landed.push(PathBuf::from(lp));
                    }
                }
                TransferState::Failed if first_err.is_none() => {
                    first_err = Some(v.error.clone().unwrap_or_else(|| "传输中断".into()));
                }
                TransferState::Failed => {}
                _ => transferred = transferred.saturating_add(v.done),
            }
        }
    }
    (done_count, transferred.min(total_cap), first_err, landed)
}

#[derive(Clone, Debug)]
struct RemotePullSlot {
    remote_path: String,
    expected_name: String,
    alt_name: Option<String>,
    size: u64,
    transfer_id: Option<TransferId>,
}

enum CoordinatorPhase {
    Idle,
    ConfirmRemoteToLocal {
        batch_id: u64,
        entries: Vec<ClipboardFsEntry>,
        total_bytes: u64,
    },
    ConfirmLocalToRemote {
        batch_id: u64,
        items: Vec<LocalClipboardItem>,
        total_bytes: u64,
    },
    SyncingRemoteToLocal {
        batch_id: u64,
        baseline_recv_ids: HashSet<TransferId>,
        slots: Vec<RemotePullSlot>,
        next_pull_idx: usize,
        pull_in_flight: bool,
        mount_dispatched: bool,
        total_bytes: u64,
    },
    SyncingLocalToRemote {
        batch_id: u64,
        file_count: u32,
        offered_ids: Vec<TransferId>,
        offers_complete: bool,
        all_done_since: Option<Instant>,
        total_bytes: u64,
    },
    // A late acknowledgement may still resolve this batch until it is dismissed
    // or superseded. Successful transfer alone does not imply clipboard access.
    MountUnconfirmed {
        batch_id: u64,
        file_count: u32,
        total_bytes: u64,
    },
    SyncingResumablePull {
        batch_id: u64,
        expected_ids: Option<Vec<TransferId>>,
        display_count: u32,
        total_bytes: u64,
        truncated: bool,
        mount_dispatched: bool,
    },
    Terminal,
}

struct CoordinatorInner {
    phase: CoordinatorPhase,
    transport: Option<Arc<dyn FileTransport>>,
    engine: Option<Arc<FileEngine>>,
    peer_rich_fn: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    #[cfg(windows)]
    peer_virtual_fn: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    #[cfg(windows)]
    virtual_host: Option<Arc<crate::clipboard_stream_host::VirtualClipboardHost>>,
    local_write_tx: Option<mpsc::Sender<ClipboardLocalWrite>>,
    cancelled_pull_absorber: usize,
    absorbed_ids: HashSet<TransferId>,
}

impl Default for CoordinatorInner {
    fn default() -> Self {
        Self {
            phase: CoordinatorPhase::Idle,
            transport: None,
            engine: None,
            peer_rich_fn: None,
            #[cfg(windows)]
            peer_virtual_fn: None,
            #[cfg(windows)]
            virtual_host: None,
            local_write_tx: None,
            cancelled_pull_absorber: 0,
            absorbed_ids: HashSet::new(),
        }
    }
}

/// Thread-safe state machine coordinating 50 MiB file clipboard triage,
/// `FileEngine` progress aggregation, drag-and-drop `mountClipboard: true`,
/// and image sync status into `session.clipboard_sync`.
pub struct ControllerClipboardCoordinator {
    state: Arc<AppState>,
    next_batch_id: AtomicU64,
    local_scan_gen: AtomicU64,
    inner: Mutex<CoordinatorInner>,
}

impl ControllerClipboardCoordinator {
    pub fn new(state: Arc<AppState>) -> Arc<Self> {
        Arc::new(Self {
            state,
            next_batch_id: AtomicU64::new(1),
            local_scan_gen: AtomicU64::new(0),
            inner: Mutex::new(CoordinatorInner::default()),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CoordinatorInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn alloc_batch_id(&self) -> u64 {
        self.next_batch_id.fetch_add(1, Ordering::Relaxed)
    }

    fn alloc_batch_id_at_least(&self, floor: u64) -> u64 {
        loop {
            let cur = self.next_batch_id.load(Ordering::Relaxed);
            let chosen = cur.max(floor.max(1));
            let next = chosen.saturating_add(1);
            if self
                .next_batch_id
                .compare_exchange(cur, next, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                return chosen;
            }
        }
    }

    pub fn set_local_write_sender(&self, tx: Option<mpsc::Sender<ClipboardLocalWrite>>) {
        self.lock().local_write_tx = tx;
    }

    pub fn attach_transport_and_engine(
        &self,
        transport: Arc<dyn FileTransport>,
        engine: Arc<FileEngine>,
        peer_rich_fn: Arc<dyn Fn() -> bool + Send + Sync>,
    ) {
        let mut guard = self.lock();
        guard.transport = Some(transport);
        guard.engine = Some(engine);
        guard.peer_rich_fn = Some(peer_rich_fn);
    }

    pub fn peer_supports_rich(&self) -> bool {
        let f = self.lock().peer_rich_fn.clone();
        f.is_some_and(|check| check())
    }

    pub fn peer_supports_folder(&self) -> bool {
        match &self.lock().engine {
            Some(eng) => eng.peer_features().has(FEATURE_FOLDER_TRANSFER),
            None => false,
        }
    }

    #[cfg(windows)]
    pub fn attach_virtual_host(
        &self,
        host: Arc<crate::clipboard_stream_host::VirtualClipboardHost>,
        peer_virtual_fn: Arc<dyn Fn() -> bool + Send + Sync>,
    ) {
        let mut guard = self.lock();
        guard.virtual_host = Some(host);
        guard.peer_virtual_fn = Some(peer_virtual_fn);
    }

    #[cfg(windows)]
    pub fn peer_supports_virtual_clipboard(&self) -> bool {
        let f = self.lock().peer_virtual_fn.clone();
        f.is_some_and(|check| check())
    }

    #[cfg(windows)]
    pub fn reset_legacy_for_virtual(&self) {
        self.local_scan_gen.fetch_add(1, Ordering::AcqRel);
        self.abort_active_transfers();
        self.lock().phase = CoordinatorPhase::Idle;
    }

    pub fn detach_and_reset(&self) {
        self.local_scan_gen.fetch_add(1, Ordering::AcqRel);
        self.abort_active_transfers();
        #[cfg(windows)]
        let vhost = {
            let mut guard = self.lock();
            guard.peer_virtual_fn = None;
            guard.virtual_host.take()
        };
        #[cfg(windows)]
        if let Some(vh) = vhost {
            vh.abort_all_and_revoke();
        }
        {
            let mut guard = self.lock();
            guard.phase = CoordinatorPhase::Idle;
            guard.transport = None;
            guard.engine = None;
            guard.peer_rich_fn = None;
            guard.local_write_tx = None;
            guard.cancelled_pull_absorber = 0;
            guard.absorbed_ids.clear();
        }
        self.set_snapshot(ClipboardSyncSnapshot::default());
    }

    pub fn cancel_sync(&self) {
        self.local_scan_gen.fetch_add(1, Ordering::AcqRel);
        self.abort_active_transfers();
        #[cfg(windows)]
        let vhost = self.lock().virtual_host.clone();
        #[cfg(windows)]
        if let Some(vh) = vhost {
            vh.cancel_active_virtual();
        }
        self.lock().phase = CoordinatorPhase::Idle;
        self.set_snapshot(ClipboardSyncSnapshot::default());
    }

    pub fn dismiss(&self) {
        #[cfg(windows)]
        if let Some(vh) = self.lock().virtual_host.clone()
            && !vh.can_dismiss_capsule()
        {
            return;
        }
        let should_clear = {
            let mut guard = self.lock();
            match guard.phase {
                CoordinatorPhase::Idle
                | CoordinatorPhase::MountUnconfirmed { .. }
                | CoordinatorPhase::ConfirmRemoteToLocal { .. }
                | CoordinatorPhase::ConfirmLocalToRemote { .. }
                | CoordinatorPhase::Terminal => {
                    guard.phase = CoordinatorPhase::Idle;
                    true
                }
                CoordinatorPhase::SyncingRemoteToLocal { .. }
                | CoordinatorPhase::SyncingLocalToRemote { .. }
                | CoordinatorPhase::SyncingResumablePull { .. } => false,
            }
        };
        if should_clear {
            self.set_snapshot(ClipboardSyncSnapshot::default());
        }
    }

    pub fn confirm_sync(self: &Arc<Self>) {
        enum Action {
            None,
            Remote(u64, Vec<ClipboardFsEntry>, u64),
            Local(u64, Vec<LocalClipboardItem>, u64),
        }
        let action = {
            let mut guard = self.lock();
            match std::mem::replace(&mut guard.phase, CoordinatorPhase::Idle) {
                CoordinatorPhase::ConfirmRemoteToLocal {
                    batch_id,
                    entries,
                    total_bytes,
                } => Action::Remote(batch_id, entries, total_bytes),
                CoordinatorPhase::ConfirmLocalToRemote {
                    batch_id,
                    items,
                    total_bytes,
                } => Action::Local(batch_id, items, total_bytes),
                other => {
                    guard.phase = other;
                    Action::None
                }
            }
        };
        match action {
            Action::Remote(bid, entries, total) => {
                self.begin_remote_to_local_sync(bid, entries, total)
            }
            Action::Local(bid, items, total) => self.begin_local_to_remote_sync(bid, items, total),
            Action::None => {}
        }
    }

    pub fn handle_clipboard_event(self: &Arc<Self>, event: RichClipboardEvent) {
        match event {
            RichClipboardEvent::LocalFilesCopied { paths, .. } => {
                self.on_local_files_copied(paths, false);
            }
            RichClipboardEvent::RemoteFilesCopied { batch_id, files } => {
                self.on_remote_files_copied(batch_id, files);
            }
            RichClipboardEvent::RemoteEntriesCopied { batch_id, entries } => {
                self.on_remote_entries_copied(batch_id, entries);
            }
            RichClipboardEvent::ImageProgress {
                direction,
                image_id,
                transferred_bytes,
                total_bytes,
            } => {
                if !self.is_file_batch_busy() {
                    self.set_snapshot(image_snap(
                        "syncing",
                        direction_str(direction),
                        image_id,
                        0,
                        (transferred_bytes, total_bytes),
                        "正在同步剪贴板截图…",
                    ));
                }
            }
            RichClipboardEvent::ImageReady {
                direction,
                image_id,
                total_bytes,
                ..
            } => {
                if !self.is_file_batch_busy() {
                    self.lock().phase = CoordinatorPhase::Terminal;
                    let msg = match direction {
                        RichClipboardDirection::RemoteToLocal => {
                            "已同步远端截图到本地剪贴板，可直接 Ctrl+V 粘贴"
                        }
                        RichClipboardDirection::LocalToRemote => {
                            "已同步本机截图到远端剪贴板，可在远端直接 Ctrl+V 粘贴"
                        }
                    };
                    self.set_snapshot(image_snap(
                        "ready",
                        direction_str(direction),
                        image_id,
                        1,
                        (total_bytes, total_bytes),
                        msg,
                    ));
                }
            }
            RichClipboardEvent::ImageError { direction, message } => {
                if !self.is_file_batch_busy() {
                    self.lock().phase = CoordinatorPhase::Terminal;
                    let bid = self.alloc_batch_id();
                    self.set_snapshot(error_snap(
                        direction_str(direction),
                        "image",
                        bid,
                        0,
                        0,
                        message,
                    ));
                }
            }
        }
    }

    pub fn on_local_files_copied(self: &Arc<Self>, paths: Vec<PathBuf>, bypass_confirm: bool) {
        #[cfg(windows)]
        if !bypass_confirm && self.peer_supports_virtual_clipboard() {
            let maybe_vh = self.lock().virtual_host.clone();
            if let Some(vh) = maybe_vh {
                self.reset_legacy_for_virtual();
                vh.on_local_files_copied(paths);
                return;
            }
        }

        let folder_supported = self.peer_supports_folder();
        let scan_id = self.local_scan_gen.fetch_add(1, Ordering::AcqRel) + 1;
        if folder_supported && paths_contain_real_directory(&paths) {
            let coord = Arc::clone(self);
            tokio::spawn(async move {
                let Ok(outcome) =
                    tokio::task::spawn_blocking(move || scan_local_clipboard_items(&paths, true))
                        .await
                else {
                    return;
                };
                if coord.local_scan_gen.load(Ordering::Acquire) != scan_id {
                    return;
                }
                coord.apply_local_scan_outcome(outcome, bypass_confirm);
            });
        } else {
            let outcome = scan_local_clipboard_items(&paths, folder_supported);
            self.apply_local_scan_outcome(outcome, bypass_confirm);
        }
    }

    fn apply_local_scan_outcome(self: &Arc<Self>, outcome: LocalScanOutcome, bypass_confirm: bool) {
        if let Some(err) = outcome.hard_error {
            self.abort_active_transfers();
            let batch_id = self.alloc_batch_id();
            self.lock().phase = CoordinatorPhase::Terminal;
            self.set_snapshot(error_snap("local_to_remote", "files", batch_id, 0, 0, err));
            return;
        }
        if outcome.items.is_empty() {
            if outcome.saw_unsupported_dir {
                self.report_local_dir_only_error();
            }
            return;
        }

        self.abort_active_transfers();
        let batch_id = self.alloc_batch_id();
        let total_bytes = outcome
            .items
            .iter()
            .fold(0u64, |acc, item| acc.saturating_add(item.size()));
        let count = outcome.items.len() as u32;

        if !bypass_confirm && total_bytes > CLIPBOARD_AUTO_SYNC_MAX_BYTES {
            self.lock().phase = CoordinatorPhase::ConfirmLocalToRemote {
                batch_id,
                items: outcome.items,
                total_bytes,
            };
            let msg = format!(
                "已复制 {count} 个文件（{}），超过 50 MB，确认同步到远端剪贴板？",
                format_byte_size(total_bytes)
            );
            self.set_snapshot(files_snap(
                "confirm",
                "local_to_remote",
                batch_id,
                (0, count),
                (0, total_bytes),
                msg,
            ));
        } else {
            self.begin_local_to_remote_sync(batch_id, outcome.items, total_bytes);
        }
    }

    pub fn report_local_dir_only_error(&self) {
        self.abort_active_transfers();
        let batch_id = self.alloc_batch_id();
        self.lock().phase = CoordinatorPhase::Terminal;
        self.set_snapshot(error_snap(
            "local_to_remote",
            "files",
            batch_id,
            0,
            0,
            CLIPBOARD_DIR_ONLY_ERROR,
        ));
    }

    pub fn on_remote_files_copied(
        self: &Arc<Self>,
        remote_batch_id: u64,
        files: Vec<ClipboardFileItem>,
    ) {
        self.on_remote_entries_copied(remote_batch_id, files_to_fs_entries(files));
    }

    pub fn on_remote_entries_copied(
        self: &Arc<Self>,
        remote_batch_id: u64,
        mut entries: Vec<ClipboardFsEntry>,
    ) {
        self.abort_active_transfers();
        let batch_id = self.alloc_batch_id_at_least(remote_batch_id);
        if entries.is_empty() {
            self.lock().phase = CoordinatorPhase::Terminal;
            self.set_snapshot(error_snap(
                "remote_to_local",
                "files",
                batch_id,
                0,
                0,
                CLIPBOARD_DIR_ONLY_ERROR,
            ));
            return;
        }
        if entries.len() > CLIPBOARD_FILES_MAX_ITEMS {
            entries.truncate(CLIPBOARD_FILES_MAX_ITEMS);
        }
        let total_bytes = entries
            .iter()
            .fold(0u64, |acc, e| acc.saturating_add(e.size));
        let count = entries.len() as u32;

        if total_bytes > CLIPBOARD_AUTO_SYNC_MAX_BYTES {
            self.lock().phase = CoordinatorPhase::ConfirmRemoteToLocal {
                batch_id,
                entries,
                total_bytes,
            };
            let msg = format!(
                "远端复制了 {count} 个文件（{}），超过 50 MB，确认拉取到本地剪贴板？",
                format_byte_size(total_bytes)
            );
            self.set_snapshot(files_snap(
                "confirm",
                "remote_to_local",
                batch_id,
                (0, count),
                (0, total_bytes),
                msg,
            ));
        } else {
            self.begin_remote_to_local_sync(batch_id, entries, total_bytes);
        }
    }

    /// Escalates an active large (`> 2 GiB`) or truncated (`> 2,048` entries)
    /// remote virtual clipboard batch into a resumable `FileEngine` pull.
    pub fn pull_resumable(self: &Arc<Self>) -> Result<(), String> {
        let hint = {
            #[cfg(windows)]
            let vhost_hint = self
                .lock()
                .virtual_host
                .as_ref()
                .and_then(|vh| vh.active_resumable_hint());
            #[cfg(not(windows))]
            let vhost_hint: Option<crate::clipboard_resumable::ResumableClipboardHint> = None;

            match vhost_hint {
                Some(h) => h,
                None => {
                    let state = self.state.lock();
                    let cur = &state.session.clipboard_sync;
                    if !cur.can_pull_resumable || cur.batch_id == 0 {
                        return Err("当前没有可断点续传拉取的远端剪贴板批次".to_owned());
                    }
                    crate::clipboard_resumable::ResumableClipboardHint {
                        batch_id: cur.batch_id,
                        total_entries: u64::from(cur.file_count),
                        total_bytes: cur.total_bytes,
                        truncated: cur.truncated,
                    }
                }
            }
        };

        let (transport, engine) = {
            let guard = self.lock();
            (guard.transport.clone(), guard.engine.clone())
        };
        let (Some(transport), Some(_engine)) = (transport, engine) else {
            return Err("当前会话不支持文件传输或尚未就绪".to_owned());
        };

        self.abort_active_transfers();
        let display_count = hint.total_entries.min(u32::MAX as u64) as u32;
        self.lock().phase = CoordinatorPhase::SyncingResumablePull {
            batch_id: hint.batch_id,
            expected_ids: None,
            display_count,
            total_bytes: hint.total_bytes,
            truncated: hint.truncated,
            mount_dispatched: false,
        };
        let mut snap = files_snap(
            "syncing",
            "remote_to_local",
            hint.batch_id,
            (0, display_count),
            (0, hint.total_bytes),
            "正在启动断点续传拉取…",
        );
        snap.truncated = hint.truncated;
        self.set_snapshot(snap);

        let coord = Arc::clone(self);
        let batch_id = hint.batch_id;
        let total_bytes = hint.total_bytes;
        let truncated = hint.truncated;
        tokio::spawn(async move {
            if let Err(err) = transport
                .send_control(ControlMessage::ClipboardPullResumable { batch_id })
                .await
            {
                let mut guard = coord.lock();
                if matches!(
                    guard.phase,
                    CoordinatorPhase::SyncingResumablePull {
                        batch_id: active_id,
                        ..
                    } if active_id == batch_id
                ) {
                    guard.phase = CoordinatorPhase::Terminal;
                    drop(guard);
                    let mut snap = error_snap(
                        "remote_to_local",
                        "files",
                        batch_id,
                        display_count,
                        total_bytes,
                        format!("发送断点续传拉取请求失败：{err}"),
                    );
                    snap.can_pull_resumable = true;
                    snap.truncated = truncated;
                    coord.set_snapshot(snap);
                }
            }
        });
        Ok(())
    }

    /// Binds `ControlMessage::ClipboardStageFiles { batch_id, transfer_ids }`
    /// returned by the peer in response to `ClipboardPullResumable`.
    pub fn on_resumable_pull_staged(
        self: &Arc<Self>,
        batch_id: u64,
        transfer_ids: Vec<TransferId>,
    ) {
        let engine_opt = {
            let mut guard = self.lock();
            match &mut guard.phase {
                CoordinatorPhase::SyncingResumablePull {
                    batch_id: active_id,
                    expected_ids,
                    display_count,
                    total_bytes,
                    truncated,
                    ..
                } if *active_id == batch_id => {
                    if transfer_ids.is_empty() {
                        let (cnt, tot, trunc) = (*display_count, *total_bytes, *truncated);
                        guard.phase = CoordinatorPhase::Terminal;
                        drop(guard);
                        let mut snap = error_snap(
                            "remote_to_local",
                            "files",
                            batch_id,
                            cnt,
                            tot,
                            "远端剪贴板无可拉取文件",
                        );
                        snap.can_pull_resumable = true;
                        snap.truncated = trunc;
                        self.set_snapshot(snap);
                        return;
                    }
                    self.track_transfers(batch_id, "remote_to_local", &transfer_ids);
                    *expected_ids = Some(transfer_ids);
                    guard.engine.clone()
                }
                _ => None,
            }
        };
        if let Some(engine) = engine_opt {
            self.reconcile_with_engine(&engine);
        }
    }

    pub fn on_remote_files_mounted(&self, batch_id: u64, ok: bool, message: String) {
        enum MatchKind {
            LocalToRemote(u32, u64),
            ResumablePullError(u32, u64, bool),
        }
        let matched = {
            let mut guard = self.lock();
            match &guard.phase {
                CoordinatorPhase::SyncingLocalToRemote {
                    batch_id: active_id,
                    file_count,
                    total_bytes,
                    ..
                }
                | CoordinatorPhase::MountUnconfirmed {
                    batch_id: active_id,
                    file_count,
                    total_bytes,
                } if *active_id == batch_id => {
                    let pair = (*file_count, *total_bytes);
                    guard.phase = CoordinatorPhase::Terminal;
                    Some(MatchKind::LocalToRemote(pair.0, pair.1))
                }
                CoordinatorPhase::SyncingResumablePull {
                    batch_id: active_id,
                    display_count,
                    total_bytes,
                    truncated,
                    ..
                } if *active_id == batch_id && !ok => {
                    let triple = (*display_count, *total_bytes, *truncated);
                    guard.phase = CoordinatorPhase::Terminal;
                    Some(MatchKind::ResumablePullError(triple.0, triple.1, triple.2))
                }
                _ => None,
            }
        };
        let Some(kind) = matched else {
            return;
        };
        match kind {
            MatchKind::ResumablePullError(count, total, truncated) => {
                self.abort_active_transfers();
                let err_msg = if message.trim().is_empty() {
                    "断点续传拉取剪贴板失败".to_owned()
                } else {
                    message
                };
                let mut snap =
                    error_snap("remote_to_local", "files", batch_id, count, total, err_msg);
                snap.can_pull_resumable = true;
                snap.truncated = truncated;
                self.set_snapshot(snap);
            }
            MatchKind::LocalToRemote(count, total) => {
                if ok {
                    self.set_snapshot(files_snap(
                        "ready",
                        "local_to_remote",
                        batch_id,
                        (count, count),
                        (total, total),
                        format!("已同步 {count} 个文件到远端剪贴板，可在远端直接 Ctrl+V 粘贴"),
                    ));
                } else {
                    self.abort_active_transfers();
                    let err_msg = if message.trim().is_empty() {
                        "远端剪贴板挂载失败".to_owned()
                    } else {
                        format!("远端剪贴板挂载失败：{message}")
                    };
                    self.set_snapshot(error_snap(
                        "local_to_remote",
                        "files",
                        batch_id,
                        count,
                        total,
                        err_msg,
                    ));
                }
            }
        }
    }

    pub fn on_pull_op_error(&self, error: &str, engine: &FileEngine) {
        let failed = {
            let mut guard = self.lock();
            match &guard.phase {
                CoordinatorPhase::SyncingRemoteToLocal {
                    batch_id,
                    pull_in_flight: true,
                    slots,
                    total_bytes,
                    ..
                } => {
                    let ids: Vec<TransferId> = slots.iter().filter_map(|s| s.transfer_id).collect();
                    let out = (*batch_id, slots.len() as u32, *total_bytes, ids);
                    guard.phase = CoordinatorPhase::Terminal;
                    Some(out)
                }
                _ => None,
            }
        };
        if let Some((bid, count, total, ids)) = failed {
            for id in ids {
                engine.cancel(id);
            }
            self.set_snapshot(error_snap(
                "remote_to_local",
                "files",
                bid,
                count,
                total,
                format!("拉取远端剪贴板文件失败：{error}"),
            ));
        }
    }

    pub fn reconcile_with_engine(self: &Arc<Self>, engine: &Arc<FileEngine>) {
        let views = engine.snapshot();
        let view_map: HashMap<TransferId, &TransferView> =
            views.iter().map(|v| (v.id, v)).collect();

        enum PostAction {
            None,
            Snapshot(ClipboardSyncSnapshot),
            CancelAndError(Vec<TransferId>, ClipboardSyncSnapshot),
            PullNext(String, u64, ClipboardSyncSnapshot),
            MountLocal(
                u64,
                u32,
                u64,
                Vec<PathBuf>,
                Option<mpsc::Sender<ClipboardLocalWrite>>,
            ),
        }

        let mut immediate_cancels: Vec<TransferId> = Vec::new();
        let post_action = {
            let mut guard = self.lock();
            let inner = &mut *guard;
            if inner.cancelled_pull_absorber > 0 {
                let active_baseline: Option<&HashSet<TransferId>> = match &inner.phase {
                    CoordinatorPhase::SyncingRemoteToLocal {
                        baseline_recv_ids, ..
                    } => Some(baseline_recv_ids),
                    _ => None,
                };
                for v in &views {
                    if inner.cancelled_pull_absorber == 0 {
                        break;
                    }
                    if v.dir == Direction::Recv
                        && !matches!(v.state, TransferState::Done | TransferState::Failed)
                        && !inner.absorbed_ids.contains(&v.id)
                        && !active_baseline.is_some_and(|b| b.contains(&v.id))
                    {
                        inner.absorbed_ids.insert(v.id);
                        inner.cancelled_pull_absorber -= 1;
                        immediate_cancels.push(v.id);
                    }
                }
            }

            let absorbed = inner.absorbed_ids.clone();
            match &mut inner.phase {
                CoordinatorPhase::SyncingRemoteToLocal {
                    batch_id,
                    baseline_recv_ids,
                    slots,
                    next_pull_idx,
                    pull_in_flight,
                    mount_dispatched,
                    total_bytes,
                } => {
                    let (bid, total, count) = (*batch_id, *total_bytes, slots.len() as u32);
                    for v in &views {
                        if v.dir != Direction::Recv
                            || baseline_recv_ids.contains(&v.id)
                            || absorbed.contains(&v.id)
                            || slots.iter().any(|s| s.transfer_id == Some(v.id))
                        {
                            continue;
                        }
                        if let Some(slot) = slots.iter_mut().find(|s| {
                            s.transfer_id.is_none()
                                && (s.expected_name == v.name
                                    || s.alt_name.as_deref() == Some(v.name.as_str()))
                        }) {
                            slot.transfer_id = Some(v.id);
                            self.track_transfers(bid, "remote_to_local", &[v.id]);
                            *pull_in_flight = false;
                        }
                    }

                    let (done_count, transferred, first_err, landed) = tally_views(
                        slots.iter().map(|s| (s.transfer_id, s.size)),
                        &view_map,
                        total,
                    );

                    let progress_snap = || {
                        files_snap(
                            "syncing",
                            "remote_to_local",
                            bid,
                            (done_count, count),
                            (transferred, total),
                            format!("正在拉取远端剪贴板文件（{done_count}/{count}）…"),
                        )
                    };
                    if let Some(err) = first_err {
                        let cids = slots.iter().filter_map(|s| s.transfer_id).collect();
                        if *pull_in_flight {
                            inner.cancelled_pull_absorber += 1;
                        }
                        inner.phase = CoordinatorPhase::Terminal;
                        let msg = format!("拉取剪贴板文件失败：{err}");
                        PostAction::CancelAndError(
                            cids,
                            files_snap(
                                "error",
                                "remote_to_local",
                                bid,
                                (done_count, count),
                                (transferred, total),
                                msg,
                            ),
                        )
                    } else if done_count == count && !*mount_dispatched {
                        *mount_dispatched = true;
                        let tx = inner.local_write_tx.clone();
                        inner.phase = CoordinatorPhase::Terminal;
                        PostAction::MountLocal(bid, count, total, landed, tx)
                    } else if !*pull_in_flight
                        && *next_pull_idx < slots.len()
                        && (*next_pull_idx == 0
                            || slots[*next_pull_idx - 1]
                                .transfer_id
                                .and_then(|id| view_map.get(&id))
                                .is_some_and(|v| v.state == TransferState::Done))
                    {
                        let rpath = slots[*next_pull_idx].remote_path.clone();
                        *next_pull_idx += 1;
                        *pull_in_flight = true;
                        PostAction::PullNext(rpath, bid, progress_snap())
                    } else if !*mount_dispatched {
                        PostAction::Snapshot(progress_snap())
                    } else {
                        PostAction::None
                    }
                }
                CoordinatorPhase::SyncingLocalToRemote {
                    batch_id,
                    file_count,
                    offered_ids,
                    offers_complete,
                    all_done_since,
                    total_bytes,
                } => {
                    let (bid, count, total) = (*batch_id, *file_count, *total_bytes);
                    let (done_count, transferred, first_err, _) = tally_views(
                        offered_ids.iter().map(|&id| (Some(id), 0)),
                        &view_map,
                        total,
                    );

                    if let Some(err) = first_err {
                        let cids = offered_ids.clone();
                        inner.phase = CoordinatorPhase::Terminal;
                        PostAction::CancelAndError(
                            cids,
                            files_snap(
                                "error",
                                "local_to_remote",
                                bid,
                                (done_count, count),
                                (transferred, total),
                                format!("同步文件到远端剪贴板失败：{err}"),
                            ),
                        )
                    } else if *offers_complete && done_count == count {
                        let since = *all_done_since.get_or_insert_with(Instant::now);
                        if since.elapsed() >= MOUNT_ACK_TIMEOUT {
                            inner.phase = CoordinatorPhase::MountUnconfirmed {
                                batch_id: bid,
                                file_count: count,
                                total_bytes: total,
                            };
                            PostAction::Snapshot(files_snap(
                                "error",
                                "local_to_remote",
                                bid,
                                (count, count),
                                (total, total),
                                "文件已传输，尚未收到远端剪贴板挂载确认，请检查远端接收目录",
                            ))
                        } else {
                            PostAction::Snapshot(files_snap(
                                "syncing",
                                "local_to_remote",
                                bid,
                                (done_count, count),
                                (total, total),
                                "文件传输完成，正在挂载远端剪贴板…",
                            ))
                        }
                    } else {
                        PostAction::Snapshot(files_snap(
                            "syncing",
                            "local_to_remote",
                            bid,
                            (done_count, count),
                            (transferred, total),
                            format!("正在同步文件到远端剪贴板（{done_count}/{count}）…"),
                        ))
                    }
                }
                CoordinatorPhase::SyncingResumablePull {
                    batch_id,
                    expected_ids,
                    display_count,
                    total_bytes,
                    truncated,
                    mount_dispatched,
                } => {
                    let (bid, trunc) = (*batch_id, *truncated);
                    if let Some(ids) = expected_ids.as_ref() {
                        let root_count = ids.len() as u32;
                        let view_total = ids.iter().fold(0u64, |acc, id| {
                            acc.saturating_add(view_map.get(id).map_or(0, |v| v.size))
                        });
                        let total = (*total_bytes).max(view_total);
                        let (done_roots, transferred, first_err, landed) =
                            tally_views(ids.iter().map(|&id| (Some(id), 0)), &view_map, total);
                        let shown_total = (*display_count).max(root_count);

                        if let Some(err) = first_err {
                            let cids = ids.clone();
                            inner.phase = CoordinatorPhase::Terminal;
                            let mut snap = files_snap(
                                "error",
                                "remote_to_local",
                                bid,
                                (done_roots, root_count),
                                (transferred, total),
                                format!("断点续传拉取失败：{err}"),
                            );
                            snap.can_pull_resumable = true;
                            snap.truncated = trunc;
                            PostAction::CancelAndError(cids, snap)
                        } else if done_roots == root_count && !*mount_dispatched {
                            *mount_dispatched = true;
                            let tx = inner.local_write_tx.clone();
                            inner.phase = CoordinatorPhase::Terminal;
                            PostAction::MountLocal(bid, root_count, total, landed, tx)
                        } else if !*mount_dispatched {
                            let mut snap = files_snap(
                                "syncing",
                                "remote_to_local",
                                bid,
                                (done_roots, shown_total),
                                (transferred, total),
                                format!("正在断点续传拉取剪贴板文件（{done_roots}/{root_count}）…"),
                            );
                            snap.truncated = trunc;
                            PostAction::Snapshot(snap)
                        } else {
                            PostAction::None
                        }
                    } else {
                        PostAction::None
                    }
                }
                _ => PostAction::None,
            }
        };

        for tid in immediate_cancels {
            engine.cancel(tid);
        }

        match post_action {
            PostAction::None => {}
            PostAction::Snapshot(snap) => self.publish_file_progress(snap),
            PostAction::CancelAndError(cids, snap) => {
                for tid in cids {
                    engine.cancel(tid);
                }
                self.publish_file_progress(snap);
            }
            PostAction::PullNext(rpath, bid, snap) => {
                self.publish_file_progress(snap);
                self.spawn_remote_pull(Arc::clone(engine), bid, rpath);
            }
            PostAction::MountLocal(bid, count, total, landed, write_tx) => {
                let primary_path = landed
                    .first()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let state = Arc::clone(&self.state);
                tokio::spawn(async move {
                    let res = match write_tx {
                        Some(tx) => mount_files_via_loop(&tx, landed).await,
                        None => Ok(()),
                    };
                    let snap = match res {
                        Ok(()) => {
                            let msg =
                                format!("已同步 {count} 个文件到本地剪贴板，可直接 Ctrl+V 粘贴");
                            let mut s = files_snap(
                                "ready",
                                "remote_to_local",
                                bid,
                                (count, count),
                                (total, total),
                                msg,
                            );
                            s.primary_path = primary_path;
                            s
                        }
                        Err(err) => error_snap(
                            "remote_to_local",
                            "files",
                            bid,
                            count,
                            total,
                            format!("挂载本地文件剪贴板失败：{err}"),
                        ),
                    };
                    Self::update_file_progress(&state, snap);
                });
            }
        }
    }

    fn is_file_batch_busy(&self) -> bool {
        matches!(
            self.lock().phase,
            CoordinatorPhase::ConfirmRemoteToLocal { .. }
                | CoordinatorPhase::ConfirmLocalToRemote { .. }
                | CoordinatorPhase::SyncingRemoteToLocal { .. }
                | CoordinatorPhase::SyncingLocalToRemote { .. }
                | CoordinatorPhase::SyncingResumablePull { .. }
        )
    }

    fn begin_remote_to_local_sync(
        self: &Arc<Self>,
        batch_id: u64,
        entries: Vec<ClipboardFsEntry>,
        total_bytes: u64,
    ) {
        let count = entries.len() as u32;
        let Some(engine) = self.lock().engine.clone() else {
            self.lock().phase = CoordinatorPhase::Terminal;
            self.set_snapshot(error_snap(
                "remote_to_local",
                "files",
                batch_id,
                count,
                total_bytes,
                "当前会话不支持文件传输或尚未就绪",
            ));
            return;
        };

        let baseline_recv_ids: HashSet<TransferId> = engine
            .snapshot()
            .into_iter()
            .filter(|v| v.dir == Direction::Recv)
            .map(|v| v.id)
            .collect();
        let first_remote = entries[0].path.clone();
        let slots = entries
            .into_iter()
            .map(|entry| {
                let expected_name = expected_offer_name(&entry);
                let alt_name = if entry.is_dir && expected_name != entry.name {
                    Some(entry.name)
                } else {
                    None
                };
                RemotePullSlot {
                    remote_path: entry.path,
                    expected_name,
                    alt_name,
                    size: entry.size,
                    transfer_id: None,
                }
            })
            .collect();

        self.lock().phase = CoordinatorPhase::SyncingRemoteToLocal {
            batch_id,
            baseline_recv_ids,
            slots,
            next_pull_idx: 1,
            pull_in_flight: true,
            mount_dispatched: false,
            total_bytes,
        };
        self.set_snapshot(files_snap(
            "syncing",
            "remote_to_local",
            batch_id,
            (0, count),
            (0, total_bytes),
            format!("正在拉取远端剪贴板文件（0/{count}）…"),
        ));
        self.spawn_remote_pull(engine, batch_id, first_remote);
    }

    fn spawn_remote_pull(
        self: &Arc<Self>,
        engine: Arc<FileEngine>,
        batch_id: u64,
        remote_path: String,
    ) {
        let coord = Arc::clone(self);
        tokio::spawn(async move {
            if let Err(err) = engine.pull(remote_path).await {
                let fail = {
                    let mut guard = coord.lock();
                    match &guard.phase {
                        CoordinatorPhase::SyncingRemoteToLocal {
                            batch_id: active_id,
                            slots,
                            total_bytes,
                            ..
                        } if *active_id == batch_id => {
                            let cids: Vec<TransferId> =
                                slots.iter().filter_map(|s| s.transfer_id).collect();
                            let out = (slots.len() as u32, *total_bytes, cids);
                            guard.phase = CoordinatorPhase::Terminal;
                            Some(out)
                        }
                        _ => None,
                    }
                };
                if let Some((count, total, cids)) = fail {
                    for id in cids {
                        engine.cancel(id);
                    }
                    coord.set_snapshot(error_snap(
                        "remote_to_local",
                        "files",
                        batch_id,
                        count,
                        total,
                        format!("拉取远端剪贴板文件失败：{err}"),
                    ));
                }
            }
        });
    }

    fn begin_local_to_remote_sync(
        self: &Arc<Self>,
        batch_id: u64,
        items: Vec<LocalClipboardItem>,
        total_bytes: u64,
    ) {
        let count = items.len() as u32;
        let (engine, transport) = {
            let guard = self.lock();
            (guard.engine.clone(), guard.transport.clone())
        };
        let (Some(engine), Some(transport)) = (engine, transport) else {
            self.lock().phase = CoordinatorPhase::Terminal;
            self.set_snapshot(error_snap(
                "local_to_remote",
                "files",
                batch_id,
                count,
                total_bytes,
                "当前会话不支持文件传输或尚未就绪",
            ));
            return;
        };

        self.lock().phase = CoordinatorPhase::SyncingLocalToRemote {
            batch_id,
            file_count: count,
            offered_ids: Vec::with_capacity(items.len()),
            offers_complete: false,
            all_done_since: None,
            total_bytes,
        };
        self.set_snapshot(files_snap(
            "syncing",
            "local_to_remote",
            batch_id,
            (0, count),
            (0, total_bytes),
            format!("正在同步文件到远端剪贴板（0/{count}）…"),
        ));

        let coord = Arc::clone(self);
        tokio::spawn(async move {
            for item in items {
                if !coord.is_active_local_batch(batch_id) {
                    return;
                }
                match offer_local_clipboard_item(&engine, item).await {
                    Ok(tid) => {
                        if !coord.record_offered_id(batch_id, tid) {
                            engine.cancel(tid);
                            return;
                        }
                        coord.reconcile_with_engine(&engine);
                    }
                    Err(err) => {
                        coord.fail_local_batch(
                            &engine,
                            batch_id,
                            count,
                            total_bytes,
                            &err.to_string(),
                        );
                        return;
                    }
                }
            }
            if let Some(transfer_ids) = coord.complete_local_offers(batch_id) {
                let _ = transport
                    .send_control(ControlMessage::ClipboardStageFiles {
                        batch_id,
                        transfer_ids,
                    })
                    .await;
                coord.reconcile_with_engine(&engine);
            }
        });
    }

    fn is_active_local_batch(&self, bid: u64) -> bool {
        matches!(self.lock().phase, CoordinatorPhase::SyncingLocalToRemote { batch_id, .. } if batch_id == bid)
    }

    fn record_offered_id(&self, bid: u64, tid: TransferId) -> bool {
        let mut guard = self.lock();
        if let CoordinatorPhase::SyncingLocalToRemote {
            batch_id,
            offered_ids,
            ..
        } = &mut guard.phase
            && *batch_id == bid
        {
            offered_ids.push(tid);
            self.track_transfers(bid, "local_to_remote", &[tid]);
            true
        } else {
            false
        }
    }

    fn complete_local_offers(&self, bid: u64) -> Option<Vec<TransferId>> {
        let mut guard = self.lock();
        if let CoordinatorPhase::SyncingLocalToRemote {
            batch_id,
            offered_ids,
            offers_complete,
            ..
        } = &mut guard.phase
            && *batch_id == bid
        {
            *offers_complete = true;
            Some(offered_ids.clone())
        } else {
            None
        }
    }

    fn fail_local_batch(&self, engine: &FileEngine, bid: u64, count: u32, total: u64, err: &str) {
        let cids = {
            let mut guard = self.lock();
            match &guard.phase {
                CoordinatorPhase::SyncingLocalToRemote {
                    batch_id,
                    offered_ids,
                    ..
                } if *batch_id == bid => {
                    let ids = offered_ids.clone();
                    guard.phase = CoordinatorPhase::Terminal;
                    Some(ids)
                }
                _ => None,
            }
        };
        if let Some(ids) = cids {
            for id in ids {
                engine.cancel(id);
            }
            self.set_snapshot(error_snap(
                "local_to_remote",
                "files",
                bid,
                count,
                total,
                format!("发送剪贴板文件失败：{err}"),
            ));
        }
    }

    fn abort_active_transfers(&self) {
        let (engine, to_cancel) = {
            let mut guard = self.lock();
            let inner = &mut *guard;
            let engine = inner.engine.clone();
            let ids = match &inner.phase {
                CoordinatorPhase::SyncingRemoteToLocal {
                    slots,
                    pull_in_flight,
                    ..
                } => {
                    if *pull_in_flight {
                        inner.cancelled_pull_absorber += 1;
                    }
                    slots.iter().filter_map(|s| s.transfer_id).collect()
                }
                CoordinatorPhase::SyncingLocalToRemote { offered_ids, .. } => offered_ids.clone(),
                CoordinatorPhase::SyncingResumablePull { expected_ids, .. } => {
                    expected_ids.clone().unwrap_or_default()
                }
                _ => Vec::new(),
            };
            (engine, ids)
        };
        if let Some(engine) = engine {
            for id in to_cancel {
                engine.cancel(id);
            }
        }
    }

    fn track_transfers(&self, bid: u64, direction: &str, ids: &[TransferId]) {
        let mut state = self.state.lock();
        let current = &mut state.session.clipboard_sync;
        if current.phase == "syncing"
            && current.kind == "files"
            && current.batch_id == bid
            && current.direction == direction
        {
            current
                .transfer_ids
                .extend(ids.iter().map(encode_transfer_id));
        }
    }

    fn publish_file_progress(&self, snap: ClipboardSyncSnapshot) {
        Self::update_file_progress(&self.state, snap);
    }

    fn update_file_progress(state: &AppState, mut snap: ClipboardSyncSnapshot) {
        // A mount ACK may have landed since reconciliation released the
        // coordinator lock. Compare and publish under only the state lock.
        let mut state = state.lock();
        let current = &mut state.session.clipboard_sync;
        if current.phase == "syncing"
            && current.kind == "files"
            && current.direction == snap.direction
            && current.batch_id == snap.batch_id
        {
            snap.transfer_ids = std::mem::take(&mut current.transfer_ids);
            *current = snap;
        }
    }

    fn set_snapshot(&self, mut snap: ClipboardSyncSnapshot) {
        self.state.update(|s| {
            let current = &mut s.session.clipboard_sync;
            if matches!(snap.phase.as_str(), "ready" | "error")
                && snap.kind == "files"
                && current.kind == "files"
                && current.batch_id == snap.batch_id
                && current.direction == snap.direction
            {
                snap.transfer_ids = std::mem::take(&mut current.transfer_ids);
            }
            *current = snap;
        });
    }
}

fn direction_str(dir: RichClipboardDirection) -> &'static str {
    match dir {
        RichClipboardDirection::RemoteToLocal => "remote_to_local",
        RichClipboardDirection::LocalToRemote => "local_to_remote",
    }
}

/// Commands routed from `controller_host.rs` to [`ControllerClipboardHost`].
#[derive(Debug, Clone, Copy)]
pub enum ClipboardHostCmd {
    SetEnabled(bool),
    ConfirmSync,
    CancelSync,
    Dismiss,
    PullResumable,
}

/// Controller-side session clipboard lifecycle wrapper used by `controller_host.rs`.
pub struct ControllerClipboardHost {
    state: Arc<AppState>,
    coordinator: Arc<ControllerClipboardCoordinator>,
    enabled_tx: Option<watch::Sender<bool>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl ControllerClipboardHost {
    pub fn new(state: Arc<AppState>) -> Self {
        let coordinator = ControllerClipboardCoordinator::new(Arc::clone(&state));
        Self {
            state,
            coordinator,
            enabled_tx: None,
            tasks: Vec::new(),
        }
    }

    pub fn coordinator(&self) -> &Arc<ControllerClipboardCoordinator> {
        &self.coordinator
    }

    pub async fn handle_cmd(
        &self,
        cmd: ClipboardHostCmd,
        session: Option<&Arc<ControllerSession>>,
    ) {
        match cmd {
            ClipboardHostCmd::SetEnabled(enabled) => {
                if let Some(sess) = session {
                    self.set_enabled(sess, enabled).await;
                }
            }
            ClipboardHostCmd::ConfirmSync => self.coordinator.confirm_sync(),
            ClipboardHostCmd::CancelSync => self.coordinator.cancel_sync(),
            ClipboardHostCmd::Dismiss => self.coordinator.dismiss(),
            ClipboardHostCmd::PullResumable => {
                if let Err(err) = self.coordinator.pull_resumable() {
                    tracing::debug!(error = %err, "clipboard_pull_resumable 跳过");
                }
            }
        }
    }

    #[cfg(windows)]
    pub async fn start_windows_session(&mut self, session: &Arc<ControllerSession>, enabled: bool) {
        self.teardown_session();
        if session.permission() != permission::CONTROL {
            return;
        }
        let (cb_tx, cb_rx) = watch::channel(enabled);
        let (out_tx, out_rx) = mpsc::channel(CLIPBOARD_CHANNEL_CAP);
        let (wire_in_tx, wire_in_rx) = mpsc::channel(CLIPBOARD_CHANNEL_CAP);
        let (in_tx, in_rx) = mpsc::channel(CLIPBOARD_CHANNEL_CAP);
        let (lw_tx, lw_rx) = mpsc::channel(LOCAL_WRITE_CAP);
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();

        self.coordinator.set_local_write_sender(Some(lw_tx.clone()));
        let takeover_coord = Arc::clone(&self.coordinator);
        let (vhost, vhost_pump) =
            crate::clipboard_stream_host::VirtualClipboardHost::new_controller(
                Arc::clone(&self.state),
                out_tx.clone(),
                Some(lw_tx),
                cb_rx.clone(),
                crate::clipboard_stream_host::OleClipboardMounter::new(),
                Some(Arc::new(move || takeover_coord.reset_legacy_for_virtual())),
            );
        let vultra_sess = Arc::clone(session);
        vhost.set_peer_ultra_fn(Arc::new(move || {
            vultra_sess.peer_features().has(FEATURE_ULTRA_FILE_TRANSFER)
        }));
        let vpeer_sess = Arc::clone(session);
        self.coordinator.attach_virtual_host(
            Arc::clone(&vhost),
            Arc::new(move || vpeer_sess.peer_features().has(FEATURE_VIRTUAL_CLIPBOARD)),
        );
        self.tasks.push(vhost_pump);
        self.tasks.push(tokio::spawn(
            crate::clipboard_stream_host::route_incoming_clipboard(wire_in_rx, in_tx, vhost),
        ));

        let _ = session
            .send_control(ControlMessage::SetClipboardSync { enabled })
            .await;

        let peer_sess = Arc::clone(session);
        self.tasks.push(tokio::spawn(run_rich_clipboard_sync(
            Box::new(WinClipboard::new()),
            RichClipboardEndpoints {
                outgoing: out_tx,
                incoming: in_rx,
                enabled: cb_rx,
                local_writes: Some(lw_rx),
                events: Some(ev_tx),
            },
            move || peer_sess.peer_features().has(FEATURE_RICH_CLIPBOARD),
        )));
        self.tasks.push(tokio::spawn(send_controller_clipboard(
            out_rx,
            Arc::clone(session),
        )));
        self.tasks.push(tokio::spawn(receive_controller_clipboard(
            Arc::clone(session),
            wire_in_tx,
        )));

        let coord = Arc::clone(&self.coordinator);
        self.tasks.push(tokio::spawn(async move {
            while let Some(ev) = ev_rx.recv().await {
                coord.handle_clipboard_event(ev);
            }
        }));
        self.enabled_tx = Some(cb_tx);
    }

    pub async fn set_enabled(&self, session: &Arc<ControllerSession>, enabled: bool) {
        if session.permission() != permission::CONTROL {
            return;
        }
        let _ = session
            .send_control(ControlMessage::SetClipboardSync { enabled })
            .await;
        if let Some(tx) = &self.enabled_tx {
            let _ = tx.send(enabled);
        }
        if !enabled {
            self.coordinator.cancel_sync();
        }
        self.state.update(|s| s.session.clipboard_on = enabled);
    }

    pub fn teardown_session(&mut self) {
        self.enabled_tx = None;
        for task in self.tasks.drain(..) {
            task.abort();
        }
        self.coordinator.detach_and_reset();
    }
}

impl Drop for ControllerClipboardHost {
    fn drop(&mut self) {
        self.teardown_session();
    }
}

#[cfg(test)]
#[path = "clipboard_host_tests.rs"]
pub(crate) mod tests;
