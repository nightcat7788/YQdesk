//! Bidirectional file-transfer host wiring for `yq-ffi`:
//! - Controller side: local/remote directory browsing with back history,
//!   remote mkdir, file send/pull/cancel, drag-and-drop directory notice,
//!   500 ms snapshot reconciliation into [`AppState`], and native folder reveal.
//! - Controlled side: bounded `FEATURE_FILE_TRANSFER` wait + `FileEngine`
//!   control & stream pumps mirroring `crates/yq-app-desktop/src/controlled.rs`.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use iroh::endpoint::RecvStream;
use tokio::sync::mpsc;
use yq_core::file::browse::list_dir;
use yq_core::file::{
    Direction, FileEngine, FileEngineConfig, FileEvent, FileTransport, TransferState, TransferView,
    is_symlink_or_reparse,
};
use yq_core::protocol::{
    ControlMessage, FEATURE_FILE_TRANSFER, FEATURE_FOLDER_TRANSFER, FEATURE_RICH_CLIPBOARD,
    FileEntry, FileListing, TransferId, permission,
};
use yq_core::transport::controlled::ControlledSession;
use yq_core::transport::controller::ControllerSession;

use crate::clipboard_host::{ControlledClipboardStageCoordinator, ControllerClipboardCoordinator};
use crate::state::{AppState, FileEntrySnapshot, TransferItemSnapshot};

/// Notice message recorded in `transfers` when the user attempts to drop or
/// send a directory instead of regular files.
pub const DIR_DROP_NOTICE: &str = "暂不支持直接拖拽文件夹，请选择文件";

const SNAPSHOT_POLL: Duration = Duration::from_millis(500);
const FEATURES_WAIT: Duration = Duration::from_secs(5);
const FEATURES_POLL: Duration = Duration::from_millis(25);
const FILE_EVENTS_QUEUE: usize = 64;

/// Commands routed from `yq_ffi_dispatch_json` into the active controller
/// session's file host.
#[derive(Debug)]
pub enum FileHostCmd {
    BrowseLocal {
        path: String,
    },
    BackLocal,
    BrowseRemote {
        path: String,
    },
    BackRemote,
    MkdirRemote {
        name: String,
    },
    Send {
        paths: Vec<String>,
        mount_clipboard: bool,
    },
    Pull {
        paths: Vec<String>,
    },
    Cancel {
        id: String,
    },
}

/// Pure receive-directory resolution: `override_dir` (`YQDESK_DOWNLOAD_DIR`)
/// wins; otherwise `<home>/Downloads/YQdesk`.
pub fn receive_dir_from(home: Option<PathBuf>, override_dir: Option<OsString>) -> Option<PathBuf> {
    match override_dir.filter(|v| !v.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => home.map(|h| h.join("Downloads").join("YQdesk")),
    }
}

