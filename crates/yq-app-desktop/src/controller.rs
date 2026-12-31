//! 主控端运行逻辑：解析票据 → 连接 → 解码显示，浮层与标题条每 200 ms
//! 刷新（统计、信号格、会话计时）。
//!
//! `--no-pin` 时完全不碰公钥记录（冒烟测试依赖这一点）；连接建立后立刻在
//! 标准输出打印 `CONNECTED`（裁决 R34，冒烟测试靠它确认建链）；
//! `--exit-after-first-frame` 在第一帧确认渲染后打印 `FIRST_FRAME <毫秒>`
//! 并以 0 退出。
//!
//! 权限与只读：`--permission view|control` 申请（默认 control），能不能控制
//! 以被控端授予的（`session.permission()`）为准；不是 CONTROL 就不开输入
//! 通道、不起剪贴板同步，窗口挂"只读"标记、采集面不转发指针
//! （`input-enabled` 为假）。离开（退出远控行、窗口关闭、连接结束、首帧
//! 退出）时先给被控端发一个 `ReleaseAll`，再停接收管线。
//!
//! 公钥告警：被控端出示的公钥与 pin 记录不符时（`ConnectError::IdentityChanged`），
//! [`connect_trusting_new_key`] 把两个公钥显示在窗口的模态告警里等
//! [`yq_core::transport::pin_alert::PIN_ALERT_WAIT`]；"信任并连接"把新公钥
//! 记进 pin 再连一次，"取消"、超时和 `--no-pin` 都原样返回错误。令牌不受
//! 威胁：核心在开口之前就核对公钥。
//!
//! 剪贴板：只在可控制会话里起三件套（本机同步、向被控端发送、从被控端接收）；
//! 开关默认关着、会话建立后才打开——Task 5 的同步在开关打开那一刻取基线，
//! 会话之前就在剪贴板里的内容不会被发出去；离开时三个任务一并 `abort()`。
//!
//! 声音（2C Task 8）：控制中心的声音行由三个 watch 驱动（`sound_row` 纯装
//! 配；行的可用位是对端宣布的 `FEATURE_AUDIO`，静音叶要 CONTROL）。「开启
//! 声音」发 `AudioRequest` 并在 2 s 内等回执起停 `run_audio_receiver`（sound.rs；视
//! 频延迟喂接收快照的 glass-to-glass p50；换显示器重建后跟随新接收端的
//! 快照，评审 SF-2）；「静音远行」「恢复设置」发
//! `SetSpeakerMute`；会话收尾停并 join 接收端。音频的计数不上界面（基准
//! 的事，Task 11）。
//!
//! 显示器（2C Task 9）：控制中心的显示屏行由 `DisplayList`/`DisplaySwitched`
//! 驱动（`display_row` 纯装配；行的可用位是对端宣布的 `FEATURE_MULTI_DISPLAY`
//! 且多于一台）。点叶发 `SelectDisplay`；收到 `DisplaySwitched{d, w, h}` 后
//! 接收管线全重建——停旧（stop + 有界 join）→ 按新尺寸建解码器/
//! [`SlintPresenter`]/`run_receiver` → `set_physical_size(w, h)`。重建的
//! bridge 是窗口建好的那个 [`VideoBridge`]：notifier 只能注册一次，重建走
//! [`BridgeShare`] 委托。
//!
//! 线程与等待纪律与被控端一致（见 [`crate::controlled`]）：界面线程托管共用
//! [`crate::controlled::UiHost`]。接收管线的句柄由所有者直接持有（收尾的
//! `stop()` → 有界 `join()` 就在这里做），统计与首帧用 watch 克隆，见
//! [`drive_receiver`]。

use std::cell::RefCell;
use std::future::Future;
use std::io::Write as _;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use slint::ComponentHandle as _;
use slint::wgpu_30::wgpu;
use tokio::sync::watch;
use yq_core::clock::monotonic_ns;
use yq_core::discovery;
use yq_core::media::recv::{ReceiverConfig, ReceiverHandle, ReceiverSnapshot, run_receiver};
use yq_core::panel::{Action, Effect, PanelNumbers, PanelState, format_panel};
use yq_core::pin::{PinCheck, PinStore};
use yq_core::platform::PlatformError;
use yq_core::protocol::{
    Capabilities, Codec, ControlMessage, DisplayEntry, FEATURE_AUDIO, FEATURE_FILE_TRANSFER,
    FEATURE_MULTI_DISPLAY, InputEvent, InputKind, PeerFeatures, our_features, permission,
};
use yq_core::settings::{SettingsFile, SettingsStore};
use yq_core::ticket::Ticket;
use yq_core::transport::RelayOpt;
use yq_core::transport::controller::ControllerSession;
use yq_core::transport::controller::{
    ConnectError, PasswordInput, connect_controller_addr, connect_controller_report,
    supervise_sessions,
};
use yq_core::transport::endpoint::{EndpointConfig, NodeEndpoint, build_endpoint};
use yq_core::transport::pin_alert::{PinAnswer, connect_trusting_new_key};
use yq_core::transport::{ConnectionInfo, InputSender, PathKind};

use crate::sound::run_sound;
use crate::stream_input::{Capture, InputSink};
use crate::supervise::{CurrentSession, LiveSink, SupervisedFlow};

use yq_platform_windows::clipboard::WinClipboard;
use yq_platform_windows::decoder::MfDecoder;
use yq_platform_windows::gpu::{Gpu, pick_render_gpu};
use yq_platform_windows::media::{
    can_reuse_prebuilt, controller_decoder_on, controller_decoder_prebuilt,
};
use yq_platform_windows::present::{SlintPresenter, VideoBridge};
use yq_platform_windows::slint_ui::{UiGlobals, UiHandle, VideoView, request_redraw_now};

use crate::controlled::{UiHost, with_ui_teardown};
use crate::settings_ui::DirectoryHandle;
use crate::ui::{CenterItem, CenterLeaf, StreamWindow, StreamWindowHandle};
use crate::{AppError, ControllerOpts};

/// 声音行的三个叶 id → 动作（stream_panel.rs 的 center-action 分发转交，
#[path = "controller_center.rs"]
mod center;
#[path = "controller_ui.rs"]
mod ui;
pub(crate) use center::{
    CenterAction, DisplayWatches, SoundLeaf, SoundWatches, center_action, clear_display_controls,
    clear_sound_controls, dispatch_display_action, dispatch_sound_action, format_elapsed,
    install_display_controls, install_sound_controls, security_note, signal_for,
};
pub use center::{DisplayRowState, SoundRowState, center_items, shortcut_items, sound_row};
use ui::build_ui;
pub(crate) use ui::{
    bind_stream_window_close, first_frame_ms, open_stream_window, panel_numbers,
    refresh_center_rows,
};

/// 等界面线程起好、等句柄交回的上界（与被控端一致）。
const UI_START_TIMEOUT: Duration = Duration::from_secs(15);
const UI_HANDOFF_TIMEOUT: Duration = Duration::from_secs(3);
/// 收尾等待的上界（界面线程、接收管线）。
pub(crate) const TEARDOWN_BOUND: Duration = Duration::from_secs(3);
/// 连接失败后窗口停留的时间，让用户读完状态。
const ERROR_WINDOW_STAY: Duration = Duration::from_secs(3);
/// 浮层刷新间隔。
pub(crate) const STATS_INTERVAL: Duration = Duration::from_millis(200);

/// 解码器预建线程的句柄（`run` 在起界面线程之前启动；`controller_flow` 的
/// 产品管线在握手后按 [`can_reuse_prebuilt`] 复用或现建；连接失败等未消费
/// 的路径就地丢弃——分离线程自己销毁产物）。握着它去等的那条阻塞任务可能
/// 比会话活得久，所以运行时收尾用 `Runtime::shutdown_timeout`（见 `run`，
/// 上限 [`crate::RUNTIME_SHUTDOWN_BOUND`]）：任何退出都不无限期等预建线程。
pub type PrebuiltDecoderHandle = std::thread::JoinHandle<Result<MfDecoder, PlatformError>>;

/// 起解码器预建线程（`spawn_controller_ui` 与主窗口的连接分发在起界面
/// 之前调）。
pub(crate) fn spawn_prebuild(gpu: &Gpu) -> Result<PrebuiltDecoderHandle, AppError> {
    let gpu = gpu.clone();
    std::thread::Builder::new()
        .name("decoder-prebuild".to_string())
        .spawn(move || controller_decoder_prebuilt(&gpu))
        .map_err(|e| AppError::Startup(format!("解码器预建线程：{e}")))
}

/// 界面收尾句柄：退出事件循环前先把窗口藏起来（与基准的
/// `BenchWindowHandle` 同一收尾）。窗口带着在制的交换链内容被销毁会让
/// Slint 上下文（含 wgpu 设备/队列）在线程本地析构里的销毁在显卡被对端
/// 占用时拖到秒级（测得 ≥3 s，窗口先藏则 ~0.1 s）；先藏窗口就是让销毁
/// 发生在合成器不再引用它之后。闭包在事件循环线程上跑（`shutdown` 由
/// [`UiThread`] 的定时器在那条线程上调），持有 `slint::Weak`（`Send`）。
struct HideStreamWindowOnShutdown {
    hide: std::sync::Arc<dyn Fn() + Send + Sync>,
}

impl UiHandle for HideStreamWindowOnShutdown {
    fn shutdown(&self) {
        (self.hide)();
    }
}

/// 界面线程交回所有者的东西：窗口句柄、Slint 渲染所用的 wgpu 设备/队列
/// （presenter 必须建在同一个设备上）、以及必须在界面线程上创建的 [`VideoView`]。
/// 字段公开（Task 10 的 Produces 形状）：无头测试就地构造 [`ControllerUi`]。
pub struct UiHandoff {
    pub window: StreamWindowHandle,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub view: Box<dyn VideoBridge>,
}

