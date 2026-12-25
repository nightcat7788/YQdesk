//! Rich clipboard & file-staging coordinator (`yq-ffi`):
//! - Bridges `yq_core::clipboard::run_rich_clipboard_sync` with `FileEngine`
//!   for 50 MiB smart triage (`confirm` vs automatic `syncing`), drag-and-drop
//!   `file_send(mountClipboard: true)`, real-time batch progress aggregation,
//!   cancellation, and race-free zero-echo `CF_HDROP` mounting on both ends.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::{mpsc, oneshot, watch};
use yq_core::clipboard::{
    ClipboardLocalWrite, RichClipboardDirection, RichClipboardEndpoints, RichClipboardEvent,
    collect_regular_file_items, receive_controller_clipboard, run_rich_clipboard_sync,
    send_controlled_clipboard, send_controller_clipboard,
};
use yq_core::file::{Direction, FileEngine, FileTransport, TransferState, TransferView};
use yq_core::protocol::{
    CLIPBOARD_FILES_MAX_ITEMS, CLIPBOARD_MAX_LEN, ClipboardFileItem, ClipboardMessage,
    ControlMessage, FEATURE_FILE_TRANSFER, FEATURE_RICH_CLIPBOARD, TransferId, encode_clipboard,
    permission,
};
use yq_core::transport::controlled::ControlledSession;
use yq_core::transport::controller::ControllerSession;

#[cfg(windows)]
use yq_platform_windows::clipboard::WinClipboard;

use crate::state::{AppState, ClipboardSyncSnapshot};

/// Files up to `50 MiB` (`52_428_800` B) sync automatically; larger batches
/// wait in `phase = "confirm"` until the user confirms.
pub const CLIPBOARD_AUTO_SYNC_MAX_BYTES: u64 = 50 * 1024 * 1024;

/// Error message displayed when the user copies only folders (`CF_HDROP` with
/// zero regular files).
pub const CLIPBOARD_DIR_ONLY_ERROR: &str = "暂不支持直接复制文件夹，请选择文件";

const CLIPBOARD_CHANNEL_CAP: usize = 64;
const LOCAL_WRITE_CAP: usize = 16;
const MAX_REMEMBERED_INBOUND: usize = 512;
const MOUNT_ACK_FALLBACK: Duration = Duration::from_millis(1500);

/// Formats a byte size into a concise human-readable label (`KB` / `MB` / `GB`).
pub fn format_byte_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.2} GB", b / GB)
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
        file_count,
        done_count,
        total_bytes,
        transferred_bytes,
        message: msg.into(),
        primary_path: String::new(),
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
struct LocalRegularFile {
    path: PathBuf,
    size: u64,
}

#[derive(Clone, Debug)]
struct RemotePullSlot {
    remote_path: String,
    name: String,
    size: u64,
    transfer_id: Option<TransferId>,
}

