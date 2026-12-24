//! 被控端运行逻辑：显示票据、等待主控端、有会话就采集编码发送；会话结束
//! 后换新票据继续等。离开只有两条路：主窗口被关（Slint 事件循环结束），
//! 或 UI 起来之后的致命错误（`AppError`）。
//!
//! 线程与等待纪律：tokio 运行时在调用方线程上建、`block_on` 跑异步主流程；
//! 界面线程由 [`yq_platform_windows::slint_ui::spawn_ui_thread`] 提供，按钮
//! 回调只把请求投给所有者（不在这里做异步工作）；`UiThread::join` 这类阻塞
//! 等待放在专用的看护线程上，从不占用运行时的异步线程；所有收尾等待都有界。
//!
//! 声音（2C Task 8）：主控端的 `AudioRequest` 启停音频发送任务（回环采集 +
//! Opus，真设备只在产品路径上构造）；`SetSpeakerMute` 走 [`MuteGuard`] 状态
//! 机——只读会话拒收并计数（R-2C-3），可控制会话记下原值、收尾按
//! `restore_on_end` 还原（取消路径由 `Drop` 兜底）。
//!
//! 显示器（2C Task 9）：握手后发一份 `DisplayList`（只读的 DXGI 枚举）；
//! `SelectDisplay` 经 [`switch_target`] 校验、按 R-2C-5 走全重建——停旧
//! **视频**发送管线（有界 join；音频管线与显示器无关，不动）→
//! `controlled_media` 重建捕获与编码器 → `run_sender` 重来（序号从 0、
//! 第 0 帧关键帧）→ 回 `DisplaySwitched{d, w, h}`。特性闸：对端（主控端）
//! 没宣布 `FEATURE_MULTI_DISPLAY` 一律拒绝（本端在 Task 10 置位并宣布）。

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use iroh::endpoint::RecvStream;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;

use yq_core::audio::codec::AudioCodec as _;
use yq_core::audio::opus::OpusCodec;
use yq_core::audio::sender::{AudioSenderHandle, run_audio_sender};
use yq_core::auth::{GraceTrust, RateLimitConfig, RateLimiterState};
use yq_core::clipboard::{read_clipboard_stream, run_clipboard_sync, send_controlled_clipboard};
use yq_core::file::{Direction, FileEngine, FileEngineConfig, FileEvent};
use yq_core::input::run_input;
use yq_core::media::send::{SenderConfig, SenderHandle, SenderSnapshot, run_sender};
use yq_core::platform::Clipboard as _;
use yq_core::platform::PlatformError;
use yq_core::platform::SpeakerMute;
use yq_core::protocol::{
    AUDIO_CODEC_OPUS, AudioFormat, Codec, ControlMessage, DisplayEntry, DisplayInfo, FEATURE_AUDIO,
    FEATURE_FILE_TRANSFER, FEATURE_MULTI_DISPLAY, RejectReason, our_features, permission,
};
use yq_core::settings::{
    AuthStateFile, CodeRefresh, PasswordStoreFile, SettingsStore, TrustedDevices,
};
use yq_core::ticket::{TICKET_TTL, Ticket, generate_token, new_ticket};
use yq_core::transport::Incoming;
use yq_core::transport::controlled::{
    AUTHORIZE_TIMEOUT, AcceptError, AcceptOutcome, AuthHooks, ConnectRequest, ControlledSession,
    Decision, TicketTokens, VideoOffer, accept_controller_auth,
};
use yq_core::transport::controller::ConnectError;
use yq_core::transport::endpoint::{EndpointConfig, NodeEndpoint, build_endpoint};
use yq_core::transport::keys::{NodeKey, load_or_create};

use yq_platform_windows::audio_capture::LoopbackCapture;
use yq_platform_windows::audio_mute::EndpointMute;
use yq_platform_windows::clipboard::WinClipboard;
use yq_platform_windows::dpapi::DpapiFileStore;
use yq_platform_windows::gpu::{Gpu, pick_render_gpu};
use yq_platform_windows::input::{
    DisplayMap, DisplayRect, SendInputInjector, virtual_desktop_bounds,
};
use yq_platform_windows::media::{ControlledMedia, controlled_media, enumerate_displays};
use yq_platform_windows::slint_ui::{UiGlobals, UiHandle, UiThread, spawn_ui_thread};

use crate::auth_ui;
use crate::security_ui;
use crate::settings_ui;
use crate::supervise;
use crate::ui::{DeviceItem, MainWindowHandle, StreamWindowHandle};
use crate::{AppError, AutoAccept, ControlledOpts};

/// 阶梯第一档 trusted 闭包的类型（与核心 `AuthHooks::trusted` 同型，
/// `auth_ui::trusted_closure` 的返回；`security_ui::build_security_hooks`
/// 的签名也用它）。
pub(crate) type TrustedFn = Arc<dyn Fn(&iroh::EndpointId) -> Option<u8> + Send + Sync>;

/// 剩余寿齿低于这个值就换新票据（接受连接的窗口是 30 s，一张临近过期的票
/// 不该被继续挂出去）。
const RENEW_AHEAD: Duration = Duration::from_secs(120);

/// 发送管线收尾等待的上界。
const PIPELINE_JOIN_BOUND: Duration = Duration::from_secs(3);

/// 界面收尾等待的上界（评审 A-M10：与 [`PIPELINE_JOIN_BOUND`] 同值，但各管
/// 各的用途——这里是“界面线程退出事件循环”的确认窗口）。
const UI_TEARDOWN_BOUND: Duration = Duration::from_secs(3);

/// 等界面线程起好的上界。
const UI_START_TIMEOUT: Duration = Duration::from_secs(15);

/// 等界面线程把窗口句柄交回所有者的上界。
const UI_HANDOFF_TIMEOUT: Duration = Duration::from_secs(3);

/// 界面存活探测的轮询周期：探测本身是 `invoke_from_event_loop`——winit 的
/// 代理在事件循环还活着时只把事件排队（拖模态窗口、系统挂起都不会报错），
/// 循环终止后 `send_event` 才失败。所以它报错等价于“事件循环确实结束了”，
/// 不是忙闲启发式。
const WATCH_POLL: Duration = Duration::from_millis(200);

/// 等待连接时的明细提示。
const WAITING_DETAIL: &str = "把票据发给主控端；连接结束后票据会自动更换";

/// 等待主控端时的明细行。节点密钥换过（Task 6 的 `replaced_unreadable`）时
/// 第一行说明身份变了——这一次运行里，记着旧公钥的主控端都会弹出告警。
/// 分成两行：明细行是不带 `wrap` 的单行 `Text`，一行长字会在窗口边缘被截
/// 断，`\n` 给出的第二行由布局自己撑开。
fn waiting_detail(identity_changed: bool) -> String {
    if identity_changed {
        format!(
            "节点密钥读不出来，已换成新的：这台机器的身份变了，主控端会提示。\n{WAITING_DETAIL}"
        )
    } else {
        WAITING_DETAIL.to_owned()
    }
}

/// 本机在侧边栏「我的设备」里的名称。
fn local_host_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "本机".into())
}

/// 当前 UNIX 毫秒：授权装配与验证码换新的时钟（存储层与验证器同读真钟）。
fn unix_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 卡片要显示的当前临时验证码明文。只在本进程内存里走（裁决 R-2A-3）：
/// 界面属性与「复制并分享」各取一份，别处不去。
fn card_code(auth: &auth_ui::AuthState) -> String {
    auth.temp_code
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .expose()
        .to_owned()
}

/// 本机的设备条目。id 固定 "local"（9 位短 ID 是 2A 的；在那之前没有别的
/// 设备可列）。`controlled` 是「这台设备正被本机控制」——本机不会控制自己，
/// 本计划里恒为假；「本机正在被远程控制」是窗口级的另一个事实
/// （`set_being_controlled`），由被控会话的开始/结束翻动。
pub(crate) fn local_device() -> DeviceItem {
    DeviceItem {
        id: "local".into(),
        name: local_host_name().into(),
        platform: "windows".into(),
        online: true,
        controlled: false,
    }
}

/// 「已发起」提示的原文：第二个连接请求摆出它，连接流程收场后由收尾任务
/// 清掉（只在提示仍是这句时清，别的提示不碰）。
pub const CONNECT_BUSY_HINT: &str = "已经发起过一个连接；本计划一次只支持一个连接。";

/// 连接的一次只许一个：发起成功就置位，连接流程收场后由任务自己放行
/// （[`finish_connect_flight`]）。
type ConnectFlight = Arc<AtomicBool>;

/// 当前进行中的进程内主控会话把手（断开信号 + 串流窗口句柄）：
/// 托盘「退出」/「断开所有远控」、主窗口「断开所有远控」借它优雅断开主控会话
/// （触发 `ReleaseAll`），设备页「显示远控窗口」借它唤起串流窗口。
pub(crate) type ActiveOutgoing = Arc<Mutex<Option<(UnboundedSender<()>, StreamWindowHandle)>>>;

/// 向当前进行中的主控会话发送断开信号（没有活跃主控会话时无事可做）。
pub(crate) fn disconnect_active_outgoing(active: &ActiveOutgoing) {
    if let Some((tx, window)) = lock_shared(active).as_ref() {
        window.set_notice("正在断开…".into());
        let _ = tx.send(());
    }
}

/// 主窗口发起连接的共享件（Task 10，裁决 R-2A-8：主进程里跑会话）。
pub(crate) struct LaunchShared {
    gpu: Arc<Gpu>,
    device: slint::wgpu_30::wgpu::Device,
    queue: slint::wgpu_30::wgpu::Queue,
    runtime: tokio::runtime::Handle,
    flight: ConnectFlight,
    controlling: Arc<Mutex<Option<String>>>,
    active_outgoing: ActiveOutgoing,
}

