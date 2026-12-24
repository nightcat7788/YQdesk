//! 文件传输的应用侧入口：接收目录、拖放过滤、文件窗口与引擎的装配，以及
//! 会话侧的两处接线（控制中心叶子与拖放；设备页回调走子进程，见
//! `controlled.rs`）。被控端没有界面，它的装配在 `controlled.rs`（Task 11）。

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;
use yq_core::file::browse::list_dir;
use yq_core::file::{
    Direction, FileEngine, FileEngineConfig, FileEvent, FileTransport, TransferState, TransferView,
};
use yq_core::protocol::{FEATURE_FILE_TRANSFER, FileListing, PeerFeatures, TransferId, permission};
use yq_core::transport::controller::ControllerSession;

use crate::ui::{BrowserEntry, FileWindowHandle, StreamWindowHandle, TransferRow};

/// 纯函数，只算路径，不碰文件系统（测试不碰环境变量，模式同
/// [`crate::paths::data_dir_from`]）：有 `override_dir`
/// （`YQDESK_DOWNLOAD_DIR`）就是它；否则是 `home` 下的 `Downloads\YQdesk`；
/// 两者皆缺是 `None`。
pub fn receive_dir_from(home: Option<PathBuf>, override_dir: Option<OsString>) -> Option<PathBuf> {
    match override_dir {
        Some(dir) => Some(PathBuf::from(dir)),
        None => home.map(|home| home.join("Downloads").join("YQdesk")),
    }
}

/// 读 `%USERPROFILE%` 与 `YQDESK_DOWNLOAD_DIR` 再调 [`receive_dir_from`]；
/// 目录不存在就建（幂等）。
pub fn receive_dir() -> std::io::Result<PathBuf> {
    let dir = receive_dir_from(
        std::env::var_os("USERPROFILE").map(PathBuf::from),
        std::env::var_os("YQDESK_DOWNLOAD_DIR"),
    )
    .ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "%USERPROFILE% 未设置，无法定位文件接收目录",
        )
    })?;
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// 一侧浏览器「返回」的历史（裁决 R-2B-13）：进入新路径前把来路压栈，
/// 返回弹出上一条来路。空历史不可后退（「返回」按钮灰），后退动不了。
#[derive(Default)]
pub struct PathHistory {
    stack: Vec<String>,
}

impl PathHistory {
    /// 进入新路径前调用：把当前所在路径（来路）压进栈。
    pub fn push(&mut self, from: &str) {
        self.stack.push(from.to_string());
    }

    /// 弹出上一条来路；空历史返回 `None`（后退不动）。
    pub fn back(&mut self) -> Option<String> {
        self.stack.pop()
    }

    /// 历史非空，「返回」按钮可用。
    pub fn can_back(&self) -> bool {
        !self.stack.is_empty()
    }
}

/// 从一次拖放的路径里挑出可发送的普通文件：目录与不存在项剔除（R-2B-3：
/// v1 只发文件，拖进来的文件夹给明确拒绝提示），按出现次序去重。
pub fn droppable_files(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = Vec::new();
    for path in paths {
        let is_file = std::fs::metadata(path)
            .map(|m| m.is_file())
            .unwrap_or(false);
        if is_file && !files.contains(path) {
            files.push(path.clone());
        }
    }
    files
}

/// 窗口一侧浏览器的状态：路径、条目、历史。界面从不自改（Rust 是唯一的
/// 真值），勾选也在这里翻。
#[derive(Default)]
struct BrowserSide {
    path: String,
    entries: Vec<BrowserEntry>,
    history: PathHistory,
}

/// 文件窗口的界面状态：两侧浏览器、通知行（拖不动的与远端操作失败的在
/// 传输列表里记一行失败）、传输行行号到传输 id 的映射、远端浏览的待压来
/// 路（Task 10 复审 N-2：来路要等列表成功才进历史，失败的浏览不留幽灵
/// 历史）。界面回调（界面线程）与泵（运行时线程）都要碰它，锁只护住取
/// 放，从不跨 await 持有。
struct FileUiState {
    local: BrowserSide,
    remote: BrowserSide,
    notices: Vec<TransferRow>,
    row_ids: Vec<TransferId>,
    pending_remote_push: Option<String>,
}

/// 传输列表的对账节奏（Task 6 复审：引擎事件只是提示、随时会丢，连 Done
/// 也会丢——列表从 snapshot() 重排，事件只当"立刻对账一次"的提示）。
const SNAPSHOT_POLL: Duration = Duration::from_millis(500);

/// 文件窗口在界面线程上建好交回的限时。
const FILE_WINDOW_BUILD_BOUND: Duration = Duration::from_secs(5);

/// 把引擎的一条传输快照映射成传输列表的一行。状态字是界面的六个词之一
/// （.slint 按字面匹配「失败」挑危险红）；`running` 盖住 暂停/取消（暂停
/// 行的按钮由 transfer-pause 翻成继续）；`has-location` 用快照的本地路径。
fn transfer_row(view: &TransferView) -> TransferRow {
    let state_text = match (view.dir, view.state) {
        (_, TransferState::Waiting) => "等待中",
        (_, TransferState::Transferring) => "传输中",
        (_, TransferState::Paused) => "已暂停",
        (Direction::Send, TransferState::Done) => "已发送",
        (Direction::Recv, TransferState::Done) => "已接收",
        (_, TransferState::Failed) => "失败",
    };
    let running = matches!(
        view.state,
        TransferState::Waiting | TransferState::Transferring | TransferState::Paused
    );
    let path = view.local_path.clone().unwrap_or_default();
    let (send_path, recv_path) = match view.dir {
        Direction::Send => (path, String::new()),
        Direction::Recv => (String::new(), path),
    };
    let progress = if view.size == 0 {
        0.0
    } else {
        (view.done as f32 / view.size as f32).min(1.0)
    };
    TransferRow {
        name: view.name.clone().into(),
        state: state_text.into(),
        progress,
        done: view.state == TransferState::Done,
        // ✓ 的颜色按方向（§7）：已发送主色蓝、已接收在线绿。
        ok: view.dir == Direction::Send,
        size: format_size(view.size).into(),
        send_path: send_path.into(),
        recv_path: recv_path.into(),
        running,
        has_location: view.local_path.is_some(),
    }
}

