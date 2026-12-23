//! 会话守护的应用半边（Task 13）：中继会话的起步码率钳制（设计 7.2 的
//! 「走中继限码率」，裁决 R-2A-5）、受控端的两处宽限记忆（brief 的 S3：
//! 宽限从断开起算）、以及主进程路径消费核心 [`SessionEvent`] 的守护循环
//! ——`Connected` 换新会话对象重建接收管线、状态条恢复；`Down` 状态条
//! 「网络切换中…」不退出串流窗口；用户点断开 → shutdown（R-2A-8：这一切
//! 都读主进程里的活会话）。
//!
//! 新逻辑归本模块（controlled.rs/controller.rs 都在上限附近）；拨号闭包
//! 与既有的一次连接路径仍在 `controller.rs`——本模块经 `pub(crate)` 帮手
//! 复用它们的统计与收尾，不复制一份。重连不重接窗口：捕获与控制中心的
//! 回调接线一次，会话件（输入通道、当前会话）装在跨会话的槽里换新。

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use slint::ComponentHandle as _;
use slint::wgpu_30::wgpu;
use tokio::sync::{mpsc, watch};
use yq_core::auth::GraceTrust;
use yq_core::media::recv::{ReceiverHandle, ReceiverSnapshot};
use yq_core::panel::{Effect, PanelState};
use yq_core::protocol::{InputEvent, InputKind, permission};
use yq_core::transport::NodeEndpoint;
use yq_core::transport::controlled::ControlledSession;
use yq_core::transport::controller::{
    ConnectError, ControllerSession, InputSender, RESUME_GRACE, SessionEvent,
};
use yq_platform_windows::gpu::Gpu;
use yq_platform_windows::present::VideoBridge;
use yq_platform_windows::slint_ui::{VideoView, request_redraw_now};

use crate::stream_input::{Capture, InputSink, SharedCapture};
use crate::stream_panel::{EffectSink, SharedPanel};
use crate::ui::StreamWindowHandle;
use crate::{AppError, ControllerOpts, controller};

/// 会话起步码率的上限（裁决 R-2A-5 的第一个值；要变成设置项）：走中继的
/// 会话按 [`capped_bitrate_kbps`] 钳到这个值，直连原样。会话建立时按
/// `path_kind()` 一次性钳制——路径升级回直连不回补（计划 3 的自适应管
/// 动态）。
pub const RELAY_BITRATE_CAP_KBPS: u32 = 20_000;

/// 会话起步码率：走中继时钳到 [`RELAY_BITRATE_CAP_KBPS`]，其余路径原样。
/// 低于上限的请求不放大（20 000 是上限，不是目标值）。
pub fn capped_bitrate_kbps(requested: u32, path: yq_core::transport::PathKind) -> u32 {
    match path {
        yq_core::transport::PathKind::Relay => requested.min(RELAY_BITRATE_CAP_KBPS),
        yq_core::transport::PathKind::Direct | yq_core::transport::PathKind::Unknown => requested,
    }
}

/// 受控端把对端记进会话宽限（brief 的两处记忆）：接受时记一次（覆盖秒级
/// 重连——刚记下的 TTL 在秒级重连时还活着）；会话结束——`wait_closed` 返
/// 回或连接丢失——再记一次，宽限期从断开起算（S3：长会话断开时按接受时
/// 刻计的 TTL 早已过期，重连就会弹窗）。
pub(crate) fn remember_grace(grace: &GraceTrust, session: &ControlledSession) {
    grace.remember(&session.remote_id(), session.granted(), RESUME_GRACE);
}

/// 锁 poisoned（此前持有者 panic）不毁数据：恢复而不是传播。
fn lock<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 跨会话的输入汇：串流窗口的捕获接线（接线一次，回调捕获这个 sink）在
/// 重连后仍指着一个槽——新会话把新的 [`InputSender`] 装进去，按键不落空。
/// 没有活会话（连接中/切换中）时事件就地丢弃：键着的那台机器已经不在。
pub(crate) struct LiveSink {
    slot: StdMutex<Option<InputSender>>,
}

