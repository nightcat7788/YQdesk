//! 被控端桌面外壳集成：系统托盘（`TrayHandle`）、置顶状态提示条（`OverlayHandle`）、
//! 防息屏休眠（`SleepInhibitor`）以及把远程输入时间戳喂给防隐藏保护的注入器包装。
//!
//! 独立成模块以控制 `controlled.rs` 行数（<= 2,000 行）并把平台外壳生命周期收拢一处：
//! 托盘或提示条初始化失败均安全降级，不阻断被控端核心功能。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{mpsc, watch};
use yq_core::platform::{Clipboard as _, InputInjector, PlatformError};
use yq_core::protocol::InputKind;
use yq_core::settings::SettingsStore;
use yq_platform_windows::clipboard::WinClipboard;
use yq_platform_windows::input::SendInputInjector;
use yq_platform_windows::overlay::{OverlayEvent, OverlayHandle};
use yq_platform_windows::power::SleepInhibitor;
use yq_platform_windows::tray::{TrayEvent, TrayHandle, TrayState};

use crate::controlled::{ActiveOutgoing, Request, disconnect_active_outgoing};
use crate::settings_ui;
use crate::ui::{DeviceItem, MainWindowHandle, RecentDeviceItem};

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 在每次注入远端输入前通知 `OverlayHandle::note_remote_input()`，
/// 支撑 1.5s 内禁止关闭/隐藏被控端顶部提示条的防欺诈保护。
pub(crate) struct OverlayNotingInjector {
    inner: SendInputInjector,
    overlay: Option<Arc<OverlayHandle>>,
}

impl OverlayNotingInjector {
    pub(crate) fn new(inner: SendInputInjector, overlay: Option<Arc<OverlayHandle>>) -> Self {
        Self { inner, overlay }
    }
}

impl InputInjector for OverlayNotingInjector {
    fn inject(&mut self, event: &InputKind) -> Result<(), PlatformError> {
        if let Some(overlay) = &self.overlay {
            overlay.note_remote_input();
        }
        self.inner.inject(event)
    }

    fn release_all(&mut self) -> Result<(), PlatformError> {
        self.inner.release_all()
    }
}

/// 被控端外壳句柄：托盘 + 置顶提示条 + 防息屏 + 后台事件泵。
pub(crate) struct ControlledShell {
    tray: Option<Arc<TrayHandle>>,
    tray_state: Arc<Mutex<TrayState>>,
    overlay: Option<Arc<OverlayHandle>>,
    sleep_inhibitor: SleepInhibitor,
    tray_active: Arc<AtomicBool>,
    pump_shutdown: watch::Sender<bool>,
}

