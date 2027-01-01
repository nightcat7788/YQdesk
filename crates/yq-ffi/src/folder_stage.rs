//! Folder staging, mixed file+folder clipboard scanning, and controlled-side
//! staged `CF_HDROP` mounting (`yq-ffi` Phase 2A).
//!
//! Extracted into its own module to keep `clipboard_host.rs` and
//! `controller_host.rs` well below the 1,980-line ceiling while isolating
//! folder bundle coordination and controlled-side staging state machines.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

#[cfg(windows)]
use tokio::sync::watch;
use tokio::sync::{mpsc, oneshot};
use yq_core::clipboard::{
    ClipboardLocalWrite, RichClipboardEvent, collect_clipboard_entries, collect_regular_file_items,
};
#[cfg(windows)]
use yq_core::clipboard::{
    RichClipboardEndpoints, run_rich_clipboard_sync, send_controlled_clipboard,
};
use yq_core::file::{
    Direction, FileEngine, FileError, FileTransport, TransferState, TransferView,
    bundle_file_name_for_name, is_real_directory, is_symlink_or_reparse, scan_directory_stats,
};
use yq_core::platform::{Clipboard, ClipboardContent, ClipboardImage, PlatformError};
use yq_core::protocol::{
    CLIPBOARD_FILES_MAX_ITEMS, CLIPBOARD_MAX_LEN, ClipboardFileItem, ClipboardFsEntry,
    ClipboardMessage, ControlMessage, TransferId, encode_clipboard,
};

use crate::service_ipc::{ServiceAgentContext, ensure_not_reparse_point};
#[cfg(windows)]
use yq_core::protocol::{
    FEATURE_FOLDER_TRANSFER, FEATURE_RICH_CLIPBOARD, FEATURE_ULTRA_FILE_TRANSFER,
    FEATURE_VIRTUAL_CLIPBOARD,
};
#[cfg(windows)]
use yq_core::transport::controlled::ControlledSession;

#[cfg(windows)]
use yq_platform_windows::clipboard::WinClipboard;

#[cfg(windows)]
const CLIPBOARD_CHANNEL_CAP: usize = 64;
#[cfg(windows)]
const LOCAL_WRITE_CAP: usize = 16;
const MAX_REMEMBERED_INBOUND: usize = 512;

/// One local regular file or directory selected for `Local -> Remote` clipboard
/// or drag-and-drop (`mountClipboard: true`) staging.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalClipboardItem {
    File {
        path: PathBuf,
        size: u64,
    },
    Directory {
        path: PathBuf,
        uncompressed_size: u64,
    },
}

impl LocalClipboardItem {
    pub fn size(&self) -> u64 {
        match self {
            Self::File { size, .. } => *size,
            Self::Directory {
                uncompressed_size, ..
            } => *uncompressed_size,
        }
    }
}

/// Result of scanning local `CF_HDROP` or dropped paths against the peer's
/// negotiated `FEATURE_FOLDER_TRANSFER` capability.
#[derive(Debug, Default)]
pub struct LocalScanOutcome {
    pub items: Vec<LocalClipboardItem>,
    pub saw_unsupported_dir: bool,
    pub hard_error: Option<String>,
}

/// Fast `O(min(paths.len(), 128))` check (using [`std::fs::symlink_metadata`])
/// for whether `paths` includes at least one real non-symlink directory.
pub fn paths_contain_real_directory(paths: &[PathBuf]) -> bool {
    paths
        .iter()
        .take(CLIPBOARD_FILES_MAX_ITEMS)
        .any(|p| !p.as_os_str().is_empty() && is_real_directory(p))
}