/// 排出传输列表的行序（裁决 R-2B-14）：按引擎的入队序号 `queue_seq` 稳定
/// 排序——等待行在列表里的先后就是用户排队的先后，随机的传输 id 不再决
/// 定次序。引擎快照自己也按 `queue_seq` 排；这里再排一道，纯函数把同一
/// 个真相钉住，喂给窗口模型的就是这个次序。
pub fn ordered_transfer_rows(mut views: Vec<TransferView>) -> Vec<TransferView> {
    views.sort_by_key(|view| view.queue_seq);
    views
}

/// 引擎的目录条目映射成浏览器条目（勾选归 Rust，进来都是没勾的）。
fn browser_entries(entries: &[yq_core::protocol::FileEntry]) -> Vec<BrowserEntry> {
    entries
        .iter()
        .map(|entry| BrowserEntry {
            name: entry.name.clone().into(),
            is_dir: entry.is_dir,
            size: if entry.is_dir {
                "".into()
            } else {
                format_size(entry.size).into()
            },
            modified: format_modified(entry.modified_ms).into(),
            selected: false,
        })
        .collect()
}

/// 字节数的人话（大小列）：B 起步，KB 起一位小数。
fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let value = bytes as f64;
    let (size, unit) = if value < KB * KB {
        (value / KB, "KB")
    } else if value < KB * KB * KB {
        (value / (KB * KB), "MB")
    } else if value < KB * KB * KB * KB {
        (value / (KB * KB * KB), "GB")
    } else {
        (value / (KB * KB * KB * KB), "TB")
    };
    format!("{size:.1} {unit}")
}

/// Unix 毫秒 → "YYYY-MM-DD HH:MM"（UTC；std 拿不到本地时区，跨机器的对
/// 端时间本来也没有共同的本地说法；0 显示为空）。civil_from_days 是
/// Howard Hinnant 的天数折年月日算法。
fn format_modified(ms: u64) -> String {
    if ms == 0 {
        return String::new();
    }
    let secs = (ms / 1000) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (hour, minute) = ((rem / 3600) as u32, ((rem % 3600) / 60) as u32);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}")
}

fn lock_ui(state: &Mutex<FileUiState>) -> std::sync::MutexGuard<'_, FileUiState> {
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 传输列表的行号 → 传输 id：通知行排在最前、只占行不占 id（失败的一行
/// 没有可暂停的传输）。
fn row_transfer_id(ui: &FileUiState, row: usize) -> Option<TransferId> {
    if row < ui.notices.len() {
        return None;
    }
    ui.row_ids.get(row - ui.notices.len()).copied()
}

/// 列本机目录（不走网络）：阻塞的 read_dir 丢给 blocking 线程，结果写回
/// 状态与窗口。`record_history`：用户发起的进入（enter/上级/回车提交）压
/// 来路进栈，初装、刷新与后退不压（裁决 R-2B-13）。
async fn list_local_dir(
    state: &Arc<Mutex<FileUiState>>,
    window: &FileWindowHandle,
    dir: PathBuf,
    record_history: bool,
) {
    let listed = match tokio::task::spawn_blocking(move || list_dir(&dir)).await {
        Ok(listing) => listing,
        Err(error) => {
            tracing::warn!(error = %error, "本机目录列表任务没有跑完");
            return;
        }
    };
    let entries = browser_entries(&listed.entries);
    let can_back;
    {
        let mut ui = lock_ui(state);
        let from = ui.local.path.clone();
        if record_history && !from.is_empty() {
            ui.local.history.push(&from);
        }
        ui.local.path = listed.path.clone();
        ui.local.entries = entries.clone();
        can_back = ui.local.history.can_back();
    }
    window.set_local_path(listed.path.clone());
    window.set_local_entries(entries);
    window.set_local_loading(false);
    window.set_local_can_back(can_back);
}

/// 对端的列表回来（FileListing）：路径、条目、历史可用位一次喂窗口。
/// path 为空 = 对端主目录（R-2B-9），列表的 path 字段带真实绝对路径。
fn apply_remote_listing(
    state: &Arc<Mutex<FileUiState>>,
    window: &FileWindowHandle,
    engine: Option<&FileEngine>,
    listing: &FileListing,
) {
    let entries = browser_entries(&listing.entries);
    let can_back;
    {
        let mut ui = lock_ui(state);
        // 来路在列表成功落地时才进历史（Task 10 复审 N-2）：带着来路的浏
        // 览失败（error 非空）就丢掉待压的来路，不留一条只会原路重浏览一
        // 遍的幽灵「返回」。刷新与后退本来就不带待压来路。
        if let Some(origin) = ui.pending_remote_push.take()
            && listing.error.is_empty()
        {
            ui.remote.history.push(&origin);
        }
        ui.remote.path = listing.path.clone();
        ui.remote.entries = entries.clone();
        can_back = ui.remote.history.can_back();
    }
    window.set_remote_path(listing.path.clone());
    window.set_remote_entries(entries);
    window.set_remote_loading(false);
    window.set_remote_can_back(can_back);
    if listing.truncated {
        push_notice(state, window, engine, "远端目录条目太多，列表已截断".into());
    }
}