/// User home directory (`USERPROFILE` on Windows, `HOME` elsewhere).
pub fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Resolves and idempotently creates the file receive directory.
pub fn receive_dir() -> std::io::Result<PathBuf> {
    let dir = receive_dir_from(user_home_dir(), std::env::var_os("YQDESK_DOWNLOAD_DIR"))
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "%USERPROFILE% 未设置，无法定位文件接收目录",
            )
        })?;
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Opens Windows Explorer selecting `path` (or `receive_dir()` when `path` is
/// empty) on a short background thread so callers never block.
pub fn open_location(path: &str) -> Result<(), String> {
    let trimmed = path.trim();
    let target = if trimmed.is_empty() {
        receive_dir().map_err(|e| format!("无法定位文件接收目录：{e}"))?
    } else {
        PathBuf::from(trimmed)
    };
    #[cfg(windows)]
    {
        std::thread::Builder::new()
            .name("yq-ffi-open-loc".into())
            .spawn(move || {
                if let Err(err) = yq_platform_windows::open_folder_and_select(&target) {
                    tracing::warn!(error = %err, "打开文件所在位置失败");
                }
            })
            .map_err(|e| format!("启动打开位置线程失败：{e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = target;
        Err("当前平台暂不支持打开文件所在位置".to_owned())
    }
}

/// Joins a directory path and a child entry name while preserving the remote
/// path separator (`/` for POSIX paths, `\` for Windows paths).
pub fn join_peer_path(base: &str, name: &str) -> String {
    let trimmed = base.trim();
    if trimmed.is_empty() {
        return name.to_owned();
    }
    let sep = if trimmed.contains('/') && !trimmed.contains('\\') {
        '/'
    } else {
        '\\'
    };
    if trimmed.ends_with('/') || trimmed.ends_with('\\') {
        format!("{trimmed}{name}")
    } else {
        format!("{trimmed}{sep}{name}")
    }
}

/// Encodes a 16-byte [`TransferId`] as 32 lowercase hex characters.
pub fn encode_transfer_id(id: &TransferId) -> String {
    let mut out = String::with_capacity(32);
    for byte in id {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Decodes a 32-character hex string back into a [`TransferId`].
pub fn decode_transfer_id(raw: &str) -> Option<TransferId> {
    let bytes = raw.trim().as_bytes();
    if bytes.len() != 32 {
        return None;
    }
    let mut id = [0u8; 16];
    for (idx, chunk) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        id[idx] = (hi << 4) | lo;
    }
    Some(id)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Validates a single folder name for `file_mkdir_remote`.
pub fn validate_folder_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("文件夹名称不能为空".to_owned());
    }
    if name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err("文件夹名称不能包含路径分隔符或 ..".to_owned());
    }
    Ok(name.to_owned())
}

fn map_entries(base: &str, entries: &[FileEntry]) -> Vec<FileEntrySnapshot> {
    entries
        .iter()
        .map(|entry| FileEntrySnapshot {
            name: entry.name.clone(),
            path: join_peer_path(base, &entry.name),
            is_dir: entry.is_dir,
            size: entry.size,
            modified_ms: entry.modified_ms,
        })
        .collect()
}

fn map_transfer_view(view: &TransferView) -> TransferItemSnapshot {
    let direction = match view.dir {
        Direction::Send => "send",
        Direction::Recv => "recv",
    };
    let state = match view.state {
        TransferState::Waiting => "waiting",
        TransferState::Transferring => "transferring",
        TransferState::Paused => "paused",
        TransferState::Done => "done",
        TransferState::Failed => "failed",
    };
    let state_label = match (view.dir, view.state) {
        (_, TransferState::Waiting) => "等待中",
        (_, TransferState::Transferring) => "传输中",
        (_, TransferState::Paused) => "已暂停",
        (Direction::Send, TransferState::Done) => "已发送",
        (Direction::Recv, TransferState::Done) => "已接收",
        (_, TransferState::Failed) => "失败",
    };
    let progress = if view.state == TransferState::Done {
        1.0
    } else if view.size == 0 {
        0.0
    } else {
        (view.done as f32 / view.size as f32).clamp(0.0, 1.0)
    };
    let can_cancel = matches!(
        view.state,
        TransferState::Waiting | TransferState::Transferring | TransferState::Paused
    );
    let local_path = view.local_path.clone().unwrap_or_default();
    let can_open_folder = !local_path.is_empty();
    TransferItemSnapshot {
        id: encode_transfer_id(&view.id),
        name: view.name.clone(),
        direction: direction.to_owned(),
        state: state.to_owned(),
        state_label: state_label.to_owned(),
        size: view.size,
        done_bytes: view.done,
        progress,
        local_path,
        error: view.error.clone().unwrap_or_default(),
        can_cancel,
        can_open_folder,
    }
}

#[derive(Default)]
struct FileHostShared {
    local_path: String,
    local_history: Vec<String>,
    remote_path: String,
    remote_history: Vec<String>,
    pending_remote_push: Option<String>,
    notices: Vec<TransferItemSnapshot>,
}

/// Controller-side file-transfer host bound to one active remote session.
pub struct ControllerFileHost {
    state: Arc<AppState>,
    clipboard: Option<Arc<ControllerClipboardCoordinator>>,
    shared: Arc<Mutex<FileHostShared>>,
    notice_seq: Arc<AtomicU64>,
    local_browse_gen: Arc<AtomicU64>,
    pending_mkdir_refresh: Arc<AtomicBool>,
    engine: Option<Arc<FileEngine>>,
    pumps: Vec<tokio::task::JoinHandle<()>>,
}

impl ControllerFileHost {
    /// Creates a new controller file host, populates `receiveDir`, and starts
    /// listing the local home directory asynchronously.
    #[cfg(test)]
    pub fn new(state: Arc<AppState>) -> Self {
        Self::new_with_clipboard(state, None)
    }

    /// Creates a new controller file host linked to the rich-clipboard coordinator.
    pub fn new_with_clipboard(
        state: Arc<AppState>,
        clipboard: Option<Arc<ControllerClipboardCoordinator>>,
    ) -> Self {
        let recv_dir_str = receive_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        state.update(|s| {
            s.session.file_transfer.receive_dir = recv_dir_str;
            s.session.file_transfer.local_error.clear();
            s.session.file_transfer.remote_error.clear();
            s.session.file_transfer.remote_loading = false;
            s.session.file_transfer.transfers.clear();
        });

        let host = Self {
            state,
            clipboard,
            shared: Arc::new(Mutex::new(FileHostShared::default())),
            notice_seq: Arc::new(AtomicU64::new(1)),
            local_browse_gen: Arc::new(AtomicU64::new(0)),
            pending_mkdir_refresh: Arc::new(AtomicBool::new(false)),
            engine: None,
            pumps: Vec::new(),
        };
        if let Some(home) = user_home_dir() {
            host.spawn_local_browse(home, false);
        }
        host
    }

    /// Attaches [`FileEngine`] and its control/stream/event pumps once the
    /// session has both `permission::CONTROL` and `FEATURE_FILE_TRANSFER`.
    /// Safe and idempotent to call repeatedly as `Features` arrives.
    pub fn attach_if_ready(&mut self, session: &Arc<ControllerSession>) {
        if self.engine.is_some() {
            return;
        }
        if session.permission() != permission::CONTROL {
            return;
        }
        let peer = session.peer_features();
        if !peer.has(FEATURE_FILE_TRANSFER) {
            return;
        }
        let receive = match receive_dir() {
            Ok(dir) => dir,
            Err(err) => {
                tracing::warn!(kind = %err.kind(), "文件接收目录不可用，跳过文件引擎装配");
                return;
            }
        };
        let browse_root = user_home_dir().unwrap_or_else(|| receive.clone());
        let (events_tx, mut events_rx) = mpsc::channel::<FileEvent>(FILE_EVENTS_QUEUE);
        let cfg = FileEngineConfig {
            receive_dir: receive.clone(),
            browse_root,
            granted_control: true,
        };
        let engine = match FileEngine::new(
            Arc::new(Arc::clone(session)) as Arc<dyn FileTransport>,
            peer,
            cfg,
            events_tx,
        ) {
            Ok(engine) => engine,
            Err(err) => {
                tracing::warn!(error = %err, "主控端文件引擎启动失败");
                return;
            }
        };

        self.state.update(|s| {
            s.session.file_transfer.receive_dir = receive.to_string_lossy().into_owned();
            s.session.file_transfer.remote_loading = true;
            s.session.file_transfer.remote_error.clear();
        });

        if let Some(cb) = &self.clipboard {
            let peer_sess = Arc::clone(session);
            cb.attach_transport_and_engine(
                Arc::new(Arc::clone(session)) as Arc<dyn FileTransport>,
                Arc::clone(&engine),
                Arc::new(move || peer_sess.peer_features().has(FEATURE_RICH_CLIPBOARD)),
            );
        }

        // Pump 1: control broadcast -> engine.on_control
        {
            let engine = Arc::clone(&engine);
            let mut control = session.subscribe_control();
            self.pumps.push(tokio::spawn(async move {
                loop {
                    match control.recv().await {
                        Ok(msg) => engine.on_control(&msg),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                            tracing::debug!(n, "主控端文件控制订阅落后，丢弃旧消息");
                        }
                        Err(_) => break,
                    }
                }
            }));
        }

        // Pump 2: incoming File uni-streams -> engine.on_stream
        {
            let engine = Arc::clone(&engine);
            let session = Arc::clone(session);
            self.pumps.push(tokio::spawn(async move {
                while let Some(recv) = session.next_file_stream().await {
                    engine.on_stream(recv);
                }
            }));
        }

        // Pump 3: FileEvent + 500ms snapshot reconciliation -> AppState
        {
            let engine = Arc::clone(&engine);
            let state = Arc::clone(&self.state);
            let shared = Arc::clone(&self.shared);
            let notice_seq = Arc::clone(&self.notice_seq);
            let pending_mkdir = Arc::clone(&self.pending_mkdir_refresh);
            let clipboard = self.clipboard.clone();
            self.pumps.push(tokio::spawn(async move {
                let mut ticker = tokio::time::interval(SNAPSHOT_POLL);
                loop {
                    let event = tokio::select! {
                        ev = events_rx.recv() => match ev {
                            Some(ev) => ev,
                            None => break,
                        },
                        _ = ticker.tick() => {
                            reconcile_transfers(&state, &shared, Some(&engine));
                            if let Some(cb) = &clipboard {
                                cb.reconcile_with_engine(&engine);
                            }
                            continue;
                        }
                    };
                    match event {
                        FileEvent::Update(_) => {}
                        FileEvent::Listing(listing) => {
                            apply_remote_listing(&state, &shared, &notice_seq, &listing);
                        }
                        FileEvent::OpResult { error, .. } => {
                            let was_mkdir = pending_mkdir.swap(false, Ordering::AcqRel);
                            if !error.is_empty() {
                                if !was_mkdir && let Some(cb) = &clipboard {
                                    cb.on_pull_op_error(&error, &engine);
                                }
                                push_notice(
                                    &state,
                                    &shared,
                                    &notice_seq,
                                    Some(&engine),
                                    format!("远端操作失败：{error}"),
                                    error,
                                );
                            } else if was_mkdir {
                                let cur = lock_shared(&shared).remote_path.clone();
                                let engine_ref = Arc::clone(&engine);
                                tokio::spawn(async move {
                                    let _ = engine_ref.browse(cur).await;
                                });
                            }
                        }
                        FileEvent::Notice(text) => {
                            push_notice(
                                &state,
                                &shared,
                                &notice_seq,
                                Some(&engine),
                                text.clone(),
                                text,
                            );
                        }
                    }
                    reconcile_transfers(&state, &shared, Some(&engine));
                    if let Some(cb) = &clipboard {
                        cb.reconcile_with_engine(&engine);
                    }
                }
            }));
        }

        // Kick off initial remote home listing.
        {
            let engine = Arc::clone(&engine);
            tokio::spawn(async move {
                if let Err(err) = engine.browse(String::new()).await {
                    tracing::debug!(error = %err, "远端主目录浏览请求发送失败");
                }
            });
        }

        self.engine = Some(engine);
    }

    /// Executes one file command against local filesystem or remote `FileEngine`.
    pub async fn handle_cmd(&mut self, cmd: FileHostCmd) {
        match cmd {
            FileHostCmd::BrowseLocal { path } => {
                let trimmed = path.trim();
                let target = if trimmed.is_empty() {
                    match user_home_dir() {
                        Some(h) => h,
                        None => {
                            self.state.update(|s| {
                                s.session.file_transfer.local_error =
                                    "无法定位本机主目录".to_owned();
                            });
                            return;
                        }
                    }
                } else {
                    PathBuf::from(trimmed)
                };
                let cur = lock_shared(&self.shared).local_path.clone();
                let target_str = target.to_string_lossy();
                let push_history = !cur.is_empty() && cur != target_str.as_ref();
                self.spawn_local_browse(target, push_history);
            }
            FileHostCmd::BackLocal => {
                let prev = lock_shared(&self.shared).local_history.pop();
                if let Some(prev_path) = prev {
                    self.spawn_local_browse(PathBuf::from(prev_path), false);
                }
            }
            FileHostCmd::BrowseRemote { path } => {
                let Some(engine) = self.engine.as_ref().map(Arc::clone) else {
                    self.state.update(|s| {
                        s.session.file_transfer.remote_error = "当前会话不支持文件传输".to_owned();
                    });
                    return;
                };
                let trimmed = path.trim().to_owned();
                {
                    let mut guard = lock_shared(&self.shared);
                    if !trimmed.is_empty()
                        && !guard.remote_path.is_empty()
                        && guard.remote_path != trimmed
                    {
                        guard.pending_remote_push = Some(guard.remote_path.clone());
                    } else {
                        guard.pending_remote_push = None;
                    }
                }
                self.state.update(|s| {
                    s.session.file_transfer.remote_loading = true;
                    s.session.file_transfer.remote_error.clear();
                });
                if let Err(err) = engine.browse(trimmed).await {
                    self.state.update(|s| {
                        s.session.file_transfer.remote_loading = false;
                        s.session.file_transfer.remote_error = format!("浏览远端目录失败：{err}");
                    });
                }
            }
            FileHostCmd::BackRemote => {
                let Some(engine) = self.engine.as_ref().map(Arc::clone) else {
                    return;
                };
                let (prev, can_back) = {
                    let mut guard = lock_shared(&self.shared);
                    guard.pending_remote_push = None;
                    let prev = guard.remote_history.pop();
                    (prev, !guard.remote_history.is_empty())
                };
                let Some(prev_path) = prev else {
                    return;
                };
                self.state.update(|s| {
                    s.session.file_transfer.remote_can_back = can_back;
                    s.session.file_transfer.remote_loading = true;
                    s.session.file_transfer.remote_error.clear();
                });
                if let Err(err) = engine.browse(prev_path).await {
                    self.state.update(|s| {
                        s.session.file_transfer.remote_loading = false;
                        s.session.file_transfer.remote_error = format!("返回上级目录失败：{err}");
                    });
                }
            }
            FileHostCmd::MkdirRemote { name } => {
                let Some(engine) = self.engine.as_ref().map(Arc::clone) else {
                    push_notice(
                        &self.state,
                        &self.shared,
                        &self.notice_seq,
                        None,
                        "当前会话不支持文件传输".to_owned(),
                        "当前会话不支持文件传输".to_owned(),
                    );
                    return;
                };
                let folder = match validate_folder_name(&name) {
                    Ok(v) => v,
                    Err(err) => {
                        push_notice(
                            &self.state,
                            &self.shared,
                            &self.notice_seq,
                            Some(&engine),
                            err.clone(),
                            err,
                        );
                        return;
                    }
                };
                let base = lock_shared(&self.shared).remote_path.clone();
                if base.is_empty() {
                    push_notice(
                        &self.state,
                        &self.shared,
                        &self.notice_seq,
                        Some(&engine),
                        "远端目录尚未加载完成".to_owned(),
                        "远端目录尚未加载完成".to_owned(),
                    );
                    return;
                }
                let full_path = join_peer_path(&base, &folder);
                self.pending_mkdir_refresh.store(true, Ordering::Release);
                if let Err(err) = engine.mkdir(full_path).await {
                    self.pending_mkdir_refresh.store(false, Ordering::Release);
                    let msg = format!("新建远端文件夹失败：{err}");
                    push_notice(
                        &self.state,
                        &self.shared,
                        &self.notice_seq,
                        Some(&engine),
                        msg.clone(),
                        msg,
                    );
                }
            }
            FileHostCmd::Send {
                paths,
                mount_clipboard,
            } => {
                self.handle_send_paths(&paths, mount_clipboard);
            }
            FileHostCmd::Pull { paths } => {
                let Some(engine) = self.engine.as_ref().map(Arc::clone) else {
                    push_notice(
                        &self.state,
                        &self.shared,
                        &self.notice_seq,
                        None,
                        "当前会话不支持文件传输".to_owned(),
                        "当前会话不支持文件传输".to_owned(),
                    );
                    return;
                };
                for raw in paths {
                    let remote_path = raw.trim().to_owned();
                    if remote_path.is_empty() {
                        continue;
                    }
                    let engine = Arc::clone(&engine);
                    let state = Arc::clone(&self.state);
                    let shared = Arc::clone(&self.shared);
                    let notice_seq = Arc::clone(&self.notice_seq);
                    tokio::spawn(async move {
                        if let Err(err) = engine.pull(remote_path).await {
                            let msg = format!("拉取远端文件失败：{err}");
                            push_notice(
                                &state,
                                &shared,
                                &notice_seq,
                                Some(&engine),
                                msg.clone(),
                                msg,
                            );
                        }
                    });
                }
            }
            FileHostCmd::Cancel { id } => {
                if id.starts_with("notice-") {
                    lock_shared(&self.shared)
                        .notices
                        .retain(|item| item.id != id);
                    reconcile_transfers(&self.state, &self.shared, self.engine.as_deref());
                    return;
                }
                if let (Some(engine), Some(tid)) = (self.engine.as_ref(), decode_transfer_id(&id)) {
                    engine.cancel(tid);
                    reconcile_transfers(&self.state, &self.shared, Some(engine));
                    if let Some(cb) = &self.clipboard {
                        cb.reconcile_with_engine(engine);
                    }
                }
            }
        }
    }

    fn handle_send_paths(&self, paths: &[String], mount_clipboard: bool) {
        let folder_supported = self
            .engine
            .as_ref()
            .is_some_and(|e| e.peer_features().has(FEATURE_FOLDER_TRANSFER));
        let mut seen_targets: Vec<(PathBuf, bool)> = Vec::new();
        let mut dir_notice_recorded = false;

        for raw in paths {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let pb = PathBuf::from(trimmed);
            match std::fs::symlink_metadata(&pb) {
                Ok(md) if is_symlink_or_reparse(&md) => {
                    let label = pb
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| trimmed.to_owned());
                    let msg = format!("无法发送「{label}」：不支持发送符号链接或重解析点");
                    push_notice(
                        &self.state,
                        &self.shared,
                        &self.notice_seq,
                        self.engine.as_deref(),
                        msg.clone(),
                        msg,
                    );
                }
                Ok(md) if md.is_dir() => {
                    if folder_supported {
                        if !seen_targets.iter().any(|(existing, _)| existing == &pb) {
                            seen_targets.push((pb, true));
                        }
                    } else if !dir_notice_recorded {
                        dir_notice_recorded = true;
                        push_notice(
                            &self.state,
                            &self.shared,
                            &self.notice_seq,
                            self.engine.as_deref(),
                            DIR_DROP_NOTICE.to_owned(),
                            DIR_DROP_NOTICE.to_owned(),
                        );
                    }
                }
                Ok(md) if md.is_file() => {
                    if !seen_targets.iter().any(|(existing, _)| existing == &pb) {
                        seen_targets.push((pb, false));
                    }
                }
                _ => {
                    let label = pb
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| trimmed.to_owned());
                    let msg = format!("无法发送「{label}」：文件不存在或不可读");
                    push_notice(
                        &self.state,
                        &self.shared,
                        &self.notice_seq,
                        self.engine.as_deref(),
                        msg.clone(),
                        msg,
                    );
                }
            }
        }

        if seen_targets.is_empty() {
            if mount_clipboard
                && dir_notice_recorded
                && self.state.lock().session.clipboard_on
                && let Some(cb) = &self.clipboard
            {
                cb.report_local_dir_only_error();
            }
            return;
        }
        if mount_clipboard
            && self.state.lock().session.clipboard_on
            && let Some(cb) = &self.clipboard
            && cb.peer_supports_rich()
        {
            let all_paths: Vec<PathBuf> = seen_targets.into_iter().map(|(p, _)| p).collect();
            cb.on_local_files_copied(all_paths, true);
            return;
        }
        let Some(engine) = self.engine.as_ref().map(Arc::clone) else {
            push_notice(
                &self.state,
                &self.shared,
                &self.notice_seq,
                None,
                "当前会话不支持文件传输或尚未就绪".to_owned(),
                "当前会话不支持文件传输或尚未就绪".to_owned(),
            );
            return;
        };

        for (target_path, is_dir) in seen_targets {
            let engine = Arc::clone(&engine);
            let state = Arc::clone(&self.state);
            let shared = Arc::clone(&self.shared);
            let notice_seq = Arc::clone(&self.notice_seq);
            tokio::spawn(async move {
                let res = if is_dir {
                    engine.offer_directory(target_path).await
                } else {
                    engine.offer(target_path).await
                };
                if let Err(err) = res {
                    let msg = if is_dir {
                        format!("发送文件夹失败：{err}")
                    } else {
                        format!("发送文件失败：{err}")
                    };
                    push_notice(
                        &state,
                        &shared,
                        &notice_seq,
                        Some(&engine),
                        msg.clone(),
                        msg,
                    );
                } else {
                    reconcile_transfers(&state, &shared, Some(&engine));
                }
            });
        }
    }

    fn spawn_local_browse(&self, dir: PathBuf, record_history: bool) {
        let request_gen = self.local_browse_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let browse_gen = Arc::clone(&self.local_browse_gen);
        let state = Arc::clone(&self.state);
        let shared = Arc::clone(&self.shared);
        tokio::spawn(async move {
            let listed = match tokio::task::spawn_blocking(move || list_dir(&dir)).await {
                Ok(listing) => listing,
                Err(err) => {
                    if browse_gen.load(Ordering::Acquire) == request_gen {
                        state.update(|s| {
                            s.session.file_transfer.local_error =
                                format!("读取本机目录失败：{err}");
                        });
                    }
                    return;
                }
            };
            if browse_gen.load(Ordering::Acquire) != request_gen {
                return;
            }
            let entries = map_entries(&listed.path, &listed.entries);
            let can_back = {
                let mut guard = lock_shared(&shared);
                if listed.error.is_empty() {
                    if record_history && !guard.local_path.is_empty() {
                        let prev = guard.local_path.clone();
                        guard.local_history.push(prev);
                    }
                    guard.local_path = listed.path.clone();
                }
                !guard.local_history.is_empty()
            };
            state.update(|s| {
                if listed.error.is_empty() {
                    s.session.file_transfer.local_path = listed.path;
                    s.session.file_transfer.local_entries = entries;
                    s.session.file_transfer.local_error.clear();
                } else {
                    s.session.file_transfer.local_error = listed.error;
                }
                s.session.file_transfer.local_can_back = can_back;
            });
        });
    }

    /// Aborts all file-engine pumps and releases the engine cleanly.
    pub fn teardown(&mut self) {
        self.local_browse_gen.fetch_add(1, Ordering::AcqRel);
        for pump in self.pumps.drain(..) {
            pump.abort();
        }
        self.engine = None;
    }
}