/// 什么都不做的 [`VideoBridge`]（无头 handoff 用；注入的假管线不读它）。
struct DeadBridge;

impl VideoBridge for DeadBridge {
    fn submit_frame(&self, _texture: wgpu::Texture, _on_rendered: Box<dyn FnOnce(u64) + Send>) {}
    fn set_stats(&self, _text: String) {}
}

impl UiHandoff {
    /// 无头构造（Task 10 的注入点，外部测试用；产品路径走 `build_ui`）：
    /// wgpu 设备按现有适配器申请一次——只建设备，注入的假管线不读它、
    /// 永不渲染；view 是空实现。
    #[doc(hidden)]
    pub fn headless(window: StreamWindowHandle) -> Result<Self, PlatformError> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::None,
            compatible_surface: None,
            force_fallback_adapter: false,
            ..Default::default()
        }))
        .map_err(|e| PlatformError::Other(format!("无头 wgpu 适配器：{e}")))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("yqdesk headless handoff"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            experimental_features: wgpu::ExperimentalFeatures::default(),
            memory_hints: wgpu::MemoryHints::default(),
            trace: wgpu::Trace::Off,
        }))
        .map_err(|e| PlatformError::Other(format!("无头 wgpu 设备：{e}")))?;
        Ok(Self {
            window,
            device,
            queue,
            view: Box::new(DeadBridge),
        })
    }
}

/// 主控端的中继模式跟着票据走：票据带中继地址就从默认（公共中继）端点拨号；
/// 不带就从禁用中继的端点拨号——被控端 `--relay disabled` 时主控端不触网。
pub fn relay_mode_for(ticket: &Ticket) -> RelayOpt {
    relay_mode_for_addr(&ticket.addr)
}

// Directory replies with only direct addresses must not wait for a public
// relay to come online before trying a reachable local endpoint.
fn relay_mode_for_addr(addr: &iroh::EndpointAddr) -> RelayOpt {
    if addr.relay_urls().next().is_some() {
        RelayOpt::Default
    } else {
        RelayOpt::Disabled
    }
}

/// 连接目标（Task 10）：`ControllerOpts` 的目标从单一票据文本换成这个枚举
/// （`classify_target` 的结果）。`Directory` 携带的注册码非空时随
/// `PasswordInput` 走（被控端挑战时作答）。`Lan` 同理带伙伴验证码（Task
/// 12）：局域网对端走与其他对端同一架验证阶梯，挑战要能应答就得把验证
/// 码带到 `connect_controller_addr`。`Lan` 还带着分发半边解析好的设备
/// （裁决 R-2A-20：浏览的命中随目标交给流程，流程不再浏览——一场连接
/// 至多一个 2 s 的浏览窗口，在分发半边；未命中的输入在那里就地收到提示，
/// 起不了流程）。
///
/// `Debug` 手写（评审 N-T10-1）：`Ticket(..)` 与 `code` 带着票据文本和伙
/// 伴验证码的明文——机密不进任何日志或断言消息，与 `PasswordInput` 的手
/// 写 Debug 同一纪律。`PartialEq` 供 cli.rs 的断言用（`LanDevice` 只有
/// `PartialEq` 没有 `Eq`，这个枚举也就到 PartialEq 为止）。
#[derive(Clone, PartialEq)]
pub enum ConnectTarget {
    Ticket(String),
    Directory {
        short_id: String,
        code: Option<String>,
    },
    Lan {
        device: discovery::LanDevice,
        code: Option<String>,
    },
}

impl std::fmt::Debug for ConnectTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ticket(_) => f.write_str("Ticket(<redacted>)"),
            Self::Directory { short_id, .. } => {
                write!(f, "Directory {{ short_id: {short_id}, code: <redacted> }}")
            }
            // id_b64 与地址是公开材料（公告在 mDNS 里的就是它们）。
            Self::Lan { device, .. } => write!(
                f,
                "Lan {{ device: {}@{}, code: <redacted> }}",
                device.id_b64, device.addr
            ),
        }
    }
}

/// `connect()`/`enter-desktop` 输入的分发结果（Task 10）：`YQ1.` 前缀走
/// 票据、恰好 9 位数字走目录、带点的地址或 IPv6 字面量当局域网（Task 12
/// 接手；裁决 R-2A-21），其余不认。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Ticket,
    ShortId,
    LanAddress,
    Invalid,
}

/// connect() 的分发（Task 10）：`partner-id` 以 "YQ1." 开头 → 既有票据
/// 路径；9 位数字 → 目录 lookup + `connect_controller_addr`；带点的地址
/// 或 IPv6 字面量（裸写、方括号、方括号带端口——裁决 R-2A-21，判定与核
/// 心的 [`discovery::is_ipv6_literal`] 共用，两边规则不会漂移）→ 局域网
/// （Task 12 接手，之前 assist-hint 提示未找到局域网设备）；其余（裸主
/// 机名等）→ 不认。前后空白先去掉（用户粘贴的常见形态）。
pub fn classify_target(partner_id: &str) -> TargetKind {
    let trimmed = partner_id.trim();
    if trimmed.starts_with("YQ1.") {
        TargetKind::Ticket
    } else if trimmed.len() == 9 && trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        TargetKind::ShortId
    } else if !trimmed.is_empty() && (trimmed.contains('.') || discovery::is_ipv6_literal(trimmed))
    {
        // IPv4、带域后缀的主机名，或 IPv6 字面量（R-2A-21）：当局域网
        // 地址交给 Task 12。
        TargetKind::LanAddress
    } else {
        TargetKind::Invalid
    }
}

/// 局域网浏览的窗口期（Task 12 的 brief：`browse(Duration::from_secs(2))`）。
pub const LAN_BROWSE_WINDOW: Duration = Duration::from_secs(2);

/// 输入没有命中浏览缓存时 assist-hint 的文案（brief 的「未找到局域网设备」）。
pub const LAN_NOT_FOUND_HINT: &str = "未找到局域网设备";

/// 主流程的依赖（Task 10）：节点密钥、设置、目录句柄（没配置服务器 =
/// `None`，裁决 R-2A-2）、pin 库。pin 标签按目标算（票据 = 被控端公钥的
/// JSON；地址路径 = 对端节点 id 的 `to_string()`，见下面 label 的注释）。
/// pin 库在 `Arc` 里：守护路径的
/// connect 闭包要跨多次拨号持有它（Task 13）。
pub struct ControllerDeps {
    pub node_key: yq_core::transport::keys::NodeKey,
    pub pins: Option<Arc<PinStore>>,
    pub directory: Option<DirectoryHandle>,
    pub settings: SettingsFile,
}

impl ControllerDeps {
    /// 从数据目录装配（`controller` 子命令与主窗口路径共用）：节点密钥、
    /// pin 库（`no_pin` 时完全不碰）、设置与目录句柄。
    pub fn from_data_dir(no_pin: bool) -> Result<Self, AppError> {
        let node_key = crate::controlled::load_node_key()?;
        let dir =
            crate::paths::data_dir().map_err(|e| AppError::Startup(format!("数据目录：{e}")))?;
        let pins = if no_pin {
            None
        } else {
            Some(Arc::new(
                PinStore::open(&dir).map_err(|e| AppError::Connect(ConnectError::Pin(e)))?,
            ))
        };
        let settings_store = SettingsStore::open(&dir)
            .and_then(|store| store.load())
            .map_err(|e| AppError::Startup(format!("设置存储：{e}")))?;
        let directory = DirectoryHandle::from_settings(&settings_store, node_key.key.clone());
        Ok(Self {
            node_key,
            pins,
            directory,
            settings: settings_store,
        })
    }
}

/// 「起界面」与「跑会话」拆分后的界面半边（Task 10，裁决 R-2A-8）：
/// `controller` 子命令自起（[`spawn_controller_ui`]）；主窗口路径在已运行
/// 的界面线程上就地构造（字段公开就是给这一路用的）。
pub struct ControllerUi {
    /// UI 线程 + 事件循环（子命令自起；主窗口用已运行的——`controller_flow`
    /// 只读它的 `gone`，从不收它）。
    pub host: UiHost,
    pub window: StreamWindowHandle,
    pub handoff: UiHandoff,
    pub gpu: Gpu,
    pub answers: tokio::sync::mpsc::UnboundedReceiver<PinAnswer>,
    pub disconnect_tx: tokio::sync::mpsc::UnboundedSender<()>,
    pub disconnect_rx: tokio::sync::mpsc::UnboundedReceiver<()>,
    pub disconnecting: Arc<AtomicBool>,
}

