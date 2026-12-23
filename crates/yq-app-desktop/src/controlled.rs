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
use yq_core::clipboard::{read_clipboard_stream, run_clipboard_sync, send_controlled_clipboard};
use yq_core::file::{Direction, FileEngine, FileEngineConfig, FileEvent};
use yq_core::input::run_input;
use yq_core::media::send::{SenderConfig, SenderHandle, SenderSnapshot, run_sender};
use yq_core::platform::Clipboard as _;
use yq_core::platform::PlatformError;
use yq_core::platform::SpeakerMute;
use yq_core::protocol::{
    AUDIO_CODEC_OPUS, AudioFormat, Codec, ControlMessage, DisplayEntry, DisplayInfo, FEATURE_AUDIO,
    FEATURE_FILE_TRANSFER, FEATURE_MULTI_DISPLAY, RejectReason, permission,
};
use yq_core::ticket::{TICKET_TTL, Ticket, generate_token, new_ticket};
use yq_core::transport::Incoming;
use yq_core::transport::controlled::{
    AUTHORIZE_TIMEOUT, AcceptError, AcceptOutcome, ConnectRequest, ControlledSession, Decision,
    VideoOffer, accept_controller_with,
};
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

use crate::ui::{DeviceItem, MainWindowHandle};
use crate::{AppError, AutoAccept, ControlledOpts};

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

/// 用对方的连接票据发起今天的连接：与 `main.rs` 的 `controller <票据>` 是
/// 同一条代码——同一个可执行文件、同一个子命令。开子进程而不在进程内直接
/// 调 `controller::run`：Slint 的平台是进程全局且线程亲和的（见
/// `ui_handles_cross_thread.rs` 的注释），被控端的界面线程之外再开一个
/// Slint 事件循环会相撞；子进程里跑的就是今天从命令行连接的完整路径。
/// 失败要还给调用方摆到界面上（assist-hint）——杀毒软件拦掉 spawn、exe
/// 找不到，在 Windows 上都是现实情况，用户点了连接不能毫无动静。
/// 票据走子进程的标准输入（`controller --ticket-stdin`）：票据是本机的
/// 运行秘密，放在命令行上同用户的进程列表看得见。子进程的标准输出接空：
/// 协议行（CONNECTED/FIRST_FRAME）不能混进本进程的票据协议流；日志照走
/// 标准错误与本机的 yqdesk.log。返回的 `Child` 交给看护路径收尸。
fn spawn_controller_with_ticket(ticket: &str, files: bool) -> Result<std::process::Child, String> {
    let exe = std::env::current_exe().map_err(|error| format!("无法定位可执行文件：{error}"))?;
    let mut command = std::process::Command::new(exe);
    command.arg("controller").arg("--ticket-stdin");
    // 设备页「文件传输」（R-2B-1）的标记：子进程连接建立后自动装配文件
    // 会话并打开文件窗口（Task 10 的接线）。票据还是只走标准输入。
    if files {
        command.arg("--files");
    }
    let mut child = command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .map_err(|error| format!("拉起主控端进程：{error}"))?;
    // 票据几百字节，一发就进管道；写完就地丢弃 stdin（关管道 = 子进程读到
    // EOF）。写失败只记日志：spawn 已成，子进程那边会在它自己的窗口里报
    // 票据残缺，这里的错误没有别的出口。
    if let Some(mut stdin) = child.stdin.take()
        && let Err(error) = stdin.write_all(ticket.as_bytes())
    {
        tracing::warn!(error = %error, "连接票据没有写进子进程的标准输入");
    }
    Ok(child)
}

/// 「已发起」提示的原文：第二个连接请求摆出它，主控端子进程收场后由
/// [`watch_controller_child`] 清掉（只在提示仍是这句时清，别的提示不碰）。
pub const CONNECT_BUSY_HINT: &str = "已经发起过一个连接；本计划一次只支持一个连接。";

/// 连接的一次只许一个：发起成功就置位，主控端子进程收场后由
/// [`watch_controller_child`] 放行。`Arc<AtomicBool>`：旗要从看护线程放下
/// 来，`Rc` 过不去。
type ConnectFlight = Arc<AtomicBool>;

/// 看护一条刚发起的连接：等主控端子进程收场（好票坏票都算，顺带收尸——
/// 不等的子进程在 Windows 上不留僵尸，但句柄一直攥着也不体面），然后放行
/// single-flight 旗，并把仍挂着的「已发起」提示清掉——坏票的子进程几秒
/// 内就退了，不放行的话用户从此点连接都只听到「已经发起过一个」，而这句
/// 话已经是假的。别的提示不碰：那不是这条连接的声明。阻塞等待活在这条
/// 专用线程上，与仓库的等待纪律一致；提示的清理走句柄的界面线程派发，
/// 事件循环退出后自动丢弃（ui.rs 的既有行为）。
pub fn watch_controller_child(
    mut child: std::process::Child,
    window: MainWindowHandle,
    connecting: ConnectFlight,
    busy_hint: &'static str,
) {
    let _ = child.wait();
    connecting.store(false, Ordering::Release);
    window.dispatch(move |ui| {
        if ui.get_assist_hint() == busy_hint {
            ui.set_assist_hint(String::new().into());
        }
    });
}