impl Drop for ControllerFileHost {
    fn drop(&mut self) {
        self.teardown();
    }
}

fn lock_shared(shared: &Mutex<FileHostShared>) -> std::sync::MutexGuard<'_, FileHostShared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

fn apply_remote_listing(
    state: &Arc<AppState>,
    shared: &Arc<Mutex<FileHostShared>>,
    notice_seq: &Arc<AtomicU64>,
    listing: &FileListing,
) {
    let entries = map_entries(&listing.path, &listing.entries);
    let can_back = {
        let mut guard = lock_shared(shared);
        if let Some(origin) = guard.pending_remote_push.take()
            && listing.error.is_empty()
        {
            guard.remote_history.push(origin);
        }
        if listing.error.is_empty() {
            guard.remote_path = listing.path.clone();
        }
        !guard.remote_history.is_empty()
    };
    state.update(|s| {
        if listing.error.is_empty() {
            s.session.file_transfer.remote_path = listing.path.clone();
            s.session.file_transfer.remote_entries = entries;
            s.session.file_transfer.remote_error.clear();
        } else {
            s.session.file_transfer.remote_error = listing.error.clone();
        }
        s.session.file_transfer.remote_loading = false;
        s.session.file_transfer.remote_can_back = can_back;
    });
    if listing.truncated {
        push_notice(
            state,
            shared,
            notice_seq,
            None,
            "远端目录条目太多，列表已截断".to_owned(),
            "远端目录条目太多，列表已截断".to_owned(),
        );
    }
}