/// Scans `paths` into [`LocalClipboardItem`]s:
/// - Skips symlinks and Windows reparse points via [`std::fs::symlink_metadata`].
/// - When `folder_supported == false`, ignores directories and records
///   `saw_unsupported_dir = true` for legacy fallback notices.
/// - When `folder_supported == true`, recursively computes each directory's
///   uncompressed byte total via [`scan_directory_stats`] (`<= 10,000` entries,
///   `<= 16 GiB`) so the 50 MiB smart-triage threshold applies accurately.
pub fn scan_local_clipboard_items(paths: &[PathBuf], folder_supported: bool) -> LocalScanOutcome {
    let mut out = LocalScanOutcome::default();
    let mut seen = Vec::new();
    for pb in paths {
        if pb.as_os_str().is_empty() || seen.contains(pb) {
            continue;
        }
        if out.items.len() >= CLIPBOARD_FILES_MAX_ITEMS {
            break;
        }
        let Ok(md) = std::fs::symlink_metadata(pb) else {
            continue;
        };
        if is_symlink_or_reparse(&md) {
            continue;
        }
        if md.is_file() {
            seen.push(pb.clone());
            out.items.push(LocalClipboardItem::File {
                path: pb.clone(),
                size: md.len(),
            });
        } else if md.is_dir() {
            if !folder_supported {
                out.saw_unsupported_dir = true;
                continue;
            }
            let label = pb
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| pb.to_string_lossy().into_owned());
            match scan_directory_stats(pb) {
                Ok(stats) => {
                    seen.push(pb.clone());
                    out.items.push(LocalClipboardItem::Directory {
                        path: pb.clone(),
                        uncompressed_size: stats.total_bytes,
                    });
                }
                Err(err) => {
                    out.hard_error = Some(format!("无法同步文件夹「{label}」：{err}"));
                    return out;
                }
            }
        }
    }
    out
}

/// Converts legacy [`ClipboardFileItem`] records into [`ClipboardFsEntry`] records.
pub fn files_to_fs_entries(files: Vec<ClipboardFileItem>) -> Vec<ClipboardFsEntry> {
    files
        .into_iter()
        .map(|f| ClipboardFsEntry {
            path: f.path,
            name: f.name,
            size: f.size,
            is_dir: false,
        })
        .collect()
}

/// Returns the wire `FileOffer.name` expected when pulling `entry`:
/// `<safe_stem>.yqdir` for directories, or `entry.name` for regular files.
pub fn expected_offer_name(entry: &ClipboardFsEntry) -> String {
    if entry.is_dir {
        bundle_file_name_for_name(&entry.name)
    } else {
        entry.name.clone()
    }
}

/// Offers one [`LocalClipboardItem`] over `engine` (`offer` for regular files,
/// `offer_directory` for directories).
pub async fn offer_local_clipboard_item(
    engine: &FileEngine,
    item: LocalClipboardItem,
) -> Result<TransferId, FileError> {
    match item {
        LocalClipboardItem::File { path, .. } => engine.offer(path).await,
        LocalClipboardItem::Directory { path, .. } => engine.offer_directory(path).await,
    }
}