enum CoordinatorPhase {
    Idle,
    ConfirmRemoteToLocal {
        batch_id: u64,
        files: Vec<ClipboardFileItem>,
        total_bytes: u64,
    },
    ConfirmLocalToRemote {
        batch_id: u64,
        files: Vec<LocalRegularFile>,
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
    Terminal,
}

struct CoordinatorInner {
    phase: CoordinatorPhase,
    transport: Option<Arc<dyn FileTransport>>,
    engine: Option<Arc<FileEngine>>,
    peer_rich_fn: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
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
    inner: Mutex<CoordinatorInner>,
}

impl ControllerClipboardCoordinator {
    pub fn new(state: Arc<AppState>) -> Arc<Self> {
        Arc::new(Self {
            state,
            next_batch_id: AtomicU64::new(1),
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

    pub fn detach_and_reset(&self) {
        self.abort_active_transfers();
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
        self.abort_active_transfers();
        self.lock().phase = CoordinatorPhase::Idle;
        self.set_snapshot(ClipboardSyncSnapshot::default());
    }

    pub fn dismiss(&self) {
        let should_clear = {
            let mut guard = self.lock();
            match guard.phase {
                CoordinatorPhase::Idle
                | CoordinatorPhase::ConfirmRemoteToLocal { .. }
                | CoordinatorPhase::ConfirmLocalToRemote { .. }
                | CoordinatorPhase::Terminal => {
                    guard.phase = CoordinatorPhase::Idle;
                    true
                }
                CoordinatorPhase::SyncingRemoteToLocal { .. }
                | CoordinatorPhase::SyncingLocalToRemote { .. } => false,
            }
        };
        if should_clear {
            self.set_snapshot(ClipboardSyncSnapshot::default());
        }
    }

    pub fn confirm_sync(self: &Arc<Self>) {
        enum Action {
            None,
            Remote(u64, Vec<ClipboardFileItem>, u64),
            Local(u64, Vec<LocalRegularFile>, u64),
        }
        let action = {
            let mut guard = self.lock();
            match std::mem::replace(&mut guard.phase, CoordinatorPhase::Idle) {
                CoordinatorPhase::ConfirmRemoteToLocal {
                    batch_id,
                    files,
                    total_bytes,
                } => Action::Remote(batch_id, files, total_bytes),
                CoordinatorPhase::ConfirmLocalToRemote {
                    batch_id,
                    files,
                    total_bytes,
                } => Action::Local(batch_id, files, total_bytes),
                other => {
                    guard.phase = other;
                    Action::None
                }
            }
        };
        match action {
            Action::Remote(bid, files, total) => self.begin_remote_to_local_sync(bid, files, total),
            Action::Local(bid, files, total) => self.begin_local_to_remote_sync(bid, files, total),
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
        let mut regular_files = Vec::new();
        let mut saw_dir = false;
        let mut seen = Vec::new();
        for pb in paths {
            if pb.as_os_str().is_empty() {
                continue;
            }
            match std::fs::metadata(&pb) {
                Ok(md) if md.is_dir() => saw_dir = true,
                Ok(md) if md.is_file() => {
                    if !seen.contains(&pb) && regular_files.len() < CLIPBOARD_FILES_MAX_ITEMS {
                        seen.push(pb.clone());
                        regular_files.push(LocalRegularFile {
                            path: pb,
                            size: md.len(),
                        });
                    }
                }
                _ => {}
            }
        }

        if regular_files.is_empty() {
            if saw_dir {
                self.report_local_dir_only_error();
            }
            return;
        }

        self.abort_active_transfers();
        let batch_id = self.alloc_batch_id();
        let total_bytes = regular_files
            .iter()
            .fold(0u64, |acc, f| acc.saturating_add(f.size));
        let count = regular_files.len() as u32;

        if !bypass_confirm && total_bytes > CLIPBOARD_AUTO_SYNC_MAX_BYTES {
            self.lock().phase = CoordinatorPhase::ConfirmLocalToRemote {
                batch_id,
                files: regular_files,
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
            self.begin_local_to_remote_sync(batch_id, regular_files, total_bytes);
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
        mut files: Vec<ClipboardFileItem>,
    ) {
        self.abort_active_transfers();
        let batch_id = self.alloc_batch_id_at_least(remote_batch_id);
        if files.is_empty() {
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
        if files.len() > CLIPBOARD_FILES_MAX_ITEMS {
            files.truncate(CLIPBOARD_FILES_MAX_ITEMS);
        }
        let total_bytes = files.iter().fold(0u64, |acc, f| acc.saturating_add(f.size));
        let count = files.len() as u32;

        if total_bytes > CLIPBOARD_AUTO_SYNC_MAX_BYTES {
            self.lock().phase = CoordinatorPhase::ConfirmRemoteToLocal {
                batch_id,
                files,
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
            self.begin_remote_to_local_sync(batch_id, files, total_bytes);
        }
    }

    pub fn on_remote_files_mounted(&self, batch_id: u64, ok: bool, message: String) {
        let matched = {
            let mut guard = self.lock();
            match &guard.phase {
                CoordinatorPhase::SyncingLocalToRemote {
                    batch_id: active_id,
                    file_count,
                    total_bytes,
                    ..
                } if *active_id == batch_id => {
                    let pair = (*file_count, *total_bytes);
                    guard.phase = CoordinatorPhase::Terminal;
                    Some(pair)
                }
                _ => None,
            }
        };
        let Some((count, total)) = matched else {
            return;
        };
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
                        if let Some(slot) = slots
                            .iter_mut()
                            .find(|s| s.transfer_id.is_none() && s.name == v.name)
                        {
                            slot.transfer_id = Some(v.id);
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
                        if since.elapsed() >= MOUNT_ACK_FALLBACK {
                            inner.phase = CoordinatorPhase::Terminal;
                            PostAction::Snapshot(files_snap(
                                "ready",
                                "local_to_remote",
                                bid,
                                (count, count),
                                (total, total),
                                format!(
                                    "已同步 {count} 个文件到远端剪贴板，可在远端直接 Ctrl+V 粘贴"
                                ),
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
                _ => PostAction::None,
            }
        };

        for tid in immediate_cancels {
            engine.cancel(tid);
        }

        match post_action {
            PostAction::None => {}
            PostAction::Snapshot(snap) => self.set_snapshot(snap),
            PostAction::CancelAndError(cids, snap) => {
                for tid in cids {
                    engine.cancel(tid);
                }
                self.set_snapshot(snap);
            }
            PostAction::PullNext(rpath, bid, snap) => {
                self.set_snapshot(snap);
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
                    state.update(|s| s.session.clipboard_sync = snap);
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
        )
    }

    fn begin_remote_to_local_sync(
        self: &Arc<Self>,
        batch_id: u64,
        files: Vec<ClipboardFileItem>,
        total_bytes: u64,
    ) {
        let count = files.len() as u32;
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
        let first_remote = files[0].path.clone();
        let slots = files
            .into_iter()
            .map(|f| RemotePullSlot {
                remote_path: f.path,
                name: f.name,
                size: f.size,
                transfer_id: None,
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
        files: Vec<LocalRegularFile>,
        total_bytes: u64,
    ) {
        let count = files.len() as u32;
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
            offered_ids: Vec::with_capacity(files.len()),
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
            for item in files {
                if !coord.is_active_local_batch(batch_id) {
                    return;
                }
                match engine.offer(item.path).await {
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

    fn set_snapshot(&self, snap: ClipboardSyncSnapshot) {
        self.state.update(|s| s.session.clipboard_sync = snap);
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
        }
    }

    #[cfg(windows)]
    pub async fn start_windows_session(&mut self, session: &Arc<ControllerSession>) {
        self.teardown_session();
        if session.permission() != permission::CONTROL {
            return;
        }
        let (cb_tx, cb_rx) = watch::channel(true);
        let (out_tx, out_rx) = mpsc::channel(CLIPBOARD_CHANNEL_CAP);
        let (in_tx, in_rx) = mpsc::channel(CLIPBOARD_CHANNEL_CAP);
        let (lw_tx, lw_rx) = mpsc::channel(LOCAL_WRITE_CAP);
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();

        self.coordinator.set_local_write_sender(Some(lw_tx));
        let _ = session
            .send_control(ControlMessage::SetClipboardSync { enabled: true })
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
            move || {
                let pf = peer_sess.peer_features();
                pf.has(FEATURE_RICH_CLIPBOARD) && pf.has(FEATURE_FILE_TRANSFER)
            },
        )));
        self.tasks.push(tokio::spawn(send_controller_clipboard(
            out_rx,
            Arc::clone(session),
        )));
        self.tasks.push(tokio::spawn(receive_controller_clipboard(
            Arc::clone(session),
            in_tx,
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

// ===========================================================================
// Controlled-side file staging & rich clipboard wiring
// ===========================================================================

#[derive(Debug, PartialEq, Eq)]
pub enum StageOutcome {
    Pending,
    Ready { batch_id: u64, paths: Vec<PathBuf> },
    Failed { batch_id: u64, error: String },
}

struct StagedBatch {
    batch_id: u64,
    transfer_ids: Vec<TransferId>,
}

/// Pure, race-free tracker correlating inbound `FileEngine` completions with
/// `ControlMessage::ClipboardStageFiles` regardless of arrival order.
#[derive(Default)]
pub struct ControlledStageTracker {
    done_order: VecDeque<TransferId>,
    done_paths: HashMap<TransferId, PathBuf>,
    failed_errors: HashMap<TransferId, String>,
    staged: Option<StagedBatch>,
}

impl ControlledStageTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_view(&mut self, view: &TransferView) -> StageOutcome {
        self.ingest_view(view);
        self.evaluate()
    }

    fn ingest_view(&mut self, view: &TransferView) {
        if view.dir != Direction::Recv {
            return;
        }
        match view.state {
            TransferState::Done => {
                if let Some(lp) = &view.local_path
                    && !self.done_paths.contains_key(&view.id)
                {
                    if self.done_order.len() >= MAX_REMEMBERED_INBOUND
                        && let Some(old) = self.done_order.pop_front()
                    {
                        self.done_paths.remove(&old);
                    }
                    self.done_order.push_back(view.id);
                    self.done_paths.insert(view.id, PathBuf::from(lp));
                }
            }
            TransferState::Failed => {
                self.failed_errors
                    .entry(view.id)
                    .or_insert_with(|| view.error.clone().unwrap_or_else(|| "文件接收失败".into()));
            }
            _ => {}
        }
    }

    pub fn stage_batch(
        &mut self,
        batch_id: u64,
        transfer_ids: Vec<TransferId>,
        current_views: &[TransferView],
    ) -> StageOutcome {
        if transfer_ids.is_empty() || transfer_ids.len() > CLIPBOARD_FILES_MAX_ITEMS {
            return StageOutcome::Failed {
                batch_id,
                error: "无效的剪贴板文件批次".to_owned(),
            };
        }
        for v in current_views {
            self.ingest_view(v);
        }
        self.staged = Some(StagedBatch {
            batch_id,
            transfer_ids,
        });
        self.evaluate()
    }

    fn evaluate(&mut self) -> StageOutcome {
        let Some(staged) = &self.staged else {
            return StageOutcome::Pending;
        };
        for tid in &staged.transfer_ids {
            if let Some(err) = self.failed_errors.get(tid) {
                let batch_id = staged.batch_id;
                let error = err.clone();
                self.staged = None;
                return StageOutcome::Failed { batch_id, error };
            }
        }
        if staged
            .transfer_ids
            .iter()
            .all(|tid| self.done_paths.contains_key(tid))
        {
            let batch_id = staged.batch_id;
            let paths = staged
                .transfer_ids
                .iter()
                .filter_map(|tid| self.done_paths.get(tid).cloned())
                .collect();
            self.staged = None;
            StageOutcome::Ready { batch_id, paths }
        } else {
            StageOutcome::Pending
        }
    }
}

pub struct ControlledClipboardStageCoordinator {
    transport: Arc<dyn FileTransport>,
    local_write_tx: mpsc::Sender<ClipboardLocalWrite>,
    tracker: Mutex<ControlledStageTracker>,
}

impl ControlledClipboardStageCoordinator {
    pub fn new(
        transport: Arc<dyn FileTransport>,
        local_write_tx: mpsc::Sender<ClipboardLocalWrite>,
    ) -> Arc<Self> {
        Arc::new(Self {
            transport,
            local_write_tx,
            tracker: Mutex::new(ControlledStageTracker::new()),
        })
    }

    pub async fn on_transfer_update(&self, view: &TransferView) {
        let outcome = self
            .tracker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .record_view(view);
        self.apply_outcome(outcome).await;
    }

    pub async fn on_stage_files(
        &self,
        batch_id: u64,
        transfer_ids: Vec<TransferId>,
        engine: &FileEngine,
    ) {
        let views = engine.snapshot();
        let outcome = self
            .tracker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stage_batch(batch_id, transfer_ids, &views);
        self.apply_outcome(outcome).await;
    }

    async fn apply_outcome(&self, outcome: StageOutcome) {
        let (batch_id, ok, message) = match outcome {
            StageOutcome::Pending => return,
            StageOutcome::Ready { batch_id, paths } => {
                match mount_files_via_loop(&self.local_write_tx, paths).await {
                    Ok(()) => (batch_id, true, String::new()),
                    Err(err) => (batch_id, false, err),
                }
            }
            StageOutcome::Failed { batch_id, error } => (batch_id, false, error),
        };
        let _ = self
            .transport
            .send_control(ControlMessage::ClipboardFilesMounted {
                batch_id,
                ok,
                message,
            })
            .await;
    }
}

async fn mount_files_via_loop(
    tx: &mpsc::Sender<ClipboardLocalWrite>,
    paths: Vec<PathBuf>,
) -> Result<(), String> {
    let (ack_tx, ack_rx) = oneshot::channel();
    tx.send(ClipboardLocalWrite::Files {
        paths,
        reply: Some(ack_tx),
    })
    .await
    .map_err(|_| "剪贴板同步通道已关闭".to_owned())?;
    ack_rx
        .await
        .unwrap_or_else(|_| Err("剪贴板同步通道已关闭".to_owned()))
}

async fn pump_controlled_local_files(
    mut ev_rx: mpsc::UnboundedReceiver<RichClipboardEvent>,
    out_tx: mpsc::Sender<ClipboardMessage>,
) {
    while let Some(ev) = ev_rx.recv().await {
        if let RichClipboardEvent::LocalFilesCopied { batch_id, paths } = ev {
            let (files, saw_dir) = collect_regular_file_items(&paths);
            if files.is_empty() && !saw_dir {
                continue;
            }
            let msg = ClipboardMessage::Files { batch_id, files };
            if let Ok(frame) = encode_clipboard(&msg)
                && frame.len() <= CLIPBOARD_MAX_LEN + 4
                && out_tx.send(msg).await.is_err()
            {
                break;
            }
        }
    }
}

#[cfg(windows)]
pub fn spawn_controlled_rich_clipboard_windows(
    session: Arc<ControlledSession>,
    mut control: tokio::sync::broadcast::Receiver<ControlMessage>,
) -> (
    mpsc::Sender<ClipboardMessage>,
    Arc<ControlledClipboardStageCoordinator>,
) {
    let (sync_tx, sync_rx) = watch::channel(false);
    let (out_tx, out_rx) = mpsc::channel(CLIPBOARD_CHANNEL_CAP);
    let (in_tx, in_rx) = mpsc::channel(CLIPBOARD_CHANNEL_CAP);
    let (lw_tx, lw_rx) = mpsc::channel(LOCAL_WRITE_CAP);
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();

    let out_tx_files = out_tx.clone();
    let peer_session = Arc::clone(&session);
    tokio::spawn(run_rich_clipboard_sync(
        Box::new(WinClipboard::new()),
        RichClipboardEndpoints {
            outgoing: out_tx,
            incoming: in_rx,
            enabled: sync_rx,
            local_writes: Some(lw_rx),
            events: Some(ev_tx),
        },
        move || peer_session.peer_features().has(FEATURE_RICH_CLIPBOARD),
    ));
    tokio::spawn(send_controlled_clipboard(out_rx, Arc::clone(&session)));
    tokio::spawn(pump_controlled_local_files(ev_rx, out_tx_files));

    tokio::spawn(async move {
        loop {
            match control.recv().await {
                Ok(ControlMessage::SetClipboardSync { enabled }) => {
                    let _ = sync_tx.send(enabled);
                }
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    let stage_coord = ControlledClipboardStageCoordinator::new(
        Arc::new(Arc::clone(&session)) as Arc<dyn FileTransport>,
        lw_tx,
    );
    (in_tx, stage_coord)
}

#[cfg(test)]
mod tests {
    use super::*;
    use yq_core::clipboard::run_rich_clipboard_sync_with;
    use yq_core::file::{FileEngineConfig, FileEvent};
    use yq_core::testutil::{FakeClipboard, connected_pair_with_permission};

    struct LoopbackHarness {
        state: Arc<AppState>,
        coord: Arc<ControllerClipboardCoordinator>,
        controller_clip: Arc<FakeClipboard>,
        controlled_clip: Arc<FakeClipboard>,
        _controller_engine: Arc<FileEngine>,
        _tasks: Vec<tokio::task::JoinHandle<()>>,
    }

    fn spawn_fake_clip_node(
        tasks: &mut Vec<tokio::task::JoinHandle<()>>,
    ) -> (
        Arc<FakeClipboard>,
        mpsc::Sender<ClipboardMessage>,
        mpsc::Receiver<ClipboardMessage>,
        mpsc::Sender<ClipboardMessage>,
        mpsc::Sender<ClipboardLocalWrite>,
        mpsc::UnboundedReceiver<RichClipboardEvent>,
    ) {
        let clip = Arc::new(FakeClipboard::new(None));
        let (en_tx, en_rx) = watch::channel(true);
        std::mem::forget(en_tx);
        let (out_tx, out_rx) = mpsc::channel(64);
        let (in_tx, in_rx) = mpsc::channel(64);
        let (lw_tx, lw_rx) = mpsc::channel(16);
        let (ev_tx, ev_rx) = mpsc::unbounded_channel();
        let out_clone = out_tx.clone();
        tasks.push(tokio::spawn(run_rich_clipboard_sync_with(
            Box::new(Arc::clone(&clip)),
            RichClipboardEndpoints {
                outgoing: out_tx,
                incoming: in_rx,
                enabled: en_rx,
                local_writes: Some(lw_rx),
                events: Some(ev_tx),
            },
            || true,
            Duration::from_millis(15),
        )));
        (clip, out_clone, out_rx, in_tx, lw_tx, ev_rx)
    }

    fn make_engine(
        transport: Arc<dyn FileTransport>,
        peer: yq_core::protocol::PeerFeatures,
        dir: PathBuf,
    ) -> (Arc<FileEngine>, mpsc::Receiver<FileEvent>) {
        let (tx, rx) = mpsc::channel(64);
        let cfg = FileEngineConfig {
            receive_dir: dir.clone(),
            browse_root: dir,
            granted_control: true,
        };
        (FileEngine::new(transport, peer, cfg, tx).unwrap(), rx)
    }

    async fn build_loopback_harness(
        ctrl_recv_dir: PathBuf,
        rem_recv_dir: PathBuf,
    ) -> LoopbackHarness {
        let (controlled_sess, controller_sess) =
            connected_pair_with_permission(permission::CONTROL).await;

        let deadline = Instant::now() + Duration::from_secs(3);
        while !controller_sess.peer_features().has(FEATURE_RICH_CLIPBOARD)
            || !controlled_sess.peer_features().has(FEATURE_RICH_CLIPBOARD)
        {
            assert!(Instant::now() < deadline, "features negotiation timed out");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let state = Arc::new(AppState::default());
        state.update(|s| {
            s.session.phase = "connected".to_owned();
            s.session.clipboard_on = true;
        });

        let coord = ControllerClipboardCoordinator::new(Arc::clone(&state));
        let mut tasks = Vec::new();
        let ctrl_tp = Arc::new(Arc::clone(&controller_sess)) as Arc<dyn FileTransport>;
        let (controller_engine, mut ctrl_fe_rx) = make_engine(
            Arc::clone(&ctrl_tp),
            controller_sess.peer_features(),
            ctrl_recv_dir,
        );

        let peer_sess_chk = Arc::clone(&controller_sess);
        coord.attach_transport_and_engine(
            ctrl_tp,
            Arc::clone(&controller_engine),
            Arc::new(move || peer_sess_chk.peer_features().has(FEATURE_RICH_CLIPBOARD)),
        );

        let (eng_c1, coord_c1) = (Arc::clone(&controller_engine), Arc::clone(&coord));
        let mut ctrl_sub = controller_sess.subscribe_control();
        tasks.push(tokio::spawn(async move {
            while let Ok(msg) = ctrl_sub.recv().await {
                if let ControlMessage::ClipboardFilesMounted {
                    batch_id,
                    ok,
                    message,
                } = &msg
                {
                    coord_c1.on_remote_files_mounted(*batch_id, *ok, message.clone());
                }
                eng_c1.on_control(&msg);
            }
        }));

        let (eng_c2, sess_c2) = (Arc::clone(&controller_engine), Arc::clone(&controller_sess));
        tasks.push(tokio::spawn(async move {
            while let Some(recv) = sess_c2.next_file_stream().await {
                eng_c2.on_stream(recv);
            }
        }));

        let (eng_c3, coord_c3) = (Arc::clone(&controller_engine), Arc::clone(&coord));
        tasks.push(tokio::spawn(async move {
            while let Some(ev) = ctrl_fe_rx.recv().await {
                if let FileEvent::OpResult { error, .. } = &ev
                    && !error.is_empty()
                {
                    coord_c3.on_pull_op_error(error, &eng_c3);
                }
                coord_c3.reconcile_with_engine(&eng_c3);
            }
        }));

        let (controller_clip, _, ctrl_out_rx, ctrl_in_tx, ctrl_lw_tx, mut ctrl_ev_rx) =
            spawn_fake_clip_node(&mut tasks);
        coord.set_local_write_sender(Some(ctrl_lw_tx));
        tasks.push(tokio::spawn(send_controller_clipboard(
            ctrl_out_rx,
            Arc::clone(&controller_sess),
        )));
        tasks.push(tokio::spawn(receive_controller_clipboard(
            Arc::clone(&controller_sess),
            ctrl_in_tx,
        )));
        let coord_ev = Arc::clone(&coord);
        tasks.push(tokio::spawn(async move {
            while let Some(ev) = ctrl_ev_rx.recv().await {
                coord_ev.handle_clipboard_event(ev);
            }
        }));

        let (controlled_clip, rem_out_files, rem_out_rx, rem_in_tx, rem_lw_tx, rem_ev_rx) =
            spawn_fake_clip_node(&mut tasks);
        tasks.push(tokio::spawn(send_controlled_clipboard(
            rem_out_rx,
            Arc::clone(&controlled_sess),
        )));
        tasks.push(tokio::spawn(pump_controlled_local_files(
            rem_ev_rx,
            rem_out_files,
        )));

        let rem_tp = Arc::new(Arc::clone(&controlled_sess)) as Arc<dyn FileTransport>;
        let stage_coord = ControlledClipboardStageCoordinator::new(Arc::clone(&rem_tp), rem_lw_tx);
        let (controlled_engine, mut rem_fe_rx) =
            make_engine(rem_tp, controlled_sess.peer_features(), rem_recv_dir);

        let sc_ev = Arc::clone(&stage_coord);
        tasks.push(tokio::spawn(async move {
            while let Some(ev) = rem_fe_rx.recv().await {
                if let FileEvent::Update(view) = ev {
                    sc_ev.on_transfer_update(&view).await;
                }
            }
        }));

        let (eng_r1, sc_r1) = (Arc::clone(&controlled_engine), Arc::clone(&stage_coord));
        let mut rem_sub = controlled_sess.subscribe_control();
        tasks.push(tokio::spawn(async move {
            while let Ok(msg) = rem_sub.recv().await {
                eng_r1.on_control(&msg);
                if let ControlMessage::ClipboardStageFiles {
                    batch_id,
                    transfer_ids,
                } = msg
                {
                    sc_r1.on_stage_files(batch_id, transfer_ids, &eng_r1).await;
                }
            }
        }));

        let (eng_r2, sess_r2) = (Arc::clone(&controlled_engine), Arc::clone(&controlled_sess));
        tasks.push(tokio::spawn(async move {
            while let Ok(Some(inc)) = sess_r2.next_incoming().await {
                match inc {
                    yq_core::transport::Incoming::Clipboard(recv) => {
                        tokio::spawn(yq_core::clipboard::read_clipboard_stream(
                            recv,
                            rem_in_tx.clone(),
                        ));
                    }
                    yq_core::transport::Incoming::File(recv) => eng_r2.on_stream(recv),
                    _ => {}
                }
            }
        }));

        tokio::task::yield_now().await;
        LoopbackHarness {
            state,
            coord,
            controller_clip,
            controlled_clip,
            _controller_engine: controller_engine,
            _tasks: tasks,
        }
    }

    async fn wait_phase(state: &AppState, expected: &str) -> ClipboardSyncSnapshot {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let snap = state.snapshot().session.clipboard_sync;
            if snap.phase == expected {
                return snap;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for clipboardSync.phase == {expected:?}, got {snap:?}"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }

    #[test]
    fn stage_tracker_handles_out_of_order_stage_and_completion() {
        let mut tracker = ControlledStageTracker::new();
        let (t1, t2): (TransferId, TransferId) = ([1; 16], [2; 16]);
        let mk_view = |id, name: &str, path: &str, seq| TransferView {
            id,
            name: name.into(),
            dir: Direction::Recv,
            size: 10,
            done: 10,
            state: TransferState::Done,
            error: None,
            local_path: Some(path.into()),
            queue_seq: seq,
        };
        let v1 = mk_view(t1, "a.txt", r"C:\Recv\a.txt", 0);
        let v2 = mk_view(t2, "b.txt", r"C:\Recv\b.txt", 1);

        assert_eq!(tracker.record_view(&v1), StageOutcome::Pending);
        assert_eq!(
            tracker.stage_batch(9, vec![t1, t2], std::slice::from_ref(&v1)),
            StageOutcome::Pending
        );
        assert_eq!(
            tracker.record_view(&v2),
            StageOutcome::Ready {
                batch_id: 9,
                paths: vec![
                    PathBuf::from(r"C:\Recv\a.txt"),
                    PathBuf::from(r"C:\Recv\b.txt")
                ],
            }
        );
    }

    fn setup_dirs(root: &std::path::Path) -> (PathBuf, PathBuf, PathBuf) {
        let (a, b, c) = (
            root.join("ctrl_recv"),
            root.join("rem_recv"),
            root.join("src"),
        );
        for d in [&a, &b, &c] {
            std::fs::create_dir_all(d).unwrap();
        }
        (a, b, c)
    }

    #[tokio::test]
    async fn small_remote_files_auto_pull_and_mount_local_clipboard_without_echo() {
        let tmp = tempfile::tempdir().unwrap();
        let (ctrl_recv, rem_recv, rem_src) = setup_dirs(tmp.path());
        let (f1, f2) = (rem_src.join("alpha.txt"), rem_src.join("beta.bin"));
        std::fs::write(&f1, b"hello rich clipboard").unwrap();
        std::fs::write(&f2, vec![0x5Au8; 4096]).unwrap();

        let h = build_loopback_harness(ctrl_recv, rem_recv).await;
        h.controlled_clip.user_copies_files(vec![f1, f2]);

        let ready = wait_phase(&h.state, "ready").await;
        assert_eq!(ready.direction, "remote_to_local");
        assert_eq!(ready.kind, "files");
        assert_eq!((ready.file_count, ready.done_count), (2, 2));
        assert_eq!(ready.total_bytes, 20 + 4096);
        assert!(PathBuf::from(&ready.primary_path).is_file());

        let mounted = h.controller_clip.files().expect("controller files mounted");
        assert_eq!(mounted.len(), 2);
        assert_eq!(std::fs::read(&mounted[0]).unwrap(), b"hello rich clipboard");

        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            (h.controller_clip.set_count(), h.controlled_clip.set_count()),
            (1, 0)
        );
        h.coord.dismiss();
        assert_eq!(h.state.snapshot().session.clipboard_sync.phase, "idle");
    }

    #[tokio::test]
    async fn over_50mb_remote_batch_waits_in_confirm_and_supports_cancel_or_dismiss() {
        let state = Arc::new(AppState::default());
        let coord = ControllerClipboardCoordinator::new(Arc::clone(&state));
        let item = ClipboardFileItem {
            path: r"C:\Big\archive.iso".into(),
            name: "archive.iso".into(),
            size: 60 * 1024 * 1024,
        };
        coord.on_remote_files_copied(12, vec![item]);
        let snap = state.snapshot().session.clipboard_sync;
        assert_eq!(
            (
                snap.phase.as_str(),
                snap.direction.as_str(),
                snap.file_count
            ),
            ("confirm", "remote_to_local", 1)
        );

        coord.cancel_sync();
        assert_eq!(state.snapshot().session.clipboard_sync.phase, "idle");

        coord.on_remote_files_copied(13, Vec::new());
        let err_snap = state.snapshot().session.clipboard_sync;
        assert_eq!(
            (err_snap.phase.as_str(), err_snap.message.as_str()),
            ("error", CLIPBOARD_DIR_ONLY_ERROR)
        );
        coord.dismiss();
        assert_eq!(state.snapshot().session.clipboard_sync.phase, "idle");
    }

    #[tokio::test]
    async fn drag_drop_mount_clipboard_pushes_and_mounts_on_controlled_without_echo() {
        let tmp = tempfile::tempdir().unwrap();
        let (ctrl_recv, rem_recv, ctrl_src) = setup_dirs(tmp.path());
        let local_file = ctrl_src.join("dragged_payload.dat");
        std::fs::write(&local_file, vec![0xABu8; 8192]).unwrap();

        let h = build_loopback_harness(ctrl_recv, rem_recv.clone()).await;
        h.coord.on_local_files_copied(vec![local_file], true);

        let ready = wait_phase(&h.state, "ready").await;
        assert_eq!(
            (
                ready.direction.as_str(),
                ready.kind.as_str(),
                ready.done_count
            ),
            ("local_to_remote", "files", 1)
        );
        assert_eq!(ready.total_bytes, 8192);

        let rem_mounted = h.controlled_clip.files().expect("controlled files mounted");
        assert_eq!(rem_mounted.len(), 1);
        assert!(rem_mounted[0].starts_with(&rem_recv));

        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            (h.controlled_clip.set_count(), h.controller_clip.set_count()),
            (1, 0)
        );
    }

    #[tokio::test]
    async fn over_50mb_confirm_then_confirm_sync_transfers_and_mounts_local_clipboard() {
        let tmp = tempfile::tempdir().unwrap();
        let (ctrl_recv, rem_recv, rem_src) = setup_dirs(tmp.path());
        let real_remote_file = rem_src.join("confirmed_bundle.bin");
        std::fs::write(&real_remote_file, b"confirmed payload bytes").unwrap();

        let h = build_loopback_harness(ctrl_recv, rem_recv).await;
        let item = ClipboardFileItem {
            path: real_remote_file.to_string_lossy().into_owned(),
            name: "confirmed_bundle.bin".into(),
            size: CLIPBOARD_AUTO_SYNC_MAX_BYTES + 1,
        };
        h.coord.on_remote_files_copied(77, vec![item]);
        assert_eq!(h.state.snapshot().session.clipboard_sync.phase, "confirm");

        h.coord.confirm_sync();
        let ready = wait_phase(&h.state, "ready").await;
        assert_eq!(ready.direction, "remote_to_local");
        assert_eq!(
            std::fs::read(&ready.primary_path).unwrap(),
            b"confirmed payload bytes"
        );
        assert_eq!(h.controller_clip.files().unwrap().len(), 1);
    }
}
