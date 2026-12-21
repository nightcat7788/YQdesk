//! 主控端运行逻辑：解析票据 → 连接 → 解码显示，浮层每 200 ms 刷新。
//!
//! `--no-pin` 时完全不碰公钥记录（冒烟测试依赖这一点）；连接建立后立刻在
//! 标准输出打印 `CONNECTED`（裁决 R34，冒烟测试靠它确认建链）；
//! `--exit-after-first-frame` 在第一帧确认渲染后打印 `FIRST_FRAME <毫秒>`
//! 并以 0 退出。
//!
//! 线程与等待纪律与被控端一致（见 [`crate::controlled`]）：界面线程托管共用
//! [`crate::controlled::UiHost`]。接收管线的句柄由所有者直接持有（收尾的
//! `stop()` → 有界 `join()` 就在这里做），统计与首帧用 watch 克隆，见
//! [`drive_receiver`]。

use std::io::Write as _;
use std::sync::Arc;
use std::time::Duration;

use slint::ComponentHandle as _;
use slint::wgpu_30::wgpu;
use tokio::sync::watch;
use yq_core::clock::monotonic_ns;
use yq_core::media::recv::{ReceiverConfig, ReceiverHandle, ReceiverSnapshot, run_receiver};
use yq_core::pin::PinStore;
use yq_core::platform::PlatformError;
use yq_core::protocol::{Capabilities, Codec};
use yq_core::ticket::Ticket;
use yq_core::transport::RelayOpt;
use yq_core::transport::controller::ControllerSession;
use yq_core::transport::controller::{ConnectError, connect_controller};
use yq_core::transport::endpoint::{EndpointConfig, build_endpoint};

use yq_platform_windows::decoder::MfDecoder;
use yq_platform_windows::gpu::{Gpu, pick_render_gpu};
use yq_platform_windows::media::{
    can_reuse_prebuilt, controller_decoder_on, controller_decoder_prebuilt,
};
use yq_platform_windows::present::{SlintPresenter, VideoBridge};
use yq_platform_windows::slint_ui::{UiGlobals, UiHandle, VideoView, request_redraw_now};

use crate::controlled::{UiHost, with_ui_teardown};
use crate::ui::StreamWindowHandle;
use crate::{AppError, ControllerOpts};

/// 等界面线程起好、等句柄交回的上界（与被控端一致）。
const UI_START_TIMEOUT: Duration = Duration::from_secs(15);
const UI_HANDOFF_TIMEOUT: Duration = Duration::from_secs(3);
/// 收尾等待的上界（界面线程、接收管线）。
const TEARDOWN_BOUND: Duration = Duration::from_secs(3);
/// 连接失败后窗口停留的时间，让用户读完状态。
const ERROR_WINDOW_STAY: Duration = Duration::from_secs(3);
/// 浮层刷新间隔。
const STATS_INTERVAL: Duration = Duration::from_millis(200);

/// 解码器预建线程的句柄（`run` 在起界面线程之前启动；`flow` 在握手后按
/// [`can_reuse_prebuilt`] 复用或现建；连接失败等未消费的路径就地丢弃——
/// 分离线程自己销毁产物）。握着它去等的那条阻塞任务可能比会话活得久，
/// 所以运行时收尾用 `Runtime::shutdown_timeout`（见 `run`，上限
/// [`crate::RUNTIME_SHUTDOWN_BOUND`]）：任何退出都不无限期等预建线程。
type PrebuiltDecoderHandle = std::thread::JoinHandle<Result<MfDecoder, PlatformError>>;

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
struct UiHandoff {
    window: StreamWindowHandle,
    device: wgpu::Device,
    queue: wgpu::Queue,
    view: Box<dyn VideoBridge>,
}