/// 传输列表里记一行失败（目录拖放、远端操作失败这一类不进引擎的通知；
/// Review Focus 第 1 行的先例：本端传输列表记一行失败给用户看）。名字列
/// 放整句，列宽会截尾，句子写短。
fn push_notice(
    state: &Arc<Mutex<FileUiState>>,
    window: &FileWindowHandle,
    engine: Option<&FileEngine>,
    text: String,
) {
    {
        let mut ui = lock_ui(state);
        ui.notices.push(TransferRow {
            name: text.into(),
            state: "失败".into(),
            progress: 0.0,
            done: false,
            ok: false,
            size: "".into(),
            send_path: "".into(),
            recv_path: "".into(),
            running: false,
            has_location: false,
        });
    }
    rebuild_transfers(state, window, engine);
}

/// 从引擎快照对账传输列表并喂窗口（引擎不在——还没装配好——就只喂通知
/// 行）。汇总句按参考的措辞（已发送/已接收 N 个文件），数两向完任务的行。
fn rebuild_transfers(
    state: &Arc<Mutex<FileUiState>>,
    window: &FileWindowHandle,
    engine: Option<&FileEngine>,
) {
    // 快照先按入队序号排好再喂（裁决 R-2B-14）：等待行按用户排队的先后。
    let snapshot = engine
        .map(FileEngine::snapshot)
        .map(ordered_transfer_rows)
        .unwrap_or_default();
    let (rows, sent_done, recv_done) = {
        let mut ui = lock_ui(state);
        let mut rows: Vec<TransferRow> = ui.notices.clone();
        ui.row_ids.clear();
        for view in &snapshot {
            ui.row_ids.push(view.id);
            rows.push(transfer_row(view));
        }
        let sent_done = snapshot
            .iter()
            .filter(|v| v.dir == Direction::Send && v.state == TransferState::Done)
            .count();
        let recv_done = snapshot
            .iter()
            .filter(|v| v.dir == Direction::Recv && v.state == TransferState::Done)
            .count();
        (rows, sent_done, recv_done)
    };
    let mut summary_parts: Vec<String> = Vec::new();
    if sent_done > 0 {
        summary_parts.push(format!("已发送 {sent_done} 个文件"));
    }
    if recv_done > 0 {
        summary_parts.push(format!("已接收 {recv_done} 个文件"));
    }
    window.set_transfers(rows);
    window.set_transfer_summary(summary_parts.join("，"));
}

/// 在资源管理器里选中该文件（「打开位置」）。经 Win32 原生 Shell API
/// `SHOpenFolderAndSelectItems` 在短后台线程打开，避免拼接 `explorer /select,`
/// 带来的逗号/空格参数注入，也不阻塞界面线程。
fn open_location(path: &str) {
    let target = PathBuf::from(path);
    let spawned = std::thread::Builder::new()
        .name("open-location".into())
        .spawn(move || {
            if let Err(error) = yq_platform_windows::open_folder_and_select(&target) {
                tracing::warn!(error = %error, "打开位置没有成功");
            }
        });
    if let Err(error) = spawned {
        tracing::warn!(error = %error, "打开位置线程没有起起来");
    }
}

/// 文件会话的把手：close() 中止泵、藏起文件窗口、摘掉拖放处理器。随会话
/// 生灭——flow 的收尾与中心条目的清理都会调它；实现 `Drop` 兜底，防止装配
/// 竞态下丢弃把手时泄漏泵任务与窗口。
pub struct FileSessionHandle {
    pumps: Vec<tokio::task::JoinHandle<()>>,
    file_window: FileWindowHandle,
    stream_window: StreamWindowHandle,
    closed: std::sync::atomic::AtomicBool,
}

impl FileSessionHandle {
    /// 会话收尾：幂等中止泵、藏起文件窗口、摘掉串流窗口拖放处理器。
    pub fn close(&self) {
        if self.closed.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        for pump in &self.pumps {
            pump.abort();
        }
        let file_window = self.file_window.clone();
        self.stream_window.with_component(move |_| {
            crate::stream_input::remove_drop_target();
            if let Err(error) = file_window.hide() {
                tracing::debug!(error = %error, "文件窗口藏起时已经不在");
            }
        });
    }

    /// 窗口重新可见（控制中心的叶子再点一次）。
    fn show(&self) {
        let file_window = self.file_window.clone();
        self.stream_window.with_component(move |_| {
            if let Err(error) = file_window.show() {
                tracing::debug!(error = %error, "文件窗口亮起时已经不在");
            }
        });
    }
}

impl Drop for FileSessionHandle {
    fn drop(&mut self) {
        self.close();
    }
}