/// 发起一次连接：成功就置位 single-flight 并起看护线程（收尸 + 放行 + 清
/// 提示）；失败把原因摆到提示条上。看护线程起不来（线程资源耗尽这类）就
/// 立刻放行——宁可回到没有守卫的状态，也不把用户锁死。
fn start_controller_child(
    window: &MainWindowHandle,
    ticket: &str,
    connecting: &ConnectFlight,
    files: bool,
) {
    let child = match spawn_controller_with_ticket(ticket, files) {
        Ok(child) => child,
        Err(error) => {
            window.set_assist_hint(format!("无法发起连接：{error}"));
            return;
        }
    };
    connecting.store(true, Ordering::Release);
    let watcher = window.clone();
    let flight = Arc::clone(connecting);
    if let Err(error) = std::thread::Builder::new()
        .name("controller-watch".into())
        .spawn(move || watch_controller_child(child, watcher, flight, CONNECT_BUSY_HINT))
    {
        connecting.store(false, Ordering::Release);
        tracing::warn!(error = %error, "主控端看护线程没有起来，连接守卫放行");
    }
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
    let gpu = pick_render_gpu()?;
    let (requests_tx, requests_rx) = mpsc::unbounded_channel::<Request>();
    // 授权提示的按钮答案通道：发送端进界面线程的按钮回调，接收端随流程轮转。
    let (prompt_tx, prompt_rx) = mpsc::channel::<PromptAnswer>(1);
    let prompt_rx: PromptAnswers = Arc::new(tokio::sync::Mutex::new(prompt_rx));
    // “复制”按钮在界面线程上就地取票据文本；所有者每次换票都更新这个单元格。
    let current_ticket = Arc::new(Mutex::new(String::new()));
    let (window_tx, window_rx) = std::sync::mpsc::channel::<MainWindowHandle>();

    let host = UiHost::spawn(
        &gpu,
        {
            let requests_tx = requests_tx.clone();
            let current_ticket = Arc::clone(&current_ticket);
            move |_globals| {
                build_ui(requests_tx, prompt_tx, current_ticket, window_tx)
                    .map_err(|e| e.to_string())
            }
        },
        UI_START_TIMEOUT,
    )
    .map_err(|e| AppError::Startup(format!("界面线程：{e}")))?;
    let window = window_rx
        .recv_timeout(UI_HANDOFF_TIMEOUT)
        .map_err(|_| AppError::Startup("界面线程没有交回主窗口句柄".into()))?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| AppError::Startup(format!("tokio 运行时：{e}")))?;
    // 每条退出路径都以“请求界面退出并限时确认”收尾（with_ui_teardown）。
    let outcome = runtime.block_on(with_ui_teardown(
        &host,
        UI_TEARDOWN_BOUND,
        flow(opts, &host, window, requests_rx, current_ticket, prompt_rx),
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

/// 主循环：建端点 →（换）票据 → 接受连接 → 串流 → 收尾换票，直到窗口关闭。
async fn flow(
    opts: ControlledOpts,
    host: &UiHost,
    window: MainWindowHandle,
    mut requests_rx: mpsc::UnboundedReceiver<Request>,
    current_ticket: Arc<Mutex<String>>,
    prompt_rx: PromptAnswers,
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
        secret_key: Some(node_key.key),
        cc: Default::default(),
    })
    .await
    .map_err(|e| AppError::Startup(format!("建立端点：{e}")))?;

    window.set_status("等待主控端连接".into());
    window.set_detail(waiting_detail(identity_changed));

    let mut gone = host.gone();
    // None 表示“下一轮必须换新票”（启动、重新生成、断开之后）。
    let mut ticket: Option<Ticket> = None;
    // 在途媒体构建：等待连接期间就把捕获和编码器建好（见
    // [`PendingBuild::start`]），任何退出路径由它的 Drop 中止。
    let mut build = PendingBuild(None);
    loop {
        // 没有在途构建就启动一个；Timeout/握手失败后保留，下一轮接着用。
        build.start(&opts);

        let must_renew = match ticket.as_ref() {
            None => true,
            Some(current) => ticket_remaining(current) < RENEW_AHEAD,
        };
        if must_renew {
            ticket = Some(fresh_ticket(&node, &window, &current_ticket)?);
        }
        // must_renew 分支保证了 Some；这个分支仅为满足类型检查。
        let Some(current) = ticket.as_ref() else {
            return Err(AppError::Startup("内部错误：没有可用的票据".into()));
        };

        // 接受一轮回合：永远停在 accept_round 里或会话等待里，绝不空转。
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
            result = accept_round(&opts, &node, current.token, offer, &window, &prompt_rx) => result,
        };
        // 授权回合结束（任何结果）都把提示收起来：set_prompting 走 dispatch，
        // 在运行时线程上调没问题。
        window.set_prompting(false);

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

/// 一轮接受连接：按 `auto_accept` 自动应答（只给基准和测试用），或把请求
/// 摆到界面上等人回答。
async fn accept_round(
    opts: &ControlledOpts,
    node: &NodeEndpoint,
    token: [u8; 32],
    offer: VideoOffer,
    window: &MainWindowHandle,
    prompt_rx: &PromptAnswers,
) -> Result<AcceptOutcome, AcceptError> {
    match opts.auto_accept {
        // 基准与测试：自动允许所请求的权限（核心会钳到请求，见 Decision::Allow）。
        AutoAccept::Control => {
            accept_controller_with(node, token, offer, false, |request| async move {
                Decision::Allow(request.requested)
            })
            .await
        }
        // 基准与测试：自动只允许观看。
        AutoAccept::View => {
            accept_controller_with(node, token, offer, false, |_| async {
                Decision::Allow(permission::VIEW)
            })
            .await
        }
        // 默认：弹提示等人点。回调要求 'static，窗口句柄和接收端都按值搬进去。
        AutoAccept::Off => {
            let window = window.clone();
            let prompt_rx = Arc::clone(prompt_rx);
            accept_controller_with(node, token, offer, false, move |request| {
                prompt(window, request, prompt_rx)
            })
            .await
        }
    }
}

/// 把一次连接请求摆到界面上等人回答。核心那边在 [`AUTHORIZE_TIMEOUT`] 后
/// 自己按拒绝收尾；这里早 1 秒放弃，保证界面先于握手结果安静下来。
async fn prompt(
    window: MainWindowHandle,
    request: ConnectRequest,
    prompt_rx: PromptAnswers,
) -> Decision {
    // 排空迟到的旧答案：只有这次提示弹出的回答作数。
    while prompt_rx.lock().await.try_recv().is_ok() {}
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

/// 对方节点公钥的缩写：十六进制形式的前 8 位加“…”加后 4 位。只有授权提示
/// 用它（主控端的公钥告警显示的是两个完整的公钥）。
fn short_id(id: &iroh::EndpointId) -> String {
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
    // 句柄装在 Option 里：SelectDisplay 的重建要"停旧 → 重建 → 换新"，
    // join 消费句柄（self），取走才能换。
    let sender_handle = run_sender(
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

    // 会话主等待：select 一轮只能完成一件，SelectDisplay 处理完要回到同一
    // 组等待——外面套一层 loop（continue = 继续等，break = 会话该收场了）。
    let end = loop {
        tokio::select! {
            _ = gone.changed() => break StreamEnd::UiGone,
            _ = session.wait_closed() => break StreamEnd::Continue,
            request = requests_rx.recv() => match request {
                // 断开和重新生成在这里是同一件事：结束会话，外层换票。
                Some(Request::NewTicket) | Some(Request::Disconnect) => break StreamEnd::Continue,
                None => break StreamEnd::UiGone,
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
                tokio::spawn(async move {
                    match run_input(
                        session,
                        recv,
                        Box::new(SendInputInjector::from_map(display_map)),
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
const AUDIO_WIRE_FORMAT: AudioFormat = AudioFormat {
    sample_rate: 48_000,
    channels: 2,
    frame_ms: 20,
    codec: AUDIO_CODEC_OPUS,
};

/// Opus 码率：R-2C-6，64 kbps 起步（96 kbps 是上限，不是起步值）。
const AUDIO_BITRATE_BPS: u32 = 64_000;

/// 静音的状态机（纯结构，测试直接打它）：[`MuteGuard::arm`] 记下原值，
/// [`MuteGuard::set`] 按请求翻动设备并记下收尾策略，[`MuteGuard::restore`]
/// 按 `restore_on_end` 还原——策略为假或从未改过设备时不动。收尾（含
/// panic/取消路径）由 `Drop` 兜底：进程默认 unwind，会话任务被取消时守卫
/// 随 future 析构。硬杀/断电无法在进程内还原——代码只保证 unwind-and-cancel
/// 路径（正式测量的"会话异常中断后的恢复"清单管剩下的）。设备是首次静音
/// 所用的同一个实例：中途换默认设备时换实例会还原到另一条端点上去。
pub struct MuteGuard<'m> {
    device: &'m mut dyn SpeakerMute,
    /// 首次静音前的原值（`restore` 取走，还原只落一次）。
    original: Option<bool>,
    /// 收尾按策略还原。
    restore: bool,
    /// `set` 过才算改过设备：从未改过时收尾不碰它。
    changed: bool,
}

impl<'m> MuteGuard<'m> {
    /// 记下原值（首次静音前调用）。
    pub fn arm(device: &'m mut dyn SpeakerMute) -> Result<Self, PlatformError> {
        let original = device.get_muted()?;
        Ok(Self {
            device,
            original: Some(original),
            restore: true,
            changed: false,
        })
    }

    /// 翻动设备的静音并记下收尾策略。每次 `SetSpeakerMute` 都会来：静音中
    /// 途也可以改策略。错误路径上也记下策略与"改过"——设备可能已经翻了
    /// （错误语义只保证这次调用没成功），收尾按策略尽力还原。
    pub fn set(&mut self, muted: bool, restore_on_end: bool) -> Result<(), PlatformError> {
        let outcome = self.device.set_muted(muted);
        self.restore = restore_on_end;
        self.changed = true;
        outcome
    }

    /// 按 `restore_on_end` 还原；没改过设备或策略为假时不动。还原过的守卫
    /// 再 restore/Drop 是无操作（原值已取走）。
    pub fn restore(&mut self) -> Result<(), PlatformError> {
        if !self.restore || !self.changed {
            return Ok(());
        }
        match self.original.take() {
            Some(original) => {
                self.changed = false;
                self.device.set_muted(original)
            }
            None => Ok(()),
        }
    }
}

impl Drop for MuteGuard<'_> {
    /// 收尾（含 panic/取消路径）：按策略还原，尽力而为——还原失败只记日志
    /// （设备已经没了时写不进去，不该 panic）。
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            tracing::warn!(error = %error, "静音还原失败");
        }
    }
}

/// 一条会话的音频控制块：订阅控制广播，`AudioRequest` 启停发送端
/// （[`LoopbackCapture`] + [`OpusCodec`]），`SetSpeakerMute` 走
/// [`MuteGuard`]——`granted == CONTROL` 才执行（R-2C-3），只读会话拒收并
/// 计入返回的拒收数（与核心 `refused_streams` 同类的拒绝计数；核心的计数
/// 器在核心里，应用这份只数自己拒掉的静音请求）。收尾：停发送端（有界
/// join）→ 按策略还原静音（`Drop` 只是取消路径的兜底）。
async fn run_audio_control(
    session: Arc<ControlledSession>,
    granted_control: bool,
    mut shutdown: watch::Receiver<bool>,
) -> u64 {
    let mut control = session.subscribe_control();
    // 元组第三位是线格式：回执丢失后的重试要原样重发（SF-B）。
    let mut sender: Option<(AudioSenderHandle, watch::Sender<bool>, AudioFormat)> = None;
    let mut refused: u64 = 0;
    // 设备与守卫挂在任务整段生命周期上：会话开始就位（开始时的读数就在
    // 首次静音之前），端点拿不到的机器（没有音频设备的）静音请求逐条拒绝。
    // 声明顺序即析构顺序：守卫先于设备析构，借用不悬空。
    let mut mute_device = match EndpointMute::new() {
        Ok(device) => Some(device),
        Err(error) => {
            tracing::warn!(error = %error, "音频端点拿不到：静音请求将被拒绝");
            None
        }
    };
    let mut mute_guard: Option<MuteGuard<'_>> = None;
    // 端点在而原值读不出来与端点不在是两回事（评审 N-2）：装配时就记下是
    // 哪一种（守卫借住设备，循环里不能再碰 mute_device）。
    let mute_missing = mute_device.is_none();
    if let Some(device) = mute_device.as_mut() {
        match MuteGuard::arm(device) {
            Ok(guard) => mute_guard = Some(guard),
            Err(error) => {
                tracing::warn!(error = %error, "静音原值读不出来：静音请求将被拒绝");
            }
        }
    }

    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            message = control.recv() => match message {
                Ok(ControlMessage::AudioRequest { on }) => {
                    let live = sender.as_ref().map(|(_, _, format)| *format);
                    match audio_request_decision(live, on) {
                        AudioDecision::Start => audio_start(&session, &mut sender).await,
                        // 回执丢了（主控端 2 s 超时回退）后的重试：幂等重发
                        // `AudioStarted`，主控端拿到回执就能把接收端起起来
                        // （SF-B：从前的静默忽略让声音再也开不起来）。
                        AudioDecision::ReAnswer(format) => {
                            tracing::info!("音频已在放：重发 AudioStarted 回执");
                            audio_reply(&session, ControlMessage::AudioStarted { format }).await;
                        }
                        AudioDecision::Stop => audio_stop(&mut sender).await,
                        AudioDecision::Ignore => {}
                    }
                }
                Ok(ControlMessage::SetSpeakerMute { muted, restore_on_end }) => {
                    if !granted_control {
                        refused += 1;
                        tracing::warn!(refused, "只读会话拒绝 SetSpeakerMute");
                        continue;
                    }
                    match mute_guard.as_mut() {
                        Some(guard) => {
                            if let Err(error) = guard.set(muted, restore_on_end) {
                                tracing::warn!(error = %error, muted, "静音没有落上");
                            }
                        }
                        None => {
                            refused += 1;
                            // 端点在而原值读不出来与端点不在是两回事（评审
                            // N-2），分开说；这里也计入拒收数。
                            let why = if mute_missing {
                                "没有可用的音频端点：静音请求被拒绝"
                            } else {
                                "静音原值读不出来：静音请求被拒绝"
                            };
                            tracing::warn!(refused, muted, "{why}");
                        }
                    }
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "控制消息落后了，音频的开关可能不是最新值");
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },
        }
    }

    // 收尾：先停发送端（有界 join），再按策略还原静音。
    audio_stop(&mut sender).await;
    if let Some(guard) = mute_guard.as_mut()
        && let Err(error) = guard.restore()
    {
        tracing::warn!(error = %error, "静音还原失败");
    }
    refused
}

/// `AudioRequest` 的分派决策（纯函数，测试直接打它）：没在放就起；已在放
/// （回执丢了）重试的 on:true 幂等回 `AudioStarted`（SF-B）；on:false 停掉
/// 活着的发送端；没在放时的关闭无事可做。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AudioDecision {
    /// 起发送端。
    Start,
    /// 已在放：回执重发（SF-B）。
    ReAnswer(AudioFormat),
    /// 停发送端。
    Stop,
    /// 本来就没在放：忽略。
    Ignore,
}

fn audio_request_decision(live: Option<AudioFormat>, on: bool) -> AudioDecision {
    match (live, on) {
        (None, true) => AudioDecision::Start,
        (Some(format), true) => AudioDecision::ReAnswer(format),
        (Some(_), false) => AudioDecision::Stop,
        (None, false) => AudioDecision::Ignore,
    }
}

/// 开启发送端：先查主控端宣布的特性（R-2C-8；核心的 `run_audio_sender` 也
/// 会拒，但应用先自查就不为一个不会开始的请求碰真设备），再建真采集与编
/// 解码器（真设备只在产品路径上构造），回 `AudioStarted{format}` 或
/// `AudioRefused{reason≤64}`。已在放的路上就忽略重复的开启。
async fn audio_start(
    session: &Arc<ControlledSession>,
    sender: &mut Option<(AudioSenderHandle, watch::Sender<bool>, AudioFormat)>,
) {
    if sender.is_some() {
        tracing::debug!("音频已在放：忽略重复的开启请求");
        return;
    }
    if !session.peer_features().has(FEATURE_AUDIO) {
        audio_reply(
            session,
            ControlMessage::AudioRefused {
                reason: "主控端未宣布音频特性".into(),
            },
        )
        .await;
        return;
    }
    let capture = match LoopbackCapture::new() {
        Ok(capture) => capture,
        Err(error) => {
            tracing::warn!(error = %error, "回环采集打不开");
            audio_reply(
                session,
                ControlMessage::AudioRefused {
                    reason: "音频设备不可用".into(),
                },
            )
            .await;
            return;
        }
    };
    let codec = match OpusCodec::new(AUDIO_WIRE_FORMAT, AUDIO_BITRATE_BPS) {
        Ok(codec) => codec,
        Err(error) => {
            tracing::warn!(error = %error, "Opus 编解码器建不起来");
            audio_reply(
                session,
                ControlMessage::AudioRefused {
                    reason: "音频设备不可用".into(),
                },
            )
            .await;
            return;
        }
    };
    let format = codec.format();
    // enabled 恒真：发送端的启停就是这条块里的任务启停。
    let (enabled_tx, enabled_rx) = watch::channel(true);
    match run_audio_sender(Arc::clone(session), capture, codec, enabled_rx) {
        Ok(handle) => {
            *sender = Some((handle, enabled_tx, format));
            tracing::info!(format = ?format, "音频发送端已起");
            audio_reply(session, ControlMessage::AudioStarted { format }).await;
        }
        Err(_) => {
            audio_reply(
                session,
                ControlMessage::AudioRefused {
                    reason: "音频发送端无法启动".into(),
                },
            )
            .await;
        }
    }
}

/// 停发送端（有界 join）。join 的 Err 记日志——发送端给收尾让路，会话继续。
async fn audio_stop(sender: &mut Option<(AudioSenderHandle, watch::Sender<bool>, AudioFormat)>) {
    let Some((handle, _enabled, _format)) = sender.take() else {
        return;
    };
    handle.stop();
    match tokio::time::timeout(PIPELINE_JOIN_BOUND, handle.join()).await {
        Ok(Ok(_)) => {}
        Ok(Err(reason)) => tracing::warn!(reason = %reason, "音频发送端以错误结束"),
        Err(_) => tracing::warn!(
            "音频发送端没有在 {} s 内停下",
            PIPELINE_JOIN_BOUND.as_secs()
        ),
    }
}

/// 回执发给主控端；发送失败只记日志（会话正在死，主控端很快也会看到连接
/// 结束）。
async fn audio_reply(session: &Arc<ControlledSession>, message: ControlMessage) {
    if let Err(error) = session.send_control(message).await {
        tracing::warn!(error = %error, "音频回执没有送到主控端");
    }
}

// ===== 2C：显示器清单与切换 =====

/// 切换的重建上界：停旧管线用 [`PIPELINE_JOIN_BOUND`]；新捕获与编码器的
/// 构建（真设备，D3D/MF 枚举）用这条更宽的界。
const SWITCH_BUILD_BOUND: Duration = Duration::from_secs(10);

/// 清单（只读的 DXGI/DisplayConfig 枚举，阻塞）丢给 blocking 线程并限时；
/// 失败发空清单——主控端的显示屏行灰着，会话不受影响。
async fn display_inventory(gpu: &Gpu) -> Vec<yq_platform_windows::media::DesktopDisplay> {
    let gpu = gpu.clone();
    let task = tokio::task::spawn_blocking(move || enumerate_displays(&gpu));
    match tokio::time::timeout(SWITCH_BUILD_BOUND, task).await {
        Ok(Ok(Ok(displays))) => {
            tracing::info!(count = displays.len(), "显示器清单已枚举");
            displays
        }
        Ok(Ok(Err(error))) => {
            tracing::warn!(error = %error, "显示器枚举失败：清单按空发");
            Vec::new()
        }
        Ok(Err(error)) => {
            tracing::warn!(error = %error, "显示器枚举任务失败：清单按空发");
            Vec::new()
        }
        Err(_) => {
            tracing::warn!(
                "显示器枚举没有在 {} s 内完成：清单按空发",
                SWITCH_BUILD_BOUND.as_secs()
            );
            Vec::new()
        }
    }
}

/// 校验切换目标（纯函数，测试直接打它）：id 在清单内带出重建用的
/// `(id, 宽, 高)`，清单外 `Err`。
fn switch_target(display_id: u8, displays: &[DisplayEntry]) -> Result<(u8, u16, u16), String> {
    let found = displays
        .iter()
        .find(|display| display.info.display_id == display_id);
    match found {
        Some(display) => Ok((
            display.info.display_id,
            display.info.width,
            display.info.height,
        )),
        None => Err(format!(
            "显示器 {display_id} 不在清单内（清单共 {} 台）",
            displays.len()
        )),
    }
}

/// 清单里所选显示器的物理矩形（Task 10）：角落是 `entry.x/y`，尺寸是
/// `info.width/height`——注入器 [`map_absolute`] 的第一步要的形状。
fn display_rect(display_id: u8, displays: &[DisplayEntry]) -> Option<DisplayRect> {
    displays
        .iter()
        .find(|display| display.info.display_id == display_id)
        .map(|display| DisplayRect {
            x: display.x,
            y: display.y,
            width: i32::from(display.info.width),
            height: i32::from(display.info.height),
        })
}

/// 整个虚拟桌面的包围矩形（Task 10）：清单里所有显示器的外接矩形——
/// `MOUSEEVENTF_VIRTUALDESK` 的归一化范围。空清单没有。
fn desktop_bounds(displays: &[DisplayEntry]) -> Option<DisplayRect> {
    let first = displays.first()?;
    let mut left = first.x;
    let mut top = first.y;
    let mut right = first.x + i32::from(first.info.width);
    let mut bottom = first.y + i32::from(first.info.height);
    for display in displays.iter().skip(1) {
        let width = i32::from(display.info.width);
        let height = i32::from(display.info.height);
        left = left.min(display.x);
        top = top.min(display.y);
        right = right.max(display.x + width);
        bottom = bottom.max(display.y + height);
    }
    Some(DisplayRect {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    })
}

/// 注入器映射要用的桌面矩形（Task 10 的评审 SF-1，裁定 R-2C-9）：系统的
/// 虚拟桌面（`GetSystemMetrics` 的 `SM_*VIRTUALSCREEN`）才是
/// `MOUSEEVENTF_VIRTUALDESK` 坐标归一化的真实范围——清单的并集只是采集
/// 适配器自己的输出，多适配器的机器上它小于真实桌面，按它归一化会把
/// 坐标压进子矩形再被系统拉伸。系统度量读得到就用它（度量与并集不一致
/// 时度量赢）；读不到（理论上有）退回清单的并集。
fn injector_desktop_bounds(entries: &[DisplayEntry]) -> Option<DisplayRect> {
    virtual_desktop_bounds().or_else(|| desktop_bounds(entries))
}

/// 一条 `SelectDisplay` 的全重建路径（R-2C-5）：对端没宣布
/// `FEATURE_MULTI_DISPLAY` 一律拒绝（本端在 Task 10 置位并宣布）；id 校验过清单后，
/// 停旧**视频**发送管线（stop + 有界 join；音频管线与显示器无关，不动）→
/// `controlled_media` 重建捕获与编码器 → `run_sender` 重来——序号从 0、
/// 第 0 帧关键帧是 `run_sender` 的既有起步语义，接收端因此从起步态等
/// 关键帧——→ 回 `DisplaySwitched{d, w, h}`。
///
/// 任何一步失败都只记日志交还循环：旧管线已经停下的失败会让快照的发送端
/// 消失（`wait_running_false` 立即成真），会话随之干净收场，主控端看到
/// 连接结束而不是一帧黑屏。
async fn switch_display(
    session: &Arc<ControlledSession>,
    sender: &mut Option<SenderHandle>,
    snapshot: &mut watch::Receiver<SenderSnapshot>,
    opts: &ControlledOpts,
    displays: &[DisplayEntry],
    display_map: &DisplayMap,
    display_id: u8,
) {
    if !session.peer_features().has(FEATURE_MULTI_DISPLAY) {
        tracing::warn!(
            display_id,
            "主控端没有宣布 FEATURE_MULTI_DISPLAY：拒绝 SelectDisplay"
        );
        return;
    }
    let (target, width, height) = match switch_target(display_id, displays) {
        Ok(target) => target,
        Err(reason) => {
            tracing::warn!(reason = %reason, "SelectDisplay 的目标校验失败");
            return;
        }
    };
    tracing::info!(display = target, "切换显示器：停旧视频发送管线");

    // 停旧视频发送管线（音频管线与显示器无关，不动）。join 消费句柄。
    if let Some(old) = sender.take() {
        old.stop();
        match tokio::time::timeout(PIPELINE_JOIN_BOUND, old.join()).await {
            Ok(Ok(())) => {}
            Ok(Err(reason)) => tracing::warn!(reason = %reason, "旧发送管线以错误结束"),
            Err(_) => tracing::warn!(
                "旧发送管线没有在 {} s 内停下",
                PIPELINE_JOIN_BOUND.as_secs()
            ),
        }
    }

    // 重建捕获（新 DxgiCapture）与编码器：真设备只在产品路径上构造，
    // 构建是阻塞的，丢给 blocking 线程并限时。
    let (build_width, build_height, build_bitrate, build_display) =
        (width, height, opts.bitrate_kbps, target);
    let build = tokio::task::spawn_blocking(move || {
        controlled_media(
            Codec::H264,
            build_width,
            build_height,
            build_bitrate,
            120,
            build_display,
            false,
        )
    });
    let media = match tokio::time::timeout(SWITCH_BUILD_BOUND, build).await {
        Ok(Ok(Ok(media))) => media,
        Ok(Ok(Err(error))) => {
            tracing::warn!(error = %error, display = target, "重建捕获与编码器失败");
            return;
        }
        Ok(Err(error)) => {
            tracing::warn!(error = %error, display = target, "重建任务失败");
            return;
        }
        Err(_) => {
            tracing::warn!(
                display = target,
                "重建没有在 {} s 内完成",
                SWITCH_BUILD_BOUND.as_secs()
            );
            return;
        }
    };

    // 发送管线重来：seq 从 0、第 0 帧关键帧（R-2C-5）。
    let new_sender = match run_sender(
        Arc::clone(session),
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
    ) {
        Ok(handle) => handle,
        Err(error) => {
            tracing::warn!(error = %error, display = target, "重建的发送管线起不来");
            return;
        }
    };
    *snapshot = new_sender.snapshot.clone();
    *sender = Some(new_sender);
    // 注入器的映射跟着换（Task 10）：新所选显示器的矩形 + 桌面包围矩形，
    // 之后的绝对事件就落在新显示器上。清单里的数据足够时才换；换不成
    // （理论上有：清单被换掉）注入器保持旧映射并记一句。
    match (
        display_rect(target, displays),
        injector_desktop_bounds(displays),
    ) {
        (Some(rect), Some(desktop)) => display_map.set(rect, desktop),
        _ => tracing::warn!(display = target, "切换后的注入器映射没有换成：清单缺数据"),
    }
    tracing::info!(display = target, width, height, "已切换到所选显示器");

    if let Err(error) = session
        .send_control(ControlMessage::DisplaySwitched {
            display_id: target,
            width,
            height,
        })
        .await
    {
        tracing::warn!(error = %error, "DisplaySwitched 没有送到主控端");
    }
}

enum StreamEnd {
    /// 窗口已关：整个应用该退出了。
    UiGone,
    /// 会话结束但窗口还在：换票继续等。
    Continue,
}

/// 生成新的令牌和票据，更新窗口与“复制”单元格，打印 `TICKET`（立即刷新）。
fn fresh_ticket(
    node: &NodeEndpoint,
    window: &MainWindowHandle,
    current_ticket: &Mutex<String>,
) -> Result<Ticket, AppError> {
    let token = generate_token().map_err(|e| AppError::Startup(format!("生成令牌：{e}")))?;
    let ticket = new_ticket(node.addr.clone(), token, TICKET_TTL)
        .map_err(|e| AppError::Startup(format!("生成票据：{e}")))?;
    let text = ticket.encode_to_string();
    *lock_shared(current_ticket) = text.clone();
    window.set_ticket(text.clone());
    // 协议行只走标准输出，且必须立刻可见（冒烟测试在读它）。
    println!("TICKET {text}");
    let _ = std::io::stdout().flush();
    Ok(ticket)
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
/// 与验证码显隐是纯界面状态：回调把新值写回属性就算完成。没接回调的
/// 控件（复制并分享、铅笔、文件传输、更多、信任复选框、允许开关）是给
/// 2A/2B 留的位置，界面上各自禁用或原样无操作。
fn build_ui(
    requests_tx: UnboundedSender<Request>,
    prompt_tx: mpsc::Sender<PromptAnswer>,
    current_ticket: Arc<Mutex<String>>,
    window_tx: std::sync::mpsc::Sender<MainWindowHandle>,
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
    let ticket_cell = Arc::clone(&current_ticket);
    let ticket_window = window.clone();
    window.on_copy_ticket(move || copy_ticket(&ticket_cell, &ticket_window));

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

    // 眼睛图标：翻验证码的显隐。状态是界面线程自己的（Cell 就地翻）。
    let visible = std::cell::Cell::new(false);
    let reveal = window.clone();
    window.on_reveal_code(move || {
        visible.set(!visible.get());
        reveal.set_code_visible(visible.get());
    });

    // 「连接」与设备页「进入桌面」：票据（YQ1. 开头）走今天的主控端路径
    // （子进程，见 spawn_controller_with_ticket）；不是票据时提示一句，
    // 按设备 ID 连接是 2A 的。一次只许一个：发起成功置位，子进程收场由
    // 看护线程放行（watch_controller_child）——坏票的子进程几秒内就退，
    // 不放行的话用户从此点连接只听到一句已经不真的「已发起」。
    let connect = window.clone();
    let connecting: ConnectFlight = Arc::new(AtomicBool::new(false));
    let single = Arc::clone(&connecting);
    window.on_connect(move || {
        if let Some(ui) = connect.component().upgrade() {
            let partner = ui.get_partner_id().to_string();
            if !partner.starts_with("YQ1.") {
                ui.set_assist_hint(
                    "按设备 ID 连接在第 2A 步提供：现在可以把对方的连接票据粘贴到“伙伴的设备ID”里。".into(),
                );
            } else if single.load(Ordering::Acquire) {
                ui.set_assist_hint(CONNECT_BUSY_HINT.into());
            } else {
                start_controller_child(&connect, partner.trim(), &single, false);
            }
        }
    });
    let single = Arc::clone(&connecting);
    let enter = window.clone();
    window.on_enter_desktop(move |id| {
        // 本机条目的 id 不是票据：无事可做。
        if id.starts_with("YQ1.") {
            if single.load(Ordering::Acquire) {
                enter.set_assist_hint(CONNECT_BUSY_HINT.into());
            } else {
                start_controller_child(&enter, id.trim(), &single, false);
            }
        }
    });
    // 设备页「文件传输」（R-2B-1：先开进入桌面开的那个会话，再开文件窗
    // 口；Task 10 接线）。与「进入桌面」同一条路——子进程跑主控端，`--files`
    // 让它在连接建立、对端宣告记到账后自动装配文件会话并亮出文件窗口；
    // 对端没宣告特性位或只读授予时，子进程里的窗口装配静默不来（叶子同
    // 源的闸）。
    let single = Arc::clone(&connecting);
    let transfer = window.clone();
    window.on_file_transfer(move |id| {
        if id.starts_with("YQ1.") {
            if single.load(Ordering::Acquire) {
                transfer.set_assist_hint(CONNECT_BUSY_HINT.into());
            } else {
                start_controller_child(&transfer, id.trim(), &single, true);
            }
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
pub(crate) struct UiHost {
    slot: Arc<Mutex<Option<UiThread>>>,
    gone_rx: watch::Receiver<bool>,
    /// 看护线程 join 的结果（填一次），配 [`Notify`] 唤醒等待方。
    joined: Arc<Mutex<Option<Result<(), String>>>>,
    joined_ready: Arc<Notify>,
}

impl UiHost {
    /// 起界面线程、等它起好、再起看护线程。
    pub(crate) fn spawn(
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
}