impl LiveSink {
    /// 空槽起步：接线可以在首场会话建立之前发生。
    pub(crate) fn empty() -> Arc<Self> {
        Arc::new(Self {
            slot: StdMutex::new(None),
        })
    }

    /// 重连的新会话换上新输入通道；`None` 摘下（切换中没有可发的）。
    pub(crate) fn set(&self, sender: Option<InputSender>) {
        *lock(&self.slot) = sender;
    }

    /// 松开一切还按着的键与鼠标键（收尾序与既有路径一致）：交给当时活着
    /// 的会话，没有就算了。
    pub(crate) fn release_all(&self) {
        self.send(InputEvent {
            seq: u32::MAX,
            t_ns: yq_core::clock::monotonic_ns(),
            kind: InputKind::ReleaseAll,
        });
    }
}

impl InputSink for LiveSink {
    fn send(&self, event: InputEvent) {
        let guard = lock(&self.slot);
        if let Some(sender) = guard.as_ref()
            && let Err(error) = sender.send(event)
        {
            tracing::debug!(error = %error, "输入事件被丢弃：会话已经不在");
        }
    }
}

/// 跨会话的「当前会话」槽：窗口接线里捕获会话的回调（控制中心的剪贴板
/// 开关）与统计 tick 在重连后读到这里的是当时的会话——接线不重做，会话
/// 换新。
pub(crate) struct CurrentSession {
    slot: StdMutex<Option<Arc<ControllerSession>>>,
}

impl CurrentSession {
    pub(crate) fn empty() -> Arc<Self> {
        Arc::new(Self {
            slot: StdMutex::new(None),
        })
    }

    pub(crate) fn set(&self, session: Option<Arc<ControllerSession>>) {
        *lock(&self.slot) = session;
    }

    /// 现在的会话，没有就是 `None`。
    pub(crate) fn get(&self) -> Option<Arc<ControllerSession>> {
        lock(&self.slot).clone()
    }
}

/// 重连会话的视频桥必须回到界面线程上现建（`VideoView` 要窗口）：经
/// `with_component` 派发过去现建，本线程有界等它交回。
const BRIDGE_BOUND: Duration = Duration::from_secs(10);

/// 重连会话的新视频桥：第一个 `VideoView` 已随首场会话进了 presenter；
/// 重建的接收管线要一个新的桥。同一窗口的 rendering notifier 只能注册
/// 一次——第二个 `VideoView` 的注册失败由它自己记成警告，画面照常显示
/// （`show_frame` 直接走事件循环），只有重连会话的渲染确认时刻收不到
/// （首帧确认对重连会话缺失，仅此而已；托管的窗口关闭后这里按错误收场）。
fn fresh_video_bridge(window: &StreamWindowHandle) -> Result<Box<dyn VideoBridge>, AppError> {
    let (tx, rx) = std::sync::mpsc::channel::<Box<dyn VideoBridge>>();
    window.with_component(move |ui| {
        let weak = ui.as_weak();
        let show_frame = move |img: slint::Image| {
            if let Some(ui) = weak.upgrade() {
                ui.set_frame(img);
                request_redraw_now(ui.window());
            }
        };
        let weak = ui.as_weak();
        let set_stats = move |text: String| {
            if let Some(ui) = weak.upgrade() {
                ui.set_stats(text.into());
            }
        };
        let _ = tx.send(Box::new(VideoView::new(ui.window(), show_frame, set_stats)));
    });
    rx.recv_timeout(BRIDGE_BOUND)
        .map_err(|_| AppError::Startup("重连会话的视频桥没有建出来：串流窗口已经关闭".into()))
}

