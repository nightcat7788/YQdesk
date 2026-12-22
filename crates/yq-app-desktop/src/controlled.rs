//! 被控端运行逻辑：显示票据、等待主控端、有会话就采集编码发送；会话结束
//! 后换新票据继续等。离开只有两条路：主窗口被关（Slint 事件循环结束），
//! 或 UI 起来之后的致命错误（`AppError`）。
//!
//! 线程与等待纪律：tokio 运行时在调用方线程上建、`block_on` 跑异步主流程；
//! 界面线程由 [`yq_platform_windows::slint_ui::spawn_ui_thread`] 提供，按钮
//! 回调只把请求投给所有者（不在这里做异步工作）；`UiThread::join` 这类阻塞
//! 等待放在专用的看护线程上，从不占用运行时的异步线程；所有收尾等待都有界。

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use iroh::Watcher as _;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;

use yq_core::auth::{GraceTrust, RateLimitConfig, RateLimiterState};
use yq_core::clipboard::{read_clipboard_stream, run_clipboard_sync, send_controlled_clipboard};
use yq_core::input::run_input;
use yq_core::media::send::{SenderConfig, SenderSnapshot, run_sender};
use yq_core::platform::Clipboard as _;
use yq_core::platform::PlatformError;
use yq_core::protocol::{
    Codec, ControlMessage, DisplayInfo, RejectReason, our_features, permission,
};
use yq_core::settings::{
    AuthStateFile, CodeRefresh, PasswordStoreFile, SettingsStore, TrustedDevices,
};
use yq_core::ticket::{TICKET_TTL, Ticket, generate_token, new_ticket};
use yq_core::transport::Incoming;
use yq_core::transport::controlled::{
    AUTHORIZE_TIMEOUT, AcceptError, AcceptOutcome, AuthHooks, AuthorizerBoxed, ConnectRequest,
    ControlledSession, Decision, PasswordVerifier, TicketTokens, VideoOffer,
    accept_controller_auth, clamp_grant,
};
use yq_core::transport::controller::ConnectError;
use yq_core::transport::endpoint::{EndpointConfig, NodeEndpoint, build_endpoint};
use yq_core::transport::keys::{NodeKey, load_or_create};

use yq_platform_windows::clipboard::WinClipboard;
use yq_platform_windows::dpapi::DpapiFileStore;
use yq_platform_windows::gpu::{Gpu, pick_render_gpu};
use yq_platform_windows::input::SendInputInjector;
use yq_platform_windows::media::{ControlledMedia, controlled_media};
use yq_platform_windows::slint_ui::{UiGlobals, UiHandle, UiThread, spawn_ui_thread};

use crate::auth_ui;
use crate::settings_ui;
use crate::ui::{DeviceItem, MainWindowHandle, TrustedDeviceItem};
use crate::{AppError, AutoAccept, ControlledOpts};

/// 阶梯第一档 trusted 闭包的类型（与核心 `AuthHooks::trusted` 同型，
/// `auth_ui::trusted_closure` 的返回）。
type TrustedFn = Arc<dyn Fn(&iroh::EndpointId) -> Option<u8> + Send + Sync>;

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

/// 把可信设备名单推给设置 › 安全 的列表（Task 11）：启动、每行移除、以及
/// 提示里勾选信任落盘之后都重推一遍。任意线程可调——名单在本线程读，模
/// 型在界面线程上现建（`slint::Image` 不是 Send 的同一结论）。读失败按空
/// 列表处理并记日志：列表少一条是可见的，不会错放谁。
fn refresh_trusted_devices(window: &MainWindowHandle, data_dir: &Path) {
    let items = match TrustedDevices::open(data_dir) {
        Ok(trusted) => match trusted.list() {
            Ok(rows) => rows
                .into_iter()
                .map(|(key, entry)| TrustedDeviceItem {
                    key: key.into(),
                    name: entry.name.into(),
                    permission: if entry.permission == permission::CONTROL {
                        "可控制"
                    } else {
                        "只读"
                    }
                    .into(),
                })
                .collect::<Vec<TrustedDeviceItem>>(),
            Err(error) => {
                tracing::warn!(error = %error, "可信名单没有读出来，列表按空显示");
                Vec::new()
            }
        },
        Err(error) => {
            tracing::warn!(error = %error, "可信名单没有打开，列表按空显示");
            Vec::new()
        }
    };
    window.dispatch(move |ui| {
        ui.set_trusted_devices(slint::ModelRc::from(std::rc::Rc::new(
            slint::VecModel::from(items),
        )));
    });
}

/// 界面当前的安全页状态 → [`settings_ui::save_security`]（Task 11 的三档
/// 开关与换新三选的保存回调共用）：读窗口属性，落盘两个存储。失败只记日
/// 志——页面上显示的就是已保存的值，失败时下次启动回到旧值。
fn save_security_from_window(window: &MainWindowHandle) {
    let security = match window.component().upgrade() {
        Some(ui) => settings_ui::SecuritySettings {
            code: ui.get_security_auth_code(),
            prompt: ui.get_security_auth_prompt(),
            dual: ui.get_security_auth_dual(),
            refresh: if ui.get_security_refresh_never() {
                CodeRefresh::Never
            } else if ui.get_security_refresh_daily() {
                CodeRefresh::Daily
            } else {
                CodeRefresh::AfterSession
            },
        },
        None => return,
    };
    match crate::paths::data_dir() {
        Ok(dir) => {
            let result = (|| -> Result<(), AppError> {
                let settings = SettingsStore::open(&dir)
                    .map_err(|e| AppError::Startup(format!("设置存储：{e}")))?;
                let passwords = PasswordStoreFile::open(&dir)
                    .map_err(|e| AppError::Startup(format!("访问密码存储：{e}")))?;
                settings_ui::save_security(&settings, &passwords, security)
            })();
            if let Err(error) = result {
                tracing::warn!(error = %error, "安全设置没有保存，下次启动回到旧值");
            }
        }
        Err(error) => tracing::warn!(error = %error, "数据目录不可用，安全设置没有保存"),
    }
}