/// 子命令路径（Task 10）：起解码器预建线程 → 在新 UI 线程上建串流窗口与
/// pin 告警按钮 → 交回句柄。
pub fn spawn_controller_ui(gpu: &Gpu) -> Result<(ControllerUi, PrebuiltDecoderHandle), AppError> {
    let decoder_build = spawn_prebuild(gpu)?;
    let (answer_tx, answers) = tokio::sync::mpsc::unbounded_channel::<PinAnswer>();
    let (disconnect_tx, disconnect_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let disconnecting = Arc::new(AtomicBool::new(false));
    let (ui_tx, ui_rx) = std::sync::mpsc::channel::<UiHandoff>();
    let build_disc_tx = disconnect_tx.clone();
    let build_disconnecting = Arc::clone(&disconnecting);
    let host = UiHost::spawn(
        gpu,
        move |globals: &UiGlobals| {
            build_ui(
                globals,
                ui_tx,
                answer_tx,
                build_disc_tx,
                build_disconnecting,
            )
        },
        UI_START_TIMEOUT,
    )
    .map_err(|e| AppError::Startup(format!("界面线程：{e}")))?;
    let handoff = ui_rx
        .recv_timeout(UI_HANDOFF_TIMEOUT)
        .map_err(|_| AppError::Startup("界面线程没有交回窗口句柄".into()))?;
    Ok((
        ControllerUi {
            host,
            window: handoff.window.clone(),
            handoff,
            gpu: gpu.clone(),
            answers,
            disconnect_tx,
            disconnect_rx,
            disconnecting,
        },
        decoder_build,
    ))
}

/// 产品接收管线的构造器（Task 10）：解码器预建句柄的取用（按
/// [`can_reuse_prebuilt`] 复用或按协商结果现建）+ MF 解码器 + Slint 上屏
/// 器 + [`run_receiver`]。无头测试注入自己的假管线（假解码 + 假上屏器），
/// 不走这里。
/// 注入的接收管线构造器（Task 10）：产品 = MF 解码器 + SlintPresenter
/// （[`product_pipeline_factory`]）；无头测试 = 假解码 + 假上屏器（同基
/// 准的形态）。会话以 `Arc` 交给工厂：`controller_flow` 自己还要留着它等
/// 关闭、读连接信息与驱动剪贴板开关，不能把唯一句柄交出去。`FnMut`（Task
/// 13）：守护重连的每场 `Connected` 各建一条管线，同一工厂可调多次。
pub type PipelineFactory = Box<
    dyn FnMut(Arc<ControllerSession>, Gpu, UiHandoff) -> Result<BuiltPipeline, AppError> + Send,
>;

/// 一次建成的接收管线：句柄，加上换显示器重建所需的材料（计划 2C Task 9，
/// [`drive_receiver`] 在 `DisplaySwitched` 到了时用）。产品的工厂把窗口的
/// 设备、队列与共享的 bridge 交在这里；无头测试的假管线没有设备，材料给
/// `None`——没有材料的管线收到切换不重建。
pub struct BuiltPipeline {
    pub receiver: ReceiverHandle,
    pub kit: Option<RebuildKit>,
}

pub(crate) fn product_pipeline_factory(decoder_build: PrebuiltDecoderHandle) -> PipelineFactory {
    // 预建句柄是一次性的（一场连接的解码器热身）：`FnMut` 工厂的第一次
    // 调用可取用它，之后（守护重连的重建）按协商结果现建。
    let mut decoder_build = Some(decoder_build);
    Box::new(move |session, gpu, handoff| {
        let UiHandoff {
            window,
            device,
            queue,
            view,
        } = handoff;
        // 窗口的渲染 notifier 只能注册一次（VideoView 在界面线程建好交过
        // 来），bridge 存成共享的：这一次与每次换显示器重建都包一层
        // [`BridgeShare`] 交给新的 SlintPresenter。设备/队列随材料留给重建。
        let view: Arc<Mutex<Box<dyn VideoBridge>>> = Arc::new(Mutex::new(view));
        // 按协商出的编码尺寸调整窗口，建解码器和 presenter，启动接收管线。
        let welcome = session.welcome();
        let (width, height) = (welcome.width, welcome.height);
        window.set_physical_size(width as u32, height as u32);
        // 解码器：预建可用（协商出的就是 H.264）就直接取预建线程的产物；
        // join 是阻塞调用，等它的线程限时 [`UI_START_TIMEOUT`]（纯 std 的
        // 通道 + recv_timeout——工厂是同步闭包，不进 tokio 的异步等待），
        // 限时内没完成按启动失败交回。不可用（其他编解码器）或预建已用过
        // （Task 13 的重连重建）就按协商出的编解码器和尺寸现建。
        let prebuilt = decoder_build.take();
        let decoder = match prebuilt {
            // 预建可用（协商出的就是 H.264）就走 join；句柄不是 Clone，
            // 模式守卫把它吃进来。
            Some(decoder_build) if can_reuse_prebuilt(welcome.codec) => {
                let (done_tx, done_rx) = std::sync::mpsc::channel();
                std::thread::Builder::new()
                    .name("decoder-prebuild-join".to_string())
                    .spawn(move || {
                        let _ = done_tx.send(decoder_build.join());
                    })
                    .map_err(|e| AppError::Startup(format!("解码器预建等待线程：{e}")))?;
                match done_rx.recv_timeout(UI_START_TIMEOUT) {
                    Ok(Ok(Ok(decoder))) => decoder,
                    Ok(Ok(Err(e))) => return Err(AppError::Startup(format!("解码器预建：{e}"))),
                    Ok(Err(_)) => return Err(AppError::Startup("解码器预建线程 panic".into())),
                    Err(_) => {
                        return Err(AppError::Startup(format!(
                            "解码器预建没有在 {} s 内完成",
                            UI_START_TIMEOUT.as_secs()
                        )));
                    }
                }
            }
            // 不可用（其他编解码器）或预建已用过（Task 13 的重连重建）：
            // 按协商出的编解码器和尺寸现建。
            other => {
                drop(other);
                controller_decoder_on(&gpu, welcome.codec, width, height)?
            }
        };
        let presenter = SlintPresenter::new(
            &gpu,
            device.clone(),
            queue.clone(),
            width as u32,
            height as u32,
            Box::new(BridgeShare(Arc::clone(&view))),
        )
        .map_err(AppError::from)?;
        let receiver = run_receiver(
            Arc::clone(&session),
            decoder,
            presenter,
            ReceiverConfig::default(),
        )
        .map_err(|e| AppError::Startup(format!("接收管线：{e}")))?;
        Ok(BuiltPipeline {
            receiver,
            kit: Some(RebuildKit {
                gpu,
                device,
                queue,
                bridge: view,
                codec: welcome.codec,
            }),
        })
    })
}

/// 主控端入口：起界面（[`spawn_controller_ui`]）、备好依赖、建运行时、
/// 跑 [`controller_flow`]（产品管线）。界面收尾仍在这里（子命令自己的
/// 事件循环随流程退出）。
pub fn run(opts: ControllerOpts) -> Result<(), AppError> {
    let gpu = pick_render_gpu()?;
    let (ui, decoder_build) = spawn_controller_ui(&gpu)?;
    let host = ui.host.clone();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| AppError::Startup(format!("tokio 运行时：{e}")))?;
    let deps = ControllerDeps::from_data_dir(opts.no_pin)?;
    let pipeline = product_pipeline_factory(decoder_build);
    // 每条退出路径都以“请求界面退出并限时确认”收尾（with_ui_teardown）。
    let outcome = runtime.block_on(with_ui_teardown(
        &host,
        TEARDOWN_BOUND,
        controller_flow(ui, opts, deps, pipeline),
    ));
    // 运行时收尾不无限期等后台阻塞任务：握着解码器预建线程句柄的那条
    // （限时放弃后仍在跑）可能比会话活得久，进程的退出不能被它拖住。
    runtime.shutdown_timeout(crate::RUNTIME_SHUTDOWN_BOUND);
    outcome
}

/// 等对端的特性宣告记到账（最多 5 s，20 ms 一轮——被控端接线 Task 11 的
/// 同一形状）：握手把 Features 放上了线，读任务异步记账，接上就读会竞出
/// 空。宣告一到（任何位都算）就返回快照；超时把空快照交回去（老构建，
/// 文件叶子灰着）。
async fn wait_peer_features(session: &Arc<ControllerSession>) -> PeerFeatures {
    const FEATURES_WAIT: Duration = Duration::from_secs(5);
    const FEATURES_POLL: Duration = Duration::from_millis(20);
    let deadline = std::time::Instant::now() + FEATURES_WAIT;
    loop {
        let peer = session.peer_features();
        if !peer.is_empty() || std::time::Instant::now() >= deadline {
            return peer;
        }
        tokio::time::sleep(FEATURES_POLL).await;
    }
}

/// 单场会话的功能接线集合（子命令路径与主进程守护路径共用）：
/// 声音控制中心 + `run_sound`、多显示器控制中心 + `run_display`、
/// 文件传输控制中心条目（含 `opts.files` 自动打开）以及剪贴板三件套。
/// 在 `Down` 或会话结束时调用 [`SessionFeatures::teardown`] 统一干净卸载。
pub(crate) struct SessionFeatures {
    window: StreamWindowHandle,
    features_task: tokio::task::JoinHandle<()>,
    clipboard_tasks: Vec<tokio::task::JoinHandle<()>>,
    sound_shutdown_tx: watch::Sender<bool>,
    sound_task: tokio::task::JoinHandle<()>,
    display_shutdown_tx: watch::Sender<bool>,
    display_task: tokio::task::JoinHandle<()>,
    pub(crate) latency_swap_tx:
        tokio::sync::mpsc::UnboundedSender<watch::Receiver<ReceiverSnapshot>>,
    pub(crate) switch_rx: tokio::sync::mpsc::UnboundedReceiver<(u8, u16, u16)>,
}