/// 守护循环的全部随身物：窗口与注入点、事件与 shutdown 两头、跨会话槽、
/// 收尾要用的端点与安全行的料。窗口接线在首场会话建立时做一次（回调捕
/// 获的 LiveSink/CurrentSession/通道跨会话存活），之后的每场 `Connected`
/// 只做会话级的更新与管线重建。
pub(crate) struct SupervisedFlow {
    pub opts: ControllerOpts,
    pub window: StreamWindowHandle,
    pub gpu: Gpu,
    /// 首场会话的 handoff：设备/队列是同一副（窗口就是它们建的），画面桥
    /// 只用一次（管线工厂吃掉它）；重连的桥经 [`fresh_video_bridge`] 现建。
    pub handoff: crate::controller::UiHandoff,
    pub pipeline: crate::controller::PipelineFactory,
    /// 占位预建线程（主进程路径不碰它，就地收场）。
    pub decoder_build: crate::controller::PrebuiltDecoderHandle,
    pub events: mpsc::Receiver<SessionEvent>,
    pub shutdown: watch::Sender<bool>,
    pub gone: watch::Receiver<bool>,
    pub disconnect_tx: mpsc::UnboundedSender<()>,
    pub disconnect: mpsc::UnboundedReceiver<()>,
    pub disconnecting: Arc<AtomicBool>,
    pub live_input: Arc<LiveSink>,
    pub current: Arc<CurrentSession>,
    pub node: NodeEndpoint,
    /// pin 库与标签只给接线时的安全行注记用（会话开始时的事实，Task 11）。
    pub pins: Option<Arc<yq_core::pin::PinStore>>,
    pub label: String,
    pub t0: u64,
}

/// 守护循环的离开方式（收尾共用一个出口）。
enum Leaving {
    /// 首帧已确认渲染（基准模式的退出条件；主窗口路径不设它，收场不带数）。
    FirstFrame,
    /// 界面线程没了。
    UiGone,
    /// 用户点了「退出远控」（✕ 的断开同路）。
    UserDisconnect,
    /// 接收管线自己停了（连接还活着——与既有路径同一处理：整条流程收场）。
    ReceiverStopped,
    /// `Connected` 之后的会话级装配失败（开输入通道/建桥/建管线出错）：
    /// 与守护的终局分开记，但同样走共享的收尾再带错误出去（评审 S-13-1
    /// ——原来在 select 臂里直接 return，收尾全体缺席）。
    Failed(AppError),
    /// 守护给了终局（首连失败，或重连里的身份告警被拒）：错误要浮出去。
    GivenUp(ConnectError),
    /// 守护意外收场（任务 panic；事件通道关闭而 shutdown 没发）。
    SupervisorGone,
}