impl ControlledShell {
    /// 启动系统托盘、置顶提示条与事件分发任务；初始化失败时记录警告并安全降级。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn(
        data_dir: PathBuf,
        initial_device_id: String,
        window: MainWindowHandle,
        requests_tx: UnboundedSender<Request>,
        allow_tx: watch::Sender<bool>,
        tray_active: Arc<AtomicBool>,
        quitting: Arc<AtomicBool>,
        active_outgoing: ActiveOutgoing,
    ) -> Self {
        let settings = SettingsStore::open(&data_dir)
            .and_then(|s| s.load())
            .unwrap_or_default();

        let initial_state = TrayState {
            device_id: initial_device_id,
            allow_remote: *allow_tx.borrow(),
            remote_peer: None,
            overlay_hidden: false,
        };
        let tray_state = Arc::new(Mutex::new(initial_state.clone()));

        let (tray_tx, tray_rx) = mpsc::unbounded_channel::<TrayEvent>();
        let tray = match TrayHandle::spawn(initial_state, tray_tx) {
            Ok(handle) => {
                tray_active.store(true, Ordering::Release);
                Some(Arc::new(handle))
            }
            Err(error) => {
                tray_active.store(false, Ordering::Release);
                tracing::warn!(error = %error, "系统托盘初始化失败，关闭主窗口将直接退出");
                None
            }
        };

        let (overlay_tx, overlay_rx) = mpsc::unbounded_channel::<OverlayEvent>();
        let overlay = match OverlayHandle::spawn(
            settings.overlay_show,
            settings.overlay_pos,
            tray.is_some(),
            overlay_tx,
        ) {
            Ok(handle) => Some(Arc::new(handle)),
            Err(error) => {
                tracing::warn!(error = %error, "被控端顶部提示条初始化失败，继续无提示条运行");
                None
            }
        };

        // 接线 设置 › 常规 的「被远程控制时显示顶部提示条」开关：
        // 远程输入 1.5s 内禁止关闭并把拒绝提示显示到界面上。
        {
            let ov = overlay.clone();
            let dir = data_dir.clone();
            let win = window.clone();
            window.dispatch(move |ui| {
                let ov = ov.clone();
                let dir = dir.clone();
                let win = win.clone();
                ui.on_overlay_show_changed(move |next: bool| {
                    if let Some(overlay) = &ov
                        && let Err(reason) = overlay.set_overlay_show(next)
                    {
                        win.set_overlay_show(true);
                        win.set_overlay_status(reason);
                        return;
                    }
                    win.set_overlay_show(next);
                    win.set_overlay_status(String::new());
                    if let Ok(store) = SettingsStore::open(&dir)
                        && let Err(error) = settings_ui::save_overlay_show(&store, next)
                    {
                        tracing::warn!(error = %error, "顶部提示条开关没有保存进 settings.json");
                    }
                });
            });
        }

        // 后台事件泵：在空闲与被控串流期间实时响应托盘菜单、提示条事件与允许开关变化。
        // 某一路初始化失败导致其通道提前关闭时只禁用该路分支，绝不退出整个事件泵。
        let (pump_shutdown, pump_shutdown_rx) = watch::channel(false);
        let allow_rx = allow_tx.subscribe();
        let tray_rx = tray.is_some().then_some(tray_rx);
        let overlay_rx = overlay.is_some().then_some(overlay_rx);
        let pump_ctx = LivePumpCtx {
            tray: tray.clone(),
            tray_state: Arc::clone(&tray_state),
            overlay: overlay.clone(),
            window,
            requests_tx,
            allow_tx,
            data_dir,
            quitting,
            active_outgoing,
        };
        tokio::spawn(run_shell_pump(
            pump_shutdown_rx,
            allow_rx,
            tray_rx,
            overlay_rx,
            pump_ctx,
        ));

        Self {
            tray,
            tray_state,
            overlay,
            sleep_inhibitor: SleepInhibitor::new(),
            tray_active,
            pump_shutdown,
        }
    }

    pub(crate) fn set_device_id(&self, id: String) {
        let next = {
            let mut st = lock(&self.tray_state);
            st.device_id = id;
            st.clone()
        };
        if let Some(tray) = &self.tray {
            tray.update(next);
        }
    }

    pub(crate) fn on_session_start(&self, peer_label: String) {
        if let Err(error) = self.sleep_inhibitor.acquire() {
            tracing::warn!(error = %error, "防息屏休眠获取失败，继续会话");
        }
        let next = {
            let mut st = lock(&self.tray_state);
            st.remote_peer = Some(peer_label.clone());
            st.overlay_hidden = false;
            st.clone()
        };
        if let Some(tray) = &self.tray {
            tray.update(next);
        }
        if let Some(overlay) = &self.overlay {
            overlay.start_session(peer_label);
        }
    }

    pub(crate) fn on_session_end(&self) {
        self.sleep_inhibitor.release();
        let next = {
            let mut st = lock(&self.tray_state);
            st.remote_peer = None;
            st.overlay_hidden = false;
            st.clone()
        };
        if let Some(tray) = &self.tray {
            tray.update(next);
        }
        if let Some(overlay) = &self.overlay {
            overlay.end_session();
        }
    }

    pub(crate) fn overlay_handle(&self) -> Option<Arc<OverlayHandle>> {
        self.overlay.clone()
    }

    pub(crate) fn shutdown(&self) {
        let _ = self.pump_shutdown.send(true);
        self.tray_active.store(false, Ordering::Release);
        self.sleep_inhibitor.release();
        if let Some(overlay) = &self.overlay {
            overlay.shutdown();
        }
        if let Some(tray) = &self.tray {
            tray.shutdown();
        }
    }
}