/// 主控端的中继模式跟着票据走：票据带中继地址就从默认（公共中继）端点拨号；
/// 不带就从禁用中继的端点拨号——被控端 `--relay disabled` 时主控端不触网。
pub fn relay_mode_for(ticket: &Ticket) -> RelayOpt {
    if ticket.addr.relay_urls().next().is_some() {
        RelayOpt::Default
    } else {
        RelayOpt::Disabled
    }
}

/// 主控端入口：解票据、备好 pin、起界面、建运行时、跑主流程。
pub fn run(opts: ControllerOpts) -> Result<(), AppError> {
    // 1. 票据解析错误走 AppError::Connect(Ticket(..))。票据文本常从聊天窗口
    //    粘贴而来，引号里带首尾空白或换行：先 trim 再解码（评审 A-M5），
    //    错误文本与退出码不变。
    let ticket = Ticket::decode_from_string(opts.ticket.trim())
        .map_err(|e| AppError::Connect(ConnectError::Ticket(e)))?;
    // 2. pin 标签 = 节点公钥的 JSON 字符串形式（pin 文件里的形式）。
    let label = serde_json::to_string(&ticket.addr.id)
        .map_err(|e| AppError::Startup(format!("序列化节点公钥：{e}")))?;
    let pin_store = if opts.no_pin {
        None
    } else {
        let dir =
            crate::paths::data_dir().map_err(|e| AppError::Startup(format!("数据目录：{e}")))?;
        Some(PinStore::open(&dir).map_err(|e| AppError::Connect(ConnectError::Pin(e)))?)
    };
    let pins = pin_store.as_ref().map(|store| (store, label.as_str()));

    // 4. 窗口先行：渲染 GPU → 解码器预建线程 → 界面线程（窗口、VideoView、
    //    设备/队列都在线程上建）。预建线程趁窗口起来的时候把 MF 首用枚举付
    //    掉（本进程最贵的启动步，230–450 ms，diag-startup-report Q1）：按名
    //    义尺寸建 H.264 解码器，真实尺寸由首个关键帧的输出类型重协商给出
    //    （fix F7 (a)），所以尺寸可以猜；flow 在握手后按
    //    [`can_reuse_prebuilt`] 复用或按协商结果现建。
    let gpu = pick_render_gpu()?;
    let decoder_build = std::thread::Builder::new()
        .name("decoder-prebuild".to_string())
        .spawn({
            let gpu = gpu.clone();
            move || controller_decoder_prebuilt(&gpu)
        })
        .map_err(|e| AppError::Startup(format!("解码器预建线程：{e}")))?;
    let (ui_tx, ui_rx) = std::sync::mpsc::channel::<UiHandoff>();
    let host = UiHost::spawn(
        &gpu,
        move |globals: &UiGlobals| build_ui(globals, ui_tx),
        UI_START_TIMEOUT,
    )
    .map_err(|e| AppError::Startup(format!("界面线程：{e}")))?;
    let handoff = ui_rx
        .recv_timeout(UI_HANDOFF_TIMEOUT)
        .map_err(|_| AppError::Startup("界面线程没有交回窗口句柄".into()))?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| AppError::Startup(format!("tokio 运行时：{e}")))?;
    // 每条退出路径都以“请求界面退出并限时确认”收尾（with_ui_teardown）。
    let outcome = runtime.block_on(with_ui_teardown(
        &host,
        TEARDOWN_BOUND,
        flow(opts, ticket, pins, &host, handoff, gpu, decoder_build),
    ));
    // 运行时收尾不无限期等后台阻塞任务：握着解码器预建线程句柄的那条
    // （限时放弃后仍在跑）可能比会话活得久，进程的退出不能被它拖住。
    runtime.shutdown_timeout(crate::RUNTIME_SHUTDOWN_BOUND);
    outcome
}

