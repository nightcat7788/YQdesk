//! Bidirectional file-transfer host wiring for `yq-ffi`:
//! - Controller side: local/remote directory browsing with back history,
//!   remote mkdir, file send/pull/cancel, drag-and-drop directory notice,
//!   500 ms snapshot reconciliation into [`AppState`], and native folder reveal.
//! - Controlled side: bounded `FEATURE_FILE_TRANSFER` wait + `FileEngine`
//!   control & stream pumps mirroring `crates/yq-app-desktop/src/controlled.rs`.

use std::collections::BTreeMap;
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
    FEATURE_ULTRA_FILE_TRANSFER, FileListing, TransferId, permission,
};
use yq_core::transport::controlled::ControlledSession;
use yq_core::transport::controller::ControllerSession;

use crate::clipboard_host::{ControlledClipboardStageCoordinator, ControllerClipboardCoordinator};
use crate::file_resume::{
    ReconnectTransfers, TransferResumeRegistry, TransferSource, transfer_action_flags,
};
use crate::state::{AppState, DirectoryEntries, TransferItemSnapshot};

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
    Pause {
        id: String,
    },
    Resume {
        id: String,
    },
    Retry {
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

fn map_transfer_view(
    view: &TransferView,
    peer_ultra: bool,
    has_retry_source: bool,
) -> TransferItemSnapshot {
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
    let (can_pause, can_resume, can_retry) =
        transfer_action_flags(view, peer_ultra, has_retry_source);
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
        can_pause,
        can_resume,
        can_retry,
        is_folder: view.is_folder,
    }
}

// Keep recent back navigation per pane without retaining every directory
// visited during a long remote session. Account for long peer paths by bytes.
const HISTORY_PATHS: usize = 128;
const HISTORY_BYTES: usize = 256 * 1024;

#[derive(Default)]
struct BrowseHistory {
    paths: std::collections::VecDeque<Box<str>>,
    bytes: usize,
}

impl BrowseHistory {
    fn push(&mut self, path: String) {
        if path.len() > HISTORY_BYTES {
            return;
        }
        while self.paths.len() >= HISTORY_PATHS || self.bytes + path.len() > HISTORY_BYTES {
            if let Some(old) = self.paths.pop_front() {
                self.bytes -= old.len();
            }
        }
        self.bytes += path.len();
        self.paths.push_back(path.into_boxed_str());
    }

    fn pop(&mut self) -> Option<String> {
        let path = self.paths.pop_back()?;
        self.bytes -= path.len();
        Some(path.into_string())
    }

    fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }
}

#[derive(Default)]
struct FileHostShared {
    local_path: String,
    local_history: BrowseHistory,
    remote_path: String,
    remote_history: BrowseHistory,
    pending_remote_push: Option<String>,
    notices: Vec<TransferItemSnapshot>,
    resume_registry: TransferResumeRegistry,
    preparing: BTreeMap<TransferId, (TransferView, tokio::task::JoinHandle<()>)>,
    pull_dispatch: Vec<tokio::task::JoinHandle<()>>,
    paused: Vec<(TransferView, TransferSource)>,
}