impl Drop for ControlledShell {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 按当前 `devices` 模型同步「最近连接」卡片的 `online` 圆点；刚连上的目标
/// 标记为在线，其余目录短 ID 按 `devices` 列表真实在线态同步。
fn sync_recent_online_items(
    items: &mut [RecentDeviceItem],
    devices: &slint::ModelRc<DeviceItem>,
    just_connected_id: Option<&str>,
) {
    use slint::Model as _;
    for item in items {
        if just_connected_id == Some(item.id.as_str()) {
            item.online = true;
            continue;
        }
        if let Some(found_online) = (0..devices.row_count()).find_map(|idx| {
            let dev = devices.row_data(idx)?;
            (dev.id.as_str() == item.id.as_str()).then_some(dev.online)
        }) {
            item.online = found_online;
        } else if item.id.len() == 9 && item.id.bytes().all(|b| b.is_ascii_digit()) {
            item.online = false;
        }
    }
}

/// 将主窗口「最近连接」卡片的在线状态与当前 `devices` 列表同步（任意线程可调）。
pub(crate) fn sync_recent_online(window: &MainWindowHandle) {
    window.dispatch(|ui| {
        use slint::Model as _;
        let devices = ui.get_devices();
        let recents = ui.get_recent_devices();
        let mut items: Vec<RecentDeviceItem> = (0..recents.row_count())
            .filter_map(|idx| recents.row_data(idx))
            .collect();
        sync_recent_online_items(&mut items, &devices, None);
        ui.set_recent_devices(slint::ModelRc::from(std::rc::Rc::new(
            slint::VecModel::from(items),
        )));
    });
}

/// 记录一次真正 `Connected` 成功的连接到 `settings.json` 并刷新主窗口横向「最近连接」卡片。
/// 经 `window.dispatch` 切回界面线程读取设备名并同步在线点（任意线程安全可调）。
pub(crate) fn record_recent_for_target(
    window: &MainWindowHandle,
    target: &crate::controller::ConnectTarget,
    now_ms: u64,
) {
    let target = target.clone();
    window.dispatch(move |ui| {
        use slint::Model as _;
        let devices = ui.get_devices();
        let entry = match &target {
            crate::controller::ConnectTarget::Directory { short_id, .. } => {
                let (name, platform) = (0..devices.row_count())
                    .find_map(|idx| {
                        let row = devices.row_data(idx)?;
                        (row.id.as_str() == short_id.as_str()).then(|| {
                            let name = if row.name.is_empty() {
                                short_id.clone()
                            } else {
                                row.name.to_string()
                            };
                            let platform = if row.platform.is_empty() {
                                "windows".to_string()
                            } else {
                                row.platform.to_string()
                            };
                            (name, platform)
                        })
                    })
                    .unwrap_or_else(|| (short_id.clone(), "windows".to_string()));
                Some((short_id.clone(), name, platform))
            }
            crate::controller::ConnectTarget::Lan { device, .. } => {
                let addr = device.addr.ip().to_string();
                Some((
                    addr.clone(),
                    format!("局域网 {addr}"),
                    "windows".to_string(),
                ))
            }
            crate::controller::ConnectTarget::Ticket(_) => None,
        };
        if let Some((id, name, platform)) = entry
            && let Ok(dir) = crate::paths::data_dir()
            && let Some(mut items) =
                settings_ui::record_recent_device(&dir, id.clone(), name, platform, now_ms)
        {
            sync_recent_online_items(&mut items, &devices, Some(id.as_str()));
            ui.set_recent_devices(slint::ModelRc::from(std::rc::Rc::new(
                slint::VecModel::from(items),
            )));
        }
    });
}

/// 热重载目录在线心跳监督器：启动时读设置并按 `reload_rx` 信号随时重启或停用
/// `run_presence`（设置 › 网络 / 别名保存后立即生效，无需重启应用）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_presence_supervisor(
    data_dir: PathBuf,
    secret_key: iroh::SecretKey,
    endpoint: iroh::Endpoint,
    window: MainWindowHandle,
    controlling: Arc<Mutex<Option<String>>>,
    shell: Arc<ControlledShell>,
    mut shutdown: watch::Receiver<bool>,
    mut reload: watch::Receiver<u64>,
    join_bound: std::time::Duration,
) -> tokio::task::JoinHandle<()> {
    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<settings_ui::PresenceEvent>();
    let on_event: Arc<dyn Fn(settings_ui::PresenceEvent) + Send + Sync> =
        Arc::new(move |event: settings_ui::PresenceEvent| {
            let _ = event_tx.send(event);
        });
    let drain_window = window.clone();
    tokio::spawn(async move {
        while let Some(event) = event_rx.recv().await {
            match event {
                settings_ui::PresenceEvent::Registered { short_id } => {
                    let grouped = crate::ui::group_thin_id(&short_id);
                    drain_window.set_device_id(short_id.clone());
                    drain_window.set_network_status(
                        format!("已连接服务器并注册成功 · 本机设备ID：{grouped}"),
                        "ok",
                    );
                    drain_window.set_footer_status("目录在线 · 端到端加密".into(), true);
                    shell.set_device_id(short_id);
                    drain_window.dispatch(|ui| {
                        let hint = ui.get_assist_hint();
                        if hint == settings_ui::NO_SERVER_HINT
                            || hint == settings_ui::REGISTRATION_REFUSED_HINT
                        {
                            ui.set_assist_hint(String::new().into());
                            ui.set_assist_hint_dismissible(false);
                        }
                    });
                }
                settings_ui::PresenceEvent::Devices(rows) => {
                    let controlling_short_id = lock(&controlling).clone();
                    let mut items = vec![crate::controlled::local_device()];
                    for row in rows {
                        let controlled = Some(&row.short_id) == controlling_short_id.as_ref();
                        items.push(DeviceItem {
                            id: row.short_id.clone().into(),
                            name: row.name.into(),
                            platform: String::new().into(),
                            online: row.online,
                            controlled,
                        });
                    }
                    drain_window.set_devices(items);
                    sync_recent_online(&drain_window);
                }
                settings_ui::PresenceEvent::Refused => {
                    drain_window.set_assist_hint(settings_ui::REGISTRATION_REFUSED_HINT.into());
                    drain_window
                        .set_network_status(settings_ui::REGISTRATION_REFUSED_HINT.into(), "error");
                    drain_window.set_footer_status("目录注册失败".into(), false);
                }
                settings_ui::PresenceEvent::Unreachable => {
                    drain_window.set_network_status(
                        "无法连接服务器：请检查服务器地址、端口与网络连通性（后台将自动重试）"
                            .into(),
                        "error",
                    );
                    drain_window.set_footer_status("目录服务器不可达".into(), false);
                }
            }
        }
    });
    tokio::spawn(async move {
        let mut first_round = true;
        loop {
            if *shutdown.borrow() {
                break;
            }
            let loaded_store = SettingsStore::open(&data_dir);
            let loaded_file = loaded_store.as_ref().ok().and_then(|s| s.load().ok());
            let handle = loaded_file.as_ref().and_then(|file| {
                settings_ui::DirectoryHandle::from_settings(file, secret_key.clone())
            });
            match (handle, loaded_store) {
                (Some(handle), Ok(store)) => {
                    let (child_tx, child_rx) = watch::channel(false);
                    let mut child = tokio::spawn(settings_ui::run_presence(
                        handle,
                        endpoint.clone(),
                        store,
                        child_rx,
                        Arc::clone(&on_event),
                    ));
                    let stop_all = tokio::select! {
                        _ = shutdown.changed() => true,
                        changed = reload.changed() => {
                            if changed.is_ok() {
                                let _ = reload.borrow_and_update();
                                false
                            } else {
                                true
                            }
                        }
                    };
                    let _ = child_tx.send(true);
                    if tokio::time::timeout(join_bound, &mut child).await.is_err() {
                        child.abort();
                    }
                    if stop_all {
                        break;
                    }
                }
                _ => {
                    if first_round {
                        window.set_assist_hint(settings_ui::NO_SERVER_HINT.into());
                    } else {
                        window.set_footer_status("局域网直连就绪".into(), true);
                        window.set_devices(vec![crate::controlled::local_device()]);
                        sync_recent_online(&window);
                    }
                    let stop_all = tokio::select! {
                        _ = shutdown.changed() => true,
                        changed = reload.changed() => {
                            if changed.is_ok() {
                                let _ = reload.borrow_and_update();
                                false
                            } else {
                                true
                            }
                        }
                    };
                    if stop_all {
                        break;
                    }
                }
            }
            first_round = false;
        }
    })
}