/// 把窗口、引擎与泵接到一起（会话建立后在运行时线程调用；控制中心的点
/// 击经运行时派发到这里）。起引擎、两条接线泵（控制订阅 → on_control；
/// next_file_stream → on_stream）与事件泵（FileEvent → 窗口模型），并在
/// 界面线程上建/显文件窗口、注册全部回调、把拖放处理器挂进 stream_input
/// 的既有 winit 钩子（R-2B-5：一个窗口只有一个钩子，拖放搭输入钩子的车）。
///
/// 引擎只在两道闸都过时启动（R-2B-12）：本端会话真的拿到了 CONTROL 授予
/// （`session.permission()`，绝不硬编码），对端宣告了 FEATURE_FILE_TRANSFER
/// （调用方传入的快照——等宣告记到账后再读，被控端接线的有限等待是参照
/// 形状）。少任何一道：不起引擎，返回 Err，控制中心的叶子保持灰。
pub fn attach_file_session(
    session: Arc<ControllerSession>,
    peer: PeerFeatures,
    stream_window: StreamWindowHandle,
) -> Result<FileSessionHandle, String> {
    let granted = session.permission() == permission::CONTROL;
    if !granted {
        return Err("本会话没有被授予控制权，文件传输不可用".into());
    }
    if !peer.has(FEATURE_FILE_TRANSFER) {
        return Err("对端不支持文件传输".into());
    }
    let receive = receive_dir().map_err(|error| {
        // io 错误的文本可能带着本机绝对路径：日志只记错误的种类。
        tracing::warn!(kind = %error.kind(), "文件接收目录定位失败");
        "无法定位文件接收目录".to_string()
    })?;
    // 本机浏览器的起点：自己的主目录（不走网络，纯本地列目录）。浏览根
    // 是对端空路径浏览本机时的落点（对称的少用路径），缺主目录就用接收
    // 目录顶上——总之是绝对路径（R-2B-9 的相对路径拒绝）。
    let local_start = std::env::var_os("USERPROFILE").map(PathBuf::from);
    let browse_root = local_start.clone().unwrap_or_else(|| receive.clone());
    let (events_tx, mut events_rx) = mpsc::channel::<FileEvent>(64);
    let cfg = FileEngineConfig {
        receive_dir: receive,
        browse_root,
        // 授予来自会话的真实授予，绝不硬编码（R-2B-12 的结构闸）。
        granted_control: granted,
    };
    let engine = FileEngine::new(
        Arc::new(Arc::clone(&session)) as Arc<dyn FileTransport>,
        peer,
        cfg,
        events_tx.clone(),
    )
    .map_err(|error| format!("文件引擎没有启动起来：{error}"))?;

    // 拖放处理器：钩子把 DroppedFile 的路径投进来，运行时线程里过滤、逐个
    // offer（目录与不存在项走 Notice 事件，窗口的传输列表记一行失败）。
    let (drop_tx, mut drop_rx) = mpsc::unbounded_channel::<PathBuf>();

    // 界面状态：两侧浏览器、通知行、行号到 id 的映射。
    let ui_state = Arc::new(Mutex::new(FileUiState {
        local: BrowserSide::default(),
        remote: BrowserSide::default(),
        notices: Vec::new(),
        row_ids: Vec::new(),
        pending_remote_push: None,
    }));

    // 窗口与回调在界面线程上建（FileWindowHandle::new 与 on_* 只能在那
    // 里调）；建好把句柄交回来。事件循环已停（串流窗口关了）按失败收场。
    let (built_tx, built_rx) = std::sync::mpsc::channel::<Result<FileWindowHandle, String>>();
    {
        let state = Arc::clone(&ui_state);
        let runtime = tokio::runtime::Handle::current();
        let engine = Arc::clone(&engine);
        let drop_tx = drop_tx.clone();
        stream_window.with_component(move |_| {
            let outcome =
                build_and_wire_file_window(&state, &runtime, &engine, drop_tx, local_start.clone());
            let _ = built_tx.send(outcome);
        });
    }
    let file_window = match built_rx.recv_timeout(FILE_WINDOW_BUILD_BOUND) {
        Ok(Ok(handle)) => handle,
        Ok(Err(message)) => return Err(message),
        Err(_) => return Err("文件窗口没有在限时内建好".into()),
    };

    let mut pumps: Vec<tokio::task::JoinHandle<()>> = Vec::new();
    // 泵一：控制订阅 → 引擎（File* 变体是引擎的下行，其余它自己滤掉）。
    {
        let engine = Arc::clone(&engine);
        let mut control = session.subscribe_control();
        pumps.push(tokio::spawn(async move {
            loop {
                match control.recv().await {
                    Ok(msg) => engine.on_control(&msg),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        tracing::debug!(n, "文件会话的控制订阅跟不上，丢了旧消息");
                    }
                    Err(_) => break,
                }
            }
        }));
    }
    // 泵二：钩子分派来的 File 流 → 引擎。会话关（file_rx 的发件端掉）即退。
    {
        let engine = Arc::clone(&engine);
        let session = Arc::clone(&session);
        pumps.push(tokio::spawn(async move {
            while let Some(recv) = session.next_file_stream().await {
                engine.on_stream(recv);
            }
        }));
    }
    // 泵三（事件泵）：事件只当提示——到达时立刻从快照对账一次，每 500 ms
    // 再兜底对账（Update/Done 被丢也能自愈）。列表的次序按引擎的入队序号
    // queue_seq 排（裁决 R-2B-14）：等待行就是用户排队的先后。
    {
        let engine = Arc::clone(&engine);
        let state = Arc::clone(&ui_state);
        let window = file_window.clone();
        pumps.push(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(SNAPSHOT_POLL);
            loop {
                let event = tokio::select! {
                    event = events_rx.recv() => match event {
                        Some(event) => event,
                        None => break,
                    },
                    _ = ticker.tick() => {
                        rebuild_transfers(&state, &window, Some(&engine));
                        continue;
                    }
                };
                match event {
                    FileEvent::Update(_) => {}
                    FileEvent::Listing(listing) => {
                        apply_remote_listing(&state, &window, Some(&engine), &listing)
                    }
                    FileEvent::OpResult { error, .. } => {
                        if !error.is_empty() {
                            push_notice(
                                &state,
                                &window,
                                Some(&engine),
                                format!("远端操作失败：{error}"),
                            );
                        }
                    }
                    FileEvent::Notice(text) => push_notice(&state, &window, Some(&engine), text),
                }
                rebuild_transfers(&state, &window, Some(&engine));
            }
        }));
    }
    // 拖放泵：钩子一次交来一个路径（winit 的 DroppedFile 每个文件一条事
    // 件）；droppable_files 过滤，真文件逐个 offer（进了引擎的出站队列，
    // R-2B-11），目录与不存在项经 Notice 事件记一行失败（名字，不带本机
    // 绝对路径）。
    {
        let notices = events_tx.clone();
        pumps.push(tokio::spawn(async move {
            while let Some(path) = drop_rx.recv().await {
                if droppable_files(std::slice::from_ref(&path)).is_empty() {
                    // 盘符根（D:\）这类路径没有文件名成分：提示整条路径，
                    // 不让拖放无声无息（R-2B-3 的明确拒绝；路径是界面显示，
                    // 不是日志，Task 10 复审 N-1）。
                    let name = path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.to_string_lossy().into_owned());
                    let text = format!("「{name}」不是可发送的文件（拖放暂只收文件）");
                    let _ = notices.try_send(FileEvent::Notice(text));
                    continue;
                }
                let engine = Arc::clone(&engine);
                tokio::spawn(async move {
                    if let Err(error) = engine.offer(path).await {
                        tracing::debug!(error = %error, "拖放文件的 offer 没有发出去");
                    }
                });
            }
        }));
    }

    if let Err(error) = file_window.show() {
        tracing::debug!(error = %error, "文件窗口亮起时已经不在");
    }
    Ok(FileSessionHandle {
        pumps,
        file_window,
        stream_window,
        closed: std::sync::atomic::AtomicBool::new(false),
    })
}