fn push_notice(
    state: &Arc<AppState>,
    shared: &Arc<Mutex<FileHostShared>>,
    notice_seq: &Arc<AtomicU64>,
    engine: Option<&FileEngine>,
    name: String,
    error: String,
) {
    let seq = notice_seq.fetch_add(1, Ordering::Relaxed);
    let item = TransferItemSnapshot {
        id: format!("notice-{seq}"),
        name,
        direction: "send".to_owned(),
        state: "failed".to_owned(),
        state_label: "失败".to_owned(),
        size: 0,
        done_bytes: 0,
        progress: 0.0,
        local_path: String::new(),
        error,
        can_cancel: false,
        can_open_folder: false,
    };
    {
        let mut guard = lock_shared(shared);
        guard.notices.insert(0, item);
        if guard.notices.len() > 20 {
            guard.notices.truncate(20);
        }
    }
    reconcile_transfers(state, shared, engine);
}

fn reconcile_transfers(
    state: &Arc<AppState>,
    shared: &Arc<Mutex<FileHostShared>>,
    engine: Option<&FileEngine>,
) {
    let mut views = engine.map(FileEngine::snapshot).unwrap_or_default();
    views.sort_by_key(|v| v.queue_seq);
    let mut rows = lock_shared(shared).notices.clone();
    rows.extend(views.iter().map(map_transfer_view));
    state.update(|s| {
        s.session.file_transfer.transfers = rows;
    });
}