/// 等待可选通道的下一条消息；通道不存在时挂起（绝不忙轮询，也不退出整个 select）。
async fn recv_opt<T>(slot: &mut Option<mpsc::UnboundedReceiver<T>>) -> Option<T> {
    match slot.as_mut() {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

trait ShellPumpSink: Send {
    fn on_allow_changed(&mut self, allow: bool);
    fn on_tray_event(&mut self, event: TrayEvent) -> bool;
    fn on_overlay_event(&mut self, event: OverlayEvent);
}

struct LivePumpCtx {
    tray: Option<Arc<TrayHandle>>,
    tray_state: Arc<Mutex<TrayState>>,
    overlay: Option<Arc<OverlayHandle>>,
    window: MainWindowHandle,
    requests_tx: UnboundedSender<Request>,
    allow_tx: watch::Sender<bool>,
    data_dir: PathBuf,
    quitting: Arc<AtomicBool>,
    active_outgoing: ActiveOutgoing,
}

impl ShellPumpSink for LivePumpCtx {
    fn on_allow_changed(&mut self, allow: bool) {
        let next_state = {
            let mut st = lock(&self.tray_state);
            st.allow_remote = allow;
            st.clone()
        };
        if let Some(tray) = &self.tray {
            tray.update(next_state);
        }
    }

    fn on_tray_event(&mut self, event: TrayEvent) -> bool {
        match event {
            TrayEvent::ShowMainWindow => {
                self.window.show_and_raise();
            }
            TrayEvent::CopyDeviceId => {
                let id = lock(&self.tray_state).device_id.clone();
                let raw = id.replace('\u{2009}', "");
                if !raw.is_empty() && raw != "未注册" {
                    match WinClipboard::new().set_text(&raw) {
                        Ok(()) => self.window.set_detail("已复制本设备ID".into()),
                        Err(error) => {
                            tracing::warn!(error = %error, "托盘复制本设备ID失败");
                        }
                    }
                }
            }
            TrayEvent::ToggleAllowRemote => {
                let next = !*self.allow_tx.borrow();
                self.window.set_allow_remote(next);
                let _ = self.allow_tx.send(next);
            }
            TrayEvent::ShowOverlay => {
                if let Some(ov) = &self.overlay {
                    ov.show_bar();
                }
                let next_state = {
                    let mut st = lock(&self.tray_state);
                    st.overlay_hidden = false;
                    st.clone()
                };
                if let Some(tray) = &self.tray {
                    tray.update(next_state);
                }
            }
            TrayEvent::DisconnectAll => {
                disconnect_active_outgoing(&self.active_outgoing);
                let _ = self.requests_tx.send(Request::Disconnect);
            }
            TrayEvent::Quit => {
                self.quitting.store(true, Ordering::Release);
                disconnect_active_outgoing(&self.active_outgoing);
                let _ = self.requests_tx.send(Request::Quit);
                return true;
            }
        }
        false
    }

    fn on_overlay_event(&mut self, event: OverlayEvent) {
        match event {
            OverlayEvent::Disconnect => {
                let _ = self.requests_tx.send(Request::Disconnect);
            }
            OverlayEvent::HiddenByUser => {
                let next_state = {
                    let mut st = lock(&self.tray_state);
                    st.overlay_hidden = true;
                    st.clone()
                };
                if let Some(tray) = &self.tray {
                    tray.update(next_state);
                    tray.show_notice(
                        "YQdesk 正在被远程控制",
                        "顶部提示条已隐藏，可随时右键右下角系统托盘图标重新显示或断开远控。",
                    );
                }
            }
            OverlayEvent::AnchorChanged(pos) => {
                if let Ok(store) = SettingsStore::open(&self.data_dir)
                    && let Err(error) = settings_ui::save_overlay_pos(&store, pos)
                {
                    tracing::warn!(error = %error, "顶部提示条位置没有保存进 settings.json");
                }
            }
        }
    }
}

/// 统一事件泵：托盘、提示条、allow_remote 任一通道关闭只摘除该路分支，
/// 仅在 `shutdown` 或托盘 `Quit` 时退出循环。
async fn run_shell_pump<S: ShellPumpSink>(
    mut shutdown: watch::Receiver<bool>,
    mut allow_rx: watch::Receiver<bool>,
    mut tray_rx: Option<mpsc::UnboundedReceiver<TrayEvent>>,
    mut overlay_rx: Option<mpsc::UnboundedReceiver<OverlayEvent>>,
    mut sink: S,
) {
    let mut allow_open = true;
    loop {
        if *shutdown.borrow() {
            break;
        }
        tokio::select! {
            _ = shutdown.changed() => break,
            changed = allow_rx.changed(), if allow_open => {
                if changed.is_err() {
                    allow_open = false;
                    continue;
                }
                let allow = *allow_rx.borrow_and_update();
                sink.on_allow_changed(allow);
            }
            event = recv_opt(&mut tray_rx) => match event {
                None => tray_rx = None,
                Some(ev) => {
                    if sink.on_tray_event(ev) {
                        break;
                    }
                }
            },
            event = recv_opt(&mut overlay_rx) => match event {
                None => overlay_rx = None,
                Some(ev) => sink.on_overlay_event(ev),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestSink {
        requests: UnboundedSender<Request>,
        quitting: Arc<AtomicBool>,
        allows: Arc<Mutex<Vec<bool>>>,
    }

    impl ShellPumpSink for TestSink {
        fn on_allow_changed(&mut self, allow: bool) {
            lock(&self.allows).push(allow);
        }

        fn on_tray_event(&mut self, event: TrayEvent) -> bool {
            match event {
                TrayEvent::DisconnectAll => {
                    let _ = self.requests.send(Request::Disconnect);
                    false
                }
                TrayEvent::Quit => {
                    self.quitting.store(true, Ordering::Release);
                    let _ = self.requests.send(Request::Quit);
                    true
                }
                _ => false,
            }
        }

        fn on_overlay_event(&mut self, event: OverlayEvent) {
            if matches!(event, OverlayEvent::Disconnect) {
                let _ = self.requests.send(Request::Disconnect);
            }
        }
    }

    #[tokio::test]
    async fn overlay_disconnect_still_delivers_when_tray_channel_is_closed() {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (allow_tx, allow_rx) = watch::channel(true);
        // 模拟托盘初始化失败：tray_tx 立刻被丢弃，tray_rx 首次 recv 即返回 None。
        let (tray_tx, tray_rx) = mpsc::unbounded_channel::<TrayEvent>();
        drop(tray_tx);
        let (overlay_tx, overlay_rx) = mpsc::unbounded_channel::<OverlayEvent>();
        let (req_tx, mut req_rx) = mpsc::unbounded_channel::<Request>();
        let allows = Arc::new(Mutex::new(Vec::new()));
        let quitting = Arc::new(AtomicBool::new(false));

        let pump = tokio::spawn(run_shell_pump(
            shutdown_rx,
            allow_rx,
            Some(tray_rx),
            Some(overlay_rx),
            TestSink {
                requests: req_tx,
                quitting,
                allows: Arc::clone(&allows),
            },
        ));

        // 等一拍让关闭的 tray_rx 被摘除，再发 OverlayEvent::Disconnect 与 allow 变更。
        tokio::task::yield_now().await;
        overlay_tx.send(OverlayEvent::Disconnect).unwrap();
        let got = tokio::time::timeout(std::time::Duration::from_secs(2), req_rx.recv())
            .await
            .expect("overlay Disconnect 不得因托盘通道关闭而丢失");
        assert!(matches!(got, Some(Request::Disconnect)));

        let _ = allow_tx.send(false);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert_eq!(*lock(&allows), vec![false]);

        let _ = shutdown_tx.send(true);
        pump.await.unwrap();
    }

    #[tokio::test]
    async fn tray_events_still_deliver_when_overlay_channel_is_closed() {
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let (_allow_tx, allow_rx) = watch::channel(true);
        let (tray_tx, tray_rx) = mpsc::unbounded_channel::<TrayEvent>();
        // 模拟提示条初始化失败：overlay_tx 立刻被丢弃，overlay_rx 首次 recv 即返回 None。
        let (overlay_tx, overlay_rx) = mpsc::unbounded_channel::<OverlayEvent>();
        drop(overlay_tx);
        let (req_tx, mut req_rx) = mpsc::unbounded_channel::<Request>();
        let quitting = Arc::new(AtomicBool::new(false));

        let pump = tokio::spawn(run_shell_pump(
            shutdown_rx,
            allow_rx,
            Some(tray_rx),
            Some(overlay_rx),
            TestSink {
                requests: req_tx,
                quitting: Arc::clone(&quitting),
                allows: Arc::new(Mutex::new(Vec::new())),
            },
        ));

        tokio::task::yield_now().await;
        tray_tx.send(TrayEvent::DisconnectAll).unwrap();
        let first = tokio::time::timeout(std::time::Duration::from_secs(2), req_rx.recv())
            .await
            .expect("托盘断开不得因提示条通道关闭而丢失");
        assert!(matches!(first, Some(Request::Disconnect)));

        tray_tx.send(TrayEvent::Quit).unwrap();
        let second = tokio::time::timeout(std::time::Duration::from_secs(2), req_rx.recv())
            .await
            .expect("托盘退出不得因提示条通道关闭而丢失");
        assert!(matches!(second, Some(Request::Quit)));
        assert!(quitting.load(Ordering::Acquire));

        pump.await.unwrap();
    }
}