/// 在界面线程上建文件窗口、注册全部回调、装拖放处理器，并喂初值（本机
/// 浏览器从主目录起，远程等对端主目录的列表回来）。回调不在界面线程上
/// 做网络与磁盘：需要时经运行时句柄派发，结果经窗口的 setter 回来
/// （setter 自己再派发回界面线程）。
#[allow(clippy::too_many_arguments)]
fn build_and_wire_file_window(
    state: &Arc<Mutex<FileUiState>>,
    runtime: &tokio::runtime::Handle,
    engine: &Arc<FileEngine>,
    drop_tx: mpsc::UnboundedSender<PathBuf>,
    local_start: Option<PathBuf>,
) -> Result<FileWindowHandle, String> {
    // 拖放处理器挂进 stream_input 的既有钩子槽（界面线程上的 thread_local）。
    crate::stream_input::install_drop_target(drop_tx);
    let file_window =
        FileWindowHandle::new().map_err(|error| format!("文件窗口创建失败：{error}"))?;
    file_window.set_title_text("文件传输".into());

    // —— 本机浏览器 ——
    {
        let state = Arc::clone(state);
        let window = file_window.clone();
        runtime.spawn(async move {
            if let Some(dir) = local_start {
                list_local_dir(&state, &window, dir, false).await;
            } else {
                window.set_local_loading(false);
            }
        });
    }
    file_window.on_local_refresh({
        let state = Arc::clone(state);
        let window = file_window.clone();
        let runtime = runtime.clone();
        move || {
            let state = Arc::clone(&state);
            let window = window.clone();
            runtime.spawn(async move {
                let dir = lock_ui(&state).local.path.clone();
                if !dir.is_empty() {
                    list_local_dir(&state, &window, PathBuf::from(&dir), false).await;
                }
            });
        }
    });
    file_window.on_local_back({
        let state = Arc::clone(state);
        let window = file_window.clone();
        let runtime = runtime.clone();
        move || {
            let state = Arc::clone(&state);
            let window = window.clone();
            runtime.spawn(async move {
                let target = {
                    let mut ui = lock_ui(&state);
                    ui.local.history.back()
                };
                if let Some(path) = target {
                    list_local_dir(&state, &window, PathBuf::from(&path), false).await;
                }
            });
        }
    });
    file_window.on_local_up({
        let state = Arc::clone(state);
        let window = file_window.clone();
        let runtime = runtime.clone();
        move || {
            let state = Arc::clone(&state);
            let window = window.clone();
            runtime.spawn(async move {
                let target = {
                    let ui = lock_ui(&state);
                    Path::new(&ui.local.path).parent().map(Path::to_path_buf)
                };
                if let Some(dir) = target {
                    list_local_dir(&state, &window, dir, true).await;
                }
            });
        }
    });
    file_window.on_local_enter({
        let state = Arc::clone(state);
        let window = file_window.clone();
        let runtime = runtime.clone();
        move |row| {
            let state = Arc::clone(&state);
            let window = window.clone();
            runtime.spawn(async move {
                let target = {
                    let ui = lock_ui(&state);
                    ui.local
                        .entries
                        .get(row as usize)
                        .filter(|e| e.is_dir)
                        .map(|e| Path::new(&ui.local.path).join(&e.name))
                };
                if let Some(dir) = target {
                    list_local_dir(&state, &window, dir, true).await;
                }
            });
        }
    });
    file_window.on_local_path_edited({
        let state = Arc::clone(state);
        let window = file_window.clone();
        let runtime = runtime.clone();
        move |text| {
            let state = Arc::clone(&state);
            let window = window.clone();
            let typed = text.to_string();
            runtime.spawn(async move {
                list_local_dir(&state, &window, PathBuf::from(&typed), true).await;
            });
        }
    });
    file_window.on_local_new_folder({
        let state = Arc::clone(state);
        let window = file_window.clone();
        let runtime = runtime.clone();
        move || {
            let state = Arc::clone(&state);
            let window = window.clone();
            runtime.spawn(async move {
                let dir = lock_ui(&state).local.path.clone();
                if dir.is_empty() {
                    return;
                }
                let dir = PathBuf::from(&dir);
                // 名字避开同名：collision_free 给「新建文件夹 (2)」这样的后缀。
                let name = yq_core::file::collision_free(&dir, "新建文件夹");
                if let Err(error) = std::fs::create_dir(dir.join(&name)) {
                    tracing::warn!(kind = %error.kind(), "本机新建文件夹没有成功");
                }
                list_local_dir(&state, &window, dir, false).await;
            });
        }
    });
    file_window.on_local_toggle({
        let state = Arc::clone(state);
        let window = file_window.clone();
        move |row| {
            let (entries, sending_possible) = {
                let mut ui = lock_ui(&state);
                if let Some(entry) = ui.local.entries.get_mut(row as usize) {
                    entry.selected = !entry.selected;
                }
                let possible = ui.local.entries.iter().any(|e| e.selected);
                (ui.local.entries.clone(), possible)
            };
            window.set_local_entries(entries);
            window.set_sending_possible(sending_possible);
        }
    });

    // —— 远程浏览器（走引擎；列表经事件泵回来）——
    {
        let engine = Arc::clone(engine);
        let runtime = runtime.clone();
        runtime.spawn(async move {
            // path 为空 = 对端主目录（R-2B-9：拿着 CONTROL 授予的对端可以
            // 点名任何绝对路径；主目录由对端自己的浏览根解释）。
            if let Err(error) = engine.browse(String::new()).await {
                tracing::debug!(error = %error, "对端主目录的浏览请求没有发出去");
            }
        });
    }
    file_window.set_remote_loading(true);
    file_window.on_remote_refresh({
        let engine = Arc::clone(engine);
        let state = Arc::clone(state);
        let runtime = runtime.clone();
        move || {
            let engine = Arc::clone(&engine);
            let path = lock_ui(&state).remote.path.clone();
            runtime.spawn(async move {
                if let Err(error) = engine.browse(path).await {
                    tracing::debug!(error = %error, "远端刷新没有发出去");
                }
            });
        }
    });
    file_window.on_remote_back({
        let engine = Arc::clone(engine);
        let state = Arc::clone(state);
        let window = file_window.clone();
        let runtime = runtime.clone();
        move || {
            let engine = Arc::clone(&engine);
            let state = Arc::clone(&state);
            let window = window.clone();
            runtime.spawn(async move {
                let (target, can_back) = {
                    let mut ui = lock_ui(&state);
                    (ui.remote.history.back(), ui.remote.history.can_back())
                };
                window.set_remote_can_back(can_back);
                if let Some(path) = target
                    && let Err(error) = engine.browse(path).await
                {
                    tracing::debug!(error = %error, "远端后退没有发出去");
                }
            });
        }
    });
    file_window.on_remote_up({
        let engine = Arc::clone(engine);
        let state = Arc::clone(state);
        let runtime = runtime.clone();
        move || {
            let engine = Arc::clone(&engine);
            let state = Arc::clone(&state);
            runtime.spawn(async move {
                let (target, origin) = {
                    let ui = lock_ui(&state);
                    let parent = Path::new(&ui.remote.path)
                        .parent()
                        .map(|p| p.to_string_lossy().into_owned());
                    let origin = parent.as_ref().map(|_| ui.remote.path.clone());
                    (parent, origin)
                };
                if let Some(path) = target {
                    if let Some(origin) = origin {
                        // 来路等列表成功才进历史（Task 10 复审 N-2）。
                        lock_ui(&state).pending_remote_push = Some(origin);
                    }
                    if let Err(error) = engine.browse(path).await {
                        tracing::debug!(error = %error, "远端上级没有发出去");
                    }
                }
            });
        }
    });
    file_window.on_remote_enter({
        let engine = Arc::clone(engine);
        let state = Arc::clone(state);
        let runtime = runtime.clone();
        move |row| {
            let engine = Arc::clone(&engine);
            let state = Arc::clone(&state);
            runtime.spawn(async move {
                let target = {
                    let ui = lock_ui(&state);
                    ui.remote
                        .entries
                        .get(row as usize)
                        .filter(|e| e.is_dir)
                        .map(|e| {
                            Path::new(&ui.remote.path)
                                .join(&e.name)
                                .to_string_lossy()
                                .into_owned()
                        })
                };
                let Some(path) = target else {
                    return;
                };
                {
                    // 来路等列表成功才进历史（Task 10 复审 N-2）。
                    let mut ui = lock_ui(&state);
                    ui.pending_remote_push = Some(ui.remote.path.clone());
                }
                if let Err(error) = engine.browse(path).await {
                    tracing::debug!(error = %error, "远端进入没有发出去");
                }
            });
        }
    });
    file_window.on_remote_path_edited({
        let engine = Arc::clone(engine);
        let state = Arc::clone(state);
        let runtime = runtime.clone();
        move |text| {
            let engine = Arc::clone(&engine);
            let state = Arc::clone(&state);
            let typed = text.to_string();
            runtime.spawn(async move {
                {
                    // 来路等列表成功才进历史（Task 10 复审 N-2）。
                    let mut ui = lock_ui(&state);
                    ui.pending_remote_push = Some(ui.remote.path.clone());
                }
                if let Err(error) = engine.browse(typed).await {
                    tracing::debug!(error = %error, "远端路径提交没有发出去");
                }
            });
        }
    });
    file_window.on_remote_new_folder({
        let engine = Arc::clone(engine);
        let state = Arc::clone(state);
        let runtime = runtime.clone();
        move || {
            let engine = Arc::clone(&engine);
            let state = Arc::clone(&state);
            runtime.spawn(async move {
                let path = lock_ui(&state).remote.path.clone();
                // 对端建完由它自己的结果说话（OpResult / 新列表），这里不
                // 预测新路径；成功后用户刷新或进目录都能看到。
                if let Err(error) = engine.mkdir(path).await {
                    tracing::debug!(error = %error, "远端新建文件夹没有发出去");
                }
            });
        }
    });
    file_window.on_remote_toggle({
        let state = Arc::clone(state);
        let window = file_window.clone();
        move |row| {
            let (entries, pulling_possible) = {
                let mut ui = lock_ui(&state);
                if let Some(entry) = ui.remote.entries.get_mut(row as usize) {
                    entry.selected = !entry.selected;
                }
                let possible = ui.remote.entries.iter().any(|e| e.selected);
                (ui.remote.entries.clone(), possible)
            };
            window.set_remote_entries(entries);
            window.set_pulling_possible(pulling_possible);
        }
    });

    // —— 发送 ——
    file_window.on_send_to_remote({
        let engine = Arc::clone(engine);
        let state = Arc::clone(state);
        let window = file_window.clone();
        let runtime = runtime.clone();
        move || {
            let (picked, entries) = {
                let mut ui = lock_ui(&state);
                let picked: Vec<(String, bool)> = ui
                    .local
                    .entries
                    .iter()
                    .filter(|e| e.selected)
                    .map(|e| (e.name.to_string(), e.is_dir))
                    .collect();
                for entry in &mut ui.local.entries {
                    entry.selected = false;
                }
                let entries = ui.local.entries.clone();
                (picked, entries)
            };
            window.set_local_entries(entries);
            window.set_sending_possible(false);
            for (name, is_dir) in picked {
                if is_dir {
                    // R-2B-3：文件夹不给传，明确拒绝（传输列表记一行失败）。
                    push_notice(
                        &state,
                        &window,
                        Some(&engine),
                        format!("文件夹「{name}」不能发送（暂只支持文件）"),
                    );
                    continue;
                }
                let path = {
                    let ui = lock_ui(&state);
                    Path::new(&ui.local.path)
                        .join(&name)
                        .to_string_lossy()
                        .into_owned()
                };
                let engine = Arc::clone(&engine);
                runtime.spawn(async move {
                    if let Err(error) = engine.offer(PathBuf::from(path)).await {
                        tracing::debug!(error = %error, "发送的 offer 没有发出去");
                    }
                });
            }
        }
    });
    file_window.on_send_to_local({
        let engine = Arc::clone(engine);
        let state = Arc::clone(state);
        let window = file_window.clone();
        let runtime = runtime.clone();
        move || {
            let (picked, entries) = {
                let mut ui = lock_ui(&state);
                let picked: Vec<String> = ui
                    .remote
                    .entries
                    .iter()
                    .filter(|e| e.selected)
                    .map(|e| {
                        Path::new(&ui.remote.path)
                            .join(&e.name)
                            .to_string_lossy()
                            .into_owned()
                    })
                    .collect();
                for entry in &mut ui.remote.entries {
                    entry.selected = false;
                }
                let entries = ui.remote.entries.clone();
                (picked, entries)
            };
            window.set_remote_entries(entries);
            window.set_pulling_possible(false);
            for path in picked {
                let engine = Arc::clone(&engine);
                runtime.spawn(async move {
                    if let Err(error) = engine.pull(path).await {
                        tracing::debug!(error = %error, "拉取的请求没有发出去");
                    }
                });
            }
        }
    });

    // —— 传输列表 ——
    file_window.on_transfer_pause({
        let engine = Arc::clone(engine);
        let state = Arc::clone(state);
        let runtime = runtime.clone();
        move |row| {
            let engine = Arc::clone(&engine);
            let state = Arc::clone(&state);
            runtime.spawn(async move {
                let id = {
                    let ui = lock_ui(&state);
                    row_transfer_id(&ui, row as usize)
                };
                let Some(id) = id else { return };
                // 暂停行同按钮翻继续（Task 9 报告留给 Task 10 的开关语义）。
                let paused = engine
                    .snapshot()
                    .iter()
                    .find(|v| v.id == id)
                    .is_some_and(|v| v.state != TransferState::Paused);
                engine.set_paused(Some(id), paused);
            });
        }
    });
    file_window.on_transfer_cancel({
        let engine = Arc::clone(engine);
        let state = Arc::clone(state);
        let runtime = runtime.clone();
        move |row| {
            let engine = Arc::clone(&engine);
            let state = Arc::clone(&state);
            runtime.spawn(async move {
                let id = {
                    let ui = lock_ui(&state);
                    row_transfer_id(&ui, row as usize)
                };
                if let Some(id) = id {
                    engine.cancel(id);
                }
            });
        }
    });
    file_window.on_transfer_open_location({
        let engine = Arc::clone(engine);
        let state = Arc::clone(state);
        move |row| {
            // 行的本地路径（快照里发行的源路径、收行的落地路径）拿来开位
            // 置；通知行与已清掉的行没有位置可开，无事可做。这个回调不做
            // 异步：explorer 自己起进程，列表数据从快照读一次就够。
            let id = {
                let ui = lock_ui(&state);
                row_transfer_id(&ui, row as usize)
            };
            let Some(id) = id else { return };
            if let Some(view) = engine.snapshot().iter().find(|v| v.id == id)
                && let Some(path) = &view.local_path
            {
                open_location(path);
            }
        }
    });
    file_window.on_transfer_clear_done({
        let engine = Arc::clone(engine);
        let state = Arc::clone(state);
        let window = file_window.clone();
        move || {
            engine.clear_finished();
            lock_ui(&state).notices.clear();
            rebuild_transfers(&state, &window, Some(&engine));
        }
    });
    file_window.on_pause_all({
        let engine = Arc::clone(engine);
        move || engine.set_paused(None, true)
    });
    file_window.on_resume_all({
        let engine = Arc::clone(engine);
        move || engine.set_paused(None, false)
    });
    file_window.on_cancel_all({
        let engine = Arc::clone(engine);
        let runtime = runtime.clone();
        move || {
            let engine = Arc::clone(&engine);
            runtime.spawn(async move {
                for view in engine.snapshot() {
                    if !matches!(view.state, TransferState::Done | TransferState::Failed) {
                        engine.cancel(view.id);
                    }
                }
            });
        }
    });
    file_window.on_start_drag({
        let window = file_window.clone();
        move || {
            if let Some(ui) = window.component().upgrade() {
                use slint::ComponentHandle as _;
                use slint::winit_030::WinitWindowAccessor as _;
                let _ = ui
                    .window()
                    .with_winit_window(|winit_window| winit_window.drag_window());
            }
        }
    });
    file_window.on_close_requested({
        let window = file_window.clone();
        move || {
            if let Err(error) = window.hide() {
                tracing::debug!(error = %error, "文件窗口藏起时已经不在");
            }
        }
    });

    rebuild_transfers(state, &file_window, Some(engine));
    Ok(file_window)
}