/// 目录短 ID 的预解析（分发半边；评审 N-T10-3 之后依赖只建一次、随发起交给
/// 流程）：查一次目录，离线/未知/没有配置服务器都在 `hint` 里写好提示并回
/// `None`（发起就此打住）。**借**依赖里的目录句柄，不拿走——流程
/// （`controller_flow` 第 1 步）自己还要再 lookup 一次，句柄必须原样留在交给
/// 流程的依赖里（第一次实现把它 `take()` 走了，每一场按设备 ID 的连接都栽在
/// 流程的「还没有配置服务器」上；回归钉在 `tests/auth_flow.rs`）。
/// `#[doc(hidden)] pub` 是本 crate 对测试缝的既有形状。
#[doc(hidden)]
pub async fn resolve_short_id(
    deps: &crate::controller::ControllerDeps,
    short_id: &str,
    code: Option<String>,
    hint: &mut (dyn FnMut(String) + Send),
) -> Option<Option<yq_core::transport::controller::PasswordInput>> {
    let Some(handle) = deps.directory.as_ref() else {
        // 没有配置服务器（裁决 R-2A-2）：按设备 ID 连接无从谈起。
        hint(crate::settings_ui::NO_SERVER_HINT.into());
        return None;
    };
    let (_, password) = crate::settings_ui::resolve_directory_target(
        handle.dir.as_ref(),
        &handle.secret,
        short_id,
        code,
        hint,
    )
    .await?;
    Some(password)
}

/// 按分类发起一次连接（Task 10 的 connect 分发）：票据就地起进程内流程；
/// 短 ID 先在运行时任务里解析目录（离线/未知写提示），解析成功再回界面
/// 线程起流程；局域网地址提示未接（Task 12）；不认的输入写提示。
fn dispatch_connect(
    window: &MainWindowHandle,
    partner_id: &str,
    code: Option<String>,
    files: bool,
    shared: &Arc<LaunchShared>,
) {
    match crate::controller::classify_target(partner_id) {
        crate::controller::TargetKind::Ticket => {
            start_controller_flow(
                window,
                crate::controller::ConnectTarget::Ticket(partner_id.to_owned()),
                files,
                shared,
                None,
            );
        }
        crate::controller::TargetKind::ShortId => {
            let shared = Arc::clone(shared);
            let spawn_runtime = shared.runtime.clone();
            let shared_for_launch = Arc::clone(&shared);
            let hint_window = window.clone();
            let short_id = partner_id.trim().to_owned();
            spawn_runtime.spawn(async move {
                let mut hint = |text: String| hint_window.set_assist_hint(text);
                let deps = match crate::controller::ControllerDeps::from_data_dir(false) {
                    Ok(deps) => deps,
                    Err(error) => {
                        hint(format!("无法发起连接：{error}"));
                        return;
                    }
                };
                let Some(password) = resolve_short_id(&deps, &short_id, code, &mut hint).await
                else {
                    return;
                };
                let code = password.map(|input| input.expose().to_owned());
                let launch_window = hint_window.clone();
                hint_window.dispatch(move |ui| {
                    let _ = ui;
                    start_controller_flow(
                        &launch_window,
                        crate::controller::ConnectTarget::Directory { short_id, code },
                        files,
                        &shared_for_launch,
                        Some(deps),
                    );
                });
            });
        }
        crate::controller::TargetKind::LanAddress => {
            let shared = Arc::clone(shared);
            let spawn_runtime = shared.runtime.clone();
            let shared_for_launch = Arc::clone(&shared);
            let input = partner_id.trim().to_owned();
            let hint_window = window.clone();
            spawn_runtime.spawn(async move {
                let browsed = tokio::task::spawn_blocking(|| {
                    yq_core::discovery::browse(crate::controller::LAN_BROWSE_WINDOW)
                })
                .await;
                let resolved = match browsed {
                    Ok(Ok(found)) => yq_core::discovery::resolve_input(&input, &found),
                    Ok(Err(error)) => {
                        tracing::warn!(error = %error, "局域网浏览没有成功");
                        hint_window.set_assist_hint(format!("局域网浏览失败：{error}"));
                        return;
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, "局域网浏览任务没有跑完");
                        hint_window.set_assist_hint(format!("局域网浏览失败：{error}"));
                        return;
                    }
                };
                let Some(device) = resolved else {
                    hint_window.set_assist_hint(crate::controller::LAN_NOT_FOUND_HINT.into());
                    return;
                };
                let launch_window = hint_window.clone();
                hint_window.dispatch(move |ui| {
                    let _ = ui;
                    start_controller_flow(
                        &launch_window,
                        crate::controller::ConnectTarget::Lan { device, code },
                        files,
                        &shared_for_launch,
                        None,
                    );
                });
            });
        }
        crate::controller::TargetKind::Invalid => {
            window.set_assist_hint(
                "没有认出这个设备 ID：粘贴对方的连接票据，或输入对方的 9 位设备 ID。".into(),
            );
        }
    }
}

/// 就地起一次进程内连接（裁决 R-2A-8）：本函数必须在界面线程上调用。
fn start_controller_flow(
    window: &MainWindowHandle,
    target: crate::controller::ConnectTarget,
    files: bool,
    shared: &Arc<LaunchShared>,
    deps: Option<crate::controller::ControllerDeps>,
) {
    if shared.flight.load(Ordering::Acquire) {
        window.set_assist_hint(CONNECT_BUSY_HINT.into());
        return;
    }
    let built = (|| -> Result<
        (
            crate::controller::ControllerUi,
            crate::controller::PipelineFactory,
        ),
        String,
    > {
        let (answer_tx, answers) = tokio::sync::mpsc::unbounded_channel();
        let (disconnect_tx, disconnect_rx) = tokio::sync::mpsc::unbounded_channel();
        let disconnecting = Arc::new(AtomicBool::new(false));
        let handoff = crate::controller::open_stream_window(
            &shared.device,
            &shared.queue,
            answer_tx,
            disconnect_tx.clone(),
            Arc::clone(&disconnecting),
        )?;
        let decoder_build =
            crate::controller::spawn_prebuild(&shared.gpu).map_err(|e| e.to_string())?;
        let pipeline = crate::controller::product_pipeline_factory(decoder_build);
        let ui = crate::controller::ControllerUi {
            host: UiHost::detached(),
            window: handoff.window.clone(),
            handoff,
            gpu: (*shared.gpu).clone(),
            answers,
            disconnect_tx,
            disconnect_rx,
            disconnecting,
        };
        Ok((ui, pipeline))
    })();
    let (ui, pipeline) = match built {
        Ok(parts) => parts,
        Err(error) => {
            window.set_assist_hint(format!("无法发起连接：{error}"));
            return;
        }
    };
    let deps = match deps {
        Some(deps) => deps,
        None => match crate::controller::ControllerDeps::from_data_dir(false) {
            Ok(deps) => deps,
            Err(error) => {
                crate::controller::hide_stream_window(&ui.window);
                window.set_assist_hint(format!("无法发起连接：{error}"));
                return;
            }
        },
    };
    if let crate::controller::ConnectTarget::Directory { short_id, .. } = &target {
        *lock_shared(&shared.controlling) = Some(short_id.clone());
    }
    *lock_shared(&shared.active_outgoing) = Some((ui.disconnect_tx.clone(), ui.window.clone()));
    let recent_target = target.clone();
    let recent_window = window.clone();
    let opts = crate::ControllerOpts {
        target,
        no_pin: false,
        exit_after_first_frame: false,
        permission: permission::CONTROL,
        in_process: true,
        files,
    };
    shared.flight.store(true, Ordering::Release);
    let flight = Arc::clone(&shared.flight);
    let controlling = Arc::clone(&shared.controlling);
    let active_outgoing = Arc::clone(&shared.active_outgoing);
    let hint_window = window.clone();
    let was_directory = matches!(
        opts.target,
        crate::controller::ConnectTarget::Directory { .. }
    );
    shared.runtime.spawn(async move {
        let finish = FlightFinish {
            flight,
            controlling,
            active_outgoing,
            window: hint_window.clone(),
            was_directory,
        };
        let on_connected: Box<dyn FnMut() + Send> = Box::new(move || {
            crate::controlled_shell::record_recent_for_target(
                &recent_window,
                &recent_target,
                unix_ms_now(),
            );
        });
        if let Err(error) = crate::controller::controller_flow_with_connected(
            ui,
            opts,
            deps,
            pipeline,
            Some(on_connected),
        )
        .await
        {
            tracing::warn!(error = %error, "进程内连接以错误收场");
            let hint = match &error {
                AppError::Connect(ConnectError::PasswordRequired) => {
                    PASSWORD_REQUIRED_HINT.to_string()
                }
                other => format!("连接失败：{other}"),
            };
            finish.window.set_assist_hint(hint);
        }
    });
}

/// 连接失败提示里缺验证码的那句（brief 的分发文案三句之一，评审 S-T10-1）。
pub const PASSWORD_REQUIRED_HINT: &str = "需要对方的验证码：输入对方的验证码后重试";

/// 一次进程内连接的收尾守卫（评审 N-T10-2）：Drop 与
/// [`finish_connect_flight`] 同一事， panic 展开与任务中止也走得到。
struct FlightFinish {
    flight: ConnectFlight,
    controlling: Arc<Mutex<Option<String>>>,
    active_outgoing: ActiveOutgoing,
    window: MainWindowHandle,
    was_directory: bool,
}

impl Drop for FlightFinish {
    fn drop(&mut self) {
        *lock_shared(&self.active_outgoing) = None;
        finish_connect_flight(
            &self.flight,
            &self.controlling,
            &self.window,
            self.was_directory,
        );
    }
}