/// Spawns the controlled-side file-engine task: waits boundedly for
/// `FEATURE_FILE_TRANSFER`, enforces `permission::CONTROL`, pumps control
/// messages and `Incoming::File` streams into [`FileEngine`], coordinates
/// optional rich-clipboard staged-file mounting, and applies `SYSTEM` service
/// lock-screen gating + logged-in user profile + `%ProgramData%\YQdesk\private`
/// path interception when `service_ctx` is present.
pub fn spawn_controlled_file_task_with_service(
    session: Arc<ControlledSession>,
    mut stream_rx: mpsc::Receiver<RecvStream>,
    stage_coord: Option<Arc<ControlledClipboardStageCoordinator>>,
    service_ctx: Option<crate::service_ipc::ServiceAgentContext>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        if session.granted() != permission::CONTROL {
            return;
        }
        let mut control = session.subscribe_control();
        let deadline = Instant::now() + FEATURES_WAIT;
        let mut early: Vec<RecvStream> = Vec::new();
        loop {
            if session.peer_features().has(FEATURE_FILE_TRANSFER) {
                break;
            }
            if Instant::now() >= deadline {
                tracing::debug!("对端未宣告文件传输特性位，被控端跳过文件引擎装配");
                return;
            }
            tokio::select! {
                _ = tokio::time::sleep(FEATURES_POLL) => {}
                recv = stream_rx.recv() => match recv {
                    Some(recv) => early.push(recv),
                    None => return,
                },
            }
        }

        if let Some(svc_ctx) = service_ctx {
            run_service_gated_file_loop(session, control, stream_rx, early, stage_coord, svc_ctx)
                .await;
            return;
        }

        let receive = match receive_dir() {
            Ok(dir) => dir,
            Err(err) => {
                tracing::warn!(kind = %err.kind(), "接收目录不可用，被控端不起文件引擎");
                return;
            }
        };
        let browse_root = user_home_dir().unwrap_or_else(|| receive.clone());
        let (events_tx, mut events_rx) = mpsc::channel::<FileEvent>(FILE_EVENTS_QUEUE);
        let cfg = FileEngineConfig {
            receive_dir: receive,
            browse_root,
            granted_control: true,
        };
        let engine = match FileEngine::new(
            Arc::new(Arc::clone(&session)) as Arc<dyn FileTransport>,
            session.peer_features(),
            cfg,
            events_tx,
        ) {
            Ok(engine) => engine,
            Err(_) => {
                tracing::warn!("被控端文件引擎拒绝启动：缺少控制权限");
                return;
            }
        };

        let stage_for_events = stage_coord.clone();
        tokio::spawn(async move {
            while let Some(event) = events_rx.recv().await {
                match event {
                    FileEvent::Update(view) => {
                        tracing::debug!(name = %view.name, state = ?view.state, "被控端文件传输更新");
                        if let Some(sc) = &stage_for_events {
                            sc.on_transfer_update(&view).await;
                        }
                    }
                    FileEvent::Listing(_) => tracing::debug!("被控端目录列表已答复"),
                    FileEvent::OpResult { .. } => tracing::debug!("被控端文件操作已答复"),
                    FileEvent::Notice(_) => tracing::debug!("被控端文件传输提示"),
                }
            }
        });

        for recv in early {
            engine.on_stream(recv);
        }
        tracing::info!("被控端文件引擎已就绪");

        loop {
            tokio::select! {
                msg = control.recv() => match msg {
                    Ok(msg) => {
                        engine.on_control(&msg);
                        if let ControlMessage::ClipboardStageFiles { batch_id, transfer_ids } = msg
                            && let Some(sc) = &stage_coord
                        {
                            sc.on_stage_files(batch_id, transfer_ids, &engine).await;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(skipped, "被控端文件控制订阅落后");
                    }
                    Err(_) => break,
                },
                recv = stream_rx.recv() => match recv {
                    Some(recv) => engine.on_stream(recv),
                    None => break,
                },
            }
        }
    })
}

/// Checks whether a local filesystem path is a directory (used in tests).
#[cfg(test)]
pub(crate) fn path_is_dir(p: &std::path::Path) -> bool {
    std::fs::metadata(p).map(|m| m.is_dir()).unwrap_or(false)
}

async fn reply_file_control_refusal(
    session: &Arc<ControlledSession>,
    msg: &ControlMessage,
    reason: String,
) {
    match msg {
        ControlMessage::FileBrowse { path, .. } => {
            let _ = session
                .send_control(ControlMessage::FileListing(FileListing {
                    path: path.clone(),
                    error: reason,
                    truncated: false,
                    entries: Vec::new(),
                }))
                .await;
        }
        ControlMessage::FileMkdir { request_id, .. }
        | ControlMessage::FilePull { request_id, .. } => {
            let _ = session
                .send_control(ControlMessage::FileOpResult {
                    request_id: *request_id,
                    error: reason,
                })
                .await;
        }
        ControlMessage::FileOffer { transfer_id, .. } => {
            let _ = session
                .send_control(ControlMessage::FileAnswer {
                    transfer_id: *transfer_id,
                    accepted: false,
                    resume_offset: 0,
                    reason: Some(yq_core::protocol::FileReject::IoFailed),
                })
                .await;
        }
        ControlMessage::ClipboardStageFiles { batch_id, .. } => {
            let _ = session
                .send_control(ControlMessage::ClipboardFilesMounted {
                    batch_id: *batch_id,
                    ok: false,
                    message: reason,
                })
                .await;
        }
        _ => {}
    }
}