/// 控制中心「更多 › 文件传输」叶子的接线状态：可用位（授予 CONTROL 且对
/// 端宣告了特性位，接线后由有限等待定夺）、会话与对端快照、运行时句柄、
/// 串流窗口句柄与装配好的文件会话把手。只在界面线程上读写（center_items
/// 与中心动作都在那里跑）。
struct CenterEntry {
    available: Cell<bool>,
    /// 已装配过：再点只把窗口亮回来，不重复起引擎。
    attached: Cell<bool>,
    /// 装配失败的原因（Task 10 复审 SF2）：装配不出去只记日志，人就只能
    /// 看着一盏点不亮的灰叶子——失败原因写进叶子的 note（center_items
    /// 读），下一次装配成功就清掉。
    note: RefCell<String>,
    session: Arc<ControllerSession>,
    peer: PeerFeatures,
    runtime: tokio::runtime::Handle,
    stream_window: StreamWindowHandle,
    handle: RefCell<Option<FileSessionHandle>>,
}

thread_local! {
    /// 本进程当前（唯一）会话的中心条目。子进程架构里一个主控端进程一条
    /// 会话；主窗口进程没有会话，条目永远是空。
    static CENTER_ENTRY: RefCell<Option<CenterEntry>> = const { RefCell::new(None) };
}