/// 主进程路径的守护循环（Task 13）：消费 [`SessionEvent`]——`Connected` 换
/// 新会话对象重建接收管线、状态条恢复；`Down` 状态条「网络切换中…」不退
/// 出串流窗口；用户点断开 → shutdown。设备行的 `controlled` 标志与窗口级
/// `being-controlled` 由流程外的主窗口状态持有，这里不碰（重连不闪断被控
/// 状态）。
pub(crate) async fn run_supervised(flow: SupervisedFlow) -> Result<(), AppError> {
    let SupervisedFlow {
        opts,
        window,
        gpu,
        handoff,
        pipeline,
        decoder_build,
        mut events,
        shutdown,
        mut gone,
        disconnect_tx,
        mut disconnect,
        disconnecting,
        live_input,
        current,
        node,
        pins,
        label,
        t0,
    } = flow;
    let mut pipeline = pipeline;
    // 接管随身的 handoff 件：管线工厂每场会话各拿一份 handoff，设备/队列
    // 是同一副（窗口就是它们建的），画面桥每场现建（见 fresh_video_bridge）。
    let handoff_device = handoff.device.clone();
    let handoff_queue = handoff.queue.clone();
    drop(handoff);
    drop(decoder_build);
    let mut receiver: Option<ReceiverHandle> = None;
    let mut snapshot: Option<watch::Receiver<ReceiverSnapshot>> = None;
    let mut first: Option<watch::Receiver<Option<u64>>> = None;
    let mut security_wired = false;
    let mut stats_ticker = tokio::time::interval(controller::STATS_INTERVAL);
    let leaving = loop {
        if opts.exit_after_first_frame
            && first
                .as_mut()
                .and_then(|first| controller::first_frame_ms(first, t0))
                .is_some()
        {
            break Leaving::FirstFrame;
        }
        tokio::select! {
            event = events.recv() => match event {
                None => break Leaving::SupervisorGone,
                Some(SessionEvent::Connected(session)) => {
                    match on_connected(
                        &window,
                        &gpu,
                        &mut pipeline,
                        (&handoff_device, &handoff_queue),
                        *session,
                        &live_input,
                        &current,
                    )
                    .await
                    {
                        Ok(built) => {
                            // 旧管线还没收（不该发生：Down 先于重连的
                            // Connected，Down 已收过）也照样收掉。
                            if let Some(old) = receiver.replace(built.receiver)
                                && let Err(reason) = controller::teardown(old).await
                            {
                                tracing::warn!(reason = %reason, "旧接收管线没有收干净");
                            }
                            snapshot = Some(built.snapshot);
                            first = Some(built.first);
                            if !security_wired {
                                security_wired = true;
                                wire_stream_window(
                                    &window,
                                    &disconnect_tx,
                                    &disconnecting,
                                    &live_input,
                                    &current,
                                    built.control,
                                    (&pins, &label),
                                );
                            }
                        }
                        Err(error) => {
                            // 装配失败不在这里就地返回（评审 S-13-1）：带上
                            // 错误破到循环外，让共享的收尾跑（松键、停管线、
                            // 关端点、藏窗口），错误在收尾旁边交回。
                            break Leaving::Failed(error);
                        }
                    }
                }
                Some(SessionEvent::Down { reason }) => {
                    // 网络切换中：不拆窗口、不清被控状态；旧接收管线随死
                    // 连接收掉，等守护的下一场 Connected。
                    tracing::info!(reason = %reason, "会话连接断开，守护开始重试");
                    window.set_status("网络切换中…".into());
                    if let Some(old) = receiver.take() {
                        if let Err(reason) = controller::teardown(old).await {
                            tracing::warn!(reason = %reason, "旧接收管线没有收干净");
                        }
                        snapshot = None;
                        first = None;
                        live_input.set(None);
                        current.set(None);
                    }
                }
                Some(SessionEvent::GivenUp(error)) => break Leaving::GivenUp(error),
            },
            _ = stats_ticker.tick() => {
                if let (Some(receiver), Some(snapshot)) = (&receiver, &mut snapshot) {
                    let snap = snapshot.borrow_and_update().clone();
                    let Some(session) = current.get() else {
                        // 这一支状态机造不出来（评审 N-13-4）：current 与
                        // receiver 在 on_connected 里同设、Down 臂里同清，
                        // 「有管线没有会话」不该存在——真发生了是会话槽被
                        // 外力动了，不是守护进程死了；同样按意外收场处理。
                        break Leaving::SupervisorGone;
                    };
                    let info = session.connection_info();
                    window.set_stats(controller::format_stats(&snap));
                    window.set_panel_text(yq_core::panel::format_panel(
                        &controller::panel_numbers(&snap, &info),
                    ));
                    window.set_signal(
                        controller::signal_for(info.rtt_ms, info.lost_fraction).to_string(),
                    );
                    window
                        .set_session_time(controller::format_elapsed(t0, yq_core::clock::monotonic_ns()));
                    controller::set_notice_unless_disconnecting(
                        &window,
                        &disconnecting,
                        if snap.awaiting_keyframe {
                            "画面中断，等待恢复…".into()
                        } else {
                            String::new()
                        },
                    );
                    if !receiver.running() {
                        break Leaving::ReceiverStopped;
                    }
                }
            }
            _ = gone.changed() => break Leaving::UiGone,
            answer = disconnect.recv() => {
                match answer {
                    Some(()) => {
                        // 用户点断开 = shutdown：守护停，会话收，流程结束。
                        window.set_notice("正在断开…".into());
                        disconnecting.store(true, Ordering::Relaxed);
                        let _ = shutdown.send(true);
                        break Leaving::UserDisconnect;
                    }
                    None => break Leaving::UiGone,
                }
            }
            _ = watch_first_frame(&mut first), if opts.exit_after_first_frame => {}
        }
    };
    tracing::info!(
        reason = match &leaving {
            Leaving::FirstFrame => "first frame",
            Leaving::UiGone => "window closed",
            Leaving::UserDisconnect => "disconnect button",
            Leaving::ReceiverStopped => "receiver stopped",
            Leaving::Failed(_) => "session assembly failed",
            Leaving::GivenUp(_) => "supervision gave up",
            Leaving::SupervisorGone => "supervisor ended",
        },
        "supervised flow leaving; tearing down"
    );
    // 收尾序（与既有路径一致）：松键 → 停管线 → 关端点（限时）→ 藏窗口。
    live_input.release_all();
    if let Some(receiver) = receiver.take()
        && let Err(reason) = controller::teardown(receiver).await
    {
        tracing::warn!(reason = %reason, "接收管线以错误结束");
    }
    let _ = shutdown.send(true);
    if tokio::time::timeout(controller::TEARDOWN_BOUND, node.endpoint.close())
        .await
        .is_err()
    {
        tracing::warn!(
            "端点没有在 {} s 内关闭",
            controller::TEARDOWN_BOUND.as_secs()
        );
    }
    controller::hide_stream_window(&window);
    match leaving {
        Leaving::FirstFrame
        | Leaving::UiGone
        | Leaving::UserDisconnect
        | Leaving::ReceiverStopped => Ok(()),
        // 装配失败：错误原样交回（与 GivenUp 同邻；主窗口路径的提示条由
        // start_controller_flow 的收尾任务写），收尾已经跑过。
        Leaving::Failed(error) => {
            tracing::warn!(error = %error, "会话装配失败");
            Err(error)
        }
        // 连接失败：状态行给用户看（与既有路径同一句；主进程路径不留 3 s
        // 的错误窗口，状态留着等收场隐藏，提示条由主窗口路径的收尾写）。
        Leaving::GivenUp(error) => {
            window.set_status(error.to_string());
            tracing::warn!(error = %error, "连接被控端失败");
            Err(AppError::Connect(error))
        }
        Leaving::SupervisorGone => Err(AppError::Startup("会话守护意外结束".into())),
    }
}