impl SessionFeatures {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn start(
        session: Arc<ControllerSession>,
        window: StreamWindowHandle,
        control: bool,
        video_snapshot: watch::Receiver<ReceiverSnapshot>,
        initial_display: u8,
        display_control: tokio::sync::broadcast::Receiver<ControlMessage>,
        clipboard_rx: watch::Receiver<bool>,
        initial_clipboard_on: bool,
        auto_open_files: bool,
    ) -> Self {
        let initial_features = session.peer_features();
        let (peer_audio_tx, peer_audio_rx) = watch::channel(initial_features.has(FEATURE_AUDIO));
        let (sound_on_tx, sound_on_rx) = watch::channel(false);
        let (muted_tx, muted_rx) = watch::channel(false);
        let (restore_tx, restore_rx) = watch::channel(true);
        let (sound_action_tx, sound_action_rx) =
            tokio::sync::mpsc::unbounded_channel::<SoundLeaf>();
        install_sound_controls(
            SoundWatches {
                sound_on: sound_on_rx,
                speaker_muted: muted_rx,
                restore_on_end: restore_rx,
                peer_audio: peer_audio_rx,
                control,
            },
            sound_action_tx,
        );
        let (display_row_tx, display_row_rx) = watch::channel(DisplayRowState {
            displays: Vec::new(),
            current: initial_display,
            peer_multi_display: initial_features.has(FEATURE_MULTI_DISPLAY),
        });
        let (display_action_tx, display_action_rx) = tokio::sync::mpsc::unbounded_channel::<u8>();
        install_display_controls(
            DisplayWatches {
                row: display_row_rx,
            },
            display_action_tx,
        );
        refresh_center_rows(&window);

        let features_task = {
            let file_session = Arc::clone(&session);
            let file_window = window.clone();
            let entry_window = window.clone();
            let file_runtime = tokio::runtime::Handle::current();
            let display_row_for_features = display_row_tx.clone();
            tokio::spawn(async move {
                let peer = wait_peer_features(&file_session).await;
                let _ = peer_audio_tx.send(peer.has(FEATURE_AUDIO));
                if peer.has(FEATURE_MULTI_DISPLAY) {
                    display_row_for_features.send_modify(|row| {
                        row.peer_multi_display = true;
                    });
                }
                let available = control && peer.has(FEATURE_FILE_TRANSFER);
                if !available {
                    tracing::debug!("对端没有宣告文件传输或本端只读，控制中心的叶子保持灰");
                }
                file_window.with_component(move |ui| {
                    if available {
                        crate::file_transfer::install_center_entry(
                            Arc::clone(&file_session),
                            peer,
                            file_runtime,
                            entry_window,
                        );
                    }
                    crate::stream_panel::refresh_center(ui);
                    if available && auto_open_files {
                        crate::file_transfer::open_from_center();
                    }
                });
            })
        };

        let mut clipboard_tasks = Vec::new();
        if control {
            let (outgoing_tx, outgoing_rx) = tokio::sync::mpsc::channel(16);
            let (incoming_tx, incoming_rx) = tokio::sync::mpsc::channel(16);
            clipboard_tasks.push(tokio::spawn(yq_core::clipboard::run_clipboard_sync(
                Box::new(WinClipboard::new()),
                outgoing_tx,
                incoming_rx,
                clipboard_rx,
            )));
            clipboard_tasks.push(tokio::spawn(yq_core::clipboard::send_controller_clipboard(
                outgoing_rx,
                Arc::clone(&session),
            )));
            clipboard_tasks.push(tokio::spawn(
                yq_core::clipboard::receive_controller_clipboard(Arc::clone(&session), incoming_tx),
            ));
            if let Err(error) = session.set_clipboard_sync(initial_clipboard_on).await {
                tracing::warn!(error = %error, "无法告诉被控端同步剪贴板状态");
            }
        }

        let (sound_shutdown_tx, sound_shutdown_rx) = watch::channel(false);
        let (latency_swap_tx, latency_swap_rx) =
            tokio::sync::mpsc::unbounded_channel::<watch::Receiver<ReceiverSnapshot>>();
        let sound_task = tokio::spawn(run_sound(
            Arc::clone(&session),
            window.clone(),
            video_snapshot,
            latency_swap_rx,
            sound_on_tx,
            muted_tx,
            restore_tx,
            sound_action_rx,
            sound_shutdown_rx,
        ));

        let (display_shutdown_tx, display_shutdown_rx) = watch::channel(false);
        let (switch_tx, switch_rx) = tokio::sync::mpsc::unbounded_channel::<(u8, u16, u16)>();
        let display_task = tokio::spawn(run_display(
            Arc::clone(&session),
            window.clone(),
            display_row_tx,
            display_action_rx,
            switch_tx,
            initial_display,
            display_control,
            display_shutdown_rx,
        ));

        Self {
            window,
            features_task,
            clipboard_tasks,
            sound_shutdown_tx,
            sound_task,
            display_shutdown_tx,
            display_task,
            latency_swap_tx,
            switch_rx,
        }
    }

    pub(crate) async fn teardown(mut self) {
        self.features_task.abort();
        for task in self.clipboard_tasks {
            task.abort();
        }
        self.window.with_component(|ui| {
            crate::file_transfer::teardown_center_entry();
            crate::stream_panel::refresh_center(ui);
        });
        let _ = self.sound_shutdown_tx.send(true);
        match tokio::time::timeout(TEARDOWN_BOUND, &mut self.sound_task).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!(error = %error, "声音接线任务 panic"),
            Err(_) => {
                self.sound_task.abort();
                tracing::warn!("声音接线没有在 {} s 内停下", TEARDOWN_BOUND.as_secs());
            }
        }
        clear_sound_controls();
        let _ = self.display_shutdown_tx.send(true);
        match tokio::time::timeout(TEARDOWN_BOUND, &mut self.display_task).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!(error = %error, "显示屏接线任务 panic"),
            Err(_) => {
                self.display_task.abort();
                tracing::warn!("显示屏接线没有在 {} s 内停下", TEARDOWN_BOUND.as_secs());
            }
        }
        clear_display_controls();
        refresh_center_rows(&self.window);
    }
}

/// 主流程（Task 10 的「跑会话」半边，裁决 R-2A-8）：按目标建端点 → 连接
/// → 注入的接收管线 → 等离开条件。不建运行时、不开事件循环、不做界面
/// 收尾：调用方带着自己的运行时与已存在的窗口来（子命令用
/// [`with_ui_teardown`] 包住它；主窗口路径直接 spawn，串流窗口由这里在
/// 收场时隐藏）。
pub async fn controller_flow(
    ui: ControllerUi,
    opts: ControllerOpts,
    deps: ControllerDeps,
    pipeline: PipelineFactory,
) -> Result<(), AppError> {
    controller_flow_with_connected(ui, opts, deps, pipeline, None).await
}