/// 控制中心叶子的可用位（`center_items` 读）。没有接线或宣告还没等到：
/// 不可用（叶子灰着）。
pub fn center_leaf_available() -> bool {
    CENTER_ENTRY.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|entry| entry.available.get())
    })
}

/// 控制中心叶子的失败原因（`center_items` 读，填叶子的 note）：装配失败
/// 时人得知道为什么什么都打不开（Task 10 复审 SF2）。只在界面线程上读。
pub fn center_leaf_note() -> String {
    CENTER_ENTRY.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|entry| entry.note.borrow().clone())
            .unwrap_or_default()
    })
}

/// 接线（flow 在等到对端宣告后调，界面线程上）：记下这条会话的文件入口，
/// 可用位按调用方的定夺落地（授予与宣告都过才亮）。
pub fn install_center_entry(
    session: Arc<ControllerSession>,
    peer: PeerFeatures,
    runtime: tokio::runtime::Handle,
    stream_window: StreamWindowHandle,
) {
    CENTER_ENTRY.with(|slot| {
        // 防御（Task 10 复审 N-4）：覆写前把旧条目装配好的文件会话收掉。
        // 单 flow 单条目的架构里不会发生，但无声覆写会漏掉旧条目的泵——
        // 不变量写在本地，两行的事。
        if let Some(entry) = slot.borrow().as_ref()
            && let Some(handle) = entry.handle.borrow().as_ref()
        {
            handle.close();
        }
        *slot.borrow_mut() = Some(CenterEntry {
            available: Cell::new(true),
            attached: Cell::new(false),
            note: RefCell::new(String::new()),
            session,
            peer,
            runtime,
            stream_window,
            handle: RefCell::new(None),
        });
    });
}