/// 首帧 watch 的等待：没有管线（切换中）就永远不就绪；发送端没了（管线
/// 收场）按就绪后的静默处理——watch 关闭不推值。
async fn watch_first_frame(first: &mut Option<watch::Receiver<Option<u64>>>) {
    match first {
        Some(first) => {
            let _ = first.changed().await;
        }
        None => std::future::pending().await,
    }
}

/// 一场 `Connected` 的会话级装配：会话进槽、输入通道进汇、权限开关更新、
/// 接收管线重建。返回新管线与它的两份 watch，附本次授予的权限（接线的
/// 初值用第一场的）。
async fn on_connected(
    window: &StreamWindowHandle,
    gpu: &Gpu,
    pipeline: &mut crate::controller::PipelineFactory,
    handoff_parts: (&wgpu::Device, &wgpu::Queue),
    session: ControllerSession,
    live_input: &Arc<LiveSink>,
    current: &Arc<CurrentSession>,
) -> Result<BuiltSession, AppError> {
    let session = Arc::new(session);
    // 能不能控制看被控端给的，不看自己要的。
    let control = session.permission() == permission::CONTROL;
    if !control {
        tracing::info!("只读会话：被控端只允许观看");
    }
    current.set(Some(Arc::clone(&session)));
    // 可控制会话开输入通道（核心里也拒绝只读会话）；重连的新通道换进槽。
    let input = if control {
        Some(
            session
                .open_input()
                .await
                .map_err(|e| AppError::Startup(format!("打开输入通道：{e}")))?,
        )
    } else {
        None
    };
    live_input.set(input);
    window.with_component({
        move |ui| {
            ui.set_input_enabled(control);
            ui.set_read_only(!control);
        }
    });
    // 接收管线：每场会话一份 handoff（设备/队列同源，桥现建）。
    let (device, queue) = handoff_parts;
    let view = fresh_video_bridge(window)?;
    let handoff = crate::controller::UiHandoff {
        window: window.clone(),
        device: device.clone(),
        queue: queue.clone(),
        view,
    };
    // 产品工厂随管线交出的换显示器重建材料（计划 2C）这一路暂不接：守护
    // 路径的显示屏切换随合并后的对齐任务一起来，材料在这里先放掉。
    let receiver = pipeline(Arc::clone(&session), gpu.clone(), handoff)?.receiver;
    // 连接成功后的状态行按权限写：只读会话明说。
    window.set_status(if control {
        "已连接，等待第一帧…".into()
    } else {
        "已连接（只读），等待第一帧…".into()
    });
    // 两份 watch 先取（receiver 随结构体字面量移动）。
    let snapshot = receiver.snapshot.clone();
    let first = receiver.first_frame.clone();
    Ok(BuiltSession {
        control,
        receiver,
        snapshot,
        first,
    })
}