pub(crate) async fn controller_flow_with_connected(
    ui: ControllerUi,
    opts: ControllerOpts,
    deps: ControllerDeps,
    mut pipeline: PipelineFactory,
    mut on_connected: Option<Box<dyn FnMut() + Send>>,
) -> Result<(), AppError> {
    let ControllerUi {
        host,
        window,
        handoff,
        gpu,
        mut answers,
        disconnect_tx,
        mut disconnect_rx,
        disconnecting,
    } = ui;
    // 即便调用方（无头测试）跳过 open_stream_window 直接建窗，也在进入拨号
    // 之前绑定好 ✕ / HUD「断开」/ Alt+F4，保证连上之前就能立即取消。
    bind_stream_window_close(&window, disconnect_tx.clone(), Arc::clone(&disconnecting));
    let mut gone = host.gone();

    // 1. 目标解析（支持在解析/查询目录期间被用户关闭窗口立即取消）。
    let (relay, dial) = match &opts.target {
        ConnectTarget::Ticket(text) => {
            let ticket = Ticket::decode_from_string(text.trim())
                .map_err(|e| AppError::Connect(ConnectError::Ticket(e)))?;
            (relay_mode_for(&ticket), Dial::Ticket(ticket))
        }
        ConnectTarget::Directory { short_id, code } => {
            let handle = deps.directory.as_ref().ok_or_else(|| {
                window.set_status("还没有配置服务器".into());
                AppError::Startup("按设备 ID 连接需要服务器地址：设置 › 网络".into())
            })?;
            let lookup = tokio::select! {
                biased;
                _ = disconnect_rx.recv() => {
                    hide_stream_window(&window);
                    return Ok(());
                }
                _ = gone.changed() => {
                    hide_stream_window(&window);
                    return Ok(());
                }
                reply = handle.dir.lookup(&handle.secret, short_id) => reply,
            };
            let reply = lookup.map_err(|error| {
                window.set_status("未找到设备".into());
                AppError::Startup(format!("目录查询失败：{error}"))
            })?;
            if !reply.online {
                window.set_status("对方不在线".into());
                return Err(AppError::Startup("对方不在线".into()));
            }
            let Some(addr) = reply.endpoint_addr else {
                window.set_status("对方不在线".into());
                return Err(AppError::Startup("对方没有可连接的地址".into()));
            };
            let password = code.clone().filter(|code| !code.trim().is_empty());
            (relay_mode_for_addr(&addr), Dial::Addr(addr, password))
        }
        ConnectTarget::Lan { device, code } => lan_dial(device, code.as_deref())?,
    };
    let label = match &dial {
        Dial::Ticket(ticket) => serde_json::to_string(&ticket.addr.id)
            .map_err(|e| AppError::Startup(format!("序列化节点公钥：{e}")))?,
        Dial::Addr(addr, _) => addr.id.to_string(),
    };
    let pins = deps.pins.as_deref().map(|store| (store, label.as_str()));

    let node_key = deps.node_key;
    if node_key.replaced_unreadable {
        tracing::warn!("节点密钥读不出来，已换成新的：这台机器的身份变了");
    }
    let endpoint_cfg = EndpointConfig {
        relay,
        bind: None,
        accept: false,
        secret_key: Some(node_key.key),
        cc: Default::default(),
    };
    let node = tokio::select! {
        biased;
        _ = disconnect_rx.recv() => {
            hide_stream_window(&window);
            return Ok(());
        }
        _ = gone.changed() => {
            hide_stream_window(&window);
            return Ok(());
        }
        built = build_endpoint(&endpoint_cfg) => {
            built.map_err(|e| AppError::Startup(format!("建立端点：{e}")))?
        }
    };

    // 3. t0 紧贴连接——FIRST_FRAME 的起点与基准的 first_frame_ms 一致。
    let t0 = monotonic_ns();
    let capabilities = Capabilities {
        codecs: vec![Codec::H264.as_u8()],
        max_width: 3840,
        max_height: 2160,
    };
    let authorizing = |window: &StreamWindowHandle| {
        let window = window.clone();
        move || window.set_status("对方正在确认授权…".into())
    };
    // 4a. 主进程路径（R-2A-8）的会话守护（Task 13）。
    if opts.in_process {
        let answers = Arc::new(Mutex::new(Some(answers)));
        let connect = {
            let (node, dial, caps, window, permission, pins_arc, label) = (
                node.clone(),
                dial.clone(),
                capabilities.clone(),
                window.clone(),
                opts.permission,
                deps.pins.clone(),
                label.clone(),
            );
            move || {
                let (node, dial, caps, window, permission, pins_arc, label, answers) = (
                    node.clone(),
                    dial.clone(),
                    caps.clone(),
                    window.clone(),
                    permission,
                    pins_arc.clone(),
                    label.clone(),
                    Arc::clone(&answers),
                );
                Box::pin(async move {
                    let pins = pins_arc.as_deref().map(|store| (store, label.as_str()));
                    let (spare_tx, spare_rx) = tokio::sync::mpsc::unbounded_channel();
                    let mut rx = {
                        let mut guard = answers.lock().unwrap_or_else(PoisonError::into_inner);
                        guard.take().unwrap_or(spare_rx)
                    };
                    drop(spare_tx);
                    let outcome = connect_trusting_new_key(
                        || dial_once(&node, &dial, &caps, permission, pins, authorizing(&window)),
                        pins,
                        &mut rx,
                        {
                            let window = window.clone();
                            move |text| window.set_pin_alert_text(text)
                        },
                    )
                    .await;
                    answers
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .replace(rx);
                    outcome
                })
                    as Pin<Box<dyn Future<Output = Result<ControllerSession, ConnectError>> + Send>>
            }
        };
        let (events_tx, events_rx) = tokio::sync::mpsc::channel(8);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        supervise_sessions(connect, events_tx, shutdown_rx);
        return crate::supervise::run_supervised(SupervisedFlow {
            opts,
            window,
            gpu,
            handoff,
            pipeline,
            events: events_rx,
            shutdown: shutdown_tx,
            gone,
            disconnect: disconnect_rx,
            disconnecting,
            live_input: LiveSink::empty(),
            current: CurrentSession::empty(),
            node,
            pins: deps.pins.clone(),
            label,
            t0,
            on_connected,
        })
        .await;
    }
    // 4b. 子命令路径（不守护）：同样支持连上之前按 ✕ / Alt+F4 立即取消。
    let outcome = tokio::select! {
        biased;
        _ = disconnect_rx.recv() => {
            window.set_pin_alert_text(Default::default());
            let _ = tokio::time::timeout(TEARDOWN_BOUND, node.endpoint.close()).await;
            hide_stream_window(&window);
            return Ok(());
        }
        _ = gone.changed() => {
            window.set_pin_alert_text(Default::default());
            let _ = tokio::time::timeout(TEARDOWN_BOUND, node.endpoint.close()).await;
            hide_stream_window(&window);
            return Ok(());
        }
        outcome = connect_trusting_new_key(
            || {
                dial_once(
                    &node,
                    &dial,
                    &capabilities,
                    opts.permission,
                    pins,
                    authorizing(&window),
                )
            },
            pins,
            &mut answers,
            {
                let window = window.clone();
                move |text| window.set_pin_alert_text(text)
            },
        ) => outcome,
    };
    window.set_pin_alert_text(Default::default());
    let session = match outcome {
        Ok(session) => session,
        Err(error) => {
            window.set_status(error.to_string());
            tracing::warn!(error = %error, "连接被控端失败");
            tokio::time::sleep(ERROR_WINDOW_STAY).await;
            hide_stream_window(&window);
            return Err(AppError::Connect(error));
        }
    };
    if let Some(cb) = on_connected.as_mut() {
        cb();
    }
    let session = Arc::new(session);
    let control = session.permission() == permission::CONTROL;
    if !control {
        tracing::info!("只读会话：被控端只允许观看");
    }

    // 控制广播的订阅越早越好：确保不漏握手后立即发来的 DisplayList。
    let display_control = session.subscribe_control();

    println!("CONNECTED");
    let _ = std::io::stdout().flush();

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

    let welcome = session.welcome();
    let BuiltPipeline { receiver, kit } = pipeline(Arc::clone(&session), gpu, handoff)?;
    window.set_connected(true);
    window.set_peer_label(crate::controlled::short_id(&session.remote_id()));
    window.set_status(if control {
        "已连接，等待第一帧…".into()
    } else {
        "已连接（只读），等待第一帧…".into()
    });

    let (clipboard_tx, clipboard_rx) = tokio::sync::watch::channel(control);
    let runtime = tokio::runtime::Handle::current();
    let sink = input
        .clone()
        .map(|input| Arc::new(input) as Arc<dyn InputSink>);
    let ui_session = Arc::clone(&session);
    let ui_clipboard_tx = clipboard_tx.clone();
    let security_peer = session.remote_id();
    let security_trusted = crate::paths::data_dir()
        .ok()
        .and_then(|dir| yq_core::settings::TrustedDevices::open(&dir).ok())
        .and_then(|trusted| trusted.permission_of(&security_peer).ok())
        .flatten()
        .is_some();
    let security_note_text = security_note(deps.pins.as_deref(), &label, &security_peer);
    window.with_component(move |ui| {
        ui.set_input_enabled(control);
        ui.set_read_only(!control);
        let capture = sink.map(|sink| Rc::new(RefCell::new(Capture::new(sink))));
        if let Some(capture) = &capture {
            crate::stream_input::attach(ui, Rc::clone(capture));
        }
        let weak = ui.as_weak();
        let remote = ui_session.clone();
        crate::stream_panel::attach_panel(
            ui,
            Rc::new(RefCell::new(PanelState {
                control,
                clipboard_on: control,
                ..PanelState::default()
            })),
            Rc::new(move |on: bool| {
                if let Some(ui) = weak.upgrade() {
                    ui.window().set_fullscreen(on);
                }
            }),
            capture.clone(),
            Rc::new(RefCell::new(move |effect: Effect| match effect {
                Effect::Fullscreen(_) | Effect::SendText(_) => {}
                Effect::ClipboardSync(on) => {
                    if control {
                        let _ = ui_clipboard_tx.send(on);
                        let remote = remote.clone();
                        runtime.spawn(async move {
                            if let Err(error) = remote.set_clipboard_sync(on).await {
                                tracing::warn!(error = %error, "剪贴板开关没有送到被控端");
                            }
                        });
                    }
                }
            })),
        );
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
    });

    let mut features = SessionFeatures::start(
        Arc::clone(&session),
        window.clone(),
        control,
        receiver.snapshot.clone(),
        welcome.display.display_id,
        display_control,
        clipboard_rx,
        control,
        opts.files,
    )
    .await;

    let mut wiring = Control {
        input,
        disconnect: disconnect_rx,
        disconnecting,
    };
    let end = drive_receiver(
        &session,
        receiver,
        &window,
        &mut gone,
        &mut wiring,
        kit,
        &mut features.switch_rx,
        &features.latency_swap_tx,
        t0,
        opts.exit_after_first_frame,
    )
    .await;
    features.teardown().await;

    if tokio::time::timeout(TEARDOWN_BOUND, node.endpoint.close())
        .await
        .is_err()
    {
        tracing::warn!("端点没有在 {} s 内关闭", TEARDOWN_BOUND.as_secs());
    }
    match end {
        ReceiverEnd::FirstFrame(past_ms) => {
            println!("FIRST_FRAME {past_ms:.3}");
            let _ = std::io::stdout().flush();
            Ok(())
        }
        ReceiverEnd::UiGone => Ok(()),
        ReceiverEnd::Disconnected => Ok(()),
        ReceiverEnd::ConnectionEnded => Ok(()),
        ReceiverEnd::Failed(reason) => Err(AppError::Stream(reason)),
    }
}

/// LAN 目标的拨号决策（裁决 R-2A-20 的可测芯）：目标带着分发半边解析好
/// 的设备（浏览的命中），拨号地址就从它组装——LAN 连接的流程半边没有浏
/// 览可调，一场连接至多一个 2 s 的浏览窗口，在分发半边；未命中的输入在
/// 那里就地收到「未找到局域网设备」，起不了流程。中继关着（目标在本地
/// 网段：直连不成就是不成，不悄悄绕公共中继）；验证码非空才随行（拨号
/// 时才包进 `PasswordInput`）。
fn lan_dial(
    device: &discovery::LanDevice,
    code: Option<&str>,
) -> Result<(RelayOpt, Dial), AppError> {
    let dial_addr = discovery::lan_endpoint_addr(device)
        .map_err(|error| AppError::Startup(format!("局域网地址没有组装出来：{error}")))?;
    let password = code
        .filter(|code| !code.trim().is_empty())
        .map(str::to_owned);
    Ok((RelayOpt::Disabled, Dial::Addr(dial_addr, password)))
}

/// 拨号目标（内部）：票据（`connect_controller_report`）或目录地址
/// （`connect_controller_addr`）。验证码以明文字符串随行（克隆要用——
/// connect_trusting_new_key 的“信任并连接”会再拨一次），进
/// `PasswordInput` 的那一刻才开始存在为载体。
#[derive(Clone)]
enum Dial {
    Ticket(Ticket),
    Addr(iroh::EndpointAddr, Option<String>),
}

/// 一次拨号（Task 13 从两条路径的共同段里提出来的那一臂）：票据走
/// [`connect_controller_report`]，地址走 [`connect_controller_addr`]（令牌
/// `ZERO_TOKEN`、宣布 `our_features`——与既有行为逐字相同）；pin 告警的
/// 交互由调用方包（`connect_trusting_new_key`）。目标与能力表按引用借入，
/// future 随借用活。
fn dial_once<'a>(
    node: &'a NodeEndpoint,
    dial: &'a Dial,
    caps: &'a Capabilities,
    permission: u8,
    pins: Option<(&'a PinStore, &'a str)>,
    on_authorizing: impl FnOnce() + Send + 'a,
) -> Pin<Box<dyn Future<Output = Result<ControllerSession, ConnectError>> + Send + 'a>> {
    Box::pin(async move {
        match dial {
            Dial::Ticket(ticket) => {
                connect_controller_report(
                    node,
                    ticket,
                    caps.clone(),
                    permission,
                    pins,
                    on_authorizing,
                )
                .await
            }
            Dial::Addr(addr, password) => {
                let password = password
                    .as_deref()
                    .map(|code| PasswordInput::new(code.to_owned()));
                connect_controller_addr(
                    node,
                    addr,
                    caps.clone(),
                    permission,
                    pins,
                    password.as_ref(),
                    on_authorizing,
                    our_features(),
                )
                .await
            }
        }
    })
}