/// 控制中心的叶子点了（stream_panel 的分派臂 → 这里）：第一次装配起
/// [`attach_file_session`]，之后只把窗口亮回来。只在界面线程上可调——
/// `CENTER_ENTRY` 是界面线程的 thread-local，别的线程上读到的是空槽、
/// 什么都不发生（Task 10 复审 R1：设备页的自动打开曾栽在这一步，修成在
/// 装条目的同一个界面线程闭包里调用）。
pub fn open_from_center() {
    let target = CENTER_ENTRY.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|entry| entry.stream_window.clone())
    });
    let Some(stream_window) = target else {
        return;
    };
    stream_window.with_component(|_| open_from_center_on_ui());
}

/// 界面线程上的装配入口（[`open_from_center`] 的落点）。
fn open_from_center_on_ui() {
    CENTER_ENTRY.with(|slot| {
        let guard = slot.borrow();
        let Some(entry) = guard.as_ref() else {
            return;
        };
        if !entry.available.get() {
            tracing::debug!("文件传输的叶子点了，但这条会话不可用");
            return;
        }
        if entry.attached.get() {
            if let Some(handle) = entry.handle.borrow().as_ref() {
                handle.show();
            }
            return;
        }
        entry.attached.set(true);
        let session = Arc::clone(&entry.session);
        let peer = entry.peer;
        let runtime = entry.runtime.clone();
        let attach_window = entry.stream_window.clone();
        let back_window = entry.stream_window.clone();
        drop(guard);
        runtime.spawn(async move {
            let outcome = attach_file_session(session, peer, attach_window);
            let (handle, failure) = match outcome {
                Ok(handle) => (Some(handle), None),
                Err(reason) => (None, Some(reason)),
            };
            if let Some(reason) = &failure {
                tracing::warn!(reason, "文件会话没有装配起来");
            }
            // 把手交回中心条目（界面线程）；装配失败把"已装配"旗放回去
            // （下次点还能再试），失败原因写进叶子的 note（Task 10 复审
            // SF2：人得知道为什么什么都打不开）；装配成功清掉旧原因。
            back_window.with_component(move |_| {
                CENTER_ENTRY.with(|slot| {
                    let guard = slot.borrow();
                    let Some(entry) = guard.as_ref() else {
                        return;
                    };
                    match handle {
                        Some(handle) => {
                            *entry.handle.borrow_mut() = Some(handle);
                            *entry.note.borrow_mut() = String::new();
                            if let Some(handle) = entry.handle.borrow().as_ref() {
                                handle.show();
                            }
                        }
                        None => {
                            entry.attached.set(false);
                            if let Some(reason) = &failure {
                                *entry.note.borrow_mut() = reason.clone();
                            }
                        }
                    }
                });
            });
        });
    });
}

/// 会话收尾（flow 离开时调）：关掉装配好的文件会话（泵、窗口、拖放处理
/// 器），中心条目清掉。
pub fn teardown_center_entry() {
    CENTER_ENTRY.with(|slot| {
        let entry = slot.borrow_mut().take();
        if let Some(entry) = entry.as_ref()
            && let Some(handle) = entry.handle.borrow().as_ref()
        {
            handle.close();
        }
    });
}