fn ensure_service_user_file_engine(
    session: &Arc<ControlledSession>,
    stage_coord: &Option<Arc<ControlledClipboardStageCoordinator>>,
    svc_ctx: &crate::service_ipc::ServiceAgentContext,
    active: &mut Option<(PathBuf, Arc<FileEngine>)>,
) -> Result<(PathBuf, Arc<FileEngine>), String> {
    let profile_dir = match svc_ctx.ensure_unlocked_user_desktop() {
        Ok(dir) => dir,
        Err(reason) => {
            // Drop any previously mounted engine immediately so in-flight transfers
            // cannot continue after the workstation enters Winlogon lock screen.
            if let Some((_, old_eng)) = active.take() {
                for item in old_eng.snapshot() {
                    old_eng.cancel(item.id);
                }
            }
            return Err(reason);
        }
    };

    if let Some((cur_profile, eng)) = active.as_ref()
        && cur_profile == &profile_dir
    {
        // Re-verify `<USERPROFILE>\Downloads\YQdesk` reparse-point chain on reuse.
        let _ = svc_ctx.ensure_user_receive_dir_safe(&profile_dir)?;
        return Ok((cur_profile.clone(), Arc::clone(eng)));
    }

    let recv_dir = svc_ctx.ensure_user_receive_dir_safe(&profile_dir)?;

    let (events_tx, mut events_rx) = mpsc::channel::<FileEvent>(FILE_EVENTS_QUEUE);
    let cfg = FileEngineConfig {
        receive_dir: recv_dir,
        browse_root: profile_dir.clone(),
        granted_control: true,
    };
    let engine = FileEngine::new(
        Arc::new(Arc::clone(session)) as Arc<dyn FileTransport>,
        session.peer_features(),
        cfg,
        events_tx,
    )
    .map_err(|_| "被控端文件引擎拒绝启动：缺少控制权限".to_owned())?;

    let stage_for_events = stage_coord.clone();
    tokio::spawn(async move {
        while let Some(event) = events_rx.recv().await {
            if let FileEvent::Update(view) = event
                && let Some(sc) = &stage_for_events
            {
                sc.on_transfer_update(&view).await;
            }
        }
    });

    *active = Some((profile_dir.clone(), Arc::clone(&engine)));
    Ok((profile_dir, engine))
}