/// 把串流窗口藏起来（主进程路径的会话收场；跨线程派发，窗口已丢时无事
/// 可做——with_component 的既有行为）。
pub(crate) fn hide_stream_window(window: &StreamWindowHandle) {
    window.with_component(|ui| {
        if let Err(error) = ui.hide() {
            tracing::warn!(error = %error, "串流窗口藏不起来");
        }
    });
}

/// 会话的输入通道和窗口回调交给 `drive_receiver` 的东西。
struct Control {
    /// 只读会话没有。
    input: Option<InputSender>,
    /// 控制中心的“退出远控”。
    disconnect: tokio::sync::mpsc::UnboundedReceiver<()>,
    /// 断开按钮按下过的标志（按下后统计 tick 不再碰提示条）。
    disconnecting: Arc<AtomicBool>,
}

/// 接收管线的五种结束方式。
enum ReceiverEnd {
    /// 首帧已确认渲染，参数是 `(render_done_ns - t0) / 1e6`。
    FirstFrame(f64),
    /// 窗口被关（界面线程退出）。
    UiGone,
    /// 用户点了控制中心的“退出远控”。
    Disconnected,
    /// 连接结束、管线干净收场。
    ConnectionEnded,
    /// 管线自己放弃：非 0 退出（`AppError::Stream`）。
    Failed(String),
}

/// 驱动接收管线（所有者持有句柄）：统计浮层与标题条每 200 ms 刷新；等
/// “界面关闭 / 会话断开 / 管线自己停了 / 首帧 / 退出远控”里最早的一件。
/// 离开后由所有者
/// 按收尾顺序自己执行 `stop()` → 有界 `join()`；join 报 Err（或限时内没停）
/// 按管线失败以非 0 退出（`AppError::Stream`），干净收场按离开原因结束。
///
/// 统计与首帧用句柄的 watch 克隆，等待期间句柄不参与任何调用；“管线自己
/// 停了”在统计 tick 里用 [`ReceiverHandle::running`] 察觉（对端断开后的止损、
/// 或 30 连败放弃）。换显示器（2C Task 9）的 (d, w, h) 从 `switches` 到了
/// 就全重建：停旧（有界）→ 按新尺寸建解码器/[`SlintPresenter`]/
/// `run_receiver` → `set_physical_size`；重建出的新快照经
/// `latency_swap_tx` 交给声音的 video_latency 转发（评审 SF-2）。没有重建
/// 材料的管线（[`BuiltPipeline::kit`] 为 `None`，注入的假管线）收到切换不
/// 重建，旧管线继续。
// 签名是任务定的：参数表加上重建材料与切换通道后超过 clippy 的默认上限
// （与 flow 的同一处理）。
#[allow(clippy::too_many_arguments)]
async fn drive_receiver(
    session: &Arc<ControllerSession>,
    receiver: ReceiverHandle,
    window: &StreamWindowHandle,
    gone: &mut watch::Receiver<bool>,
    control: &mut Control,
    kit: Option<RebuildKit>,
    switches: &mut tokio::sync::mpsc::UnboundedReceiver<(u8, u16, u16)>,
    latency_swap_tx: &tokio::sync::mpsc::UnboundedSender<watch::Receiver<ReceiverSnapshot>>,
    t0: u64,
    exit_after_first_frame: bool,
) -> ReceiverEnd {
    let mut snapshot = receiver.snapshot.clone();
    let mut first = receiver.first_frame.clone();
    let welcome = session.welcome();
    let mut frame_w = welcome.width;
    let mut frame_h = welcome.height;
    // 句柄装在 Option 里：换显示器的重建要"停旧 → 按新尺寸重建 → 换新"，
    // teardown 消费句柄，取走才能换。
    let mut receiver = Some(receiver);
    let mut stats_ticker = tokio::time::interval(STATS_INTERVAL);
    let mut disconnect_open = true;
    let mut switch_open = true;

    enum Leaving {
        FirstFrame(f64),
        UiGone,
        UserDisconnect,
        ConnectionClosed,
        ReceiverStopped,
    }
    let leaving = loop {
        // 首帧可能在循环开始前就已确认过：watch 的 changed() 只报之后的
        // 变化，所以每轮先查一次现值。
        if exit_after_first_frame && let Some(past_ms) = first_frame_ms(&mut first, t0) {
            break Leaving::FirstFrame(past_ms);
        }
        tokio::select! {
            _ = gone.changed() => break Leaving::UiGone,
            _ = session.wait_closed() => break Leaving::ConnectionClosed,
            answer = control.disconnect.recv(), if disconnect_open => {
                match answer {
                    Some(()) => break Leaving::UserDisconnect,
                    // The window is gone and took its sender with it: stop asking.
                    None => disconnect_open = false,
                }
            }
            _ = stats_ticker.tick() => {
                let snap = snapshot.borrow_and_update().clone();
                let info = session.connection_info();
                let panel = panel_numbers(&snap, &info);
                window.set_panel_text(format_panel(&panel));
                window.set_hud_telemetry(
                    yq_core::panel::format_hud_telemetry(&panel, frame_w, frame_h),
                    matches!(info.path, PathKind::Relay),
                );
                // 标题条的两格数据与浮层同源同刻：信号档来自往返与丢包
                // （统计面板归的类），计时来自会话的 t0。浮层 200 ms 一跳，
                // 条跟着跳（brief：以面板更新的速率）。
                window.set_signal(signal_for(info.rtt_ms, info.lost_fraction).to_string());
                window.set_session_time(format_elapsed(t0, monotonic_ns()));
                // 断开按钮按下后提示条是“正在断开…”：tick 不再覆盖它。
                set_notice_unless_disconnecting(
                    window,
                    &control.disconnecting,
                    if snap.awaiting_keyframe {
                        "画面中断，等待恢复…".into()
                    } else {
                        String::new()
                    },
                );
                // 管线自己停了（对端断开后的止损、30 连败放弃），或者不在
                // （一次失败的重建之后没有新管线可等）。
                let running = receiver.as_ref().is_some_and(|handle| handle.running());
                if !running {
                    break Leaving::ReceiverStopped;
                }
            }
            // 换显示器（2C Task 9）：DisplaySwitched 的 (d, w, h) 到了就全
            // 重建——停旧接收管线（有界）→ 按新尺寸建解码器/presenter/
            // run_receiver → 窗口按新尺寸走。接收端重建后从起步态等关键帧
            // （awaiting_keyframe 的既有语义），旧管线的在途序号进不来。
            switched = switches.recv(), if switch_open => {
                match switched {
                    Some((display_id, width, height)) => {
                        let Some(kit) = kit.as_ref() else {
                            tracing::debug!("这条接收管线没有重建材料，DisplaySwitched 不重建");
                            continue;
                        };
                        tracing::info!(display = display_id, width, height, "按 DisplaySwitched 重建接收管线");
                        if let Some(old) = receiver.take()
                            && let Err(reason) = teardown(old).await
                        {
                            tracing::warn!(reason = %reason, "旧接收管线没有干净停下；继续重建");
                        }
                        match rebuild_receiver(kit, session, width, height).await {
                            Ok(new) => {
                                snapshot = new.snapshot.clone();
                                first = new.first_frame.clone();
                                receiver = Some(new);
                                frame_w = width;
                                frame_h = height;
                                window.set_physical_size(width as u32, height as u32);
                                // 声音的 video_latency 转发换手到新接收端的
                                // 快照（评审 SF-2）；声音接线已收（通道关闭）
                                // 时送不进，无碍。
                                let _ = latency_swap_tx.send(snapshot.clone());
                            }
                            Err(reason) => {
                                tracing::warn!(reason = %reason, display = display_id, "接收管线重建失败");
                                set_notice_unless_disconnecting(
                                    window,
                                    &control.disconnecting,
                                    format!("切换显示器失败：{reason}"),
                                );
                            }
                        }
                    }
                    // 接线任务没了（会话在收尾）：不再等下一个切换。
                    None => switch_open = false,
                }
            }
            // watch API 等首帧，不轮询；只在冒烟模式下参与竞争。
            _ = first.changed(), if exit_after_first_frame => {
                if let Some(past_ms) = first_frame_ms(&mut first, t0) {
                    break Leaving::FirstFrame(past_ms);
                }
            }
        }
    };
    // 离开条件的时刻是收尾计时的起点（日志落标准错误，信息级）。
    tracing::info!(
        reason = match &leaving {
            Leaving::FirstFrame(_) => "first frame",
            Leaving::UiGone => "window closed",
            Leaving::UserDisconnect => "disconnect button",
            Leaving::ConnectionClosed => "connection ended",
            Leaving::ReceiverStopped => "receiver stopped",
        },
        "leave condition reached; tearing down"
    );

    // 让被控端把还按着的键和鼠标键都松开；会话随后就关了。
    if let Some(input) = &control.input {
        let _ = input.send(InputEvent {
            seq: u32::MAX,
            t_ns: monotonic_ns(),
            kind: InputKind::ReleaseAll,
        });
    }

    // 收尾顺序（brief）：`stop()` → 有界 `join()`。Err（含超时）一律按管线
    // 失败处理；干净收场按离开原因结束。管线不在（重建失败）时没有可等的，
    // 按已停处理。
    let join_result = match receiver.take() {
        Some(receiver) => teardown(receiver).await,
        None => Ok(()),
    };
    if let Err(reason) = join_result {
        return ReceiverEnd::Failed(reason);
    }
    match leaving {
        Leaving::FirstFrame(past_ms) => ReceiverEnd::FirstFrame(past_ms),
        Leaving::UiGone => ReceiverEnd::UiGone,
        Leaving::UserDisconnect => ReceiverEnd::Disconnected,
        Leaving::ConnectionClosed | Leaving::ReceiverStopped => ReceiverEnd::ConnectionEnded,
    }
}