/// 主流程：建端点 → 连接 → 解码器（优先取预建）和 presenter → 接收管线 →
/// 等离开条件。`gpu` 就是窗口所用（`run` 里挑好）的那块渲染 GPU：解码器
/// 也建在它上面，一个主控端只有一块 D3D11 设备（界面线程只从它读适配器
/// LUID，共享安全）。
async fn flow(
    opts: ControllerOpts,
    ticket: Ticket,
    pins: Option<(&PinStore, &str)>,
    host: &UiHost,
    handoff: UiHandoff,
    gpu: Gpu,
    decoder_build: PrebuiltDecoderHandle,
) -> Result<(), AppError> {
    let UiHandoff {
        window,
        device,
        queue,
        view,
    } = handoff;
    // 3. 中继模式跟着票据走；这一侧不接受入站连接。
    let node = build_endpoint(&EndpointConfig {
        relay: relay_mode_for(&ticket),
        bind: None,
        accept: false,
        secret_key: None,
    })
    .await
    .map_err(|e| AppError::Startup(format!("建立端点：{e}")))?;

    // 5. t0 紧贴 connect_controller——FIRST_FRAME 的起点与基准的 first_frame_ms 一致。
    let t0 = monotonic_ns();
    let capabilities = Capabilities {
        codecs: vec![Codec::H264.as_u8()],
        max_width: 3840,
        max_height: 2160,
    };
    let session = match connect_controller(&node, &ticket, capabilities, 0, pins).await {
        Ok(session) => session,
        // 连接失败：状态行给用户看（IdentityChanged 会写出两个公钥，Busy 亦然），
        // 窗口留 3 s，然后带错误退出。预建的解码器没人要了：句柄就地丢弃
        // （分离线程自己结束时把产物一并销毁），退出不等它。
        Err(error) => {
            drop(decoder_build);
            window.set_status(error.to_string());
            tracing::warn!(error = %error, "连接被控端失败");
            tokio::time::sleep(ERROR_WINDOW_STAY).await;
            return Err(AppError::Connect(error));
        }
    };
    let session = Arc::new(session);
    // 裁决 R34：连接一建立就打印 `CONNECTED` 并立刻刷新（冒烟测试等这一行
    // 确认建链，不猜固定宽限）；标准输出只承载协议行
    // （TICKET / CONNECTED / FIRST_FRAME）。
    println!("CONNECTED");
    let _ = std::io::stdout().flush();

    // 6. 按协商出的编码尺寸调整窗口，建解码器和 presenter，启动接收管线。
    let welcome = session.welcome();
    let (width, height) = (welcome.width, welcome.height);
    window.set_physical_size(width as u32, height as u32);
    // 解码器：预建可用（协商出的就是 H.264）就直接取预建线程的产物——那
    // 是 launch 时就开建的构建，正常此刻早已完成；join 是阻塞调用，丢给
    // blocking 线程并限时 [`UI_START_TIMEOUT`]，限时内没完成按启动失败交
    // 回。线程 panic 也是错误，不是 unwrap。不可用（其他编解码器）就按协
    // 商出的编解码器和尺寸现建（与从前一样），预建句柄就地丢弃。
    let decoder = if can_reuse_prebuilt(welcome.codec) {
        let joined = tokio::time::timeout(
            UI_START_TIMEOUT,
            tokio::task::spawn_blocking(move || decoder_build.join()),
        )
        .await;
        match joined {
            // 线程按时结束且构建成功。
            Ok(Ok(Ok(Ok(decoder)))) => decoder,
            // 线程按时结束但构建失败。
            Ok(Ok(Ok(Err(e)))) => return Err(AppError::Startup(format!("解码器预建：{e}"))),
            // 预建线程 panic 了。
            Ok(Ok(Err(_))) => {
                return Err(AppError::Startup("解码器预建线程 panic".into()));
            }
            // blocking 任务自己失败。
            Ok(Err(e)) => return Err(AppError::Startup(format!("解码器预建任务：{e}"))),
            // 限时内没建完：按启动失败交回（限时放弃后 blocking 任务继续
            // 等，其结果随后被丢弃；进程退出时线程随之结束）。
            Err(_) => {
                return Err(AppError::Startup(format!(
                    "解码器预建没有在 {} s 内完成",
                    UI_START_TIMEOUT.as_secs()
                )));
            }
        }
    } else {
        drop(decoder_build);
        controller_decoder_on(&gpu, welcome.codec, width, height)?
    };
    let presenter = SlintPresenter::new(&gpu, device, queue, width as u32, height as u32, view)
        .map_err(AppError::from)?;
    let receiver = run_receiver(
        Arc::clone(&session),
        decoder,
        presenter,
        ReceiverConfig::default(),
    )
    .map_err(|e| AppError::Startup(format!("接收管线：{e}")))?;
    window.set_status("已连接，等待第一帧…".into());

    // 7/8. 驱动接收管线直到离开；join 的结果在这里决定退出码。
    let mut gone = host.gone();
    let end = drive_receiver(
        &session,
        receiver,
        &window,
        &mut gone,
        t0,
        opts.exit_after_first_frame,
    )
    .await;

    // 收尾：`ControllerSession` 没有 close()——关掉本端端点（连带关掉与被控
    // 端的连接），被控端会看到连接结束并走它自己的收尾。限时内没关上只记
    // 日志：端点随即随 `node` 一起被丢弃。
    if tokio::time::timeout(TEARDOWN_BOUND, node.endpoint.close())
        .await
        .is_err()
    {
        tracing::warn!("端点没有在 {} s 内关闭", TEARDOWN_BOUND.as_secs());
    }
    match end {
        ReceiverEnd::FirstFrame(past_ms) => {
            // 协议行只走标准输出，立刻刷新（冒烟测试在读它）。
            println!("FIRST_FRAME {past_ms:.3}");
            let _ = std::io::stdout().flush();
            Ok(())
        }
        ReceiverEnd::UiGone => Ok(()),
        // 窗口马上随进程关闭，状态行写了也没人能读到。
        ReceiverEnd::ConnectionEnded => Ok(()),
        ReceiverEnd::Failed(reason) => Err(AppError::Stream(reason)),
    }
}