async fn run_service_gated_file_loop(
    session: Arc<ControlledSession>,
    mut control: tokio::sync::broadcast::Receiver<ControlMessage>,
    mut stream_rx: mpsc::Receiver<RecvStream>,
    early: Vec<RecvStream>,
    stage_coord: Option<Arc<ControlledClipboardStageCoordinator>>,
    svc_ctx: crate::service_ipc::ServiceAgentContext,
) {
    let mut active_engine: Option<(PathBuf, Arc<FileEngine>)> = None;

    for mut recv in early {
        match ensure_service_user_file_engine(&session, &stage_coord, &svc_ctx, &mut active_engine)
        {
            Ok((_, eng)) => eng.on_stream(recv),
            Err(_) => {
                let _ = recv.stop(0u32.into());
            }
        }
    }

    loop {
        tokio::select! {
            msg = control.recv() => match msg {
                Ok(msg) => {
                    let is_file_msg = matches!(
                        msg,
                        ControlMessage::FileBrowse { .. }
                            | ControlMessage::FileMkdir { .. }
                            | ControlMessage::FilePull { .. }
                            | ControlMessage::FileOffer { .. }
                            | ControlMessage::FileAnswer { .. }
                            | ControlMessage::FileCancel { .. }
                            | ControlMessage::FileDone { .. }
                            | ControlMessage::FileError { .. }
                            | ControlMessage::ClipboardStageFiles { .. }
                    );
                    if !is_file_msg {
                        continue;
                    }
                    let (profile_dir, engine) = match ensure_service_user_file_engine(
                        &session,
                        &stage_coord,
                        &svc_ctx,
                        &mut active_engine,
                    ) {
                        Ok(pair) => pair,
                        Err(lock_reason) => {
                            reply_file_control_refusal(&session, &msg, lock_reason).await;
                            continue;
                        }
                    };

                    let path_check = match &msg {
                        ControlMessage::FileBrowse { path, .. }
                        | ControlMessage::FileMkdir { path, .. } => {
                            svc_ctx.check_user_profile_boundary(path, &profile_dir, false)
                        }
                        ControlMessage::FilePull { path, .. } => {
                            svc_ctx.check_user_profile_boundary(path, &profile_dir, true)
                        }
                        _ => Ok(()),
                    };
                    if let Err(priv_reason) = path_check {
                        reply_file_control_refusal(&session, &msg, priv_reason).await;
                        continue;
                    }

                    engine.on_control(&msg);
                    if let ControlMessage::ClipboardStageFiles { batch_id, transfer_ids } = msg
                        && let Some(sc) = &stage_coord
                    {
                        sc.on_stage_files(batch_id, transfer_ids, &engine).await;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "服务态文件控制订阅落后");
                }
                Err(_) => break,
            },
            recv = stream_rx.recv() => match recv {
                Some(mut recv) => {
                    match ensure_service_user_file_engine(
                        &session,
                        &stage_coord,
                        &svc_ctx,
                        &mut active_engine,
                    ) {
                        Ok((_, eng)) => eng.on_stream(recv),
                        Err(_) => {
                            let _ = recv.stop(0u32.into());
                        }
                    }
                }
                None => break,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receive_dir_from_prefers_override_and_falls_back_to_downloads() {
        let home = Some(PathBuf::from(r"C:\Users\Alice"));
        assert_eq!(
            receive_dir_from(home.clone(), Some(OsString::from(r"D:\Recv"))),
            Some(PathBuf::from(r"D:\Recv"))
        );
        assert_eq!(
            receive_dir_from(home, None),
            Some(PathBuf::from(r"C:\Users\Alice\Downloads\YQdesk"))
        );
        assert_eq!(receive_dir_from(None, None), None);
    }

    #[test]
    fn transfer_id_hex_round_trips() {
        let id: TransferId = [
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60,
            0x70, 0xff,
        ];
        let hex = encode_transfer_id(&id);
        assert_eq!(hex, "0123456789abcdef10203040506070ff");
        assert_eq!(decode_transfer_id(&hex), Some(id));
        assert_eq!(decode_transfer_id("short"), None);
        assert_eq!(decode_transfer_id(&"zz".repeat(16)), None);
    }

    #[test]
    fn join_peer_path_preserves_windows_and_posix_separators() {
        assert_eq!(
            join_peer_path(r"C:\Users\Alice", "doc.txt"),
            r"C:\Users\Alice\doc.txt"
        );
        assert_eq!(join_peer_path(r"C:\", "doc.txt"), r"C:\doc.txt");
        assert_eq!(
            join_peer_path("/home/alice", "doc.txt"),
            "/home/alice/doc.txt"
        );
        assert_eq!(
            join_peer_path("/home/alice/", "doc.txt"),
            "/home/alice/doc.txt"
        );
    }

    #[test]
    fn validate_folder_name_rejects_traversal_and_separators() {
        assert_eq!(validate_folder_name("  项目资料 ").unwrap(), "项目资料");
        assert!(validate_folder_name("").is_err());
        assert!(validate_folder_name("..").is_err());
        assert!(validate_folder_name("a/b").is_err());
        assert!(validate_folder_name(r"a\b").is_err());
    }

    #[tokio::test]
    async fn dropping_directory_records_clear_notice_row() {
        use yq_core::testutil::connected_pair_announcing;

        let tmp = tempfile::tempdir().unwrap();
        let recv_override = tmp.path().join("ctrl_recv");
        std::fs::create_dir_all(&recv_override).unwrap();
        let sub_dir = tmp.path().join("folder_to_drop");
        std::fs::create_dir(&sub_dir).unwrap();
        assert!(path_is_dir(&sub_dir));

        // Connect against an older peer announcing `FEATURE_FILE_TRANSFER` WITHOUT `FEATURE_FOLDER_TRANSFER`.
        let (_controlled, controller) = connected_pair_announcing(
            permission::CONTROL,
            FEATURE_FILE_TRANSFER | FEATURE_FOLDER_TRANSFER,
            FEATURE_FILE_TRANSFER,
        )
        .await;
        let deadline = Instant::now() + Duration::from_secs(2);
        while !controller.peer_features().has(FEATURE_FILE_TRANSFER) {
            assert!(Instant::now() < deadline, "peer features timed out");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!controller.peer_features().has(FEATURE_FOLDER_TRANSFER));

        let state = Arc::new(AppState::default());
        let mut host = ControllerFileHost::new(Arc::clone(&state));
        host.attach_if_ready(&controller);
        host.handle_cmd(FileHostCmd::Send {
            paths: vec![sub_dir.to_string_lossy().into_owned()],
            mount_clipboard: false,
        })
        .await;

        let transfers = state.snapshot().session.file_transfer.transfers;
        assert_eq!(transfers.len(), 1);
        assert_eq!(transfers[0].name, DIR_DROP_NOTICE);
        assert_eq!(transfers[0].error, DIR_DROP_NOTICE);
        assert_eq!(transfers[0].state, "failed");
        assert_eq!(transfers[0].state_label, "失败");
        assert!(!transfers[0].can_cancel);
    }

    #[tokio::test]
    async fn sending_directory_to_modern_peer_packs_transfers_and_unpacks_on_controlled() {
        use yq_core::testutil::connected_pair_with_permission;
        use yq_core::transport::Incoming;

        let tmp = tempfile::tempdir().unwrap();
        let rem_recv = tmp.path().join("rem_recv");
        std::fs::create_dir_all(&rem_recv).unwrap();

        let src_dir = tmp.path().join("PanelSentFolder");
        std::fs::create_dir_all(src_dir.join("empty_child")).unwrap();
        std::fs::create_dir_all(src_dir.join("sub")).unwrap();
        std::fs::write(src_dir.join("sub").join("hello.txt"), b"panel folder send").unwrap();

        let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
        let deadline = Instant::now() + Duration::from_secs(2);
        while !controller.peer_features().has(FEATURE_FOLDER_TRANSFER)
            || !controlled.peer_features().has(FEATURE_FOLDER_TRANSFER)
        {
            assert!(
                Instant::now() < deadline,
                "folder feature negotiation timed out"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Attach controlled side engine with `rem_recv`.
        let (ev_tx, _ev_rx) = mpsc::channel(64);
        let rem_engine = FileEngine::new(
            Arc::new(Arc::clone(&controlled)) as Arc<dyn FileTransport>,
            controlled.peer_features(),
            FileEngineConfig {
                receive_dir: rem_recv.clone(),
                browse_root: rem_recv.clone(),
                granted_control: true,
            },
            ev_tx,
        )
        .unwrap();
        let mut rem_ctrl = controlled.subscribe_control();
        let rem_eng_ctrl = Arc::clone(&rem_engine);
        let t1 = tokio::spawn(async move {
            while let Ok(msg) = rem_ctrl.recv().await {
                rem_eng_ctrl.on_control(&msg);
            }
        });
        let rem_sess_inc = Arc::clone(&controlled);
        let rem_eng_inc = Arc::clone(&rem_engine);
        let t2 = tokio::spawn(async move {
            while let Ok(Some(inc)) = rem_sess_inc.next_incoming().await {
                if let Incoming::File(recv) = inc {
                    rem_eng_inc.on_stream(recv);
                }
            }
        });

        let state = Arc::new(AppState::default());
        let mut host = ControllerFileHost::new(Arc::clone(&state));
        host.attach_if_ready(&controller);
        host.handle_cmd(FileHostCmd::Send {
            paths: vec![src_dir.to_string_lossy().into_owned()],
            mount_clipboard: false,
        })
        .await;

        let wait_deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let rows = state.snapshot().session.file_transfer.transfers;
            if rows
                .iter()
                .any(|r| r.state == "done" && r.direction == "send")
            {
                break;
            }
            assert!(
                Instant::now() < wait_deadline,
                "folder send never completed: {rows:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let unpacked = rem_recv.join("PanelSentFolder");
        assert!(unpacked.join("empty_child").is_dir());
        assert_eq!(
            std::fs::read(unpacked.join("sub").join("hello.txt")).unwrap(),
            b"panel folder send"
        );
        assert!(
            std::fs::read_dir(&rem_recv)
                .unwrap()
                .filter_map(Result::ok)
                .all(|e| !e.file_name().to_string_lossy().ends_with(".yqdir"))
        );
        t1.abort();
        t2.abort();
    }

    #[tokio::test]
    async fn local_browse_and_back_history_update_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let child_dir = tmp.path().join("alpha_dir");
        std::fs::create_dir(&child_dir).unwrap();
        std::fs::write(child_dir.join("note.txt"), b"hello").unwrap();

        let state = Arc::new(AppState::default());
        let mut host = ControllerFileHost::new(Arc::clone(&state));
        // Browse into tempdir, then into child_dir, then back.
        let root_str = tmp.path().to_string_lossy().into_owned();
        let child_str = child_dir.to_string_lossy().into_owned();
        host.handle_cmd(FileHostCmd::BrowseLocal {
            path: root_str.clone(),
        })
        .await;
        // Allow blocking list_dir task to settle.
        for _ in 0..40 {
            if state.snapshot().session.file_transfer.local_path == root_str {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(state.snapshot().session.file_transfer.local_path, root_str);

        host.handle_cmd(FileHostCmd::BrowseLocal {
            path: child_str.clone(),
        })
        .await;
        for _ in 0..40 {
            if state.snapshot().session.file_transfer.local_path == child_str {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let snap_child = state.snapshot().session.file_transfer;
        assert_eq!(snap_child.local_path, child_str);
        assert!(snap_child.local_can_back);
        assert!(
            snap_child
                .local_entries
                .iter()
                .any(|e| e.name == "note.txt" && !e.is_dir)
        );

        host.handle_cmd(FileHostCmd::BackLocal).await;
        for _ in 0..40 {
            if state.snapshot().session.file_transfer.local_path == root_str {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(state.snapshot().session.file_transfer.local_path, root_str);
    }

    #[tokio::test]
    async fn service_gated_file_host_blocks_lock_screen_and_private_dir_and_recovers_on_login() {
        use yq_core::testutil::connected_pair_with_permission;
        use yq_core::transport::Incoming;

        let tmp = tempfile::tempdir().unwrap();
        let svc_root = tmp.path().join("ProgramDataYQdesk");
        let priv_dir = svc_root.join("private");
        let user_home = tmp.path().join("Users").join("Alice");
        std::fs::create_dir_all(&priv_dir).unwrap();
        std::fs::create_dir_all(&user_home).unwrap();
        std::fs::write(
            priv_dir.join("account.json"),
            b"{\"session_token\":\"secret\"}",
        )
        .unwrap();
        std::fs::write(user_home.join("readme.txt"), b"hello alice").unwrap();

        let unlocked = Arc::new(AtomicBool::new(false));
        let unlocked_probe = Arc::clone(&unlocked);
        let user_home_probe = user_home.clone();
        let svc_ctx =
            crate::service_ipc::ServiceAgentContext::with_fake_probe(priv_dir.clone(), move || {
                if unlocked_probe.load(Ordering::Acquire) {
                    Ok(user_home_probe.clone())
                } else {
                    Err(crate::service_ipc::SERVICE_LOCKED_REFUSAL_MSG.to_owned())
                }
            });

        let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
        let deadline = Instant::now() + Duration::from_secs(2);
        while !controller.peer_features().has(FEATURE_FILE_TRANSFER)
            || !controlled.peer_features().has(FEATURE_FILE_TRANSFER)
        {
            assert!(Instant::now() < deadline, "features timed out");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let (stream_tx, stream_rx) = mpsc::channel(16);
        let file_task = spawn_controlled_file_task_with_service(
            Arc::clone(&controlled),
            stream_rx,
            None,
            Some(svc_ctx),
        );
        let incoming_pump = tokio::spawn({
            let controlled = Arc::clone(&controlled);
            async move {
                while let Ok(Some(inc)) = controlled.next_incoming().await {
                    if let Incoming::File(recv) = inc {
                        let _ = stream_tx.send(recv).await;
                    }
                }
            }
        });

        let mut ctrl_rx = controller.subscribe_control();

        // 1. While locked: FileBrowse, FileMkdir, FilePull, and FileOffer must ALL be refused!
        controller
            .send_control(ControlMessage::FileBrowse {
                request_id: 1,
                path: String::new(),
            })
            .await
            .unwrap();
        let reply1 = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(ControlMessage::FileListing(listing)) = ctrl_rx.recv().await {
                    break listing;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(reply1.error, crate::service_ipc::SERVICE_LOCKED_REFUSAL_MSG);
        assert!(reply1.entries.is_empty());

        controller
            .send_control(ControlMessage::FileOffer {
                transfer_id: [7u8; 16],
                name: "evil.exe".into(),
                size: 4,
                sha256: [0u8; 32],
                chunk_len: 65536,
                streams: 1,
            })
            .await
            .unwrap();
        let offer_ans = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(ControlMessage::FileAnswer {
                    transfer_id,
                    accepted,
                    ..
                }) = ctrl_rx.recv().await
                    && transfer_id == [7u8; 16]
                {
                    break accepted;
                }
            }
        })
        .await
        .unwrap();
        assert!(!offer_ans, "FileOffer while locked must be rejected");

        // 2. User logs in on desktop -> browse empty path lists `user_home`, NOT system32!
        unlocked.store(true, Ordering::Release);
        controller
            .send_control(ControlMessage::FileBrowse {
                request_id: 2,
                path: String::new(),
            })
            .await
            .unwrap();
        let reply2 = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(ControlMessage::FileListing(listing)) = ctrl_rx.recv().await {
                    break listing;
                }
            }
        })
        .await
        .unwrap();
        assert!(reply2.error.is_empty(), "got err: {}", reply2.error);
        assert_eq!(PathBuf::from(&reply2.path), user_home);
        assert!(reply2.entries.iter().any(|e| e.name == "readme.txt"));
        assert!(user_home.join("Downloads").join("YQdesk").is_dir());

        // 3. Even while logged in, browsing or pulling `private` (or pulling parent `svc_root`) is blocked!
        controller
            .send_control(ControlMessage::FileBrowse {
                request_id: 3,
                path: priv_dir.to_string_lossy().into_owned(),
            })
            .await
            .unwrap();
        let priv_browse = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(ControlMessage::FileListing(listing)) = ctrl_rx.recv().await {
                    break listing;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(
            priv_browse.error,
            crate::service_ipc::SERVICE_PRIVATE_PATH_REFUSAL_MSG
        );

        controller
            .send_control(ControlMessage::FilePull {
                request_id: 4,
                path: svc_root.to_string_lossy().into_owned(),
            })
            .await
            .unwrap();
        let priv_pull = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(ControlMessage::FileOpResult {
                    request_id: 4,
                    error,
                }) = ctrl_rx.recv().await
                {
                    break error;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(
            priv_pull,
            crate::service_ipc::SERVICE_PRIVATE_PATH_REFUSAL_MSG
        );

        // 4. Attempting to browse outside the logged-in user's profile is also blocked!
        let other_dir = tmp.path().join("Users").join("OtherUser");
        std::fs::create_dir_all(&other_dir).unwrap();
        controller
            .send_control(ControlMessage::FileBrowse {
                request_id: 5,
                path: other_dir.to_string_lossy().into_owned(),
            })
            .await
            .unwrap();
        let outside_browse = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Ok(ControlMessage::FileListing(listing)) = ctrl_rx.recv().await {
                    break listing;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(
            outside_browse.error,
            crate::service_ipc::SERVICE_PROFILE_BOUNDARY_REFUSAL_MSG
        );

        // 5. Reparse point on `<USERPROFILE>\Downloads` or `Downloads\YQdesk` is rejected!
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let victim = tmp.path().join("victim_dl");
            std::fs::create_dir_all(&victim).unwrap();
            let dl_yq = user_home.join("Downloads").join("YQdesk");
            std::fs::remove_dir_all(&dl_yq).unwrap();
            let st = std::process::Command::new("cmd.exe")
                .args([
                    "/C",
                    "mklink",
                    "/J",
                    &dl_yq.to_string_lossy(),
                    &victim.to_string_lossy(),
                ])
                .creation_flags(0x0800_0000)
                .status()
                .unwrap();
            assert!(st.success());

            controller
                .send_control(ControlMessage::FileBrowse {
                    request_id: 6,
                    path: String::new(),
                })
                .await
                .unwrap();
            let junc_reply = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let Ok(ControlMessage::FileListing(listing)) = ctrl_rx.recv().await {
                        break listing;
                    }
                }
            })
            .await
            .unwrap();
            assert!(
                junc_reply.error.contains("重解析点"),
                "expected reparse point rejection, got: {}",
                junc_reply.error
            );
            std::fs::remove_dir(&dl_yq).unwrap();
        }

        file_task.abort();
        incoming_pump.abort();
    }
}