// ===== 2C：显示屏行的会话接线 =====

/// 重建 [`SlintPresenter`] 时对窗口 [`VideoBridge`] 的委托壳：窗口的渲染
/// notifier 只能注册一次（第二次 `VideoView::new` 会 AlreadySet，且它只能
/// 在界面线程上构造），所以 bridge 建一次，每次重建包一层委托壳交给新的
/// presenter。`VideoBridge` 只要求 `Send`（presenter 从解码线程拿它够用），
/// 共享要跨线程，桥装进 `Mutex`（锁内的转发很轻——两半都只是往事件循环
/// 派发）；旧管线先停再重建，实际不会有两头并发转发。
pub(crate) struct BridgeShare(pub(crate) Arc<Mutex<Box<dyn VideoBridge>>>);

impl VideoBridge for BridgeShare {
    fn submit_frame(&self, texture: wgpu::Texture, on_rendered: Box<dyn FnOnce(u64) + Send>) {
        crate::controlled::lock_shared(&self.0).submit_frame(texture, on_rendered);
    }

    fn set_stats(&self, text: String) {
        crate::controlled::lock_shared(&self.0).set_stats(text);
    }
}

/// [`drive_receiver`] 换显示器重建接收管线所需的材料：渲染 GPU（解码器与
/// presenter 建在同一块卡上）、窗口的 wgpu 设备/队列（presenter 必须建在
/// Slint 渲染所用的那个设备上）、共享的 bridge 与协商出的编解码器。产品的
/// 工厂随 [`BuiltPipeline`] 交出来；字段只在这个模块里填。
pub struct RebuildKit {
    gpu: Gpu,
    device: wgpu::Device,
    queue: wgpu::Queue,
    bridge: Arc<Mutex<Box<dyn VideoBridge>>>,
    codec: Codec,
}

/// 按新尺寸重建接收管线：解码器与 [`SlintPresenter`]（阻塞的 D3D/MF 构建
/// 丢给 blocking 线程并限时）→ `run_receiver`。bridge 是 [`BridgeShare`]
/// 委托的窗口 bridge；接收端从起步态等关键帧，重建后的画面由新管线的
/// 第 0 帧关键帧喂活（R-2C-5）。
pub(crate) async fn rebuild_receiver(
    kit: &RebuildKit,
    session: &Arc<ControllerSession>,
    width: u16,
    height: u16,
) -> Result<ReceiverHandle, String> {
    let gpu = kit.gpu.clone();
    let device = kit.device.clone();
    let queue = kit.queue.clone();
    let bridge = Box::new(BridgeShare(Arc::clone(&kit.bridge)));
    let codec = kit.codec;
    let build = tokio::task::spawn_blocking(
        move || -> Result<(MfDecoder, SlintPresenter), PlatformError> {
            let decoder = controller_decoder_on(&gpu, codec, width, height)?;
            let presenter =
                SlintPresenter::new(&gpu, device, queue, width as u32, height as u32, bridge)?;
            Ok((decoder, presenter))
        },
    );
    let (decoder, presenter) = tokio::time::timeout(UI_START_TIMEOUT, build)
        .await
        .map_err(|_| format!("重建没有在 {} s 内完成", UI_START_TIMEOUT.as_secs()))?
        .map_err(|error| format!("重建任务失败：{error}"))?
        .map_err(|error| format!("重建解码器与呈现器失败：{error}"))?;
    run_receiver(
        Arc::clone(session),
        decoder,
        presenter,
        ReceiverConfig::default(),
    )
    .map_err(|_| "接收管线起不来（会话已结束）".to_string())
}

/// 显示屏接线的执行端：`DisplayList`/`DisplaySwitched` 更新行的读数（watch
/// 里的现值与一次重排），叶动作发 `SelectDisplay`；`DisplaySwitched` 同时把
/// (d, w, h) 交给 switch 通道——[`drive_receiver`] 在那头重建接收管线。
/// 收尾：不持有任何设备，退出循环即可。
// 签名是任务定的：参数表加上 switch 通道后超过 clippy 的默认上限（与 flow
// 的同一处理）。
#[allow(clippy::too_many_arguments)]
async fn run_display(
    session: Arc<ControllerSession>,
    window: StreamWindowHandle,
    row_tx: watch::Sender<DisplayRowState>,
    mut actions: tokio::sync::mpsc::UnboundedReceiver<u8>,
    switch_tx: tokio::sync::mpsc::UnboundedSender<(u8, u16, u16)>,
    initial_current: u8,
    mut control: tokio::sync::broadcast::Receiver<ControlMessage>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut row = DisplayRowState {
        displays: Vec::new(),
        current: initial_current,
        peer_multi_display: session.peer_features().has(FEATURE_MULTI_DISPLAY),
    };
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            action = actions.recv() => match action {
                // 界面线程没了：收尾。
                None => break,
                Some(display_id) => {
                    // 行的灰态已经拦过一道（对端没宣布或只有一台时点不开）。
                    if let Err(error) = session
                        .send_control(ControlMessage::SelectDisplay { display_id })
                        .await
                    {
                        tracing::warn!(error = %error, display_id, "SelectDisplay 没有送到被控端");
                    }
                }
            },
            message = control.recv() => match message {
                Ok(ControlMessage::DisplayList { displays }) => {
                    row.displays = displays;
                    row.peer_multi_display = session.peer_features().has(FEATURE_MULTI_DISPLAY);
                    let _ = row_tx.send(row.clone());
                    refresh_center_rows(&window);
                }
                Ok(ControlMessage::DisplaySwitched { display_id, width, height }) => {
                    row.current = display_id;
                    let _ = row_tx.send(row.clone());
                    refresh_center_rows(&window);
                    let _ = switch_tx.send((display_id, width, height));
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "控制消息落后了，显示屏行可能不是最新值");
                }
                // 会话的广播关了：会话已经在收尾的路上。
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },
        }
    }
}

/// 提示条的统计 tick 写入：断开按钮按下过（`disconnecting`）就不再写——
/// 按钮在界面线程上写了“正在断开…”，这条写从运行时线程派发过去，与按钮
/// 的写入之间没有先后保证，所以标志在界面线程上、写入之前查：事件按入队
/// 顺序处理，按钮先写就轮不到这条把它清掉。事件循环不在跑时与句柄的
/// `set_notice` 一样记一句日志。
pub(crate) fn set_notice_unless_disconnecting(
    window: &StreamWindowHandle,
    disconnecting: &Arc<AtomicBool>,
    text: String,
) {
    let disconnecting = Arc::clone(disconnecting);
    if let Err(error) = window.component().upgrade_in_event_loop(move |ui| {
        if !disconnecting.load(Ordering::Relaxed) {
            ui.set_notice(text.into());
        }
    }) {
        tracing::warn!(error = %error, "UI update dropped: the event loop is not running");
    }
}