/// 首场会话的窗口接线（自 `controller.rs` 的接线块搬来，会话件换成跨会
/// 话槽）：输入采集、控制中心、✕=藏起+断开、断开按钮、安全行（Task 11）。
/// 勾选态只在会话开始时喂这一次（评审 N-T11-4 的同一策略）。
#[allow(clippy::too_many_arguments)]
fn wire_stream_window(
    window: &StreamWindowHandle,
    disconnect_tx: &mpsc::UnboundedSender<()>,
    disconnecting: &Arc<AtomicBool>,
    live_input: &Arc<LiveSink>,
    current: &Arc<CurrentSession>,
    control: bool,
    security: (&Option<Arc<yq_core::pin::PinStore>>, &str),
) {
    let (pins, label) = security;
    let security_peer = current
        .get()
        .map(|session| session.remote_id())
        .expect("接线只在首场会话建立时发生");
    let security_trusted = crate::paths::data_dir()
        .ok()
        .and_then(|dir| yq_core::settings::TrustedDevices::open(&dir).ok())
        .and_then(|trusted| trusted.permission_of(&security_peer).ok())
        .flatten()
        .is_some();
    let security_note_text = controller::security_note(pins.as_deref(), label, &security_peer);
    let capture_sink = Arc::clone(live_input) as Arc<dyn InputSink>;
    // 接线闭包要 'static：借用的两端先把克隆取好（同一发送端的克隆——
    // close 与 disconnect 按钮各留一份，槽同一个）。
    let close_tx = disconnect_tx.clone();
    let notice_tx = disconnect_tx.clone();
    let close_disconnecting = Arc::clone(disconnecting);
    let notice_disconnecting = Arc::clone(disconnecting);
    let clipboard_current = Arc::clone(current);
    let runtime = tokio::runtime::Handle::current();
    window.with_component(move |ui| {
        let capture: SharedCapture = Rc::new(RefCell::new(Capture::new(capture_sink)));
        crate::stream_input::attach(ui, Rc::clone(&capture));
        let weak = ui.as_weak();
        crate::stream_panel::attach_panel(
            ui,
            Rc::new(RefCell::new(PanelState {
                control,
                // 开关的初始值就是会话的真相：主进程路径不起本机剪贴板三
                // 件套（一个进程两套同步会搅了两台机器的剪贴板，评审
                // S-T10-3），开关老实读「关」。
                clipboard_on: false,
                ..PanelState::default()
            })) as SharedPanel,
            Rc::new(move |on: bool| {
                if let Some(ui) = weak.upgrade() {
                    ui.window().set_fullscreen(on);
                }
            }),
            // 文字框发出去的文字由 attach_panel 交给采集（它编序号、切段）。
            Some(Rc::clone(&capture)),
            // 全屏和文字由 attach_panel 自己接走，这里只收剪贴板开关。
            Rc::new(RefCell::new(move |effect: Effect| match effect {
                Effect::Fullscreen(_) | Effect::SendText(_) => {}
                Effect::ClipboardSync(on) => {
                    // 只读会话在这里也拦一道：开关的保证不只靠
                    // yq_core::panel::apply 的闸门（那道闸仍在）。会话取
                    // 当前槽——重连后指到新会话。
                    if control
                        && let Some(remote) = clipboard_current.get()
                    {
                        runtime.spawn(async move {
                            if let Err(error) = remote.set_clipboard_sync(on).await {
                                tracing::warn!(error = %error, "剪贴板开关没有送到被控端");
                            }
                        });
                    }
                }
            })) as EffectSink,
        );
        // ✕ = 藏起 + 断开（评审 R-T10-1，第二次注册覆盖
        // open_stream_window 的只藏不断）。
        let weak = ui.as_weak();
        ui.on_close_window(move || {
            let _ = close_tx.send(());
            close_disconnecting.store(true, Ordering::Relaxed);
            if let Some(ui) = weak.upgrade()
                && let Err(error) = ui.hide()
            {
                tracing::warn!(error = %error, "串流窗口藏不起来：关闭按钮没有生效");
            }
        });
        // 安全行（Task 11）：勾选态喂进去，信任开关就地切换——名单的读写
        // 走 settings_ui（信任按节点公钥记），落盘后就地重排菜单。
        ui.set_security_trusted(security_trusted);
        ui.set_security_note(security_note_text.into());
        let toggle_weak = ui.as_weak();
        let toggle_peer = security_peer;
        ui.on_toggle_security_trusted(move || {
            let Some(ui) = toggle_weak.upgrade() else {
                return;
            };
            let next = !ui.get_security_trusted();
            let Ok(dir) = crate::paths::data_dir() else {
                tracing::warn!("数据目录不可用，信任开关没有写进名单");
                return;
            };
            let result = if next {
                crate::settings_ui::trust_current(
                    &dir,
                    &toggle_peer,
                    permission::CONTROL,
                    &crate::controlled::short_id(&toggle_peer),
                )
            } else {
                // 名单的键是节点 id 的 JSON 串（核心 revoke 的键形状）：序
                // 列化失败就警告并返回，不拿空键去删（评审 N-T11-3）。
                let key = match serde_json::to_string(&toggle_peer) {
                    Ok(key) => key,
                    Err(error) => {
                        tracing::warn!(error = %error, "信任开关：节点 id 没有序列化出来，名单没有改");
                        return;
                    }
                };
                crate::settings_ui::untrust(&dir, &key)
            };
            if let Err(error) = result {
                tracing::warn!(error = %error, "信任开关没有写进名单");
                return;
            }
            ui.set_security_trusted(next);
            crate::stream_panel::refresh_center(&ui);
        });
        let weak = ui.as_weak();
        ui.on_disconnect(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_notice("正在断开…".into());
            }
            notice_disconnecting.store(true, Ordering::Relaxed);
            let _ = notice_tx.send(());
        });
    });
}

/// 一场 `Connected` 建出的接收管线与它的两份 watch，附本次授予的权限。
struct BuiltSession {
    control: bool,
    receiver: ReceiverHandle,
    snapshot: watch::Receiver<ReceiverSnapshot>,
    first: watch::Receiver<Option<u64>>,
}

/// 断开按钮按下过的标志的形状断言（跨线程件随流程走）。
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    let _ = assert_send_sync::<LiveSink>;
    let _ = assert_send_sync::<CurrentSession>;
};