/// 本机的设备条目。id 固定 "local"（9 位短 ID 是 2A 的；在那之前没有别的
/// 设备可列）。`controlled` 是「这台设备正被本机控制」——本机不会控制自己，
/// 本计划里恒为假；「本机正在被远程控制」是窗口级的另一个事实
/// （`set_being_controlled`），由被控会话的开始/结束翻动。
fn local_device() -> DeviceItem {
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

/// 连接的一次只许一个：发起成功就置位，连接流程收场后由任务自己放行。
/// `Arc<AtomicBool>`：旗要从收尾任务放下来，`Rc` 过不去。
type ConnectFlight = Arc<AtomicBool>;

/// 主窗口发起连接的共享件（Task 10，裁决 R-2A-8：主进程里跑会话）：
/// 渲染 GPU（产品管线的解码器建在同一块上）、界面线程的 wgpu 设备/队列
/// （串流窗口的 handoff 必须同源）、应用运行时（`controller_flow` 交给它
/// 跑）、一次只许一个连接的旗，与「本机作为主控端进行中的目录会话」的对
/// 方短 ID（设备行的 `controlled` 位跟着它走）。全部放进 `Arc`：连接分发
/// 在界面线程上发起，目录解析与流程收尾在运行时任务里收尾。
pub(crate) struct LaunchShared {
    gpu: Arc<Gpu>,
    device: slint::wgpu_30::wgpu::Device,
    queue: slint::wgpu_30::wgpu::Queue,
    runtime: tokio::runtime::Handle,
    flight: ConnectFlight,
    controlling: Arc<Mutex<Option<String>>>,
}

/// 按分类发起一次连接（Task 10 的 connect 分发）：票据就地起进程内流程；
/// 短 ID 先在运行时任务里解析目录（离线/未知写提示），解析成功再回界面
/// 线程起流程；局域网地址提示未接（Task 12）；不认的输入写提示。
fn dispatch_connect(
    window: &MainWindowHandle,
    partner_id: &str,
    code: Option<String>,
    shared: &Arc<LaunchShared>,
) {
    match crate::controller::classify_target(partner_id) {
        crate::controller::TargetKind::Ticket => {
            start_controller_flow(
                window,
                crate::controller::ConnectTarget::Ticket(partner_id.to_owned()),
                shared,
            );
        }
        crate::controller::TargetKind::ShortId => {
            // 目录解析是异步的（lookup .await）：运行时任务里做，提示与发
            // 起按结果派发回界面线程。
            let shared = Arc::clone(shared);
            let short_id = partner_id.trim().to_owned();
            match crate::controller::ControllerDeps::from_data_dir(false) {
                Ok(deps) => match deps.directory {
                    Some(handle) => {
                        // spawn 的句柄先取（async move 块只捕获它要的克隆，
                        // 不搬走整个 shared）。
                        let spawn_runtime = shared.runtime.clone();
                        let shared_for_launch = Arc::clone(&shared);
                        let hint_window = window.clone();
                        spawn_runtime.spawn(async move {
                            let mut hint = |text: String| hint_window.set_assist_hint(text);
                            let resolved = crate::settings_ui::resolve_directory_target(
                                handle.dir.as_ref(),
                                &handle.secret,
                                &short_id,
                                code,
                                &mut hint,
                            )
                            .await;
                            let Some((_, password)) = resolved else {
                                return; // 提示已写（对方不在线 / 未找到设备）。
                            };
                            // 验证码载体只在这里存在：把明文随目标带给流程
                            // （PasswordInput 的 Debug 打 <redacted>，不经日志）。
                            let code = password.map(|input| input.expose().to_owned());
                            let launch_window = hint_window.clone();
                            hint_window.dispatch(move |ui| {
                                let _ = ui;
                                start_controller_flow(
                                    &launch_window,
                                    crate::controller::ConnectTarget::Directory { short_id, code },
                                    &shared_for_launch,
                                );
                            });
                        });
                    }
                    // 没有配置服务器（裁决 R-2A-2）：按设备 ID 连接无从谈起。
                    None => window.set_assist_hint(crate::settings_ui::NO_SERVER_HINT.into()),
                },
                Err(error) => window.set_assist_hint(format!("无法发起连接：{error}")),
            }
        }
        crate::controller::TargetKind::LanAddress => {
            // Task 12：局域网直连的分发半边。浏览在运行时任务里跑（2 s 的
            // 窗口不能占界面线程）：输入命中本机浏览缓存 → 回界面线程起进
            // 程内流程（裁决 R-2A-8，直拨的验证阶梯照旧：可信/验证码/弹窗，
            // 伙伴验证码非空就随目标带上）；未命中写 brief 的提示。流程里
            // 还会再浏览一次，缓存刚变的窗口期靠那一次兜住。
            let shared = Arc::clone(shared);
            let spawn_runtime = shared.runtime.clone();
            let shared_for_launch = Arc::clone(&shared);
            let input = partner_id.trim().to_owned();
            let hint_window = window.clone();
            spawn_runtime.spawn(async move {
                let resolved =
                    match yq_core::discovery::browse(crate::controller::LAN_BROWSE_WINDOW) {
                        Ok(found) => yq_core::discovery::resolve_input(&input, &found),
                        Err(error) => {
                            tracing::warn!(error = %error, "局域网浏览没有成功");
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
                        crate::controller::ConnectTarget::Lan {
                            addr: device.addr.ip().to_string(),
                            code,
                        },
                        &shared_for_launch,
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

/// 就地起一次进程内连接（裁决 R-2A-8）：本函数必须在界面线程上调用——
/// 串流窗口在当前（已运行的）事件循环上创建，`controller_flow` 交给应用
/// 的运行时，收场时放行 single-flight、清掉仍挂着的「已发起」提示与
/// `controlling` 标记。失败把原因摆到提示条上。
fn start_controller_flow(
    window: &MainWindowHandle,
    target: crate::controller::ConnectTarget,
    shared: &Arc<LaunchShared>,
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
        // 串流窗口就地建（本线程就是界面线程）；公钥告警的答案通道两头：
        // 按钮这头进窗口，接收那头随 ControllerUi 交给流程。
        let (answer_tx, answers) = tokio::sync::mpsc::unbounded_channel();
        let handoff =
            crate::controller::open_stream_window(&shared.device, &shared.queue, answer_tx)?;
        // 产品管线：解码器预建线程趁窗口起来的时候开跑；句柄进工厂（ui 里
        // 放一个立即收场的占位——controller_flow 不碰这个字段）。
        let decoder_build =
            crate::controller::spawn_prebuild(&shared.gpu).map_err(|e| e.to_string())?;
        let pipeline = crate::controller::product_pipeline_factory(decoder_build);
        let ui = crate::controller::ControllerUi {
            host: UiHost::detached(),
            window: handoff.window.clone(),
            handoff,
            gpu: (*shared.gpu).clone(),
            decoder_build: crate::controller::idle_prebuild().map_err(|e| e.to_string())?,
            answers,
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
    let deps = match crate::controller::ControllerDeps::from_data_dir(false) {
        Ok(deps) => deps,
        Err(error) => {
            window.set_assist_hint(format!("无法发起连接：{error}"));
            return;
        }
    };
    // 目录目标：这一场会话的对方短 ID 进 `controlling`（设备行的
    // controlled 位）；会话收场清掉。
    if let crate::controller::ConnectTarget::Directory { short_id, .. } = &target {
        *lock_shared(&shared.controlling) = Some(short_id.clone());
    }
    let opts = crate::ControllerOpts {
        target,
        no_pin: false,
        exit_after_first_frame: false,
        permission: permission::CONTROL,
        in_process: true,
    };
    shared.flight.store(true, Ordering::Release);
    let flight = Arc::clone(&shared.flight);
    let controlling = Arc::clone(&shared.controlling);
    let hint_window = window.clone();
    let was_directory = matches!(
        opts.target,
        crate::controller::ConnectTarget::Directory { .. }
    );
    shared.runtime.spawn(async move {
        // 收尾守卫（评审 N-T10-2）：流程以任何方式离开——正常返回、panic
        // 展开、任务被中止——Drop 都放行 single-flight 旗、清掉目录会话的
        // controlled 标记与「已发起」提示。流程 panic 不再把连接永久钉死在
        // 「已发起」上。
        let finish = FlightFinish {
            flight,
            controlling,
            window: hint_window.clone(),
            was_directory,
        };
        if let Err(error) = crate::controller::controller_flow(ui, opts, deps, pipeline).await {
            tracing::warn!(error = %error, "进程内连接以错误收场");
            // 连接失败要浮到主窗口的提示条（评审 S-T10-1）：错误只走
            // Display（文本不含机密），缺验证码按 brief 的文案单独说。
            let hint = match &error {
                AppError::Connect(ConnectError::PasswordRequired) => {
                    PASSWORD_REQUIRED_HINT.to_string()
                }
                other => format!("连接失败：{other}"),
            };
            finish.window.set_assist_hint(hint);
        }
        // finish 在此 drop：正常路径与 panic 展开走同一条收尾。
    });
}

/// 连接失败提示里缺验证码的那句（brief 的分发文案三句之一，评审 S-T10-1）。
pub const PASSWORD_REQUIRED_HINT: &str = "需要对方的验证码：输入对方的验证码后重试";

/// 一次进程内连接的收尾守卫（评审 N-T10-2）：Drop 与
/// [`finish_connect_flight`] 同一事， panic 展开与任务中止也走得到。
struct FlightFinish {
    flight: ConnectFlight,
    controlling: Arc<Mutex<Option<String>>>,
    window: MainWindowHandle,
    was_directory: bool,
}

impl Drop for FlightFinish {
    fn drop(&mut self) {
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

/// 界面线程发给所有者的按钮请求。
#[derive(Debug)]
enum Request {
    /// “重新生成”：作废当前票据，换新的。
    NewTicket,
    /// “断开所有远控”：结束当前会话（没有会话时无事可做）。
    Disconnect,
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
    // 「信任此设备」复选框的装配态镜像（Task 11）：界面的 trust-changed
    // 回调写，提示的复位与落盘包装读。
    let trust_flag = Arc::new(AtomicBool::new(false));
    let (window_tx, window_rx) = std::sync::mpsc::channel::<MainWindowHandle>();

    let host = UiHost::spawn(
        &gpu,
        {
            let requests_tx = requests_tx.clone();
            let current_ticket = Arc::clone(&current_ticket);
            let gpu = Arc::clone(&gpu);
            let runtime = runtime.handle().clone();
            let controlling = Arc::clone(&controlling);
            let trust_flag = Arc::clone(&trust_flag);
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
                    trust_flag,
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

    // 每条退出路径都以“请求界面退出并限时确认”收尾（with_ui_teardown）。
    let outcome = runtime.block_on(with_ui_teardown(
        &host,
        UI_TEARDOWN_BOUND,
        flow(
            opts,
            &host,
            window,
            requests_rx,
            current_ticket,
            prompt_rx,
            allow_rx,
            controlling,
            Arc::clone(&trust_flag),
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
    mut requests_rx: mpsc::UnboundedReceiver<Request>,
    current_ticket: Arc<Mutex<String>>,
    prompt_rx: PromptAnswers,
    mut allow_rx: tokio::sync::watch::Receiver<bool>,
    controlling: Arc<Mutex<Option<String>>>,
    trust_checked: Arc<AtomicBool>,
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
    let trusted = auth_ui::trusted_closure(trusted_devices, grace);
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
    window.set_device_id(raw_device_id);
    window.set_device_code(card_code(&auth));

    // Task 10：注册与在线心跳。配置了服务器地址才有目录（裁决 R-2A-2）：
    // 没配置时设备列表保持只有本机，提示条说去哪配。事件经回调派发到主窗
    // 口——Registered 回喂本设备卡片、Devices 刷侧栏设备列表、Refused 写
    // 合并文案（Review Focus 7 的客户端面）。
    let (presence_shutdown_tx, presence_shutdown_rx) = tokio::sync::watch::channel(false);
    // 宣告任务（Task 12）与 presence 共用同一条 shutdown：接收端先克隆一
    // 份（presence 的 Some 分支会把原值 move 进 run_presence）。
    let announce_shutdown = presence_shutdown_rx.clone();
    let presence_task =
        match settings_ui::DirectoryHandle::from_settings(&settings_file, node_key.key.clone()) {
            Some(handle) => {
                // 事件走通道再派发：run_presence 的回调要求 Send+Sync（spawn 的
                // future 要 Send），主窗口句柄只 Send 不 Sync——闭包只捕获通道
                // 发送端，派发在这个独立任务里做。
                let (event_tx, mut event_rx) =
                    mpsc::unbounded_channel::<settings_ui::PresenceEvent>();
                let on_event = Arc::new(move |event: settings_ui::PresenceEvent| {
                    let _ = event_tx.send(event);
                });
                let drain_window = window.clone();
                let drain_controlling = Arc::clone(&controlling);
                tokio::spawn(async move {
                    while let Some(event) = event_rx.recv().await {
                        match event {
                            settings_ui::PresenceEvent::Registered { short_id } => {
                                // 注册成功：本设备卡片换成真 ID（Task 9 报告的问
                                // 题 3）。
                                drain_window.set_device_id(short_id);
                            }
                            settings_ui::PresenceEvent::Devices(rows) => {
                                let controlling_short_id = lock_shared(&drain_controlling).clone();
                                let mut items = vec![local_device()];
                                for row in rows {
                                    let controlled =
                                        Some(&row.short_id) == controlling_short_id.as_ref();
                                    items.push(DeviceItem {
                                        id: row.short_id.clone().into(),
                                        name: row.name.into(),
                                        platform: String::new().into(),
                                        online: row.online,
                                        controlled,
                                    });
                                }
                                drain_window.set_devices(items);
                            }
                            settings_ui::PresenceEvent::Refused => {
                                drain_window
                                    .set_assist_hint(settings_ui::REGISTRATION_REFUSED_HINT.into());
                            }
                        }
                    }
                });
                Some(tokio::spawn(settings_ui::run_presence(
                    handle,
                    node.endpoint.clone(),
                    settings_store,
                    presence_shutdown_rx,
                    on_event,
                )))
            }
            None => {
                window.set_assist_hint(settings_ui::NO_SERVER_HINT.into());
                None
            }
        };

    // Task 12：局域网宣告任务（`lan_discovery` 开关控制宣告，关掉即
    // unregister）。与 presence 共用同一条 shutdown（flow 的每条出口一起
    // 收尾）；存储打不开就不宣告（安全方向），只记一条日志。宣告状态回
    // 喂设置 › 网络 的状态行。
    let announce_task = match SettingsStore::open(&data_dir) {
        Ok(store) => Some(tokio::spawn(run_lan_announcer(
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
    // 在途媒体构建：等待连接期间就把捕获和编码器建好（见
    // [`PendingBuild::start`]），任何退出路径由它的 Drop 中止。
    let mut build = PendingBuild(None);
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
            tokio::select! {
                _ = gone.changed() => return Ok(()),
                request = requests_rx.recv() => match request {
                    Some(Request::NewTicket) => {
                        ticket = Some(fresh_ticket(&node, &window, &current_ticket, &ladder.tokens)?);
                    }
                    // 没有会话可断开：按钮无事可做，继续等。
                    Some(Request::Disconnect) => {}
                    // 请求通道关了 = 界面线程没了；gone 分支随后也会触发。
                    None => return Ok(()),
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
        let outcome = tokio::select! {
            _ = gone.changed() => return Ok(()),
            request = requests_rx.recv() => match request {
                // 重新生成：作废当前票据（下一轮换新并打印）。
                Some(Request::NewTicket) => {
                    ticket = None;
                    continue;
                }
                // 没有会话可断开：按钮无事可做，继续等。
                Some(Request::Disconnect) => continue,
                // 请求通道关了 = 界面线程没了；gone 分支随后也会触发。
                None => return Ok(()),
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
        refresh_trusted_devices(&window, &data_dir);

        match outcome {
            Err(AcceptError::Timeout) => {
                // 没人来：快过期的票换新，否则原票继续等；在途构建保留。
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
                let session = Arc::new(session);
                // 控制器连上的此刻收下建好的媒体；构建失败在这里浮出——
                // 与从前 stream 里现建的位置一致。
                let media = match build.take() {
                    Some(task) => match task.await {
                        Ok(Ok(media)) => media,
                        Ok(Err(error)) => return Err(AppError::from(error)),
                        Err(error) => {
                            return Err(AppError::Startup(format!("媒体构建任务：{error}")));
                        }
                    },
                    // 循环顶部保证了在途构建；这个分支只为类型完整兜底。
                    None => {
                        return Err(AppError::Startup("内部错误：没有在途的媒体构建".into()));
                    }
                };
                match stream(session, media, opts.clone(), &mut gone, &mut requests_rx).await {
                    Ok(StreamEnd::UiGone) => return Ok(()),
                    Ok(StreamEnd::Continue) => {
                        window.set_status("等待主控端连接".into());
                        window.set_detail(waiting_detail(identity_changed));
                        // 会话结束：窗口级的「本机正在被远程控制」熄灭。
                        window.set_being_controlled(false);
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
                        // 断开后换新票据（重新打印 TICKET）；下一轮顶部会
                        // 起一轮新的构建。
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
    // presence 的每条出口收尾：shutdown 翻真 + 有界等待循环退出。
    let _ = presence_shutdown_tx.send(true);
    if let Some(task) = presence_task {
        let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, task).await;
    }
    if let Some(task) = announce_task {
        let _ = tokio::time::timeout(PIPELINE_JOIN_BOUND, task).await;
    }
    outcome
}

/// 局域网宣告的开关轮询周期（Task 12）：settings.json 是几百字节的小文
/// 件，2 s 读一次换「关掉即 unregister」的即时性，价格可以忽略。
const ANNOUNCE_POLL: Duration = Duration::from_secs(2);

/// 宣告任务（Task 12，设计 7.2 的局域网直连被控半边）：settings.json 的
/// `lan_discovery` 开着时，端点的首个带端口直连地址出现即宣告
/// `_yqdesk._udp.local.`（TXT 带节点公钥，[`yq_core::discovery`]），地址
/// 变化 stop + 重宣告，开关翻关立即 unregister。开关与短 ID（instance 名
/// 的来源）每次醒来现读存储——设置里翻开关、注册拿到短 ID，都不用重启。
/// `shutdown` 翻真或存储打不开（按关处理）时收尾注销。宣告状态回喂设置
/// › 网络 的状态行。
async fn run_lan_announcer(
    endpoint: iroh::Endpoint,
    id: iroh::EndpointId,
    settings: SettingsStore,
    mut shutdown: watch::Receiver<bool>,
    window: MainWindowHandle,
) {
    let mut watcher = endpoint.watch_addr();
    let mut announcer: Option<yq_core::discovery::Announcer> = None;
    let mut announced: Option<std::net::SocketAddr> = None;
    let mut status = String::new();
    // interval 的首拍立即到期：循环首轮就按当前状态处理，不必再等。
    let mut ticker = tokio::time::interval(ANNOUNCE_POLL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            changed = watcher.updated() => {
                // 地址变了：立即重宣告（首值也算一次——端点刚上线时地址
                // 从无到有，与 presence 的循环同一处理）。
                let _ = changed;
            }
            _ = shutdown.changed() => break,
        }
        // 开关现读；读失败按关处理——宣告不出来比多宣告出去安全。
        let file = settings.load().unwrap_or_default();
        let enabled = file.lan_discovery;
        // 首个带端口的直连地址；SERVICE_PORT_FALLBACK（0）是「没有端口」，
        // 拿不到端口就不宣告。
        let direct = watcher
            .get()
            .ip_addrs()
            .copied()
            .find(|addr| addr.port() != yq_core::discovery::SERVICE_PORT_FALLBACK);
        match (enabled, direct) {
            (true, Some(direct)) => {
                if announced.as_ref() != Some(&direct) {
                    // 地址变了（或还没有宣告）：先停旧的再重宣告。
                    stop_announcer(&mut announcer, &mut announced);
                    let instance = lan_instance_name(&file, &id);
                    match yq_core::discovery::Announcer::announce(&instance, &id, direct) {
                        Ok(new) => {
                            announcer = Some(new);
                            announced = Some(direct);
                            set_status(
                                &window,
                                &mut status,
                                "局域网发现开启中：本机正在局域网里宣告，其他设备输入 IP 就能直连"
                                    .into(),
                            );
                        }
                        Err(error) => {
                            set_status(
                                &window,
                                &mut status,
                                format!(
                                    "局域网发现开启中，但宣告没有成功：{error}（稍后自动重试）"
                                ),
                            );
                        }
                    }
                }
            }
            _ => {
                // 开关关了 / 没有带端口的地址：不宣告，已有的注销。
                if stop_announcer(&mut announcer, &mut announced) {
                    set_status(
                        &window,
                        &mut status,
                        if enabled {
                            "局域网发现开启中：还没有可宣告的直连地址，出现后自动开始宣告".into()
                        } else {
                            "局域网发现已关闭".into()
                        },
                    );
                }
            }
        }
    }
    // 收尾：注销还挂着的宣告（Announcer 的 Drop 兜底，这里显式等确认）。
    stop_announcer(&mut announcer, &mut announced);
}

/// 停掉还挂着的宣告，返回是否真的停了一个（状态行只在状态真的变化时更新）。
fn stop_announcer(
    announcer: &mut Option<yq_core::discovery::Announcer>,
    announced: &mut Option<std::net::SocketAddr>,
) -> bool {
    let Some(old) = announcer.take() else {
        *announced = None;
        return false;
    };
    *announced = None;
    if let Err(error) = old.stop() {
        tracing::warn!(error = %error, "局域网宣告没有注销干净");
    }
    true
}

/// 宣告的 instance 名（brief：「YQdesk-<短 ID 或 id 前 6 位>」）：注册缓
/// 存里有 9 位短 ID 就用它，没有用节点公钥 hex 的前 6 位。
fn lan_instance_name(file: &yq_core::settings::SettingsFile, id: &iroh::EndpointId) -> String {
    match file.short_id.as_deref() {
        Some(short_id) if !short_id.trim().is_empty() => format!("YQdesk-{short_id}"),
        _ => format!("YQdesk-{}", &id.to_string()[..6]),
    }
}

/// 状态行只在内容变化时喂（每 2 s 一次轮询，别把同一句话连发到界面线程）。
fn set_status(window: &MainWindowHandle, current: &mut String, next: String) {
    if *current != next {
        *current = next.clone();
        window.set_discovery_status(next);
    }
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

/// 数据目录下现读安全设置（accept_round 与 build_ui 共用的一步）。
fn load_security_at(data_dir: &Path) -> Result<settings_ui::SecuritySettings, AppError> {
    let settings =
        SettingsStore::open(data_dir).map_err(|e| AppError::Startup(format!("设置存储：{e}")))?;
    let passwords = PasswordStoreFile::open(data_dir)
        .map_err(|e| AppError::Startup(format!("访问密码存储：{e}")))?;
    Ok(settings_ui::load_security(&settings, &passwords))
}

/// 从设置 › 安全的装配钩子（Task 11）：挑战档由调用方按「验证码连接」与
/// 双重验证造好（`code` 关着就是 `None`；dual 时核心把答对的证明送进提示
/// 档）；弹窗档按「免密连接或双重验证」挂。提示的闭包包一层信任落盘：复
/// 选框镜像（`trust_checked`，界面的 `trust-changed` 回调写）为真且答案
/// 允许时，把对端按实际授予的权限（核心的 [`clamp_grant`]，与阶梯同一把
/// 钳）写进持久名单——信任按节点公钥记（Review Focus 6），名字是节点 id
/// 的缩写。
pub fn build_security_hooks<F, Fut>(
    security: &settings_ui::SecuritySettings,
    trusted: TrustedFn,
    verifier: Option<Arc<dyn PasswordVerifier>>,
    store_dir: PathBuf,
    trust_checked: Arc<AtomicBool>,
    prompt: F,
) -> AuthHooks
where
    F: FnOnce(ConnectRequest) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Decision> + Send + 'static,
{
    let hook: AuthorizerBoxed = Box::new(move |request: ConnectRequest| {
        let store_dir = store_dir.clone();
        let trust_checked = Arc::clone(&trust_checked);
        // 落盘要的两样先抄出来：request 随原闭包走（信任按节点公钥记，
        // permission 存实际授予的——核心 clamp_grant 同一把钳）。EndpointId
        // 是 Copy，抄出来就是一次位拷贝。
        let remote = request.remote;
        let requested = request.requested;
        Box::pin(async move {
            let decision = prompt(request).await;
            if let Decision::Allow(wish) = &decision
                && trust_checked.load(Ordering::Relaxed)
            {
                let granted = clamp_grant(*wish, requested);
                let name = short_id(&remote);
                if let Err(error) = settings_ui::trust_current(&store_dir, &remote, granted, &name)
                {
                    tracing::warn!(error = %error, "信任此设备没有写进名单");
                }
            }
            decision
        })
    });
    AuthHooks {
        trusted,
        password: verifier,
        prompt: (security.prompt || security.dual).then_some(hook),
    }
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
            let security = load_security_at(&ladder.data_dir)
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

/// 在途媒体构建任务（一轮 spawn_blocking）。流程的任何退出路径（窗口关
/// 闭、请求通道关闭、致命错误）都会走到 Drop，把还没完成的构建中止——
/// 构建不许活过流程。阻塞任务一旦已开跑就中止不掉：那是 spawn_blocking
/// 的语义，任务结束后产物随之丢弃，无害。
struct PendingBuild(Option<JoinHandle<Result<ControlledMedia, PlatformError>>>);

impl Drop for PendingBuild {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

impl PendingBuild {
    /// 没有在途构建就启动一轮。捕获会话和编码器在被控端等待主控端期间
    /// 就存在——这正是这样做的目的：还没连接就先有采集，控制器连上后立
    /// 刻能出帧。桌面收走捕获会话也没关系：`DxgiCapture` 自己会重建。
    /// offer 的尺寸在 accept 之前就是已知的，这里没有任何猜测。
    fn start(&mut self, opts: &ControlledOpts) {
        if self.0.is_none() {
            let (width, height, bitrate_kbps, display) =
                (opts.width, opts.height, opts.bitrate_kbps, opts.display);
            self.0 = Some(tokio::task::spawn_blocking(move || {
                controlled_media(
                    Codec::H264,
                    width,
                    height,
                    bitrate_kbps,
                    120,
                    display,
                    false,
                )
            }));
        }
    }

    /// 取走在途构建（调用方接管 await；取走后 Drop 不再中止它）。
    fn take(&mut self) -> Option<JoinHandle<Result<ControlledMedia, PlatformError>>> {
        self.0.take()
    }
}

/// 串流一路会话：用交给它的媒体（等待连接期间就已建好，见
/// [`PendingBuild`]）建发送管线，等“会话关闭 / 发送端自弃 / 两个按钮 /
/// 界面关闭”里最早的一件，然后按序收尾。
async fn stream(
    session: Arc<ControlledSession>,
    media: ControlledMedia,
    opts: ControlledOpts,
    gone: &mut watch::Receiver<bool>,
    requests_rx: &mut mpsc::UnboundedReceiver<Request>,
) -> Result<StreamEnd, AppError> {
    let sender = run_sender(
        Arc::clone(&session),
        media.capture,
        media.encoder,
        SenderConfig {
            codec: Codec::H264,
            bitrate_kbps: opts.bitrate_kbps,
            keyframe_interval: 120,
            max_fps: 0,
            adapt: false,
            rebuild_shrinks_frames: true,
        },
    )
    .map_err(|e| AppError::Startup(format!("发送管线：{e}")))?;

    // 输入与剪贴板的接收循环（Task 14）随会话起、随会话收。控制广播在
    // spawn 之前订阅、接收端随参数进去：spawn 之后再订阅会输给最早的一条
    // `SetClipboardSync`（主控端会话一建立就可能发它），开关就再也不动。
    let control = session.subscribe_control();
    let mut incoming = tokio::spawn(incoming_loop(Arc::clone(&session), control));

    let mut snapshot = sender.snapshot.clone();
    let end = tokio::select! {
        _ = gone.changed() => StreamEnd::UiGone,
        _ = session.wait_closed() => StreamEnd::Continue,
        request = requests_rx.recv() => match request {
            // 断开和重新生成在这里是同一件事：结束会话，外层换票。
            Some(Request::NewTicket) | Some(Request::Disconnect) => StreamEnd::Continue,
            None => StreamEnd::UiGone,
        },
        // 发送端自己放弃（连续失败 30 次）时 running 翻成 false。
        _ = wait_running_false(&mut snapshot) => StreamEnd::Continue,
    };

    // 收尾顺序：停发送端 → 有界 join（记下 Err）→ 有界关会话 → 有界等接收
    // 循环；媒体（捕获、编码器已随 run_sender 移走，这里只剩 GPU 句柄）在
    // 函数返回时一起销毁。
    sender.stop();
    match tokio::time::timeout(PIPELINE_JOIN_BOUND, sender.join()).await {
        Ok(Ok(())) => {}
        Ok(Err(reason)) => tracing::warn!(reason = %reason, "发送管线以错误结束"),
        Err(_) => tracing::warn!("发送管线没有在 {} s 内停下", PIPELINE_JOIN_BOUND.as_secs()),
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
    loop {
        match session.next_incoming().await {
            Ok(Some(Incoming::Input(recv))) => {
                // run_input 在每条结束路径上都 release_all——包括 future 被
                // 丢弃——所以这里只 spawn、不记句柄，让它跑到自己的收尾。
                let session = Arc::clone(&session);
                tokio::spawn(async move {
                    match run_input(session, recv, Box::new(SendInputInjector::new())).await {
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
            // 连接结束：一条流都不会再来了。
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(error = %error, "接收循环读流失败，结束");
                break;
            }
        }
    }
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

enum StreamEnd {
    /// 窗口已关：整个应用该退出了。
    UiGone,
    /// 会话结束但窗口还在：换票继续等。
    Continue,
}

/// 生成新的令牌和票据，记进核心的令牌账本，更新窗口（票据行与二维码）、
/// “复制”单元格，打印 `TICKET`（立即刷新）。
fn fresh_ticket(
    node: &NodeEndpoint,
    window: &MainWindowHandle,
    current_ticket: &Mutex<String>,
    tokens: &TicketTokens,
) -> Result<Ticket, AppError> {
    let token = generate_token().map_err(|e| AppError::Startup(format!("生成令牌：{e}")))?;
    let ticket = new_ticket(node.addr.clone(), token, TICKET_TTL)
        .map_err(|e| AppError::Startup(format!("生成票据：{e}")))?;
    // Task 9：每次换票把令牌记进 TicketTokens（含过期时刻，过期项核心
    // 自己剪）——阶梯的票据档按它放行扫码配对的老对端。
    tokens.insert(ticket.token, ticket.expires_unix_ms);
    let text = ticket.encode_to_string();
    *lock_shared(current_ticket) = text.clone();
    window.set_ticket(text.clone());
    // Task 9：票据行的二维码喂给外壳的 `ticket-qr`。`slint::Image` 不是
    // Send，排不进跨线程的 dispatch——在界面线程上现渲染（dispatch 的
    // 闭包就在界面线程上跑）。
    let qr_text = text.clone();
    window.dispatch(move |ui| ui.set_ticket_qr(ticket_qr_image(&qr_text)));
    // 协议行只走标准输出，且必须立刻可见（冒烟测试在读它）。
    println!("TICKET {text}");
    let _ = std::io::stdout().flush();
    Ok(ticket)
}

/// 把票据文本渲染成外壳 `ticket-qr` 要的图：白底黑点，8 px 一个模块，
/// 四周 4 格静区。在界面线程上调用（`slint::Image` 不是 Send）。票据文本
/// 超出二维码容量时记一条日志并给空图——外壳只在图有宽度时画二维码
/// 方块，空图等于这一票不显示二维码。
fn ticket_qr_image(text: &str) -> slint::Image {
    const SCALE: i32 = 8; // 每模块的像素数
    const QUIET: i32 = 4; // 四周的静区格数
    let qr = match qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium) {
        Ok(qr) => qr,
        Err(error) => {
            tracing::warn!(error = %error, "票据文本放不进二维码，本票不显示二维码");
            return slint::Image::default();
        }
    };
    let modules = qr.size() + QUIET * 2;
    let side = (modules * SCALE) as u32;
    let mut buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(side, side);
    let stride = buffer.width() as usize;
    let pixels = buffer.make_mut_slice();
    // 白底。
    for pixel in pixels.iter_mut() {
        *pixel = slint::Rgba8Pixel {
            r: 255,
            g: 255,
            b: 255,
            a: 255,
        };
    }
    // 黑模块：每个为真的模块一个 SCALE×SCALE 的方块。
    for y in 0..qr.size() {
        for x in 0..qr.size() {
            if !qr.get_module(x, y) {
                continue;
            }
            for dy in 0..SCALE {
                for dx in 0..SCALE {
                    let px = ((x + QUIET) * SCALE + dx) as usize;
                    let py = ((y + QUIET) * SCALE + dy) as usize;
                    pixels[py * stride + px] = slint::Rgba8Pixel {
                        r: 0,
                        g: 0,
                        b: 0,
                        a: 255,
                    };
                }
            }
        }
    }
    slint::Image::from_rgba8(buffer)
}

/// 票据剩余寿齿。
fn ticket_remaining(ticket: &Ticket) -> Duration {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    Duration::from_millis(ticket.expires_unix_ms.saturating_sub(now_ms))
}

/// 在界面线程上建主窗口：填本机已知的静态数据、注册回调并显示。按钮只发
/// 请求（票据按钮进请求通道，提示按钮进提示通道）；复制就地做。页面导航
/// 与验证码显隐是纯界面状态：回调把新值写回属性就算完成。Task 9 接上
/// 允许开关（镜像给接受门）、铅笔（跳设置›安全）与复制并分享（复制本机
/// ID 与验证码）。Task 10 接上连接分发（票据/短 ID/局域网按
/// classify_target 分流，主进程里跑会话）。Task 11 接上设置 › 安全（三档
/// 开关、换新三选、访问密码、可信名单的移除）与提示的信任复选框，并把
/// 本机别名/网络两行接进落盘；外壳那三个此前禁用的设备卡控件（允许开关、
/// 铅笔、复制并分享）随本任务启用。没接回调的控件（文件传输、更多）是
/// 给 2B 留的位置，界面上各自禁用或原样无操作。
// 参数表是各条通道/共享件的形态（Task 10 加 globals/gpu/runtime/
// controlling 后超过 clippy 的默认上限；与 flow 的处理一致）。
#[allow(clippy::too_many_arguments)]
fn build_ui(
    requests_tx: UnboundedSender<Request>,
    prompt_tx: mpsc::Sender<PromptAnswer>,
    current_ticket: Arc<Mutex<String>>,
    allow_tx: tokio::sync::watch::Sender<bool>,
    window_tx: std::sync::mpsc::Sender<MainWindowHandle>,
    globals: &UiGlobals,
    gpu: Arc<Gpu>,
    runtime: tokio::runtime::Handle,
    controlling: Arc<Mutex<Option<String>>>,
    trust_flag: Arc<AtomicBool>,
) -> Result<Box<dyn UiHandle>, std::string::String> {
    let window = MainWindowHandle::new().map_err(|e| format!("创建主窗口失败：{e}"))?;
    window.set_status("启动中".into());
    // 静态数据：今天就知道的只有本机（名称、在线、允许被控）；ID、验证码
    // 与「我的设备」的其余条目是 2A 的。默认停在远程协助页——今天的票据
    // 就在这一页上。
    window.set_page("assist".into());
    window.set_settings_section("machine".into());
    window.set_allow_remote(true);
    window.set_code_visible(false);
    window.set_product_version(env!("CARGO_PKG_VERSION").into());
    window.set_device_name(local_host_name());
    window.set_devices(vec![local_device()]);
    // 局域网发现的默认开（Task 12，与 SettingsFile::default 同值）：存储
    // 读不出来时页面显示默认值，读出来了由上面的装配覆盖。
    window.set_lan_discovery(true);

    // Task 11：设置页的初始数据（数据目录的存储现读；读失败只记日志，页
    // 面显示默认值，保存时再报）。本机信息/网络两行是 Task 10 的装配。
    match crate::paths::data_dir() {
        Ok(data_dir) => {
            match SettingsStore::open(&data_dir)
                .and_then(|store| store.load())
                .map_err(|e| AppError::Startup(format!("设置存储：{e}")))
            {
                Ok(file) => {
                    window.set_machine_alias(file.device_alias);
                    window.set_server_url(file.server_url);
                    window.set_registration_code(file.registration_code);
                    // Task 12：局域网发现的初始开关（SettingsFile::default
                    // 也是 true；宣告状态行由 flow 的宣告任务喂）。
                    window.set_lan_discovery(file.lan_discovery);
                }
                Err(error) => {
                    tracing::warn!(error = %error, "settings.json 没有读出来，设置页显示默认值")
                }
            }
            let security = load_security_at(&data_dir).unwrap_or_else(|error| {
                tracing::warn!(error = %error, "安全设置没有读出来，设置页显示默认值");
                settings_ui::SecuritySettings {
                    code: true,
                    prompt: true,
                    dual: false,
                    refresh: CodeRefresh::AfterSession,
                }
            });
            window.set_security_mode(security.code, security.prompt, security.dual);
            window.set_security_refresh(security.refresh);
            refresh_trusted_devices(&window, &data_dir);
        }
        Err(error) => {
            tracing::warn!(error = %error, "数据目录不可用，设置页显示默认值");
        }
    }

    let tx = requests_tx.clone();
    window.on_new_ticket(move || {
        let _ = tx.send(Request::NewTicket);
    });
    // 设备页「断开所有远控」= 原来的「断开」。
    let tx = requests_tx.clone();
    window.on_disconnect_all(move || {
        let _ = tx.send(Request::Disconnect);
    });
    // 提示的三个按钮只把答案投进通道（容量 1，迟到答案由下一次提示排空）。
    let tx = prompt_tx.clone();
    window.on_allow_control(move || {
        let _ = tx.try_send(PromptAnswer::Control);
    });
    let tx = prompt_tx.clone();
    window.on_allow_view(move || {
        let _ = tx.try_send(PromptAnswer::View);
    });
    window.on_reject(move || {
        let _ = prompt_tx.try_send(PromptAnswer::Reject);
    });
    // 「信任此设备」复选框（Task 11）：勾选状态镜像进装配态——提示弹出时
    // 复位（见 prompt），落盘包装在答案允许时读它写持久名单。
    window.on_trust_changed({
        let trust_flag = Arc::clone(&trust_flag);
        move |checked: bool| trust_flag.store(checked, Ordering::Relaxed)
    });
    let ticket_cell = Arc::clone(&current_ticket);
    let ticket_window = window.clone();
    window.on_copy_ticket(move || copy_ticket(&ticket_cell, &ticket_window));

    // Task 9：「允许他人远程协助」——翻属性并把新值镜像给接受门（flow 的
    // watch）。外壳的开关如今仍禁用（enabled: false），回调先接好。
    let toggle = window.clone();
    window.on_toggle_allow_remote(move || {
        if let Some(ui) = toggle.component().upgrade() {
            let next = !ui.get_allow_remote();
            ui.set_allow_remote(next);
            let _ = allow_tx.send(next);
        }
    });

    // Task 9：铅笔（设置固定验证码）跳设置›安全，那一页的内容归 Task 11。
    let nav = window.clone();
    window.on_edit_code(move || {
        nav.set_settings_section("security".into());
        nav.set_page("settings".into());
    });

    // Task 9：复制并分享——把本设备 ID 与验证码复制到剪贴板（外壳注释
    // 即此意）。ID 从显示值里去掉分组的细空格，复制出去的是原始数字；
    // 验证码从属性里现读。没注册/没有码时只说明，不复制半个。
    let share = window.clone();
    window.on_copy_and_share(move || {
        if let Some(ui) = share.component().upgrade() {
            let id = ui.get_device_id().replace('\u{2009}', "");
            let code = ui.get_device_code().to_string();
            if id == "未注册" || code.is_empty() {
                ui.set_detail("还没有可分享的本设备信息".into());
                return;
            }
            match copy_text_to_clipboard(&format!("本设备ID：{id}\n本设备验证码：{code}"))
            {
                Ok(()) => ui.set_detail("已复制本设备ID与验证码".into()),
                Err(error) => {
                    tracing::warn!(error = %error, "复制并分享失败");
                    ui.set_detail(format!("复制失败：{error}").into());
                }
            }
        }
    });

    // 页面导航：侧边栏项、设备行、设置的第二级导航都把新值写回属性。
    let nav = window.clone();
    window.on_select_page(move |page| nav.set_page(page.to_string()));
    let nav = window.clone();
    window.on_select_device(move |id| {
        nav.set_selected_device(id.to_string());
        nav.set_page("devices".into());
    });
    let nav = window.clone();
    window.on_select_settings(move |section| {
        nav.set_settings_section(section.to_string());
        nav.set_page("settings".into());
    });

    // Task 11 的设置页回调（都在界面线程上跑；小 JSON 的读改写与限流快照
    // 的落盘同一形态）：本机别名与网络两行是 Task 10 的行接上落盘，安全
    // 页的三档开关、换新三选、访问密码与可信名单的移除走 settings_ui 的
    // 装配。保存失败只记日志：页面上显示的就是已保存的值，失败时下次启动
    // 回到旧值（访问密码的失败走它自己的状态行，见 change-password）。
    let alias_window = window.clone();
    window.on_save_alias(move || {
        if let Some(ui) = alias_window.component().upgrade() {
            let alias = ui.get_machine_alias().to_string();
            match crate::paths::data_dir() {
                Ok(dir) => match SettingsStore::open(&dir) {
                    Ok(store) => {
                        if let Err(error) = settings_ui::save_alias(&store, &alias) {
                            tracing::warn!(error = %error, "别名没有保存");
                        }
                    }
                    Err(error) => tracing::warn!(error = %error, "设置存储打不开，别名没有保存"),
                },
                Err(error) => tracing::warn!(error = %error, "数据目录不可用，别名没有保存"),
            }
        }
    });
    let network_window = window.clone();
    window.on_save_network(move || {
        if let Some(ui) = network_window.component().upgrade() {
            let server_url = ui.get_server_url().to_string();
            let registration_code = ui.get_registration_code().to_string();
            match crate::paths::data_dir() {
                Ok(dir) => match SettingsStore::open(&dir) {
                    Ok(store) => {
                        // 注册码只进 settings.json（低值机密，裁决 R-2A-4），
                        // 不进日志。
                        if let Err(error) =
                            settings_ui::save_network(&store, &server_url, &registration_code)
                        {
                            tracing::warn!(error = %error, "网络设置没有保存");
                        }
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, "设置存储打不开，网络设置没有保存")
                    }
                },
                Err(error) => tracing::warn!(error = %error, "数据目录不可用，网络设置没有保存"),
            }
        }
    });
    let mode_window = window.clone();
    window.on_security_mode_changed(move || save_security_from_window(&mode_window));
    // Task 12：局域网发现开关——落盘 settings.json 的 lan_discovery。宣告
    // 任务每次醒来现读这个值（2 s 轮询）：开着即宣告，关掉即 unregister；
    // 状态行也由宣告任务喂（那里知道宣告是否真的成功）。保存失败只记日志：
    // 页面显示的是已保存的值，失败时下次启动回到旧值（与 Task 11 的语义
    // 同一口径）。
    let lan_window = window.clone();
    window.on_lan_discovery_changed(move || {
        if let Some(ui) = lan_window.component().upgrade() {
            let enabled = ui.get_lan_discovery();
            match crate::paths::data_dir() {
                Ok(dir) => match SettingsStore::open(&dir) {
                    Ok(store) => {
                        if let Err(error) = settings_ui::save_lan_discovery(&store, enabled) {
                            tracing::warn!(error = %error, "局域网发现开关没有保存");
                        }
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, "设置存储打不开，局域网发现开关没有保存")
                    }
                },
                Err(error) => {
                    tracing::warn!(error = %error, "数据目录不可用，局域网发现开关没有保存")
                }
            }
        }
    });
    let refresh_window = window.clone();
    window.on_security_refresh_selected(move |index: i32| {
        if let Some(ui) = refresh_window.component().upgrade() {
            // 三选一：把勾钉在被选的那格上（点在已选格上视为保持——CheckBox
            // 的 toggled 在取消勾选时也发，这里钉回去）。
            ui.set_security_refresh_never(index == 0);
            ui.set_security_refresh_daily(index == 1);
            ui.set_security_refresh_after(index == 2);
        }
        save_security_from_window(&refresh_window);
    });
    let password_window = window.clone();
    window.on_change_password(move || {
        if let Some(ui) = password_window.component().upgrade() {
            let first = ui.get_new_password().to_string();
            let again = ui.get_new_password_again().to_string();
            if first.is_empty() {
                ui.set_password_status("先输入新密码".into());
                return;
            }
            if first != again {
                ui.set_password_status("两遍输入不一致".into());
                return;
            }
            match crate::paths::data_dir() {
                Ok(dir) => match settings_ui::set_fixed_password(&dir, &first) {
                    Ok(()) => {
                        // 修改成功：清输入，状态行说明（限流的成功记录此刻
                        // 无从谈起——成功一直整条移除；失败计数刻意不动，
                        // 改密码不解救锁定中的来源）。
                        ui.set_password_status("访问密码已更新".into());
                        ui.set_new_password(String::new().into());
                        ui.set_new_password_again(String::new().into());
                    }
                    Err(error) => match settings_ui::password_error_hint(&error) {
                        // TooShort 翻成那行说明（R-2A-6 的界面半边）。
                        Some(hint) => ui.set_password_status(hint.into()),
                        None => ui.set_password_status(format!("访问密码没有更新：{error}").into()),
                    },
                },
                Err(error) => {
                    ui.set_password_status(format!("数据目录不可用：{error}").into());
                }
            }
        }
    });
    let generate_window = window.clone();
    window.on_generate_password(move || {
        if let Some(ui) = generate_window.component().upgrade() {
            match settings_ui::generate_fixed_password() {
                Ok(password) => {
                    // 两遍都填好：两遍一致，「修改」就地可用。
                    ui.set_new_password(password.clone().into());
                    ui.set_new_password_again(password.into());
                    ui.set_password_status(String::new().into());
                }
                Err(error) => ui.set_password_status(format!("生成失败：{error}").into()),
            }
        }
    });
    let untrust_window = window.clone();
    window.on_untrust_device(move |key: slint::SharedString| {
        let key = key.to_string();
        match crate::paths::data_dir() {
            Ok(dir) => {
                if let Err(error) = settings_ui::untrust(&dir, &key) {
                    tracing::warn!(error = %error, "移除可信设备失败");
                }
                refresh_trusted_devices(&untrust_window, &dir);
            }
            Err(error) => tracing::warn!(error = %error, "数据目录不可用，移除可信设备失败"),
        }
    });

    // 眼睛图标：翻验证码的显隐。状态是界面线程自己的（Cell 就地翻）。
    let visible = std::cell::Cell::new(false);
    let reveal = window.clone();
    window.on_reveal_code(move || {
        visible.set(!visible.get());
        reveal.set_code_visible(visible.get());
    });

    // Task 10 的连接分发共享件：GPU、界面线程的 wgpu 设备/队列（串流窗口
    // 的 handoff 必须同源）、应用运行时、一次只许一个连接的旗与「本机作
    // 为主控端进行中的目录会话」的对方短 ID（见 LaunchShared）。
    let shared = Arc::new(LaunchShared {
        gpu,
        device: globals.device.clone(),
        queue: globals.queue.clone(),
        runtime,
        flight: Arc::new(AtomicBool::new(false)),
        controlling,
    });

    // 「连接」与设备页「进入桌面」（Task 10 的分发）：票据/短 ID/局域网
    // 地址按 classify_target 分流——票据与短 ID 都在主进程里起连接流程
    // （裁决 R-2A-8，不再开子进程），partner-code 非空随目标带给流程。
    // 一次只许一个：发起成功置位（shared.flight），流程收场由任务自己
    // 放行并清掉仍挂着的「已发起」提示。
    let connect = window.clone();
    let connect_shared = Arc::clone(&shared);
    window.on_connect(move || {
        if let Some(ui) = connect.component().upgrade() {
            let partner = ui.get_partner_id().to_string();
            let code = ui.get_partner_code().to_string();
            let code = (!code.trim().is_empty()).then(|| code.trim().to_owned());
            dispatch_connect(&connect, partner.trim(), code, &connect_shared);
        }
    });
    let enter = window.clone();
    let enter_shared = Arc::clone(&shared);
    window.on_enter_desktop(move |id| {
        // 本机条目（id "local"）不是远端设备：无事可做。2B 的文件传输也从
        // 这里分开。
        let id = id.to_string();
        if id != "local" {
            dispatch_connect(&enter, id.trim(), None, &enter_shared);
        }
    });

    // 提示条：关闭链接清空提示，并让本次运行不再自动填入。
    let autofill_off = std::rc::Rc::new(std::cell::Cell::new(false));
    let dismiss = window.clone();
    let off = std::rc::Rc::clone(&autofill_off);
    window.on_dismiss_hint(move || {
        off.set(true);
        dismiss.set_assist_hint(String::new());
    });

    // 标题栏：最小化与关闭（无边框窗口没有原生按钮）。关闭 = 隐藏窗口，
    // 与今天原生 X 的效果一致：最后一个窗口隐藏后事件循环结束，flow 随之收尾。
    let title = window.clone();
    window.on_minimize(move || title.minimize());
    let title = window.clone();
    window.on_close_window(move || {
        let _ = title.hide();
    });

    window.show().map_err(|e| format!("显示主窗口失败：{e}"))?;
    // 参考的「已根据剪贴板自动填入设备 ID」：窗口第一次显示时读一次剪贴板，
    // 像一张连接票据就填进「伙伴的设备ID」并用提示条告知。这是本计划唯一
    // 一次读剪贴板（发起连接一侧的便利；被控会话的任何路径都不读它）。
    if !autofill_off.get()
        && let Ok(Some(text)) = WinClipboard::new().text()
    {
        let trimmed = text.trim();
        if trimmed.starts_with("YQ1.") {
            window.set_partner_id(trimmed.to_string());
            window.set_assist_hint("已根据剪贴板自动填入连接票据".into());
        }
    }
    // 组件的强引用留在 ui.rs 的线程本地 keep-alive 里；句柄交回所有者线程。
    let _ = window_tx.send(window);
    Ok(Box::new(NoCleanup))
}

/// “复制”：在界面线程上把当前票据文本放进剪贴板；失败写进明细行。
fn copy_ticket(current_ticket: &Mutex<String>, window: &MainWindowHandle) {
    let text = lock_shared(current_ticket).clone();
    if text.is_empty() {
        window.set_detail("还没有可复制的票据".into());
        return;
    }
    match copy_text_to_clipboard(&text) {
        Ok(()) => window.set_detail("已复制到剪贴板".into()),
        Err(error) => {
            tracing::warn!(error = %error, "复制到剪贴板失败");
            window.set_detail(format!("复制失败：{error}"));
        }
    }
}

/// 把文本放进剪贴板：Task 9 的 [`WinClipboard`]（占用重试、UTF-16 编码、
/// 每条路径上的资源清理都在那个带单元测试的实现里）。
fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    WinClipboard::new()
        .set_text(text)
        .map_err(|e| e.to_string())
}

/// 界面线程托管：所有权槽 + 存活探测 + 看护线程。controlled 和 controller 共用。
///
/// - 离开只由“界面线程真的结束”发起：看护线程每 [`WATCH_POLL`] 做一次
///   `invoke_from_event_loop` 探测——winit 的代理在事件循环还活着时只把事件
///   排队（拖模态窗口、系统挂起都不会报错），循环终止后 `send_event` 才失败，
///   所以探测报错等价于“事件循环确实结束了”。应用慢、界面卡都不算离开。
/// - 看护线程：循环终止后发 `gone` 信号、取走 [`UiThread`] 并 `join`（阻塞
///   调用只活在这条专用线程上；此时 join 附带的 shutdown 是无害的空操作），
///   把结果交给 `joined`。
/// - 所有者要主动关界面（致命错误路径）时调 [`UiHost::shutdown_ui`]：界面
///   线程退出事件循环 → 下一次探测报错 → 看护线程完成 join。
/// - 克隆共享同一个宿主（字段全是 Arc）：主窗口路径把克隆递给
///   `controller_flow`，让它读 `gone` 而从不收宿主。
#[derive(Clone)]
pub struct UiHost {
    slot: Arc<Mutex<Option<UiThread>>>,
    gone_rx: watch::Receiver<bool>,
    /// detached 占位的发送端（评审 R-T10-1 的无头测试修复）：`UiHost::
    /// detached` 原来把发送端就地丢掉——tokio 的 `watch::Receiver::changed`
    /// 在「值没变 + 发送端没了」时立刻报 Err，分离宿主的 `gone` 在流程的
    /// 第一个 select 就触发，与文档承诺的「永不触发」相反。发送端留在字段
    /// 里（宿主全克隆丢弃时才随之丢弃），`gone` 就真的只是等。字段从不读
    /// ——它的存在本身就是「发送端还活着」。
    #[allow(dead_code)]
    gone_tx: Option<watch::Sender<bool>>,
    /// 看护线程 join 的结果（填一次），配 [`Notify`] 唤醒等待方。
    joined: Arc<Mutex<Option<Result<(), String>>>>,
    joined_ready: Arc<Notify>,
}

impl UiHost {
    /// 无宿主线程的占位（Task 10 的注入点：外部测试与主窗口路径用）：
    /// `gone` 永不触发、`shutdown_ui` 无事可做——`controller_flow` 只读
    /// gone，从不收宿主。
    #[doc(hidden)]
    pub fn detached() -> Self {
        let (gone_tx, gone_rx) = watch::channel(false);
        Self {
            slot: Arc::new(Mutex::new(None)),
            gone_rx,
            gone_tx: Some(gone_tx),
            joined: Arc::new(Mutex::new(None)),
            joined_ready: Arc::new(Notify::new()),
        }
    }

    /// 起界面线程、等它起好、再起看护线程。
    pub fn spawn(
        gpu: &Gpu,
        build: impl FnOnce(&UiGlobals) -> Result<Box<dyn UiHandle>, String> + Send + 'static,
        start_timeout: Duration,
    ) -> Result<Self, String> {
        let ui = spawn_ui_thread(gpu, build)?;
        let started = ui.wait_started(start_timeout);
        let slot = Arc::new(Mutex::new(Some(ui)));
        started?;

        let (gone_tx, gone_rx) = watch::channel(false);
        let joined = Arc::new(Mutex::new(None));
        let joined_ready = Arc::new(Notify::new());
        let watch_slot = Arc::clone(&slot);
        let watch_joined = Arc::clone(&joined);
        let watch_ready = Arc::clone(&joined_ready);
        std::thread::Builder::new()
            .name("ui-watch".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(WATCH_POLL);
                    if slint::invoke_from_event_loop(|| {}).is_err() {
                        break;
                    }
                }
                let _ = gone_tx.send(true);
                let joined = lock_shared(&watch_slot)
                    .take()
                    .map(|ui| ui.join())
                    .unwrap_or(Ok(()));
                *lock_shared(&watch_joined) = Some(joined);
                watch_ready.notify_one();
            })
            .map_err(|e| format!("spawn ui-watch: {e}"))?;

        Ok(Self {
            slot,
            gone_rx,
            // 真 spawn 的发送端由看护线程攥着（循环终止时 send(true) 后随
            // 线程结束而丢弃），字段留空。
            gone_tx: None,
            joined,
            joined_ready,
        })
    }

    /// 界面已退出信号（每条流程的 select 都挂着它）。
    pub(crate) fn gone(&self) -> watch::Receiver<bool> {
        self.gone_rx.clone()
    }

    /// 请求界面线程退出事件循环（幂等；界面已退出时无效果）。
    pub(crate) fn shutdown_ui(&self) {
        if let Some(ui) = lock_shared(&self.slot).as_ref() {
            ui.shutdown();
        }
    }

    /// 有界等待看护线程完成 `UiThread::join`；超时或失败只记日志。
    async fn wait_joined(&self, bound: Duration) {
        let deadline = Instant::now() + bound;
        loop {
            if let Some(result) = lock_shared(&self.joined).take() {
                if let Err(reason) = result {
                    tracing::warn!(reason = %reason, "界面线程以错误结束");
                }
                return;
            }
            if Instant::now() >= deadline {
                tracing::warn!("界面线程没有在 {} s 内结束", bound.as_secs());
                return;
            }
            // Notify 保留一次许可：通知先于等待发生也不丢。
            let _ = tokio::time::timeout_at(deadline.into(), self.joined_ready.notified()).await;
        }
    }
}

/// 跑完 `body` 后无条件做界面收尾（请求退出 + 限时确认 join），再交回 `body`
/// 的结果——每个退出路径的统一出口。有意的“先收尾、后交回”结构（作用域级
/// finally），clippy 的 let_and_return 建议在这里不适用，故显式放行。
#[allow(clippy::let_and_return)]
pub(crate) async fn with_ui_teardown<T>(
    host: &UiHost,
    bound: Duration,
    body: impl std::future::Future<Output = T>,
) -> T {
    let result = body.await;
    host.shutdown_ui();
    host.wait_joined(bound).await;
    result
}

/// 无需额外清理的 UiHandle（组件强引用都在 keep-alive 里，与界面线程同寿）。
pub(crate) struct NoCleanup;

impl UiHandle for NoCleanup {
    fn shutdown(&self) {}
}

/// 锁互斥量，毒化时取回内部值（与仓库其他地方一致的处理）。
pub(crate) fn lock_shared<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