/// 收尾顺序：`stop()` → 有界 `join()`。join 的 Err（或限时内没停）带原因返回。
pub(crate) async fn teardown(receiver: ReceiverHandle) -> Result<(), String> {
    receiver.stop();
    match tokio::time::timeout(TEARDOWN_BOUND, receiver.join()).await {
        Ok(result) => {
            if let Err(reason) = &result {
                tracing::warn!(reason = %reason, "接收管线以错误结束");
            }
            result
        }
        Err(_) => {
            let reason = format!("接收管线没有在 {} s 内停下", TEARDOWN_BOUND.as_secs());
            tracing::warn!("{reason}");
            Err(reason)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use center::display_row;
    use slint::Model as _;
    use yq_core::protocol::{DisplayEntry, DisplayInfo};

    #[test]
    fn direct_directory_addresses_do_not_require_public_relay_startup() {
        for socket in ["127.0.0.1:48120", "192.168.1.20:48120", "10.199.0.2:48120"] {
            let addr = iroh::EndpointAddr::from_parts(
                iroh::SecretKey::generate().public(),
                [iroh::TransportAddr::Ip(socket.parse().unwrap())],
            );
            assert_eq!(relay_mode_for_addr(&addr), RelayOpt::Disabled);
        }
    }

    /// 两台合成显示器：display 0（3072×1920 @150 %，原点）与 display 1
    /// （1920×1080 @100 %，位于 (3072,0)）。
    fn two_displays() -> Vec<DisplayEntry> {
        vec![
            DisplayEntry::new(
                DisplayInfo {
                    display_id: 0,
                    width: 3072,
                    height: 1920,
                },
                "主屏 3072".into(),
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
                "副屏 1920".into(),
                3072,
                0,
                60_000,
                1000,
            ),
        ]
    }

    /// 显示屏行：一台显示器一个叶，当前勾选；`enabled` 是
    /// `peer.has(FEATURE_MULTI_DISPLAY) && len > 1`——对端没宣布或只有一台
    /// 都灰着；没有会话时行灰着且没有叶。
    #[test]
    fn display_row_lists_one_leaf_per_display_with_the_current_checked() {
        let displays = two_displays();
        // 对端宣布了 FEATURE_MULTI_DISPLAY，两台：行可用，1 号勾着。
        let row = display_row(DisplayRowState {
            displays: displays.clone(),
            current: 1,
            peer_multi_display: true,
        });
        assert_eq!(row.id.as_str(), "display");
        assert!(row.enabled, "宣布了特性且多于一台：行可用");
        let children = &row.children;
        assert_eq!(children.row_count(), 2, "一台显示器一个叶");
        let leaf0 = children.row_data(0).unwrap();
        let leaf1 = children.row_data(1).unwrap();
        assert_eq!(leaf0.id.as_str(), "display-0");
        assert_eq!(leaf0.label.as_str(), "主屏 3072");
        assert!(!leaf0.checked, "0 号不是当前");
        assert_eq!(leaf1.id.as_str(), "display-1");
        assert_eq!(leaf1.label.as_str(), "副屏 1920");
        assert!(leaf1.checked, "当前显示器勾着");
        assert!(leaf1.enabled);

        // 对端没宣布 FEATURE_MULTI_DISPLAY：行灰着（叶再多也点不开）。
        let row = display_row(DisplayRowState {
            displays: displays.clone(),
            current: 0,
            peer_multi_display: false,
        });
        assert!(!row.enabled);

        // 只有一台显示器：行灰着——没有可切换的对象。
        let row = display_row(DisplayRowState {
            displays: vec![displays[0].clone()],
            current: 0,
            peer_multi_display: true,
        });
        assert!(!row.enabled, "单显示器：行灰着");
        assert_eq!(row.children.row_count(), 1);

        // 没有会话（off）：行灰着、没有叶、标签保持外壳的「显示屏 1」。
        let row = display_row(DisplayRowState::off());
        assert!(!row.enabled);
        assert_eq!(row.label.as_str(), "显示屏 1");
        assert_eq!(row.children.row_count(), 0);
    }

    #[test]
    fn the_panel_takes_its_numbers_from_the_snapshot_and_the_connection() {
        let mut snapshot = ReceiverSnapshot::default();
        snapshot.report.late = 2;
        snapshot.report.dropped_stale = 3;
        snapshot.decoded_bytes_per_sec = 5_000_000;
        snapshot.last_seq = 1234;
        let info = ConnectionInfo {
            path: PathKind::Relay,
            rtt_ms: Some(42.0),
            lost_fraction: Some(0.01),
        };
        let numbers = panel_numbers(&snapshot, &info);
        assert_eq!(numbers.path, "中继");
        assert_eq!(numbers.rtt_ms, Some(42.0));
        assert_eq!(
            (numbers.late, numbers.dropped_stale, numbers.last_seq),
            (2, 3, 1234)
        );
        assert_eq!(numbers.decoded_bytes_per_sec, 5_000_000);
        assert!(format_panel(&numbers).contains("往返        42.00 ms"));
    }

    #[test]
    fn the_signal_classes_follow_round_trip_and_loss() {
        // 好：往返与丢包都在最优档；差一样就降档；没有数就不画格。
        assert_eq!(signal_for(Some(20.0), Some(0.001)), "good");
        assert_eq!(signal_for(Some(49.9), Some(0.009)), "good");
        assert_eq!(signal_for(Some(50.0), Some(0.001)), "fair");
        assert_eq!(signal_for(Some(20.0), Some(0.01)), "fair");
        assert_eq!(signal_for(Some(80.0), Some(0.02)), "fair");
        assert_eq!(signal_for(Some(150.0), Some(0.001)), "poor");
        assert_eq!(signal_for(Some(20.0), Some(0.05)), "poor");
        assert_eq!(signal_for(Some(300.0), Some(0.2)), "poor");
        assert_eq!(signal_for(None, Some(0.0)), "");
        assert_eq!(signal_for(Some(20.0), None), "");
        assert_eq!(signal_for(None, None), "");
    }

    #[test]
    fn the_session_time_formats_elapsed_hms() {
        assert_eq!(format_elapsed(0, 0), "00:00:00");
        assert_eq!(format_elapsed(0, 1_000_000_000), "00:00:01");
        assert_eq!(format_elapsed(0, 121_000_000_000), "00:02:01");
        assert_eq!(format_elapsed(0, 3_660_000_000_000), "01:01:00");
        // 时钟单调：首帧不会早于 t0，防御性的饱和减法兜住意外。
        assert_eq!(format_elapsed(10, 5), "00:00:00");
    }

    #[test]
    fn the_center_match_maps_ids_to_actions() {
        assert!(matches!(
            center_action("window", "fullscreen"),
            Some(CenterAction::Panel(Action::ToggleFullscreen))
        ));
        assert!(matches!(
            center_action("fullscreen", ""),
            Some(CenterAction::Panel(Action::ToggleFullscreen))
        ));
        assert!(matches!(
            center_action("more", "clipboard-sync"),
            Some(CenterAction::Panel(Action::ToggleClipboard))
        ));
        assert!(matches!(
            center_action("more", "stats-panel"),
            Some(CenterAction::Panel(Action::ToggleStats))
        ));
        assert!(matches!(
            center_action("more", "about"),
            Some(CenterAction::Panel(Action::ShowAbout))
        ));
        assert!(matches!(
            center_action("more", "relative-mouse"),
            Some(CenterAction::ToggleRelative)
        ));
        assert!(matches!(
            center_action("more", "send-text"),
            Some(CenterAction::TextBar)
        ));
        assert!(matches!(
            center_action("exit", ""),
            Some(CenterAction::Disconnect)
        ));
        // 显示屏行（2C Task 9）：叶 id 是 "display-{display_id}"。
        assert!(matches!(
            center_action("display", "display-0"),
            Some(CenterAction::Display(0))
        ));
        assert!(matches!(
            center_action("display", "display-3"),
            Some(CenterAction::Display(3))
        ));
        // 未知 id 没有动作；顶级的显示屏行（没有叶）也没有。
        assert!(center_action("display", "").is_none());
        assert!(center_action("display", "display-x").is_none());
        assert!(center_action("more", "nope").is_none());
        assert!(center_action("", "").is_none());
    }

    /// LAN 目标的拨号决策（裁决 R-2A-20 的可测芯）：分发的浏览命中把解析
    /// 好的设备随目标带来，流程的拨号地址就从它组装——一场 LAN 连接只有
    /// 分发半边的那一次浏览（2 s 窗口），流程半边没有浏览可调（未命中的
    /// 输入在那里就地收到「未找到局域网设备」，起不了流程）。
    #[test]
    fn a_lan_target_dials_the_handed_over_device_without_browsing() {
        let id = iroh::SecretKey::generate().public();
        let sock: std::net::SocketAddr = "192.0.2.10:48120".parse().expect("测试：文档地址");
        let device = discovery::LanDevice {
            id_b64: discovery::txt_id(&id),
            addr: sock,
            addrs: vec![sock],
            name: String::new(),
            platform: String::new(),
            short_id: String::new(),
        };
        let (relay, dial) = lan_dial(&device, Some(" 6 6 6 6 ")).expect("测试：LAN 拨号决策");
        assert_eq!(
            relay,
            RelayOpt::Disabled,
            "LAN 目标不开中继（brief：不经服务器、无中继）"
        );
        match dial {
            Dial::Addr(addr, password) => {
                assert_eq!(
                    addr,
                    discovery::lan_endpoint_addr(&device).expect("测试：端点地址"),
                    "拨号地址就是分发的命中带过来的那台设备的地址"
                );
                assert_eq!(
                    password.expect("非空验证码要进载体"),
                    " 6 6 6 6 ",
                    "非空验证码原样随行（拨号时才包 PasswordInput）"
                );
            }
            _ => panic!("LAN 目标必须直拨地址"),
        }
        // 空白验证码与没有验证码都不进载体（与目录路径同一语义）。
        let (_, dial) = lan_dial(&device, Some("   ")).expect("测试：LAN 拨号决策");
        assert!(matches!(dial, Dial::Addr(_, None)), "空白验证码不进载体");
        let (_, dial) = lan_dial(&device, None).expect("测试：LAN 拨号决策");
        assert!(matches!(dial, Dial::Addr(_, None)), "没有验证码不进载体");
    }

    /// R-2A-22（应用侧核实，绿钉）：守护的重连闭包（本文件 4a 的 connect
    /// 闭包）没有目录查询——它拨的是起程时解析好的地址。网络断掉时这一
    /// 拨必须落在「重试」的两档里（Transport / Timeout），不能是终局档：
    /// 换网恰恰是必须继续重试的情形。回环上一个没有监听者的端口就是最短
    /// 的死路——当场失败按 Transport、到点超时按 Timeout。绿钉：这个性
    /// 质今天成立（拨号失败映射在核心的 dial_and_handshake 里），钉住它
    /// 是让核心那半边的分类收紧之后它保持成立。
    #[tokio::test(flavor = "multi_thread")]
    async fn a_dial_over_a_dead_path_stays_a_retryable_error() {
        let node = build_endpoint(&EndpointConfig {
            relay: RelayOpt::Disabled,
            bind: Some("127.0.0.1:0".parse().expect("测试：解析回环地址")),
            accept: false,
            secret_key: Some(iroh::SecretKey::generate()),
            cc: Default::default(),
        })
        .await
        .expect("测试：绑定回环端点");
        let dead = iroh::EndpointAddr::from_parts(
            iroh::SecretKey::generate().public(),
            [iroh::TransportAddr::Ip(
                "127.0.0.1:9".parse().expect("测试：回环死端口"),
            )],
        );
        let caps = Capabilities {
            codecs: vec![Codec::H264.as_u8()],
            max_width: 3840,
            max_height: 2160,
        };
        let outcome = tokio::time::timeout(
            Duration::from_secs(30),
            dial_once(
                &node,
                &Dial::Addr(dead, None),
                &caps,
                permission::CONTROL,
                None,
                || {},
            ),
        )
        .await
        .expect("测试：死路拨号要在界内给回结果");
        let error = outcome.expect_err("死路拨号必须失败");
        assert!(
            matches!(error, ConnectError::Transport(_) | ConnectError::Timeout),
            "死路拨号必须是重试档（Transport/Timeout），实际：{error}"
        );
    }
}