/// 一次进程内连接的收尾（流程返回后，成功与否都走）：放行 single-flight
/// 旗、清掉目录会话的 `controlling` 标记，并把仍挂着的「已发起」提示清掉
/// ——别的提示不碰，那不是这条连接的声明。旧的子进程看护
/// （`watch_controller_child`）被进程内连接替代后，这是它的新形状
/// （ui_snapshots 的既有测试钉的就是这一段，所以是 pub）。
pub fn finish_connect_flight(
    flight: &ConnectFlight,
    controlling: &Arc<Mutex<Option<String>>>,
    window: &MainWindowHandle,
    was_directory: bool,
) {
    flight.store(false, Ordering::Release);
    if was_directory {
        *lock_shared(controlling) = None;
    }
    window.dispatch(move |ui| {
        if ui.get_assist_hint() == CONNECT_BUSY_HINT {
            ui.set_assist_hint(String::new().into());
        }
    });
}

/// 界面线程与系统托盘发给所有者的请求。
#[derive(Debug)]
pub(crate) enum Request {
    /// “重新生成”：作废当前票据，换新的。
    NewTicket,
    /// “断开所有远控”：结束当前会话（没有会话时无事可做）。
    Disconnect,
    /// 系统托盘“退出”：干净关闭整个应用。
    Quit,
}

/// 界面线程投进授权提示通道的按钮答案。按钮只投递，不做别的事。
#[derive(Debug)]
enum PromptAnswer {
    Control,
    View,
    Reject,
}

/// 按钮答案映射成核心的授权决定：拒绝就是 `Unauthorized`（与核心对无应答
/// 的兜底一致）。
fn answer_to_decision(answer: PromptAnswer) -> Decision {
    match answer {
        PromptAnswer::Control => Decision::Allow(permission::CONTROL),
        PromptAnswer::View => Decision::Allow(permission::VIEW),
        PromptAnswer::Reject => Decision::Reject(RejectReason::Unauthorized),
    }
}

/// 授权提示答案通道的接收端。授权回调要求 `'static` 捕获，而通道要活过一
/// 轮轮会话（接收端随第一个提示的 future 一起被消耗就会把通道关死），所以
/// 接收端装进 `Arc<tokio::sync::Mutex>`：每轮提示独占访问，发送端始终在界
/// 面线程的按钮回调手里。
type PromptAnswers = Arc<tokio::sync::Mutex<mpsc::Receiver<PromptAnswer>>>;

/// 被控端入口：建运行时、起界面、跑主循环。阻塞等待都不在异步线程上。
pub fn run(opts: ControlledOpts) -> Result<(), AppError> {
    let gpu = Arc::new(pick_render_gpu()?);
    // 运行时先建（主窗口的连接分发要把 controller_flow 交给它，Task 10 的
    // 裁决 R-2A-8：主进程里跑会话，不再开子进程）。
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| AppError::Startup(format!("tokio 运行时：{e}")))?;
    let (requests_tx, requests_rx) = mpsc::unbounded_channel::<Request>();
    // 授权提示的按钮答案通道：发送端进界面线程的按钮回调，接收端随流程轮转。
    let (prompt_tx, prompt_rx) = mpsc::channel::<PromptAnswer>(1);
    let prompt_rx: PromptAnswers = Arc::new(tokio::sync::Mutex::new(prompt_rx));
    // “复制”按钮在界面线程上就地取票据文本；所有者每次换票都更新这个单元格。
    let current_ticket = Arc::new(Mutex::new(String::new()));
    // 「允许他人远程协助」开关的镜像：界面线程的回调写，接受门（flow 的
    // 等待分支）读。初值 true，与 build_ui 的默认开着一致。
    let (allow_tx, allow_rx) = tokio::sync::watch::channel(true);
    // 主控端发起的目录会话的对方短 ID（Task 10）：连接分发在发起时置位，
    // 会话收场清掉；presence 的设备回调按它标 `controlled` 位。发起方在
    // build_ui 那头（LaunchShared），读取方在这头（flow 的设备回调）。
    let controlling: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let active_outgoing: ActiveOutgoing = Arc::new(Mutex::new(None));
    let (presence_reload_tx, presence_reload_rx) = tokio::sync::watch::channel(0u64);
    let trust_flag = Arc::new(AtomicBool::new(false));
    let tray_active = Arc::new(AtomicBool::new(false));
    let quitting = Arc::new(AtomicBool::new(false));
    let (window_tx, window_rx) = std::sync::mpsc::channel::<MainWindowHandle>();

    let host = UiHost::spawn(
        &gpu,
        {
            let requests_tx = requests_tx.clone();
            let current_ticket = Arc::clone(&current_ticket);
            let gpu = Arc::clone(&gpu);
            let runtime = runtime.handle().clone();
            let controlling = Arc::clone(&controlling);
            let active_outgoing = Arc::clone(&active_outgoing);
            let trust_flag = Arc::clone(&trust_flag);
            let allow_tx = allow_tx.clone();
            let tray_active = Arc::clone(&tray_active);
            let quitting = Arc::clone(&quitting);
            move |globals| {
                build_ui(
                    requests_tx,
                    prompt_tx,
                    current_ticket,
                    allow_tx,
                    window_tx,
                    globals,
                    gpu,
                    runtime,
                    controlling,
                    active_outgoing,
                    presence_reload_tx,
                    trust_flag,
                    tray_active,
                    quitting,
                )
                .map_err(|e| e.to_string())
            }
        },
        UI_START_TIMEOUT,
    )
    .map_err(|e| AppError::Startup(format!("界面线程：{e}")))?;
    let window = window_rx
        .recv_timeout(UI_HANDOFF_TIMEOUT)
        .map_err(|_| AppError::Startup("界面线程没有交回主窗口句柄".into()))?;

    let outcome = runtime.block_on(with_ui_teardown(
        &host,
        UI_TEARDOWN_BOUND,
        flow(
            opts,
            &host,
            window,
            requests_tx,
            requests_rx,
            current_ticket,
            prompt_rx,
            allow_tx,
            allow_rx,
            controlling,
            active_outgoing,
            presence_reload_rx,
            Arc::clone(&trust_flag),
            tray_active,
            quitting,
        ),
    ));
    // 运行时收尾不无限期等后台阻塞任务：等待期间开建的媒体构建可能还在
    // 跑（上限 crate::RUNTIME_SHUTDOWN_BOUND）。界面看护线程随进程结束。
    runtime.shutdown_timeout(crate::RUNTIME_SHUTDOWN_BOUND);
    outcome
}

/// 数据目录下的节点私钥：经 [`DpapiFileStore`] 调 [`load_or_create`]（Task 6：
/// 存着的照用、没存的新建并存盘、读不出来挪开换新并报告）。
pub fn load_node_key() -> Result<NodeKey, AppError> {
    let dir = crate::paths::data_dir().map_err(|e| AppError::Startup(format!("数据目录：{e}")))?;
    let store = DpapiFileStore::new(dir.join("node.key"));
    load_or_create(&store).map_err(|e| AppError::Startup(format!("节点密钥：{e}")))
}