/// Mounts landed file and unpacked directory paths onto the local `CF_HDROP`
/// clipboard through the single `run_rich_clipboard_sync` loop so post-write
/// sequence numbers and SHA-256 path fingerprints suppress echo loops.
pub async fn mount_files_via_loop(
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

// ===========================================================================
// Controlled-side file/folder staging & local CF_HDROP announcement pump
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

/// Pure, race-free tracker correlating inbound `FileEngine` completions
/// (including unpacked `.yqdir` folder paths!) with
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
        match (&view.state, &view.local_path) {
            (TransferState::Done, Some(lp)) if !self.done_paths.contains_key(&view.id) => {
                if self.done_order.len() >= MAX_REMEMBERED_INBOUND
                    && let Some(old) = self.done_order.pop_front()
                {
                    self.done_paths.remove(&old);
                }
                self.done_order.push_back(view.id);
                self.done_paths.insert(view.id, PathBuf::from(lp));
            }
            (TransferState::Failed, _) => {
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

/// Filters clipboard file/folder paths under `SYSTEM` service mode:
/// - Rejects everything when on `Winlogon` / lock screen via
///   [`ServiceAgentContext::ensure_unlocked_user_desktop`].
/// - Drops any NTFS reparse point / symlink or path touching
///   `%ProgramData%\YQdesk\{private,gnb}` (or an ancestor pull containing them).
pub fn filter_service_clipboard_paths(
    paths: Vec<PathBuf>,
    service_ctx: Option<&ServiceAgentContext>,
) -> Result<Vec<PathBuf>, String> {
    let Some(svc) = service_ctx else {
        return Ok(paths);
    };
    let profile_dir = svc.ensure_unlocked_user_desktop()?;
    let mut allowed = Vec::with_capacity(paths.len());
    for p in paths {
        if ensure_not_reparse_point(&p).is_err() {
            continue;
        }
        let raw = p.to_string_lossy();
        if svc
            .check_user_profile_boundary(&raw, &profile_dir, true)
            .is_err()
        {
            continue;
        }
        allowed.push(p);
    }
    Ok(allowed)
}

/// [`Clipboard`] decorator for Windows `SYSTEM` service `--agent` mode:
/// gates every read/write on [`ServiceAgentContext::ensure_unlocked_user_desktop`]
/// and filters `CF_HDROP` path lists against `check_file_path_allowed` and
/// reparse-point checks.
pub struct ServiceGatedClipboard {
    inner: Box<dyn Clipboard>,
    service_ctx: ServiceAgentContext,
}

impl ServiceGatedClipboard {
    pub fn new(inner: Box<dyn Clipboard>, service_ctx: ServiceAgentContext) -> Self {
        Self { inner, service_ctx }
    }
}

impl Clipboard for ServiceGatedClipboard {
    fn sequence(&self) -> Result<u64, PlatformError> {
        self.inner.sequence()
    }

    fn text(&self) -> Result<Option<String>, PlatformError> {
        if self.service_ctx.ensure_unlocked_user_desktop().is_err() {
            return Ok(None);
        }
        self.inner.text()
    }

    fn set_text(&self, text: &str) -> Result<(), PlatformError> {
        self.service_ctx
            .ensure_unlocked_user_desktop()
            .map_err(PlatformError::Other)?;
        self.inner.set_text(text)
    }

    fn read_content(&self) -> Result<Option<ClipboardContent>, PlatformError> {
        if self.service_ctx.ensure_unlocked_user_desktop().is_err() {
            return Ok(None);
        }
        match self.inner.read_content()? {
            Some(ClipboardContent::Files(paths)) => {
                let Ok(filtered) = filter_service_clipboard_paths(paths, Some(&self.service_ctx))
                else {
                    return Ok(None);
                };
                if filtered.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(ClipboardContent::Files(filtered)))
                }
            }
            other => Ok(other),
        }
    }

    fn set_image(&self, image: &ClipboardImage) -> Result<(), PlatformError> {
        self.service_ctx
            .ensure_unlocked_user_desktop()
            .map_err(PlatformError::Other)?;
        self.inner.set_image(image)
    }

    fn set_files(&self, paths: &[PathBuf]) -> Result<(), PlatformError> {
        let profile_dir = self
            .service_ctx
            .ensure_unlocked_user_desktop()
            .map_err(PlatformError::Other)?;
        for p in paths {
            ensure_not_reparse_point(p).map_err(PlatformError::Other)?;
            self.service_ctx
                .check_user_profile_boundary(&p.to_string_lossy(), &profile_dir, false)
                .map_err(PlatformError::Other)?;
        }
        self.inner.set_files(paths)
    }

    fn image_fingerprint(&self, image: &ClipboardImage) -> [u8; 32] {
        self.inner.image_fingerprint(image)
    }
}

pub struct ControlledClipboardStageCoordinator {
    transport: Arc<dyn FileTransport>,
    local_write_tx: mpsc::Sender<ClipboardLocalWrite>,
    service_ctx: Option<ServiceAgentContext>,
    tracker: Mutex<ControlledStageTracker>,
    #[cfg(windows)]
    virtual_host: Option<Arc<crate::clipboard_stream_host::VirtualClipboardHost>>,
}

impl ControlledClipboardStageCoordinator {
    #[cfg(test)]
    pub fn new(
        transport: Arc<dyn FileTransport>,
        local_write_tx: mpsc::Sender<ClipboardLocalWrite>,
    ) -> Arc<Self> {
        Self::new_with_service(
            transport,
            local_write_tx,
            None,
            #[cfg(windows)]
            None,
        )
    }

    pub fn new_with_service(
        transport: Arc<dyn FileTransport>,
        local_write_tx: mpsc::Sender<ClipboardLocalWrite>,
        service_ctx: Option<ServiceAgentContext>,
        #[cfg(windows)] virtual_host: Option<
            Arc<crate::clipboard_stream_host::VirtualClipboardHost>,
        >,
    ) -> Arc<Self> {
        Arc::new(Self {
            transport,
            local_write_tx,
            service_ctx,
            tracker: Mutex::new(ControlledStageTracker::new()),
            #[cfg(windows)]
            virtual_host,
        })
    }

    pub fn virtual_transfers(&self) -> Vec<crate::state::TransferItemSnapshot> {
        #[cfg(windows)]
        if let Some(host) = &self.virtual_host {
            return host.controlled_transfers();
        }
        Vec::new()
    }

    pub async fn on_pull_resumable(&self, batch_id: u64, engine: Arc<FileEngine>) {
        #[cfg(windows)]
        let roots = self
            .virtual_host
            .as_ref()
            .and_then(|host| host.source_roots_for_batch(batch_id));
        #[cfg(not(windows))]
        let roots = None;
        crate::clipboard_resumable::handle_controlled_clipboard_pull_resumable(
            batch_id,
            roots,
            engine,
            Arc::clone(&self.transport),
            self.service_ctx.clone(),
        )
        .await;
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
                if let Some(ref svc) = self.service_ctx {
                    let gate = (|| -> Result<(), String> {
                        let profile_dir = svc.ensure_unlocked_user_desktop()?;
                        for p in &paths {
                            ensure_not_reparse_point(p)?;
                            svc.check_file_path_allowed(&p.to_string_lossy(), &profile_dir, false)?;
                        }
                        Ok(())
                    })();
                    if let Err(err) = gate {
                        let _ = self
                            .transport
                            .send_control(ControlMessage::ClipboardFilesMounted {
                                batch_id,
                                ok: false,
                                message: err,
                            })
                            .await;
                        return;
                    }
                }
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

/// Pumps `LocalFilesCopied` events on the controlled host onto the clipboard
/// channel: sends `ClipboardMessage::Entries` (files + folders with recursive
/// uncompressed sizes) when the peer supports `FEATURE_FOLDER_TRANSFER`, or
/// falls back to `ClipboardMessage::Files` for older peers.
#[cfg(test)]
pub(crate) async fn pump_controlled_local_files<F>(
    mut ev_rx: mpsc::UnboundedReceiver<RichClipboardEvent>,
    out_tx: mpsc::Sender<ClipboardMessage>,
    peer_folder_supported: F,
) where
    F: Fn() -> bool + Send + 'static,
{
    while let Some(ev) = ev_rx.recv().await {
        if let RichClipboardEvent::LocalFilesCopied { batch_id, paths } = ev {
            let msg = if peer_folder_supported() {
                let scanned =
                    tokio::task::spawn_blocking(move || collect_clipboard_entries(&paths)).await;
                let Ok(Ok(entries)) = scanned else {
                    continue;
                };
                if entries.is_empty() {
                    continue;
                }
                ClipboardMessage::Entries { batch_id, entries }
            } else {
                let (files, saw_dir) = collect_regular_file_items(&paths);
                if files.is_empty() && !saw_dir {
                    continue;
                }
                ClipboardMessage::Files { batch_id, files }
            };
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
pub fn spawn_controlled_rich_clipboard_windows_with_service(
    session: Arc<ControlledSession>,
    mut control: tokio::sync::broadcast::Receiver<ControlMessage>,
    service_ctx: Option<crate::service_ipc::ServiceAgentContext>,
) -> (
    mpsc::Sender<ClipboardMessage>,
    Arc<ControlledClipboardStageCoordinator>,
) {
    let (sync_tx, sync_rx) = watch::channel(false);
    let (out_tx, out_rx) = mpsc::channel(CLIPBOARD_CHANNEL_CAP);
    let (wire_in_tx, wire_in_rx) = mpsc::channel(CLIPBOARD_CHANNEL_CAP);
    let (in_tx, in_rx) = mpsc::channel(CLIPBOARD_CHANNEL_CAP);
    let (lw_tx, lw_rx) = mpsc::channel(LOCAL_WRITE_CAP);
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();

    let (vhost, _vhost_pump) = crate::clipboard_stream_host::VirtualClipboardHost::new_controlled(
        service_ctx.clone(),
        out_tx.clone(),
        Some(lw_tx.clone()),
        sync_rx.clone(),
        crate::clipboard_stream_host::OleClipboardMounter::new(),
    );
    let peer_ultra_sess = Arc::clone(&session);
    vhost.set_peer_ultra_fn(Arc::new(move || {
        peer_ultra_sess
            .peer_features()
            .has(FEATURE_ULTRA_FILE_TRANSFER)
    }));
    let vhost_for_lookup = Arc::clone(&vhost);
    tokio::spawn(crate::clipboard_stream_host::route_incoming_clipboard(
        wire_in_rx,
        in_tx,
        Arc::clone(&vhost),
    ));

    let out_tx_files = out_tx.clone();
    let peer_session = Arc::clone(&session);
    let peer_file_sess = Arc::clone(&session);
    let legacy_svc_ctx = service_ctx.clone();
    let stage_svc_ctx = service_ctx.clone();
    let clipboard_backend: Box<dyn Clipboard> = match service_ctx {
        Some(svc) => Box::new(ServiceGatedClipboard::new(
            Box::new(WinClipboard::new()),
            svc,
        )),
        None => Box::new(WinClipboard::new()),
    };
    tokio::spawn(run_rich_clipboard_sync(
        clipboard_backend,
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
    tokio::spawn(async move {
        while let Some(ev) = ev_rx.recv().await {
            if let RichClipboardEvent::LocalFilesCopied { batch_id, paths } = ev {
                let peer = peer_file_sess.peer_features();
                if peer.has(FEATURE_VIRTUAL_CLIPBOARD) {
                    vhost.on_local_files_copied(paths);
                    continue;
                }
                let paths = match filter_service_clipboard_paths(paths, legacy_svc_ctx.as_ref()) {
                    Ok(p) if !p.is_empty() => p,
                    _ => continue,
                };
                let msg = if peer.has(FEATURE_FOLDER_TRANSFER) {
                    let scanned =
                        tokio::task::spawn_blocking(move || collect_clipboard_entries(&paths))
                            .await;
                    let Ok(Ok(entries)) = scanned else {
                        continue;
                    };
                    if entries.is_empty() {
                        continue;
                    }
                    ClipboardMessage::Entries { batch_id, entries }
                } else {
                    let (files, saw_dir) = collect_regular_file_items(&paths);
                    if files.is_empty() && !saw_dir {
                        continue;
                    }
                    ClipboardMessage::Files { batch_id, files }
                };
                if let Ok(frame) = encode_clipboard(&msg)
                    && frame.len() <= CLIPBOARD_MAX_LEN + 4
                    && out_tx_files.send(msg).await.is_err()
                {
                    break;
                }
            }
        }
    });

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

    let stage_coord = ControlledClipboardStageCoordinator::new_with_service(
        Arc::new(Arc::clone(&session)) as Arc<dyn FileTransport>,
        lw_tx,
        stage_svc_ctx,
        Some(vhost_for_lookup),
    );
    (wire_in_tx, stage_coord)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard_host::{
        CLIPBOARD_AUTO_SYNC_MAX_BYTES,
        tests::{build_loopback_harness, setup_dirs, wait_phase},
    };
    use std::time::Duration;

    #[test]
    fn scan_local_clipboard_items_handles_mixed_dirs_legacy_fallback_and_junctions() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("Docs");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("a.txt"), b"12345").unwrap();
        let file = tmp.path().join("top.bin");
        std::fs::write(&file, b"abcd").unwrap();

        #[cfg(windows)]
        let junc = {
            let j = tmp.path().join("junc_docs");
            let out = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&j)
                .arg(&dir)
                .output()
                .unwrap();
            assert!(out.status.success());
            j
        };

        let mut inputs = vec![dir.clone(), file.clone()];
        #[cfg(windows)]
        inputs.push(junc.clone());

        // Modern peer (`folder_supported == true`): includes directory + file, skips junction.
        let modern = scan_local_clipboard_items(&inputs, true);
        assert!(!modern.saw_unsupported_dir);
        assert!(modern.hard_error.is_none());
        assert_eq!(modern.items.len(), 2);
        assert_eq!(modern.items[0].size(), 5);
        assert_eq!(modern.items[1].size(), 4);

        // Legacy peer (`folder_supported == false`): keeps regular file, flags unsupported dir.
        let legacy = scan_local_clipboard_items(&inputs, false);
        assert!(legacy.saw_unsupported_dir);
        assert_eq!(legacy.items.len(), 1);
        assert_eq!(legacy.items[0].size(), 4);

        #[cfg(windows)]
        {
            let _ = std::fs::remove_dir(junc);
        }
    }

    #[tokio::test]
    async fn mixed_remote_folder_and_file_auto_pull_unpack_and_mount_local_clipboard_without_echo()
    {
        let tmp = tempfile::tempdir().unwrap();
        let (ctrl_recv, rem_recv, rem_src) = setup_dirs(tmp.path());

        let folder = rem_src.join("项目文件夹");
        std::fs::create_dir_all(folder.join("empty_sub")).unwrap();
        std::fs::create_dir_all(folder.join("nested")).unwrap();
        std::fs::write(
            folder.join("nested").join("spec.md"),
            b"phase-2a folder sync",
        )
        .unwrap();
        let regular = rem_src.join("notes.txt");
        std::fs::write(&regular, b"mixed file").unwrap();

        let h = build_loopback_harness(ctrl_recv.clone(), rem_recv).await;
        h.controlled_clip.user_copies_files(vec![folder, regular]);

        let ready = wait_phase(&h.state, "ready").await;
        assert_eq!(ready.direction, "remote_to_local");
        assert_eq!((ready.file_count, ready.done_count), (2, 2));
        assert_eq!(ready.total_bytes, 20 + 10);

        let mounted = h
            .controller_clip
            .files()
            .expect("controller CF_HDROP mounted");
        assert_eq!(mounted.len(), 2);
        assert_eq!(mounted[0], ctrl_recv.join("项目文件夹"));
        assert!(mounted[0].join("empty_sub").is_dir());
        assert_eq!(
            std::fs::read(mounted[0].join("nested").join("spec.md")).unwrap(),
            b"phase-2a folder sync"
        );
        assert_eq!(mounted[1], ctrl_recv.join("notes.txt"));
        assert_eq!(std::fs::read(&mounted[1]).unwrap(), b"mixed file");

        // Zero `.yqdir` residue and zero reverse echo!
        assert!(
            std::fs::read_dir(&ctrl_recv)
                .unwrap()
                .filter_map(Result::ok)
                .all(|e| !e.file_name().to_string_lossy().ends_with(".yqdir"))
        );
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            (h.controller_clip.set_count(), h.controlled_clip.set_count()),
            (1, 0)
        );
    }

    #[tokio::test]
    async fn drag_drop_and_local_copy_folder_pack_unpack_and_mount_remote_without_echo() {
        let tmp = tempfile::tempdir().unwrap();
        let (ctrl_recv, rem_recv, ctrl_src) = setup_dirs(tmp.path());

        let folder = ctrl_src.join("DraggedFolder");
        std::fs::create_dir_all(folder.join("assets").join("empty_icons")).unwrap();
        std::fs::write(folder.join("assets").join("logo.bin"), vec![0x7Eu8; 4096]).unwrap();
        let sibling_file = ctrl_src.join("readme.txt");
        std::fs::write(&sibling_file, b"dragged together").unwrap();

        let h = build_loopback_harness(ctrl_recv, rem_recv.clone()).await;
        // Drag-and-drop (`bypass_confirm = true`) with mixed folder + file.
        h.coord
            .on_local_files_copied(vec![folder, sibling_file], true);

        let ready = wait_phase(&h.state, "ready").await;
        assert_eq!(ready.direction, "local_to_remote");
        assert_eq!((ready.file_count, ready.done_count), (2, 2));
        assert_eq!(ready.total_bytes, 4096 + 16);

        let rem_mounted = h
            .controlled_clip
            .files()
            .expect("controlled CF_HDROP mounted");
        assert_eq!(rem_mounted.len(), 2);
        assert_eq!(rem_mounted[0], rem_recv.join("DraggedFolder"));
        assert!(rem_mounted[0].join("assets").join("empty_icons").is_dir());
        assert_eq!(
            std::fs::read(rem_mounted[0].join("assets").join("logo.bin")).unwrap(),
            vec![0x7Eu8; 4096]
        );
        assert_eq!(rem_mounted[1], rem_recv.join("readme.txt"));
        assert!(
            std::fs::read_dir(&rem_recv)
                .unwrap()
                .filter_map(Result::ok)
                .all(|e| !e.file_name().to_string_lossy().ends_with(".yqdir"))
        );

        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(
            (h.controlled_clip.set_count(), h.controller_clip.set_count()),
            (1, 0)
        );
    }

    #[tokio::test]
    async fn over_50mb_remote_folder_waits_in_confirm_then_pulls_and_unpacks_on_confirm_sync() {
        let tmp = tempfile::tempdir().unwrap();
        let (ctrl_recv, rem_recv, rem_src) = setup_dirs(tmp.path());
        let big_folder = rem_src.join("BigDataset");
        std::fs::create_dir_all(big_folder.join("part1")).unwrap();
        std::fs::write(big_folder.join("part1").join("chunk.dat"), b"dataset bytes").unwrap();

        let h = build_loopback_harness(ctrl_recv.clone(), rem_recv).await;
        h.coord.on_remote_entries_copied(
            91,
            vec![ClipboardFsEntry {
                path: big_folder.to_string_lossy().into_owned(),
                name: "BigDataset".into(),
                size: CLIPBOARD_AUTO_SYNC_MAX_BYTES + 1024,
                is_dir: true,
            }],
        );
        assert_eq!(h.state.snapshot().session.clipboard_sync.phase, "confirm");

        h.coord.confirm_sync();
        let ready = wait_phase(&h.state, "ready").await;
        assert_eq!(ready.direction, "remote_to_local");
        let landed_dir = ctrl_recv.join("BigDataset");
        assert_eq!(ready.primary_path, landed_dir.to_string_lossy());
        assert_eq!(
            std::fs::read(landed_dir.join("part1").join("chunk.dat")).unwrap(),
            b"dataset bytes"
        );
        assert_eq!(h.controller_clip.files(), Some(vec![landed_dir]));
    }

    #[test]
    fn service_gated_clipboard_blocks_lock_screen_private_gnb_and_reparse_points() {
        let tmp = tempfile::tempdir().unwrap();
        let svc_root = tmp.path().join("YQdesk");
        let priv_dir = svc_root.join("private");
        let gnb_dir = svc_root.join("gnb");
        let user_home = tmp.path().join("Users").join("Alice");
        std::fs::create_dir_all(&priv_dir).unwrap();
        std::fs::create_dir_all(&gnb_dir).unwrap();
        std::fs::create_dir_all(&user_home).unwrap();
        let ok_file = user_home.join("doc.txt");
        std::fs::write(&ok_file, b"ok").unwrap();
        let secret_file = priv_dir.join("node.key");
        std::fs::write(&secret_file, b"secret").unwrap();
        let gnb_file = gnb_dir.join("gnb.map");
        std::fs::write(&gnb_file, b"gnb-key").unwrap();

        // 1. Locked desktop -> refuses all paths and hides clipboard content.
        let locked_ctx = ServiceAgentContext::with_fake_probe(priv_dir.clone(), || {
            Err(crate::service_ipc::SERVICE_LOCKED_REFUSAL_MSG.to_owned())
        });
        assert!(filter_service_clipboard_paths(vec![ok_file.clone()], Some(&locked_ctx)).is_err());

        // 2. Unlocked desktop -> keeps normal user file, drops private/gnb/parent-root/junctions.
        let unlocked_home = user_home.clone();
        let unlocked_ctx =
            ServiceAgentContext::with_fake_probe(priv_dir, move || Ok(unlocked_home.clone()));

        let mut candidates = vec![ok_file.clone(), secret_file, gnb_file, svc_root];
        #[cfg(windows)]
        let junc = {
            let j = user_home.join("junc_dir");
            let out = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&j)
                .arg(&user_home)
                .output()
                .unwrap();
            assert!(out.status.success());
            candidates.push(j.clone());
            j
        };

        let filtered = filter_service_clipboard_paths(candidates, Some(&unlocked_ctx)).unwrap();
        assert_eq!(filtered, vec![ok_file]);

        #[cfg(windows)]
        {
            let _ = std::fs::remove_dir(junc);
        }
    }
}