/// 接收管线的四种结束方式。
enum ReceiverEnd {
    /// 首帧已确认渲染，参数是 `(render_done_ns - t0) / 1e6`。
    FirstFrame(f64),
    /// 窗口被关（界面线程退出）。
    UiGone,
    /// 连接结束、管线干净收场。
    ConnectionEnded,
    /// 管线自己放弃：非 0 退出（`AppError::Stream`）。
    Failed(String),
}

/// 驱动接收管线（所有者持有句柄）：统计浮层每 200 ms 刷新；等“界面关闭 /
/// 会话断开 / 管线自己停了 / 首帧”里最早的一件。离开后由所有者按收尾顺序
/// 自己执行 `stop()` → 有界 `join()`；join 报 Err（或限时内没停）按管线失败
/// 以非 0 退出（`AppError::Stream`），干净收场按离开原因结束。
///
/// 统计与首帧用句柄的 watch 克隆，等待期间句柄不参与任何调用；“管线自己
/// 停了”在统计 tick 里用 [`ReceiverHandle::running`] 察觉（对端断开后的止损、
/// 或 30 连败放弃）。
async fn drive_receiver(
    session: &Arc<ControllerSession>,
    receiver: ReceiverHandle,
    window: &StreamWindowHandle,
    gone: &mut watch::Receiver<bool>,
    t0: u64,
    exit_after_first_frame: bool,
) -> ReceiverEnd {
    let mut snapshot = receiver.snapshot.clone();
    let mut first = receiver.first_frame.clone();
    let mut stats_ticker = tokio::time::interval(STATS_INTERVAL);

    enum Leaving {
        FirstFrame(f64),
        UiGone,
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
            _ = stats_ticker.tick() => {
                let snap = snapshot.borrow_and_update().clone();
                window.set_stats(format_stats(&snap));
                if !receiver.running() {
                    break Leaving::ReceiverStopped;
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
            Leaving::ConnectionClosed => "connection ended",
            Leaving::ReceiverStopped => "receiver stopped",
        },
        "leave condition reached; tearing down"
    );

    // 收尾顺序（brief）：`stop()` → 有界 `join()`。Err（含超时）一律按管线
    // 失败处理；干净收场按离开原因结束。
    let join_result = teardown(receiver).await;
    if let Err(reason) = join_result {
        return ReceiverEnd::Failed(reason);
    }
    match leaving {
        Leaving::FirstFrame(past_ms) => ReceiverEnd::FirstFrame(past_ms),
        Leaving::UiGone => ReceiverEnd::UiGone,
        Leaving::ConnectionClosed | Leaving::ReceiverStopped => ReceiverEnd::ConnectionEnded,
    }
}

/// 收尾顺序：`stop()` → 有界 `join()`。join 的 Err（或限时内没停）带原因返回。
async fn teardown(receiver: ReceiverHandle) -> Result<(), String> {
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

/// 读 first_frame 并换算成毫秒；还没有首帧时返回 None。
fn first_frame_ms(first: &mut tokio::sync::watch::Receiver<Option<u64>>, t0: u64) -> Option<f64> {
    let render_done_ns = (*first.borrow_and_update())?;
    // 单调时钟上首帧不会早于 t0；防御性饱和减法避免意外回绕。
    Some((render_done_ns.saturating_sub(t0) as f64) / 1e6)
}

/// 浮层文本：`{fps} fps  g2g {ms} ms  seq {last}`，等待关键帧时加提示。
/// g2g 在时钟估计建立之前不存在，用“—”占位。
fn format_stats(snapshot: &ReceiverSnapshot) -> String {
    let mut text = match snapshot.glass_to_glass_p50_ns {
        Some(ns) => format!(
            "{:.0} fps  g2g {:.1} ms  seq {}",
            snapshot.fps,
            ns as f64 / 1e6,
            snapshot.last_seq
        ),
        None => format!(
            "{:.0} fps  g2g — ms  seq {}",
            snapshot.fps, snapshot.last_seq
        ),
    };
    if snapshot.awaiting_keyframe {
        text.push_str("  等待关键帧…");
    }
    text
}

/// 界面线程上建串流窗口：640×360、“连接中…”、显示，然后在窗口上创建
/// [`VideoView`]（渲染通知每窗口只能注册一次，`slint::Window` 只在界面线程
/// 有效），把设备/队列克隆和视图一起交回所有者线程。
fn build_ui(
    globals: &UiGlobals,
    ui_tx: std::sync::mpsc::Sender<UiHandoff>,
) -> Result<Box<dyn UiHandle>, String> {
    let window = StreamWindowHandle::new().map_err(|e| format!("创建串流窗口失败：{e}"))?;
    window.set_physical_size(640, 360);
    window.set_status("连接中…".into());
    window
        .show()
        .map_err(|e| format!("显示串流窗口失败：{e}"))?;

    let weak = window.component();
    let show_frame = move |img: slint::Image| {
        if let Some(ui) = weak.upgrade() {
            ui.set_frame(img);
            request_redraw_now(ui.window());
        }
    };
    let weak = window.component();
    let set_stats = move |text: String| {
        if let Some(ui) = weak.upgrade() {
            ui.set_stats(text.into());
        }
    };
    let component = window
        .component()
        .upgrade()
        .ok_or_else(|| "串流窗口组件已被丢弃".to_string())?;
    let view = VideoView::new(component.window(), show_frame, set_stats);

    let weak = window.component();
    let hide = std::sync::Arc::new(move || {
        if let Some(ui) = weak.upgrade() {
            let _ = ui.hide();
        }
    });
    let _ = ui_tx.send(UiHandoff {
        window,
        device: globals.device.clone(),
        queue: globals.queue.clone(),
        view: Box::new(view),
    });
    Ok(Box::new(HideStreamWindowOnShutdown { hide }))
}