/// Controller-side file-transfer host bound to one active remote session.
pub struct ControllerFileHost {
    state: Arc<AppState>,
    clipboard: Option<Arc<ControllerClipboardCoordinator>>,
    shared: Arc<Mutex<FileHostShared>>,
    notice_seq: Arc<AtomicU64>,
    local_browse_gen: Arc<AtomicU64>,
    pending_mkdir_refresh: Arc<AtomicBool>,
    pending_reconnect_resume: Vec<TransferSource>,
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
            pending_reconnect_resume: Vec::new(),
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
                            apply_remote_listing(&state, &shared, &notice_seq, listing);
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
        let to_resume = std::mem::take(&mut self.pending_reconnect_resume);
        if !to_resume.is_empty() {
            self.replay_transfer_sources(to_resume);
        }
    }

    /// Collects incomplete, non-user-cancelled transfers prior to a transient
    /// disconnect so `controller_host.rs` can seamlessly resume them after
    /// reconnect (preserving `.part.yq` and `tree_sync` checkpoints).
    pub fn take_incomplete_sources_for_reconnect(&self) -> ReconnectTransfers {
        let mut shared = lock_shared(&self.shared);
        let views = tracked_views(&shared, self.engine.as_deref());
        let mut out = ReconnectTransfers {
            paused: shared.paused.clone(),
            automatic: self.pending_reconnect_resume.clone(),
        };
        out.merge(
            shared
                .resume_registry
                .collect_incomplete_for_reconnect(&views),
        );
        out
    }

    /// Schedules transfers collected before a transient disconnect to resume as
    /// soon as the session's `FileEngine` attaches.
    pub fn queue_reconnect_resume(&mut self, plan: ReconnectTransfers) {
        let ReconnectTransfers {
            automatic: sources,
            paused,
        } = plan;
        if !paused.is_empty() {
            lock_shared(&self.shared).paused = paused;
            reconcile_transfers(&self.state, &self.shared, self.engine.as_deref());
        }
        if sources.is_empty() {
            return;
        }
        if self.engine.is_some() {
            self.replay_transfer_sources(sources);
        } else {
            for src in sources {
                if !self.pending_reconnect_resume.contains(&src) {
                    self.pending_reconnect_resume.push(src);
                }
            }
        }
    }

    fn take_held(&self, tid: TransferId) -> Option<TransferSource> {
        let mut shared = lock_shared(&self.shared);
        let position = shared.paused.iter().position(|(v, _)| v.id == tid)?;
        Some(shared.paused.remove(position).1)
    }

    fn replay_transfer_sources(&self, sources: Vec<TransferSource>) {
        for src in sources {
            match src {
                TransferSource::LocalSend {
                    path,
                    mount_clipboard,
                    ..
                } => {
                    self.handle_send_paths(&[path.to_string_lossy().into_owned()], mount_clipboard);
                }
                TransferSource::RemotePull { remote_path } => {
                    self.enqueue_pulls(vec![remote_path]);
                }
            }
        }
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
                self.enqueue_pulls(paths);
            }
            FileHostCmd::Cancel { id } => {
                if id.starts_with("notice-") {
                    lock_shared(&self.shared)
                        .notices
                        .retain(|item| item.id != id);
                    reconcile_transfers(&self.state, &self.shared, self.engine.as_deref());
                    return;
                }
                if let Some(tid) = decode_transfer_id(&id)
                    && self.take_held(tid).is_some()
                {
                    reconcile_transfers(&self.state, &self.shared, self.engine.as_deref());
                    return;
                }
                if let (Some(engine), Some(tid)) = (self.engine.as_ref(), decode_transfer_id(&id)) {
                    let preparing = {
                        let mut shared = lock_shared(&self.shared);
                        shared.resume_registry.mark_cancelled(tid);
                        shared.preparing.remove(&tid)
                    };
                    if let Some((_, task)) = preparing {
                        task.abort();
                        // A send can already be entering the engine. Wait for
                        // its future to stop before checking the real id.
                        let _ = task.await;
                    }
                    engine.cancel(tid);
                    reconcile_transfers(&self.state, &self.shared, Some(engine));
                    if let Some(cb) = &self.clipboard {
                        cb.reconcile_with_engine(engine);
                    }
                }
            }
            FileHostCmd::Pause { id } => {
                if let (Some(engine), Some(tid)) = (self.engine.as_ref(), decode_transfer_id(&id)) {
                    engine.set_paused(Some(tid), true);
                    reconcile_transfers(&self.state, &self.shared, Some(engine));
                }
            }
            FileHostCmd::Resume { id } => {
                if let (Some(engine), Some(tid)) = (self.engine.as_ref(), decode_transfer_id(&id)) {
                    if let Some(source) = self.take_held(tid) {
                        self.replay_transfer_sources(vec![source]);
                    } else {
                        engine.set_paused(Some(tid), false);
                    }
                    reconcile_transfers(&self.state, &self.shared, Some(engine));
                }
            }
            FileHostCmd::Retry { id } => {
                let Some(tid) = decode_transfer_id(&id) else {
                    return;
                };
                let source = lock_shared(&self.shared)
                    .resume_registry
                    .take_retry_source(tid);
                match source {
                    Some(src) => self.replay_transfer_sources(vec![src]),
                    None => {
                        let msg = "该传输项未记录源路径，无法重试".to_owned();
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
        }
    }

    fn enqueue_pulls(&self, paths: Vec<String>) {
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
            let pull = engine.prepare_pull(remote_path);
            lock_shared(&self.shared)
                .resume_registry
                .record_pending_pull(Arc::clone(&pull));
            let engine = Arc::clone(&engine);
            let state = Arc::clone(&self.state);
            let shared = Arc::clone(&self.shared);
            let notice_seq = Arc::clone(&self.notice_seq);
            let task = tokio::spawn(async move {
                if let Err(err) = engine.send_pull(pull).await {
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
            let mut shared = lock_shared(&self.shared);
            shared.pull_dispatch.retain(|job| !job.is_finished());
            shared.pull_dispatch.push(task);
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

        // Clipboard capability can disappear between the drop and dispatch.
        // Surface the actual destination and keep it stable on retries.
        if mount_clipboard {
            self.state.update(|s| {
                s.session.notice = "远端文件剪贴板不可用，已改为发送到远端接收目录".to_owned();
            });
        }
        for (target_path, is_dir) in seen_targets {
            let engine = Arc::clone(&engine);
            let state = Arc::clone(&self.state);
            let shared = Arc::clone(&self.shared);
            let notice_seq = Arc::clone(&self.notice_seq);
            let (tid, offer) = engine.prepare_send(target_path.clone(), is_dir);
            let preparing = TransferView {
                id: tid,
                dir: Direction::Send,
                name: target_path
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                size: 0,
                done: 0,
                state: TransferState::Waiting,
                error: None,
                local_path: None,
                queue_seq: u64::MAX,
                is_folder: is_dir,
            };
            let mut guard = lock_shared(&self.shared);
            guard
                .resume_registry
                .record_send(tid, target_path, is_dir, false);
            let task = tokio::spawn(async move {
                let res = offer.await;
                // Keep a closed connection's source until the disconnect
                // snapshot has picked it up. Old tasks cannot publish into
                // a new session after cancellation or teardown.
                if matches!(res, Err(yq_core::file::FileError::Closed))
                    || lock_shared(&shared).preparing.remove(&tid).is_none()
                {
                    return;
                }
                match res {
                    Ok(_) => reconcile_transfers(&state, &shared, Some(&engine)),
                    Err(err) => {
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
                    }
                }
            });
            guard.preparing.insert(tid, (preparing, task));
        }
        reconcile_transfers(&self.state, &self.shared, Some(&engine));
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
            let entries = DirectoryEntries::new(&listed.path, listed.entries);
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
        {
            let mut shared = lock_shared(&self.shared);
            for (_, (_, task)) in std::mem::take(&mut shared.preparing) {
                task.abort();
            }
            for task in shared.pull_dispatch.drain(..) {
                task.abort();
            }
        }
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
    listing: FileListing,
) {
    let entries = DirectoryEntries::new(&listing.path, listing.entries);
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
            s.session.file_transfer.remote_path = listing.path;
            s.session.file_transfer.remote_entries = entries;
            s.session.file_transfer.remote_error.clear();
        } else {
            s.session.file_transfer.remote_error = listing.error;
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
        can_pause: false,
        can_resume: false,
        can_retry: false,
        is_folder: false,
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

/// The engine may publish a real row before the preparing task returns.
/// Prefer that row and take both snapshots under the same host lock.
fn tracked_views(shared: &FileHostShared, engine: Option<&FileEngine>) -> Vec<TransferView> {
    let mut views = engine.map(FileEngine::snapshot).unwrap_or_default();
    for (tid, (view, _)) in &shared.preparing {
        if !views.iter().any(|v| &v.id == tid) {
            views.push(view.clone());
        }
    }
    views
}

fn reconcile_transfers(
    state: &Arc<AppState>,
    shared: &Arc<Mutex<FileHostShared>>,
    engine: Option<&FileEngine>,
) {
    let peer_ultra = engine.is_some_and(|e| e.peer_features().has(FEATURE_ULTRA_FILE_TRANSFER));
    let rows = {
        let mut guard = lock_shared(shared);
        let mut views = tracked_views(&guard, engine);
        views.sort_by_key(|v| v.queue_seq);
        guard.resume_registry.bind_views(&views);
        let mut rows = guard.notices.clone();
        rows.extend(
            guard
                .paused
                .iter()
                .map(|(v, _)| map_transfer_view(v, true, false)),
        );
        rows.extend(views.iter().map(|v| {
            let has_retry = guard.resume_registry.has_source(&v.id);
            let mut row = map_transfer_view(v, peer_ultra, has_retry);
            if guard.preparing.contains_key(&v.id) && v.state == TransferState::Waiting {
                row.state_label = "准备中".to_owned();
            }
            row
        }));
        rows
    };
    state.publish_transfers(rows);
}

// The host can be controlling another computer at the same time. Keep its
// inbound session's transfer rows separate from the controller's file drawer.
struct ControlledTransfers {
    state: Arc<AppState>,
    started_at_ms: Option<u64>,
    poll: tokio::time::Interval,
}

impl ControlledTransfers {
    fn new(state: Arc<AppState>) -> Self {
        let started_at_ms = state
            .lock()
            .controlled_session
            .as_ref()
            .map(|s| s.started_at_ms);
        let mut poll = tokio::time::interval(SNAPSHOT_POLL);
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        Self {
            state,
            started_at_ms,
            poll,
        }
    }

    // FileEvent is best-effort. Sample the current engine so dropped events
    // cannot strand the window at 99%, and retired service engines cannot write.
    fn publish(&self, views: &[TransferView], mut rows: Vec<TransferItemSnapshot>) {
        const MAX_ROWS: usize = 32;
        // A long send queue must not hide an incoming transfer that is moving.
        let mut selected: Vec<_> = views
            .iter()
            .filter(|v| v.state == TransferState::Transferring)
            .chain(
                views
                    .iter()
                    .filter(|v| matches!(v.state, TransferState::Waiting | TransferState::Paused)),
            )
            .chain(
                views
                    .iter()
                    .rev()
                    .filter(|v| matches!(v.state, TransferState::Done | TransferState::Failed)),
            )
            .take(MAX_ROWS.saturating_sub(rows.len()))
            .collect();
        selected.sort_unstable_by_key(|v| v.queue_seq);
        rows.extend(selected.into_iter().map(|view| {
            let mut row = map_transfer_view(view, false, false);
            // Only the basename may cross the service boundary. Native errors
            // can contain private paths, and controller buttons do not apply.
            row.name = view
                .name
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control())
                .take(255)
                .collect();
            row.local_path.clear();
            row.error.clear();
            row.can_open_folder = false;
            row.can_cancel = false;
            row.can_pause = false;
            row.can_resume = false;
            row
        }));
        let mut state = self.state.lock();
        if state.being_controlled
            && state
                .controlled_session
                .as_ref()
                .is_some_and(|s| !s.read_only && Some(s.started_at_ms) == self.started_at_ms)
            && state.controlled_transfers != rows
        {
            state.controlled_transfers = rows;
        }
    }
}

impl Drop for ControlledTransfers {
    fn drop(&mut self) {
        // A file pump can end before the media session. Do not strand its UI.
        self.publish(&[], Vec::new());
    }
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
    state: Arc<AppState>,
) -> tokio::task::JoinHandle<()> {
    let mut transfers = ControlledTransfers::new(state);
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
            run_service_gated_file_loop(
                session,
                control,
                stream_rx,
                early,
                stage_coord,
                svc_ctx,
                transfers,
            )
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
                _ = transfers.poll.tick() => {
                    let clipboard = stage_coord.as_ref().map(|sc| sc.virtual_transfers()).unwrap_or_default();
                    transfers.publish(&engine.snapshot(), clipboard);
                }
                msg = control.recv() => match msg {
                    Ok(msg) => {
                        engine.on_control(&msg);
                        match msg {
                            ControlMessage::ClipboardStageFiles {
                                batch_id,
                                transfer_ids,
                            } => {
                                if let Some(sc) = &stage_coord {
                                    sc.on_stage_files(batch_id, transfer_ids, &engine).await;
                                }
                            }
                            ControlMessage::ClipboardPullResumable { batch_id } => {
                                if let Some(sc) = stage_coord.clone() {
                                    let eng = Arc::clone(&engine);
                                    tokio::spawn(async move {
                                        sc.on_pull_resumable(batch_id, eng).await;
                                    });
                                } else {
                                    let _ = session
                                        .send_control(ControlMessage::ClipboardFilesMounted {
                                            batch_id,
                                            ok: false,
                                            message: "当前会话不支持断点续传剪贴板拉取".to_owned(),
                                        })
                                        .await;
                                }
                            }
                            _ => {}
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
        ControlMessage::FileOffer { transfer_id, .. }
        | ControlMessage::FileUltraOffer { transfer_id, .. }
        | ControlMessage::FileTreeOffer { transfer_id, .. } => {
            let _ = session
                .send_control(ControlMessage::FileAnswer {
                    transfer_id: *transfer_id,
                    accepted: false,
                    resume_offset: 0,
                    reason: Some(yq_core::protocol::FileReject::IoFailed),
                })
                .await;
        }
        ControlMessage::ClipboardStageFiles { batch_id, .. }
        | ControlMessage::ClipboardPullResumable { batch_id } => {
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

fn current_file_profile(
    svc_ctx: &crate::service_ipc::ServiceAgentContext,
    active: &mut Option<(PathBuf, Arc<FileEngine>)>,
) -> Result<PathBuf, String> {
    let profile = svc_ctx.ensure_unlocked_user_desktop();
    if let Some((_, engine)) = active.take_if(|(path, _)| profile.as_ref().ok() != Some(path)) {
        // Retire the engine on lock or user switch, but preserve resumable parts
        // from previously failed transfers.
        for item in engine.snapshot() {
            if !matches!(item.state, TransferState::Done | TransferState::Failed) {
                engine.cancel(item.id);
            }
        }
    }
    profile
}

fn ensure_service_user_file_engine(
    session: &Arc<ControlledSession>,
    stage_coord: &Option<Arc<ControlledClipboardStageCoordinator>>,
    svc_ctx: &crate::service_ipc::ServiceAgentContext,
    active: &mut Option<(PathBuf, Arc<FileEngine>)>,
) -> Result<(PathBuf, Arc<FileEngine>), String> {
    let profile_dir = current_file_profile(svc_ctx, active)?;
    if let Some((cur_profile, eng)) = active.as_ref() {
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
    engine.set_io_guard(svc_ctx.make_io_impersonation_guard());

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
    mut transfers: ControlledTransfers,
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
            _ = transfers.poll.tick() => {
                // No control messages arrive while a transfer is paused or
                // waiting for its peer. A lock must still clear the old rows.
                let mut views = active_engine.as_ref()
                    .map(|(_, engine)| engine.snapshot()).unwrap_or_default();
                let mut clipboard = stage_coord.as_ref().map(|sc| sc.virtual_transfers()).unwrap_or_default();
                if !views.is_empty() || !clipboard.is_empty() {
                    if current_file_profile(&svc_ctx, &mut active_engine).is_err() {
                        clipboard.clear();
                    }
                    if active_engine.is_none() {
                        views.clear();
                    }
                }
                transfers.publish(&views, clipboard);
            },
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
                            | ControlMessage::FileSetPaused { .. }
                            | ControlMessage::FileUltraOffer { .. }
                            | ControlMessage::FileSegmentVerify { .. }
                            | ControlMessage::FileTreeOffer { .. }
                            | ControlMessage::FileTreeNeedBatch { .. }
                            | ControlMessage::ClipboardStageFiles { .. }
                            | ControlMessage::ClipboardPullResumable { .. }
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
                        ControlMessage::FileOffer { name, .. }
                        | ControlMessage::FileUltraOffer { name, .. }
                        | ControlMessage::FileTreeOffer { root_name: name, .. } => {
                            svc_ctx
                                .ensure_user_receive_dir_safe(&profile_dir)
                                .and_then(|recv_dir| {
                                    let dest = recv_dir.join(name);
                                    svc_ctx.check_user_profile_boundary(
                                        &dest.to_string_lossy(),
                                        &profile_dir,
                                        false,
                                    )
                                })
                        }
                        _ => Ok(()),
                    };
                    if let Err(priv_reason) = path_check {
                        reply_file_control_refusal(&session, &msg, priv_reason).await;
                        continue;
                    }

                    engine.on_control(&msg);
                    match msg {
                        ControlMessage::ClipboardStageFiles {
                            batch_id,
                            transfer_ids,
                        } => {
                            if let Some(sc) = &stage_coord {
                                sc.on_stage_files(batch_id, transfer_ids, &engine).await;
                            }
                        }
                        ControlMessage::ClipboardPullResumable { batch_id } => {
                            if let Some(sc) = stage_coord.clone() {
                                let eng = Arc::clone(&engine);
                                tokio::spawn(async move {
                                    sc.on_pull_resumable(batch_id, eng).await;
                                });
                            } else {
                                reply_file_control_refusal(
                                    &session,
                                    &ControlMessage::ClipboardPullResumable { batch_id },
                                    "当前会话不支持断点续传剪贴板拉取".to_owned(),
                                )
                                .await;
                            }
                        }
                        _ => {}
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
#[path = "file_host_tests.rs"]
mod tests;