/// 主循环：建端点 → 装配授权（Task 9）→ 注册与心跳（Task 10）→（换）票
/// 据 → 接受连接 → 串流 → 收尾换票，直到窗口关闭。
// 参数表是各条会话/界面通道的既有形态（Task 10 加 controlling 后超过
// clippy 的默认上限；与 controller_flow 的处理一致）。
#[allow(clippy::too_many_arguments)]
async fn flow(
    opts: ControlledOpts,
    host: &UiHost,
    window: MainWindowHandle,
    requests_tx: UnboundedSender<Request>,
    mut requests_rx: mpsc::UnboundedReceiver<Request>,
    current_ticket: Arc<Mutex<String>>,
    prompt_rx: PromptAnswers,
    allow_tx: tokio::sync::watch::Sender<bool>,
    mut allow_rx: tokio::sync::watch::Receiver<bool>,
    controlling: Arc<Mutex<Option<String>>>,
    active_outgoing: ActiveOutgoing,
    presence_reload_rx: tokio::sync::watch::Receiver<u64>,
    trust_checked: Arc<AtomicBool>,
    tray_active: Arc<AtomicBool>,
    quitting: Arc<AtomicBool>,
) -> Result<(), AppError> {
    // 节点私钥：数据目录下的 node.key（Task 6 的规则：读不出来先挪开再换
    // 新）。换了身份，等待主控端时的明细第一行就说明它——这一次运行里，
    // 记着旧公钥的主控端都会弹出告警。
    let node_key = load_node_key()?;
    let identity_changed = node_key.replaced_unreadable;
    if identity_changed {
        tracing::warn!("节点密钥读不出来，已换成新的：这台机器的身份变了");
    }
    let node = build_endpoint(&EndpointConfig {
        relay: opts.relay.clone(),
        bind: None,
        accept: true,
        secret_key: Some(node_key.key.clone()),
        cc: Default::default(),
    })
    .await
    .map_err(|e| AppError::Startup(format!("建立端点：{e}")))?;

    // Task 9 装配：授权三源与临时验证码。限流表从 auth_state.json 恢复
    // （重启不清零，Review Focus 1），临时验证码内存生成——一次运行一个
    // 码，永不落盘（裁决 R-2A-3）。固定密码记录与三档开关不再启动时读死
    // （Task 11）：accept_round 每轮接受现读 password.json 与 settings.json，
    // 设置里改了下一条连接就生效。
    let data_dir =
        crate::paths::data_dir().map_err(|e| AppError::Startup(format!("数据目录：{e}")))?;
    let refresh_policy = PasswordStoreFile::open(&data_dir)
        .and_then(|store| store.load())
        .map(|file| file.refresh.unwrap_or_default())
        .unwrap_or_default();
    let limiter_entries = AuthStateFile::open(&data_dir)
        .and_then(|store| store.load())
        .map_err(|e| AppError::Startup(format!("授权状态存储：{e}")))?;
    let limiter = RateLimiterState::restore(limiter_entries, RateLimitConfig::default());
    let (temp_code, temp_record) = auth_ui::generate_temp_code()?;
    let auth = Arc::new(auth_ui::AuthState::new(
        temp_record,
        temp_code,
        limiter,
        node.addr.id,
        unix_ms_now(),
    ));
    let trusted_devices = TrustedDevices::open(&data_dir)
        .map(Arc::new)
        .map_err(|e| AppError::Startup(format!("可信设备名单：{e}")))?;
    // 会话宽限是内存态：每次运行空着起步（Task 13 的重连在会话里记它）。
    let grace = Arc::new(GraceTrust::new());
    // 阶梯的 trusted 闭包拿走一份（只读）；流程里另留一份做 Task 13 的
    // 两处宽限记忆（接受时 + 会话结束时）。
    let trusted = auth_ui::trusted_closure(trusted_devices, Arc::clone(&grace));
    // 阶梯的依赖收拢一处：令牌账本、trusted 闭包、授权内存态、数据目录与
    // 信任复选框镜像（验证器每轮接受现装，见 accept_round）。
    let ladder = LadderDeps {
        // 票据令牌的账本：每次换票记一笔，阶梯的票据档按它放行。
        tokens: TicketTokens::default(),
        trusted,
        auth: Arc::clone(&auth),
        data_dir: data_dir.clone(),
        trust_checked,
    };

    // 本设备卡片（Task 9）：ID 用注册短 ID（没有就是「未注册」，Task 10
    // 注册成功后由 presence 的 Registered 事件换成真 ID），验证码是内存里
    // 的临时码。
    let settings_store =
        SettingsStore::open(&data_dir).map_err(|e| AppError::Startup(format!("设置存储：{e}")))?;
    let settings_file = settings_store
        .load()
        .map_err(|e| AppError::Startup(format!("设置存储：{e}")))?;
    let raw_device_id = settings_file
        .short_id
        .clone()
        .unwrap_or_else(|| "未注册".to_owned());
    window.set_device_id(raw_device_id.clone());
    window.set_device_code(card_code(&auth));

    let shell = Arc::new(crate::controlled_shell::ControlledShell::spawn(
        data_dir.clone(),
        raw_device_id,
        window.clone(),
        requests_tx,
        allow_tx,
        tray_active,
        quitting,
        Arc::clone(&active_outgoing),
    ));

    let (presence_shutdown_tx, presence_shutdown_rx) = tokio::sync::watch::channel(false);
    let announce_shutdown = presence_shutdown_rx.clone();
    let presence_task = crate::controlled_shell::spawn_presence_supervisor(
        data_dir.clone(),
        node_key.key.clone(),
        node.endpoint.clone(),
        window.clone(),
        Arc::clone(&controlling),
        Arc::clone(&shell),
        presence_shutdown_rx,
        presence_reload_rx,
        PIPELINE_JOIN_BOUND,
    );

    // Task 12：局域网宣告任务（`lan_discovery` 开关控制宣告，关掉即
    // unregister）。与 presence 共用同一条 shutdown（flow 的每条出口一起
    // 收尾）；存储打不开就不宣告（安全方向），只记一条日志。宣告状态回
    // 喂设置 › 网络 的状态行。
    let announce_task = match SettingsStore::open(&data_dir) {
        Ok(store) => Some(tokio::spawn(settings_ui::run_lan_announcer(
            node.endpoint.clone(),
            node.addr.id,
            store,
            announce_shutdown,
            window.clone(),
        ))),
        Err(error) => {
            tracing::warn!(error = %error, "设置存储打不开，局域网宣告不启动");
            None
        }
    };

    window.set_status("等待主控端连接".into());
    window.set_detail(waiting_detail(identity_changed));

    let mut gone = host.gone();
    // 下面的循环每条退出路径都以 presence 收尾（shutdown + 有界等待）：
    // 包一层 async 块，return 也走同一个出口。
    let outcome: Result<(), AppError> = async {
    // None 表示“下一轮必须换新票”（启动、重新生成、断开之后）。
    let mut ticket: Option<Ticket> = None;
    let mut build = PendingBuild::empty();
    // 本机要串流的画面（两处接受回合共用同一份）。
    let offer = VideoOffer {
        display: DisplayInfo {
            display_id: opts.display,
            width: opts.width,
            height: opts.height,
        },
        codec: Codec::H264,
        width: opts.width,
        height: opts.height,
    };
    loop {
        // 接受门（Task 9）：「允许他人远程协助」关着时不跑真正的阶梯，但
        // 接受回合照跑、带着 busy = true（评审 S1）：quinn 会把没人 accept
        // 的连接排队，开关一开最老的那条还悄悄跑一遍阶梯——关着的门要把
        // 进来的每个对端当场答掉（Busy）并收线，阶梯与提示都不跑。「重新
        // 生成」关着也照换（票据行是本机随时可看的，令牌照记账），「断
        // 开」无会话可断。媒体构建仍在门后起步：关着的机器不白占一路采集。
        if !*allow_rx.borrow_and_update() {
            grace.clear();
            window.set_being_controlled(false);
            tokio::select! {
                _ = gone.changed() => return Ok(()),
                request = requests_rx.recv() => match request {
                    Some(Request::NewTicket) => {
                        grace.clear();
                        window.set_being_controlled(false);
                        ticket = Some(fresh_ticket(&node, &window, &current_ticket, &ladder.tokens)?);
                    }
                    Some(Request::Disconnect) => {
                        grace.clear();
                        window.set_being_controlled(false);
                    }
                    Some(Request::Quit) | None => return Ok(()),
                },
                _ = allow_rx.changed() => {}
                // 关门期间的接受回合：核心在 Hello 之后立刻回 Busy 并收
                // 线；回合出错只记日志，循环继续等。
                result = accept_round(
                    &opts,
                    &node,
                    offer.clone(),
                    &window,
                    &prompt_rx,
                    &ladder,
                    true,
                ) => {
                    if let Err(reason) = result {
                        tracing::warn!(reason = %reason, "关门期间的接受回合出错，继续等待");
                    }
                }
            }
            continue;
        }
        // 没有在途构建就启动一个；Timeout/握手失败后保留，下一轮接着用。
        build.start(&opts);

        let must_renew = match ticket.as_ref() {
            None => true,
            Some(current) => ticket_remaining(current) < RENEW_AHEAD,
        };
        if must_renew {
            ticket = Some(fresh_ticket(
                &node,
                &window,
                &current_ticket,
                &ladder.tokens,
            )?);
        }
        // must_renew 分支保证了 Some；这个分支仅为满足类型检查。
        let Some(current) = ticket.as_ref() else {
            return Err(AppError::Startup("内部错误：没有可用的票据".into()));
        };

        // 接受一轮回合：永远停在 accept_round 里或会话等待里，绝不空转。
        // 同时监听 allow_rx：用户关掉“允许他人远程协助”时立刻中断在途 30 s
        // 接听回合，不留时间窗。
        let outcome = tokio::select! {
            _ = gone.changed() => return Ok(()),
            changed = allow_rx.changed() => {
                if changed.is_err() {
                    return Ok(());
                }
                if !*allow_rx.borrow_and_update() {
                    grace.clear();
                    window.set_being_controlled(false);
                }
                continue;
            }
            request = requests_rx.recv() => match request {
                // 重新生成：清空会话宽限并作废当前票据（下一轮换新并打印）。
                Some(Request::NewTicket) => {
                    grace.clear();
                    window.set_being_controlled(false);
                    ticket = None;
                    continue;
                }
                // 断开所有远控：清空可能残留的宽限窗口与被控状态条。
                Some(Request::Disconnect) => {
                    grace.clear();
                    window.set_being_controlled(false);
                    continue;
                }
                Some(Request::Quit) | None => return Ok(()),
            },
            result = accept_round(
                &opts,
                &node,
                offer.clone(),
                &window,
                &prompt_rx,
                &ladder,
                false,
            ) => result,
        };
        // 授权回合结束（任何结果）都把提示收起来：set_prompting 走 dispatch，
        // 在运行时线程上调没问题。名单可能刚被「信任此设备」写过（Task 11
        // 的落盘包装）：设置 › 安全 的列表就地重推。
        window.set_prompting(false);
        security_ui::refresh_trusted_devices(&window, &data_dir);

        match outcome {
            Err(AcceptError::Timeout) => {
                // 没人来：快过期的票换新，否则原票继续等；在途构建保留。
                // 上一场连接断开后亮着的「本机正在被远程控制」在这里熄灭：
                // 宽限窗口过了都没人回来，就是真的没有会话了（Task 13 的
                // 重连等待在 ConnectionLost 分支里保持它亮着）。
                window.set_being_controlled(false);
                if ticket_remaining(current) < RENEW_AHEAD {
                    ticket = None;
                }
                continue;
            }
            Err(AcceptError::Handshake(reason)) => {
                tracing::warn!(reason = %reason, "一次握手失败，继续等待");
                continue;
            }
            Err(AcceptError::Transport(reason)) => {
                tracing::warn!(reason = %reason, "传输层错误，1 s 后继续等待");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
            Ok(AcceptOutcome::Rejected(reason)) => {
                window.set_status(format!("主控端被拒绝：{reason:?}"));
                tracing::warn!(reason = ?reason, "拒绝了主控端");
                continue;
            }
            // 所有者只在无会话时接受，Busy 不应发生；仍按计划把原因写进状态
            // 行（与 Rejected 一致），再继续等待。
            Ok(AcceptOutcome::Busy) => {
                window.set_status("主控端被拒绝：控制器已在会话中（Busy）".into());
                tracing::warn!("接受到 Busy 结果（不应发生），继续等待");
                continue;
            }
            Ok(AcceptOutcome::Session(session)) => {
                // 仅在 StreamEnd::ConnectionLost 记住宽限（见 stream()），用户显式断开/
                // 换票/关闭允许远控时绝不留宽限窗口。
                window.set_status("已连接".into());
                // 窗口级的「本机正在被远程控制」翻亮：远程协助页压出横条。
                window.set_being_controlled(true);
                // 权限在应用层的体现：非 CONTROL 的会话一律只读（Task 14 据
                // 此不接输入通道），明细行写明白。
                let session_kind = if session.granted() == permission::CONTROL {
                    "可控制会话"
                } else {
                    "只读会话"
                };
                window.set_detail(format!(
                    "{}x{}  H.264  {} kbit/s  display {}  {}",
                    opts.width, opts.height, opts.bitrate_kbps, opts.display, session_kind
                ));
                let peer_label = short_id(&session.remote_id());
                shell.on_session_start(peer_label);
                let session = Arc::new(session);
                // 控制器连上的此刻收下建好的媒体；构建失败在这里浮出——
                // 与从前 stream 里现建的位置一致。
                let media = match build.take() {
                    Some(task) => match task.await {
                        Ok(Ok(media)) => media,
                        Ok(Err(error)) => {
                            shell.on_session_end();
                            return Err(AppError::from(error));
                        }
                        Err(error) => {
                            shell.on_session_end();
                            return Err(AppError::Startup(format!("媒体构建任务：{error}")));
                        }
                    },
                    // 循环顶部保证了在途构建；这个分支只为类型完整兜底。
                    None => {
                        shell.on_session_end();
                        return Err(AppError::Startup("内部错误：没有在途的媒体构建".into()));
                    }
                };
                let stream_res = stream(
                    session,
                    media,
                    opts.clone(),
                    &grace,
                    shell.overlay_handle(),
                    &mut gone,
                    &mut requests_rx,
                )
                .await;
                shell.on_session_end();
                match stream_res {
                    Ok(StreamEnd::UiGone) => return Ok(()),
                    Ok(end_kind @ (StreamEnd::Continue | StreamEnd::ConnectionLost)) => {
                        if matches!(end_kind, StreamEnd::Continue) {
                            grace.clear();
                            window.set_being_controlled(false);
                        }
                        window.set_status("等待主控端连接".into());
                        window.set_detail(waiting_detail(identity_changed));
                        // 会话结束按策略换新临时验证码（Task 9 / 裁决
                        // R-2A-3），新码喂回卡片。策略每场会话结束现读
                        // （Task 11）：password.json 的单一事实源——设置里
                        // 改了策略，下一场会话结束就生效，不用重启；读失败
                        // 沿用启动时读的那份。换新失败只记日志：旧码继续
                        // 有效，应用不为一次派生失败退出。
                        let refresh_now = PasswordStoreFile::open(&data_dir)
                            .and_then(|store| store.load())
                            .map(|file| file.refresh.unwrap_or_default())
                            .unwrap_or_else(|_| refresh_policy.clone());
                        match auth_ui::rotate_temp_code(
                            &auth,
                            refresh_now,
                            unix_ms_now(),
                        ) {
                            Ok(()) => window.set_device_code(card_code(&auth)),
                            Err(error) => {
                                tracing::warn!(error = %error, "临时验证码没有换新，沿用旧码");
                            }
                        }
                        // 会话结束换新票据（重新打印 TICKET）；下一轮顶部
                        // 会起一轮新的构建。
                        ticket = None;
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
    }
    }
    .await;
    // 优雅结束任何活跃的主控会话（触发 ReleaseAll 并释放端点）再关被控端外壳与端点。
    disconnect_active_outgoing(&active_outgoing);
    let wait_deadline = Instant::now() + Duration::from_millis(1500);
    while lock_shared(&active_outgoing).is_some() && Instant::now() < wait_deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let _ = presence_shutdown_tx.send(true);
    shell.shutdown();
    let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, presence_task).await;
    if let Some(task) = announce_task {
        let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, task).await;
    }
    if tokio::time::timeout(PIPELINE_JOIN_BOUND, node.endpoint.close())
        .await
        .is_err()
    {
        tracing::warn!(
            "被控端端点没有在 {} s 内关闭",
            PIPELINE_JOIN_BOUND.as_secs()
        );
    }
    outcome
}

/// 接受回合的阶梯依赖（Task 9 装配的产物）：票据令牌的账本（换票时也
/// 记账）、trusted 闭包（持久名单 + 宽限）、本机的授权内存态与数据目录
/// （Task 11：安全设置与访问密码的记录每轮接受现读——设置里改了不用重启）、
/// 提示的「信任此设备」复选框镜像（界面的回调写，落盘包装读）。
struct LadderDeps {
    tokens: TicketTokens,
    trusted: TrustedFn,
    auth: Arc<auth_ui::AuthState>,
    data_dir: PathBuf,
    trust_checked: Arc<AtomicBool>,
}

// 设置 › 安全 的装配（Task 11）住在 `security_ui`：这里只再导出装配钩子
// ——auth_flow 的六处测试调用与 accept_round 都走 `controlled::` 这条路
// 径（评审 R-T11-1 的搬家，路径不变）。
pub use crate::security_ui::build_security_hooks;

/// 关门应客回合的芯（评审 S1 的分支；Task 11 评审留给修复波的无头钉子在
/// 这里落）：`busy = true` 直通核心——Hello 之后立刻回 Busy 并收线，阶梯
/// 与提示都不跑（钩子只是形参）。`accept_round` 的关门臂与无头测试都走
/// 这一颗（同一芯，不是平行装配）；`#[doc(hidden)] pub` 是本 crate 对测
/// 试缝的既有形状。
#[doc(hidden)]
pub async fn accept_busy_round(
    node: &NodeEndpoint,
    offer: VideoOffer,
    tokens: TicketTokens,
    hooks: AuthHooks,
) -> Result<AcceptOutcome, AcceptError> {
    accept_controller_auth(node, offer, true, tokens, hooks, our_features()).await
}

/// 一轮接受连接（Task 9 起走核心的授权阶梯）：默认装配按设置 › 安全现读
/// 的三档开关与访问密码记录把三源钩子交给阶梯——可信名单/会话宽限先放，
/// 「验证码连接」开着才有挑战档，「免密连接」开着才有弹窗档，双重验证时
/// 答对的证明也进弹窗；基准与测试的 `auto_accept` 用「票据档 + 恒答提示
/// 档」表达（评审 F1：令牌仍是硬条件，见 `auth_ui::auto_accept_hooks`）。
/// 设置或存储读失败按一次握手失败收口（fail-closed：读不出的安全设置不放
/// 人）。`busy` 为真时核心在 Hello 之后立刻回 Busy 并收线（接受门关着时
/// 的应客回合，评审 S1——阶梯与提示都不跑，钩子只是形参）。
/// `announce_features` 传 [`our_features`]——计划 2A 不加特性位，恒为 0。
async fn accept_round(
    opts: &ControlledOpts,
    node: &NodeEndpoint,
    offer: VideoOffer,
    window: &MainWindowHandle,
    prompt_rx: &PromptAnswers,
    ladder: &LadderDeps,
    busy: bool,
) -> Result<AcceptOutcome, AcceptError> {
    let hooks = match opts.auto_accept {
        // 基准与测试：自动允许所请求的权限（装配在 auth_ui::auto_accept_hooks）。
        AutoAccept::Control => auth_ui::auto_accept_hooks(permission::CONTROL),
        // 基准与测试：自动只允许观看。
        AutoAccept::View => auth_ui::auto_accept_hooks(permission::VIEW),
        // 默认：按安全设置现读装配（Task 11）。回调要求 'static，窗口句柄
        // 和接收端都按值搬进去。
        AutoAccept::Off => {
            let security = security_ui::load_security_at(&ladder.data_dir)
                .map_err(|error| AcceptError::Handshake(format!("安全设置读取失败：{error}")))?;
            let fixed = PasswordStoreFile::open(&ladder.data_dir)
                .and_then(|store| store.load())
                .map(|file| file.fixed)
                .map_err(|error| {
                    AcceptError::Handshake(format!("访问密码存储读取失败：{error}"))
                })?;
            let verifier = security.code.then(|| {
                auth_ui::password_verifier(
                    Arc::clone(&ladder.auth),
                    fixed,
                    ladder.data_dir.clone(),
                    security.dual,
                )
            });
            let window = window.clone();
            let prompt_rx = Arc::clone(prompt_rx);
            let trust_checked = Arc::clone(&ladder.trust_checked);
            let prompt_trust = Arc::clone(&trust_checked);
            build_security_hooks(
                &security,
                Arc::clone(&ladder.trusted),
                verifier,
                ladder.data_dir.clone(),
                trust_checked,
                move |request| Box::pin(prompt(window, request, prompt_rx, prompt_trust)),
            )
        }
    };
    if busy {
        // 关门臂走 [`accept_busy_round`] 这颗芯（Task 11 评审留给修复波的
        // 无头钉子把它抽了出来）：Hello 之后立刻回 Busy——钩子照装配（Off
        // 臂的设置读失败仍按一次握手失败收口，fail-closed），核心不碰它。
        return accept_busy_round(node, offer, ladder.tokens.clone(), hooks).await;
    }
    accept_controller_auth(
        node,
        offer,
        busy,
        ladder.tokens.clone(),
        hooks,
        our_features(),
    )
    .await
}

/// 把一次连接请求摆到界面上等人回答。核心那边在 [`AUTHORIZE_TIMEOUT`] 后
/// 自己按拒绝收尾；这里早 1 秒放弃，保证界面先于握手结果安静下来。
/// 「信任此设备」复选框（Task 11）随提示出现：勾选状态先清零（上一场的
/// 勾选不作数），界面的 `trust-changed` 回调把它镜像进 `trust_checked`，
/// [`build_security_hooks`] 的落盘包装在答案允许时读它。
async fn prompt(
    window: MainWindowHandle,
    request: ConnectRequest,
    prompt_rx: PromptAnswers,
    trust_checked: Arc<AtomicBool>,
) -> Decision {
    // 排空迟到的旧答案：只有这次提示弹出的回答作数。
    while prompt_rx.lock().await.try_recv().is_ok() {}
    trust_checked.store(false, Ordering::Relaxed);
    window.set_trust_offered(true);
    window.set_trust_checked(false);
    let requested = if request.requested == permission::CONTROL {
        "可控制"
    } else {
        "只读"
    };
    window.set_prompt_text(format!(
        "来源：{}\n请求的权限：{}",
        short_id(&request.remote),
        requested
    ));
    window.set_prompting(true);
    // 主窗口隐藏在托盘后台时，有入站授权请求必须拉起置前让用户看到。
    window.show_and_raise();
    let answer = {
        let mut rx = prompt_rx.lock().await;
        tokio::time::timeout(AUTHORIZE_TIMEOUT - Duration::from_secs(1), rx.recv()).await
    };
    match answer {
        Ok(Some(answer)) => answer_to_decision(answer),
        // 超时（或提示通道关闭）按拒绝处理：与核心对无应答的兜底一致。
        _ => Decision::Reject(RejectReason::Unauthorized),
    }
}

/// 对方节点公钥的缩写：十六进制形式的前 8 位加“…”加后 4 位。授权提示、
/// 信任名单的名字与主控端安全行的身份注记共用（主控端的公钥告警显示的是
/// 两个完整的公钥）。
pub(crate) fn short_id(id: &iroh::EndpointId) -> String {
    let full = id.to_string();
    format!("{}…{}", &full[..8], &full[full.len() - 4..])
}

/// 串流一路会话：用交给它的媒体（等待连接期间就已建好，见
/// [`PendingBuild`]）建发送管线，等“会话关闭 / 发送端自弃 / 两个按钮 /
/// 界面关闭”里最早的一件，然后按序收尾。
async fn stream(
    session: Arc<ControlledSession>,
    media: ControlledMedia,
    opts: ControlledOpts,
    grace: &GraceTrust,
    overlay: Option<Arc<yq_platform_windows::overlay::OverlayHandle>>,
    gone: &mut watch::Receiver<bool>,
    requests_rx: &mut mpsc::UnboundedReceiver<Request>,
) -> Result<StreamEnd, AppError> {
    // 句柄装在 Option 里：SelectDisplay 的重建要"停旧 → 重建 → 换新"，
    // join 消费句柄（self），取走才能换。
    let sender_handle = run_sender(
        Arc::clone(&session),
        media.capture,
        media.encoder,
        SenderConfig {
            codec: Codec::H264,
            // 起步码率按路径钳制（Task 13，设计 7.2 的「走中继限码率」）：
            // 中继会话钳到上限，直连原样；会话建立时钳一次，路径升级回直
            // 连不回补（计划 3 的自适应管动态）。
            bitrate_kbps: supervise::capped_bitrate_kbps(opts.bitrate_kbps, session.path_kind()),
            keyframe_interval: 120,
            max_fps: 0,
            adapt: yq_core::media::send::AdaptMode::Off,
            rebuild_shrinks_frames: true,
            intra_refresh: false,
            fec: yq_core::media::fec::FecConfig::default(),
        },
    )
    .map_err(|e| AppError::Startup(format!("发送管线：{e}")))?;
    let mut snapshot = sender_handle.snapshot.clone();
    let mut sender = Some(sender_handle);

    // 输入与剪贴板的接收循环（Task 14）随会话起、随会话收。控制广播在
    // spawn 之前订阅、接收端随参数进去：spawn 之后再订阅会输给最早的一条
    // `SetClipboardSync`（主控端会话一建立就可能发它），开关就再也不动。
    let control = session.subscribe_control();
    // 注入器的映射单元（Task 10）：这里建好、随参数进 incoming_loop，注入
    // 器与切换路径共享同一份；清单枚举完成后填入初始所选的矩形，切换成功
    // 后换内容。枚举失败单元留空——注入器按今天的主屏行为逐字节工作。
    let display_map = DisplayMap::default();
    let mut incoming = tokio::spawn(incoming_loop(
        Arc::clone(&session),
        control,
        display_map.clone(),
        overlay,
    ));

    // ===== 2C：音频发送生命周期与静音恢复 =====
    // 控制广播的第二份订阅：AudioRequest 启停音频发送端，SetSpeakerMute 走
    // MuteGuard（只读会话拒收并计数，R-2C-3）。任务随会话收：先请求退出
    // （它在退出路上停发送端、还原静音），再限时等它。
    let (audio_shutdown_tx, audio_shutdown_rx) = watch::channel(false);
    let mut audio = tokio::spawn(run_audio_control(
        Arc::clone(&session),
        session.granted() == permission::CONTROL,
        audio_shutdown_rx,
    ));

    // ===== 2C：显示器清单与切换 =====
    // 握手后发清单（协议的 DisplayList 就地一次）。清单的枚举是只读的
    // DXGI/DisplayConfig 查询（阻塞），丢给 blocking 线程并限时；枚举失败
    // 发空清单（主控端的显示屏行灰着，会话不受影响）。广播的第三份订阅
    // 专门接 SelectDisplay。
    let displays = display_inventory(&media.gpu).await;
    let entries: Vec<DisplayEntry> = displays.iter().map(|d| d.entry.clone()).collect();
    // 初始所选显示器的矩形 + 整个桌面的包围矩形填进注入器的映射单元
    // （Task 10）：输入流可能先于枚举到达——单元为空时注入器按今天的
    // 行为工作，填入后的下一个绝对事件就走映射。
    if let (Some(rect), Some(desktop)) = (
        display_rect(opts.display, &entries),
        injector_desktop_bounds(&entries),
    ) {
        display_map.set(rect, desktop);
    }
    if let Err(error) = session
        .send_control(ControlMessage::DisplayList {
            displays: entries.clone(),
        })
        .await
    {
        tracing::warn!(error = %error, "显示器清单没有送到主控端");
    }
    let mut display_control = session.subscribe_control();
    let mut current_display: u8 = opts.display;

    // 会话主等待：select 一轮只能完成一件，SelectDisplay 处理完要回到同一
    // 组等待——外面套一层 loop（continue = 继续等，break = 会话该收场了）。
    let end = loop {
        tokio::select! {
            _ = gone.changed() => break StreamEnd::UiGone,
            // 连接结束（对端断开或网络中断超时）：把对端记进宽限，宽限期从断
            // 开起算（S3）；控制器的守护在窗口内重连时走阶梯的 trusted 臂。
            _ = session.wait_closed() => {
                supervise::remember_grace(grace, &session);
                break StreamEnd::ConnectionLost;
            }
            request = requests_rx.recv() => match request {
                // 断开和重新生成在这里是同一件事：清宽限、结束会话，外层换票。
                Some(Request::NewTicket) | Some(Request::Disconnect) => {
                    grace.clear();
                    break StreamEnd::Continue;
                }
                Some(Request::Quit) | None => {
                    grace.clear();
                    break StreamEnd::UiGone;
                }
            },
            // 发送端自己放弃（连续失败 30 次）时 running 翻成 false。
            _ = wait_running_false(&mut snapshot) => break StreamEnd::Continue,
            message = display_control.recv() => match message {
                // 切换目标：整条 R-2C-5 重建路径在 switch_display 里（有界），
                // 完成后回到同一组等待。重建把 sender 换成新的。
                Ok(ControlMessage::SelectDisplay { display_id }) => {
                    switch_display(
                        &session,
                        &mut sender,
                        &mut snapshot,
                        &opts,
                        &entries,
                        &display_map,
                        &mut current_display,
                        display_id,
                    )
                    .await;
                    continue;
                }
                // 会话的广播关了 = 会话结束。
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break StreamEnd::Continue,
                _ => continue,
            },
        }
    };

    // 声音接线先收：静音的还原要赶在其他收尾之前。限时内没停就中止——
    // 取消路径上 MuteGuard 的 Drop 兜底还原。
    let _ = audio_shutdown_tx.send(true);
    match tokio::time::timeout(PIPELINE_JOIN_BOUND, &mut audio).await {
        Ok(Ok(refused)) => {
            if refused > 0 {
                tracing::info!(refused, "会话期间拒收了只读会话的静音请求");
            }
        }
        Ok(Err(error)) => tracing::warn!(error = %error, "音频控制任务 panic"),
        Err(_) => {
            audio.abort();
            tracing::warn!(
                "音频控制任务没有在 {} s 内停下",
                PIPELINE_JOIN_BOUND.as_secs()
            );
        }
    }

    // 收尾顺序：停发送端 → 有界 join（记下 Err）→ 有界关会话 → 有界等接收
    // 循环；媒体（捕获、编码器已随 run_sender 移走，这里只剩 GPU 句柄）在
    // 函数返回时一起销毁。
    if let Some(sender) = sender.take() {
        sender.stop();
        match tokio::time::timeout(PIPELINE_JOIN_BOUND, sender.join()).await {
            Ok(Ok(())) => {}
            Ok(Err(reason)) => tracing::warn!(reason = %reason, "发送管线以错误结束"),
            Err(_) => tracing::warn!("发送管线没有在 {} s 内停下", PIPELINE_JOIN_BOUND.as_secs()),
        }
    }
    // 会话关闭限时：超时只记日志，session 随函数返回被丢弃（连接随之关闭）。
    if tokio::time::timeout(PIPELINE_JOIN_BOUND, session.close())
        .await
        .is_err()
    {
        tracing::warn!("会话没有在 {} s 内关闭", PIPELINE_JOIN_BOUND.as_secs());
    }
    // 接收循环限时：连接已关，它正常情况下早就退出（next_incoming 给出
    // None）；到时没停才中止它。只中止 incoming_loop 本身——它里面 spawn
    // 的 run_input 任务（Task 3）仍然不被特意中止：核心的 run_input 如今在
    // 每条结束路径上都松开一切，future 被丢弃（取消）也在 Drop 里
    // release_all，让它跑到自己的收尾只为留下通道统计。（借 `&mut` 等待，
    // 句柄留在手里，超时分支才中止得动。）
    match tokio::time::timeout(PIPELINE_JOIN_BOUND, &mut incoming).await {
        Ok(Ok(())) => {}
        Ok(Err(reason)) => tracing::warn!(reason = %reason, "接收循环任务以错误结束"),
        Err(_) => {
            incoming.abort();
            tracing::warn!("接收循环没有在 {} s 内停下", PIPELINE_JOIN_BOUND.as_secs());
        }
    }
    Ok(end)
}

/// 剪贴板消息通道的容量：消息小而稀少，16 够缓冲一轮开关。
const CLIPBOARD_QUEUE: usize = 16;

/// 等对端特性宣告的上界。宣告由握手送上线路、读任务异步记账，这里短轮询
/// 等它；时值远大于一次往返，特性位开着的会话毫秒级就位。旧构建的对端什
/// 么也不会宣告，等满上界就照常收场——没有引擎，也没有任何文件答复。
const FEATURES_WAIT: Duration = Duration::from_secs(5);

/// 特性宣告的轮询周期。
const FEATURES_POLL: Duration = Duration::from_millis(20);

/// 被控端 File 流交接队列的容量：与核心 uni dispatcher 的 file 队列同款，
/// 满了就地停流（入站循环的臂负责），不阻塞分派。
const FILE_STREAM_QUEUE: usize = 16;

/// 引擎事件通道的容量：与引擎测试同款；日志任务随取随走，装满了引擎只丢
/// 事件不阻塞。
const FILE_EVENTS_QUEUE: usize = 64;

/// 被控端会话期间输入与剪贴板的接收循环：唯一调
/// [`ControlledSession::next_incoming`] 的地方。可控制会话先建剪贴板同步的
/// 三件套（[`WinClipboard`]、两条消息通道、默认关着的开关——开关由主控端的
/// [`ControlMessage::SetClipboardSync`] 经预先订阅好的广播接收端搬动）与开
/// 关跟随者；只读会话两者都不建：控制器能从通用控制路径发来一条
/// `SetClipboardSync`，不能让任何这样的消息让这台机器开始读自己的剪贴板
/// （核心那边 [`ControlledSession::send_clipboard`] 的拒绝不受影响）。再把
/// 流交出去：输入流给 [`run_input`]（只读会话在核心里就领不到输入流，
/// Task 3，所以这里不用再判权限；[`SendInputInjector`] 的第一次真注入就
/// 发生在这条路上），剪贴板流给 [`read_clipboard_stream`]（同样只有可控制
/// 会话领得到）。连接结束（`next_incoming` 给出 `None` 或出错）循环就结束；
/// spawn 出去的任务各自随通道/连接的关闭收尾，[`run_input`] 退出时自己
/// `release_all`。
async fn incoming_loop(
    session: Arc<ControlledSession>,
    control: tokio::sync::broadcast::Receiver<ControlMessage>,
    display_map: DisplayMap,
    overlay: Option<Arc<yq_platform_windows::overlay::OverlayHandle>>,
) {
    let incoming_tx = if session.granted() == permission::CONTROL {
        let (sync_tx, sync_rx) = watch::channel(false);
        let (outgoing_tx, outgoing_rx) = mpsc::channel(CLIPBOARD_QUEUE);
        let (incoming_tx, incoming_rx) = mpsc::channel(CLIPBOARD_QUEUE);
        tokio::spawn(run_clipboard_sync(
            Box::new(WinClipboard::new()),
            outgoing_tx,
            incoming_rx,
            sync_rx,
        ));
        tokio::spawn(send_controlled_clipboard(outgoing_rx, Arc::clone(&session)));
        // 开关跟随者：SetClipboardSync 之外的广播消息忽略；广播通道滞后只记
        // 一句继续（开关短暂落后，下一条 SetClipboardSync 会纠正）；发送端没
        // 了（会话结束）任务退出。
        tokio::spawn({
            let mut control = control;
            let sync_tx = sync_tx.clone();
            async move {
                loop {
                    match control.recv().await {
                        Ok(ControlMessage::SetClipboardSync { enabled }) => {
                            let _ = sync_tx.send(enabled);
                        }
                        Ok(_) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(skipped, "控制消息落后了，剪贴板开关可能不是最新值");
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        });
        Some(incoming_tx)
    } else {
        // 只读会话：三件套与跟随者都不建；订阅来的广播接收端就地丢弃。
        drop(control);
        None
    };
    // 文件传输的三重角色（收文件、答浏览、供文件）都活在这条装配任务里：
    // 起不起引擎由它按授权与特性宣告决定（[`attach_controlled_files`]）。
    let (file_streams_tx, file_streams_rx) = mpsc::channel::<RecvStream>(FILE_STREAM_QUEUE);
    let file_task = tokio::spawn(run_controlled_files(Arc::clone(&session), file_streams_rx));
    loop {
        match session.next_incoming().await {
            Ok(Some(Incoming::Input(recv))) => {
                // run_input 在每条结束路径上都 release_all——包括 future 被
                // 丢弃——所以这里只 spawn、不记句柄，让它跑到自己的收尾。
                let session = Arc::clone(&session);
                // 注入器建在共享的映射单元上（Task 10）：切换路径换单元的
                // 内容，注入器不动；单元为空时就是今天的主屏行为。单元按
                // 条克隆——下一条输入流还有它自己的份额。
                let display_map = display_map.clone();
                let overlay = overlay.clone();
                tokio::spawn(async move {
                    match run_input(
                        session,
                        recv,
                        Box::new(crate::controlled_shell::OverlayNotingInjector::new(
                            SendInputInjector::from_map(display_map),
                            overlay,
                        )),
                    )
                    .await
                    {
                        Ok(stats) => tracing::info!(
                            injected = stats.injected,
                            skipped_stale = stats.skipped_stale,
                            failed = stats.failed,
                            "输入通道结束"
                        ),
                        Err(error) => tracing::warn!(error = %error, "输入通道以错误结束"),
                    }
                });
            }
            Ok(Some(Incoming::Clipboard(recv))) => {
                // 只读会话在核心里就领不到剪贴板流；这个分支只为类型完整兜底。
                if let Some(incoming_tx) = &incoming_tx {
                    tokio::spawn(read_clipboard_stream(recv, incoming_tx.clone()));
                }
            }
            Ok(Some(Incoming::File(recv))) => {
                // 流交给文件装配任务（引擎起好后喂 on_stream）。任务已收场
                // （会话结束/只读会话）或交接队列满时就地停流（STOP）——与
                // “未知 kind 停掉”同效，绝不阻塞入站循环。
                if let Err(e) = file_streams_tx.try_send(recv) {
                    let mut recv = e.into_inner();
                    let _ = recv.stop(0u32.into());
                }
            }
            // 连接结束：一条流都不会再来了。
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(error = %error, "接收循环读流失败，结束");
                break;
            }
        }
    }
    // 会话收尾：中止文件装配任务，引擎随它丢弃（事件日志任务随通道关闭自
    // 止）——与剪贴板三件套“随会话收”同一道闸。即便本循环从外面被中止
    // （收尾超时的兜底），装配任务也会因流通道的发送端随之丢弃而自行退出。
    file_task.abort();
}

/// 被控端的文件装配任务：等对端宣告特性位（有界轮询），到位才装配引擎，
/// 之后一条任务里并跑两路泵——控制订阅 → `on_control`，交接来的 File 流 →
/// `on_stream`。两条出口都让引擎随任务丢弃：会话收场（入站循环把流通道的
/// 发送端丢弃、或本任务从外面被中止）与控制广播关闭。
async fn run_controlled_files(
    session: Arc<ControlledSession>,
    mut stream_rx: mpsc::Receiver<RecvStream>,
) {
    // 只读会话连答复都不回：这台机器没有授予对方控制权，也就没有授予“动
    // 文件”的权限；起引擎去拒绝，等于向对方确认授权边界就在这里。与“只
    // 读会话不开剪贴板”同一语义——什么都不给（核心那边本来也不会给只读
    // 会话交文件流）。
    if session.granted() != permission::CONTROL {
        return;
    }
    // 控制订阅先拿（引擎要等宣告，订阅不等）：装配之前到达的文件控制消息
    // 由广播缓冲着，起好引擎后再喂。
    let mut control = session.subscribe_control();
    // 等宣告：有界轮询；等待期间入站循环收场（流通道发送端丢弃）就退出。
    // 宣告前就到的流先收着（交接队列有界；`early` 本身的上界是对端的并发
    // 单流数——传输层的限，16 槽的交接队列只是过路的那一道），装配后补喂
    // 引擎。
    let deadline = Instant::now() + FEATURES_WAIT;
    let mut early = Vec::new();
    loop {
        if session.peer_features().has(FEATURE_FILE_TRANSFER) {
            break;
        }
        if Instant::now() >= deadline {
            tracing::debug!("对端没有宣告文件传输特性位，本会话不起文件引擎");
            return;
        }
        tokio::select! {
            _ = tokio::time::sleep(FEATURES_POLL) => {}
            recv = stream_rx.recv() => match recv {
                Some(recv) => early.push(recv),
                // 入站循环已收场：会话都结束了，不再装配。
                None => return,
            },
        }
    }
    // 引擎装配：接收目录按 `file_transfer::receive_dir` 建（通常
    // %USERPROFILE%\Downloads\YQdesk），浏览根是用户主目录。
    let cfg = match controlled_file_config() {
        Ok(cfg) => cfg,
        Err(error) => {
            // io 错误的文本可能带着本机绝对路径：日志只记错误的种类
            // （file_transfer.rs 的接收目录同一规矩，Task 11 复审 N-1）。
            tracing::warn!(kind = %error.kind(), "接收目录不可用，本会话不起文件引擎");
            return;
        }
    };
    let Some(engine) = attach_controlled_files(&session, session.granted(), cfg) else {
        return;
    };
    for recv in early {
        engine.on_stream(recv);
    }
    tracing::info!("文件引擎已就绪：收文件、答浏览、供文件");
    loop {
        tokio::select! {
            msg = control.recv() => match msg {
                Ok(msg) => engine.on_control(&msg),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "控制消息落后了，文件引擎可能错过一条");
                }
                Err(_) => break,
            },
            recv = stream_rx.recv() => match recv {
                Some(recv) => engine.on_stream(recv),
                // 入站循环已收场：引擎随任务丢弃。
                None => break,
            },
        }
    }
}

/// 被控端文件引擎的配置：接收目录（Task 10 的 [`crate::file_transfer::
/// receive_dir`]，不存在就建）、浏览根（用户主目录——对端可以按绝对路径
/// 点名这台机器上的任何文件，空路径即浏览根，裁决 R-2B-9）。授予位由
/// [`attach_controlled_files`] 按会话的实际授予填写，这里不预填。
fn controlled_file_config() -> std::io::Result<FileEngineConfig> {
    let home = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "%USERPROFILE% 未设置"))?;
    Ok(FileEngineConfig {
        receive_dir: crate::file_transfer::receive_dir()?,
        browse_root: home,
        granted_control: false,
    })
}

/// 被控端文件引擎的最小纯装配——授权边界在这一道（裁决 R-2B-4）：会话没
/// 有授予 CONTROL（只读会话），或对端没有宣告 `FEATURE_FILE_TRANSFER`（旧
/// 构建），就压根不起引擎。收文件、答浏览、供文件三重角色都不存在，对端
/// 发来的文件控制消息没有任何消费者，一个答复都不会有。引擎自己的构造闸
/// （[`FileEngine::new`] 认配置里的授予位）再挡一遍：绕开装配、直接构造的
/// 调用方（今日之外的接线）也起不出 lesser 会话的引擎。
///
/// “纯”指它自己不做文件系统与网络动作：接收目录与浏览根由调用方配好（产
/// 品走 [`controlled_file_config`]）。装配顺带起一条事件日志任务——被控端
/// 没有界面，引擎的事件就地记进 tracing（只记文件名与传输状态，从不记本
/// 机绝对路径）；引擎丢弃（会话结束）后发送端关闭，任务自止。要在运行时
/// 上下文里调用（内部 `tokio::spawn`）。
pub fn attach_controlled_files(
    session: &Arc<ControlledSession>,
    granted: u8,
    mut cfg: FileEngineConfig,
) -> Option<Arc<FileEngine>> {
    cfg.granted_control = granted == permission::CONTROL;
    if !cfg.granted_control || !session.peer_features().has(FEATURE_FILE_TRANSFER) {
        return None;
    }
    let (events_tx, mut events_rx) = mpsc::channel(FILE_EVENTS_QUEUE);
    // FileTransport 实现在 `Arc<ControlledSession>` 上（不是会话本身），所以
    // 这里同引擎测试一样再包一层 Arc 交出去。
    let engine = match FileEngine::new(
        Arc::new(Arc::clone(session)),
        session.peer_features(),
        cfg,
        events_tx,
    ) {
        Ok(engine) => engine,
        // FileEngine::new 只会回 GrantDenied（构造闸的唯一失败），Display
        // 是固定句、不带本机路径；日志记固定句，不展开错误文本（Task 11
        // 复审 N-1：日志只记名字）。
        Err(_) => {
            tracing::warn!("文件引擎没有起来：本会话没有被授予控制权");
            return None;
        }
    };
    tokio::spawn(async move {
        while let Some(event) = events_rx.recv().await {
            match event {
                FileEvent::Update(view) => {
                    if view.dir == Direction::Recv {
                        tracing::info!(name = %view.name, state = ?view.state, "收到的文件");
                    } else {
                        tracing::debug!(name = %view.name, state = ?view.state, "发出的文件");
                    }
                }
                FileEvent::Listing(_) => tracing::debug!("目录列表已答复"),
                FileEvent::OpResult { .. } => tracing::debug!("文件操作已答复"),
                FileEvent::Notice(_) => tracing::debug!("文件传输提示"),
            }
        }
    });
    Some(engine)
}

/// 挂起直到发送管线的 `running` 翻成 false（管线放弃或已停止）。
async fn wait_running_false(snapshot: &mut tokio::sync::watch::Receiver<SenderSnapshot>) {
    loop {
        if !snapshot.borrow_and_update().running {
            return;
        }
        if snapshot.changed().await.is_err() {
            // 快照的发送端没了：管线已经不存在。
            return;
        }
    }
}

// ===== 2C：音频发送生命周期与静音恢复 =====

/// 产品侧的音频线格式：Task 7 的采集与播放都在 48 kHz 立体声 20 ms 上转换。
#[path = "controlled_audio.rs"]
mod audio;
#[path = "controlled_display.rs"]
mod display;
#[path = "controlled_ui.rs"]
mod ui;
pub use audio::MuteGuard;
use audio::run_audio_control;
#[cfg(test)]
use audio::{AUDIO_WIRE_FORMAT, AudioDecision, audio_request_decision};
#[cfg(test)]
use display::switch_target;
use display::{
    PendingBuild, display_inventory, display_rect, injector_desktop_bounds, switch_display,
};
pub use ui::UiHost;
use ui::{build_ui, fresh_ticket, ticket_remaining};
pub(crate) use ui::{lock_shared, with_ui_teardown};

enum StreamEnd {
    /// 窗口已关：整个应用该退出了。
    UiGone,
    /// 会话结束但窗口还在：换票继续等。
    Continue,
    /// 连接自己断了（对端断开或网络中断超时；`wait_closed` 返回）：对端
    /// 已进宽限，等它重连——窗口级的「本机正在被远程控制」保持亮着（重
    /// 连不断它），真的没人回来，接受回合超时后再熄灭。
    ConnectionLost,
}

#[cfg(test)]
mod tests {
    use super::*;
    use yq_core::protocol::{DisplayEntry, DisplayInfo};

    /// 开启请求的分派（纯决策，测试直接打它）：没在放就起；已在放（回执
    /// 丢了）重试的 on:true 幂等回 `AudioStarted`；on:false 停掉活着的发送
    /// 端；没在放时的关闭无事可做。
    /// 回执丢失后的恢复（SF-B）：`AudioStarted` 在路上丢了时发送端还在放，
    /// 重试的 on:true 必须幂等回 `AudioStarted`（从前的静默忽略让声音再也
    /// 开不起来）；先关再开同样回到起点。
    #[test]
    fn sound_recovers_when_the_start_reply_was_lost() {
        const FORMAT: AudioFormat = AUDIO_WIRE_FORMAT;
        // 第一次 on:true：起发送端。
        assert_eq!(audio_request_decision(None, true), AudioDecision::Start);
        // 回执丢了，发送端活着：重试的 on:true 幂等回 AudioStarted。
        assert_eq!(
            audio_request_decision(Some(FORMAT), true),
            AudioDecision::ReAnswer(FORMAT)
        );
        // 用户先关再开：关停掉活着的发送端，再开是重新起。
        assert_eq!(
            audio_request_decision(Some(FORMAT), false),
            AudioDecision::Stop
        );
        assert_eq!(audio_request_decision(None, true), AudioDecision::Start);
        // 没在放时的关闭：无事可做。
        assert_eq!(audio_request_decision(None, false), AudioDecision::Ignore);
    }

    /// 切换目标的校验（纯函数）：id 在清单内带出重建用的 (id, 宽, 高)，
    /// 清单外 Err。与接收端既有的起步态重同步语义、`#[ignore]` 的真切换
    /// 测试共同钉住 Review Focus 第 5 条（切换后画面不死）。
    #[test]
    fn switch_target_validates_the_display_id() {
        let displays = vec![
            DisplayEntry::new(
                DisplayInfo {
                    display_id: 0,
                    width: 3072,
                    height: 1920,
                },
                "主屏".into(),
                0,
                0,
                60_000,
                1500,
            ),
            DisplayEntry::new(
                DisplayInfo {
                    display_id: 1,
                    width: 1920,
                    height: 1080,
                },
                "副屏".into(),
                3072,
                0,
                60_000,
                1000,
            ),
        ];
        // 清单内：带出重建用的宽高。
        assert_eq!(switch_target(0, &displays), Ok((0, 3072, 1920)));
        assert_eq!(switch_target(1, &displays), Ok((1, 1920, 1080)));
        // 清单外：Err。
        assert!(switch_target(2, &displays).is_err(), "越界的 id");
        assert!(switch_target(255, &displays).is_err());
        // 空清单：任何 id 都不在。
        assert!(switch_target(0, &[]).is_err());
    }

    #[test]
    fn short_id_keeps_the_ends_of_the_key() {
        let id = iroh::SecretKey::generate().public();
        let full = id.to_string();
        let short = short_id(&id);
        assert_eq!(short, format!("{}…{}", &full[..8], &full[full.len() - 4..]));
        assert_eq!(short.len(), 8 + '…'.len_utf8() + 4);
    }

    #[test]
    fn prompt_answers_map_to_decisions() {
        assert_eq!(
            answer_to_decision(PromptAnswer::Control),
            Decision::Allow(permission::CONTROL)
        );
        assert_eq!(
            answer_to_decision(PromptAnswer::View),
            Decision::Allow(permission::VIEW)
        );
        assert_eq!(
            answer_to_decision(PromptAnswer::Reject),
            Decision::Reject(RejectReason::Unauthorized)
        );
    }

    #[test]
    fn the_waiting_detail_carries_the_identity_notice() {
        let notice = waiting_detail(true);
        assert!(
            notice.starts_with("节点密钥读不出来，已换成新的：这台机器的身份变了"),
            "第一行必须是身份变化的说明：{notice}"
        );
        // 明细行是不带 wrap 的单行 Text：第二行就是普通的等待提示。
        let second = notice.split_once('\n').expect("通知与等待提示分两行").1;
        assert_eq!(second, WAITING_DETAIL, "第二行必须是普通的等待提示");
        assert_eq!(waiting_detail(false), WAITING_DETAIL);
    }

    #[test]
    fn the_sender_config_stays_at_the_step_defaults() {
        let cfg = SenderConfig::default();
        assert_eq!(cfg.adapt, yq_core::media::send::AdaptMode::Off);
        assert!(!cfg.intra_refresh);
        assert_eq!(cfg.bitrate_kbps, 8000);
        assert!(cfg.rebuild_shrinks_frames);
        assert_eq!(cfg.fec, yq_core::media::fec::FecConfig::default());
    }
}
