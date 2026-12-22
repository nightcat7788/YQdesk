//! The `_controller` child role: dials the ticket, builds the Slint window
//! the decoded frames are presented into, runs the real receiver pipeline
//! (accept → read → decode → present) for `--seconds`, and writes the
//! measurement report (all stages plus the fixed note set) to `--report`.
//! The parent picks the scenario's stages from that file. Logs go to
//! stderr only.
//!
//! Timing facts (rulings): `t0` is taken immediately before
//! `connect_controller` — the moment the app's user could click connect —
//! and by then the window is on screen **and has already rendered once**
//! (the controller waits for the window's first `AfterRendering` before
//! the exclusion, the cloak and t0: a user cannot click before the window
//! rendered),
//! and that first render already drew the overlay text: the first render
//! that draws text takes 1.3-2.5 s on the reference machine (1.3-1.7 s in
//! this window, 2.5 s in the app's stream window with its Chinese status
//! text; Slint's first text layout) while every later one takes a few
//! milliseconds, so `build_window` sets
//! the overlay before showing the window — left empty, the cost lands on
//! the first video frames (measured: `first_frame_ms` 1.7 s instead of
//! 0.1 s). With the GPU and the endpoint up and the decoder pre-build
//! already running since before the window came up, `first_frame_ms`
//! (first `render_done_ns − t0` from the receiver's `first_frame` watch)
//! covers connect, the decoder wait (the build itself began before t0),
//! the presenter/receiver start, stream start and the first render — the
//! click-to-first-frame of an app whose UI is already up. The pre-t0 time
//! (entry of `run` → window rendered once with its overlay, excluded from
//! capture and cloaked) is reported separately as `ff_before_t0_ms` and stays
//! outside `first_frame_ms`: it is what a cold process pays to reach the
//! state a running app is in at the click. Glass-to-glass
//! uses the trace's own `glass_to_glass_ns` (`render_done − capture +
//! clock offset`, same convention as `yq_core::media::recv`). The
//! presenter is built on the session thread with the same wgpu
//! device/queue clones Slint renders with, handed out of the UI `build`
//! closure through a shared cell (a window may be presented to from any
//! thread, see `crates/yq-platform-windows/tests/present.rs`); the overlay
//! text is updated through `slint::invoke_from_event_loop` every 100 ms
//! because the `VideoView` is consumed by value.

use std::io::ErrorKind;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slint::wgpu_30::wgpu;
use tokio::sync::watch;
use yq_core::clock::monotonic_ns;
use yq_core::media::recv::{FrameTrace, ReceiverConfig, run_receiver};
use yq_core::platform::PlatformError;
use yq_core::protocol::{Capabilities, Codec, permission};
use yq_core::stats::{Samples, StageStat};
use yq_core::ticket::Ticket;
use yq_core::transport::controller::{ControllerSession, connect_controller};
use yq_core::transport::{EndpointConfig, NodeEndpoint, RelayOpt, build_endpoint};
use yq_platform_windows::decoder::MfDecoder;
use yq_platform_windows::dpi::enable_per_monitor_v2;
use yq_platform_windows::gpu::{Gpu, pick_render_gpu};
use yq_platform_windows::media::{
    can_reuse_prebuilt, controller_decoder_on, controller_decoder_prebuilt,
};
use yq_platform_windows::present::{ImportRoute, SlintPresenter};
use yq_platform_windows::slint_ui::{
    UiGlobals, UiHandle, UiThread, VideoView, request_redraw_now, spawn_ui_thread_paced,
};

use crate::click::{ClickRecord, Clicker, clicks_to_json};

/// The decoder pre-build thread's handle (`run` starts it before the
/// runtime; `connect_and_measure` joins it through `spawn_blocking` when
/// the negotiated codec can reuse the pre-built decoder, and drops it on
/// every other path — a detached thread destroys its own product, and no
/// exit waits for it).
type PrebuiltDecoderHandle = std::thread::JoinHandle<Result<MfDecoder, PlatformError>>;

/// How long the controller child waits after the handshake for the pre-built
/// decoder. The build starts before the window comes up and is normally long
/// done; the bound only turns a wedged Media Foundation build into a reported
/// failure instead of a child that never writes a report.
const PREBUILT_JOIN_TIMEOUT: Duration = Duration::from_secs(30);

/// The overlay text from the window's first render until the measurement
/// loop replaces it with real numbers. Non-empty on purpose — see
/// `build_window`: the first render that draws text is the slow one, and
/// t0 waits for that render.
const WAITING_OVERLAY: &str = "waiting for the first frame";

use crate::report::{NETWORK_LABEL, Report, collect_env, write_json};
use crate::{ControllerArgs, unix_ms_now};

slint::slint! {
    #[edition = "1.19"]
    export component BenchControllerWindow inherits Window {
        title: "YQbench controller";
        background: black;
        in property <image> frame;
        in property <string> stats;

        Image {
            source: root.frame;
            width: 100%;
            height: 100%;
        }
        Text {
            text: root.stats;
            x: 12px;
            y: 12px;
            font-size: 16px;
            color: white;
        }
    }
}

/// The UI thread's handle: a `slint::Weak` because Slint components are
/// not `Send`. While the window is shown Slint holds the strong reference;
/// `shutdown` runs on the event loop thread and hides the window.
struct BenchWindowHandle {
    weak: slint::Weak<BenchControllerWindow>,
}

impl UiHandle for BenchWindowHandle {
    fn shutdown(&self) {
        if let Some(ui) = self.weak.upgrade() {
            let _ = ui.hide();
        }
    }
}

/// What the UI `build` closure hands back to the session loop: the weak
/// handle (overlay updates and the later resize), the `globals.device` /
/// `globals.queue` clones the presenter must be built on, the `VideoView`,
/// and the window's first-render observer (t0 waits for it). No presenter
/// yet — it is built on the session thread once the negotiated size is
/// known.
struct UiProducts {
    weak: slint::Weak<BenchControllerWindow>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    view: VideoView,
    /// 0 until the window rendered for the first time, then the
    /// `monotonic_ns()` of that moment (see `VideoView::first_render`).
    first_render: Arc<AtomicU64>,
}

/// Entry point of the `_controller` child role.
pub(crate) fn run(args: ControllerArgs) -> Result<(), String> {
    let entered_ns = monotonic_ns(); // ff_before_t0_ms 的起点：run 的入口
    crate::install_child_tracing();
    // DPI 感知必须发生在任何窗口创建之前。
    enable_per_monitor_v2().map_err(|e| format!("enabling per-monitor-v2 DPI: {e}"))?;

    let ticket_text = wait_for_ticket(&args.ticket_file, Duration::from_secs(60))?;
    let ticket = Ticket::decode_from_string(&ticket_text)
        .map_err(|e| format!("decoding the ticket: {e}"))?;

    // 渲染 GPU 先选好（阻塞调用，放在运行时之前）：窗口和解码器都建在它上
    // 面，且这一切都发生在 t0 之前——应用的使用者此刻已经看到了窗口。
    let gpu = pick_render_gpu().map_err(|e| format!("picking the render GPU: {e}"))?;

    // 解码器预建线程：MF 首用枚举是本进程最贵的启动步（230–450 ms，见
    // diag-startup-report Q1），趁窗口还在起来、使用者还没点“连接”的时
    // 候就把它付掉。线程按名义尺寸（NOMINAL_DECODE_*）建 H.264 解码器；
    // 真实尺寸由首个关键帧的输出类型重协商给出（fix F7 (a)），所以尺寸可
    // 以猜，编解码器不能错——不匹配时 connect_and_measure 按协商结果现建。
    // 句柄在每条未消费的退出路径上就地丢弃（分离：线程自己结束时把产物一
    // 并销毁），任何退出都不等它。
    let decoder_build = std::thread::Builder::new()
        .name("decoder-prebuild".to_string())
        .spawn({
            let gpu = gpu.clone();
            move || controller_decoder_prebuilt(&gpu)
        })
        .map_err(|e| format!("spawning the decoder pre-build thread: {e}"))?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;
    rt.block_on(session_run(ticket, args, gpu, entered_ns, decoder_build))
}

/// Waits for the ticket file to appear (the parent may spawn this role
/// before the controlled side has published it), reading it atomically
/// complete because the writer renames it into place.
fn wait_for_ticket(path: &Path, cap: Duration) -> Result<String, String> {
    let deadline = Instant::now() + cap;
    loop {
        match std::fs::read_to_string(path) {
            Ok(text) => return Ok(text),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(format!("reading {}: {e}", path.display())),
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "the ticket file {} did not appear within {cap:?}",
                path.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Parses the clicks' landing point `x,y` on the wire's 0..65535 axes
/// (the parent computes it from the click pad's rectangle; see
/// `crate::click::click_target`).
fn parse_click_target(text: Option<&str>) -> Result<(u16, u16), String> {
    let Some(text) = text else {
        return Err("--click needs --click-target x,y".to_string());
    };
    let (x, y) = text
        .split_once(',')
        .ok_or_else(|| format!("--click-target {text:?} is not x,y"))?;
    let axis = |what: &str, raw: &str| -> Result<u16, String> {
        raw.trim()
            .parse::<u16>()
            .map_err(|e| format!("--click-target {what}: {e}"))
    };
    Ok((axis("x", x)?, axis("y", y)?))
}

async fn session_run(
    ticket: Ticket,
    args: ControllerArgs,
    gpu: Gpu,
    entered_ns: u64,
    decoder_build: PrebuiltDecoderHandle,
) -> Result<(), String> {
    let node = build_endpoint(&EndpointConfig {
        relay: RelayOpt::Disabled,
        bind: None,
        accept: false,
        secret_key: None,
        cc: Default::default(),
    })
    .await
    .map_err(|e| format!("building the endpoint: {e}"))?;
    // 评审 A-M3：无论哪条路径退出，收尾都有界关闭端点——先算出结果，再关
    // 端点，最后交回（作用域级 finally）。
    #[allow(clippy::let_and_return)] // 有意的“先收尾、后交回”结构
    let outcome = connect_and_measure(&node, ticket, args, gpu, entered_ns, decoder_build).await;
    crate::close_endpoint(&node).await;
    outcome
}

/// The session itself: window, first render, exclusion and cloak first
/// (all before t0, see the module header), then dial, measure, and shut the
/// UI down.
/// The endpoint is closed bounded by `session_run` after this returns. Every
/// exit path shuts the UI thread down — including a failed connect with the
/// window already shown — and drops the decoder pre-build handle.
async fn connect_and_measure(
    node: &NodeEndpoint,
    ticket: Ticket,
    args: ControllerArgs,
    gpu: Gpu,
    entered_ns: u64,
    decoder_build: PrebuiltDecoderHandle,
) -> Result<(), String> {
    let caps = Capabilities {
        codecs: vec![Codec::H264.as_u8()],
        max_width: 3840,
        max_height: 2160,
    };

    // UI products travel from the event-loop thread through this cell.
    let products: Arc<Mutex<Option<UiProducts>>> = Arc::new(Mutex::new(None));
    let products_for_build = Arc::clone(&products);
    // 测量窗口按垂直空白呈现（AutoVsync/FIFO，fix F4）：Immediate 不等垂
    // 直空白，被控端拍的又是这块桌面——主控窗口的呈现会把合成器喂过刷新
    // 率（compositor: UNPACED），整轮作废。产品的流窗口保持 Immediate 不变
    // （见 slint_ui::present_mode_for）。
    let ui = spawn_ui_thread_paced(&gpu, move |globals: &UiGlobals| {
        build_window(globals, products_for_build)
    })?;

    let result = async {
        ui.wait_started(Duration::from_secs(30))?;
        let UiProducts {
            weak,
            device,
            queue,
            view,
            first_render,
        } = products
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .ok_or("the UI build did not hand back the window products")?;

        // 窗口已显示（show() 返回）不等于渲染过：Slint 的渲染器要等事件循
        // 环转起来才画第一帧（fix F6 的探测：首个事件循环 turn 在 show() 后
        // 约 760–830 ms）。规则 R38 把 t0 定义为“应用使用者能点连接的时
        // 刻”——窗口还没渲染过，用户也点不了——所以先等首次 AfterRendering
        // （盖戳即首帧时刻，上限 30 s），再做抓屏排除，然后才取 t0。
        let render_deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if first_render.load(Ordering::SeqCst) != 0 {
                break;
            }
            if Instant::now() >= render_deadline {
                return Err("the window did not render for the first time within 30 s".to_string());
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        // 窗口已出来：把自己从抓屏里排除并隐匿（除非明确要求都不做）；失败写
        // 进备注，不中止测量——但那条备注以 NOT_CLOAKED 开头，报告的 --check
        // 会判它不过（见 capture_exclude 的模块注释：不隐匿的窗口会用自己
        // 的帧喂给抓屏）。查找有 2 s 的等待余量：HWND 是事件循环起来之后的
        // 一轮才真正创建的（见 capture_exclude 的模块注释）。
        let exclusion_note = if args.no_window_exclusion {
            format!(
                "{EXCLUSION_SKIPPED_NOTE}; not cloaked either — the window's own frames reach the \
                 compositor and can feed the capture"
            )
        } else {
            crate::capture_exclude::isolate_window("YQbench controller", Duration::from_secs(2))
                .unwrap_or_else(|failure| failure)
        };
        // ff_before_t0_ms 的终点：窗口渲染过一次、抓屏排除和隐匿也做完了。
        let before_t0_ns = monotonic_ns();

        // t0 紧贴 connect_controller：此刻窗口已渲染、GPU、端点都已就绪——
        // 与应用使用者点下“连接”的那一刻同一时刻。
        let t0 = monotonic_ns();
        // --click 时请求可控制权限（被控端在 --click-pad 时自动授予，基准里
        // 没有人在场）；其余场景照旧只请求只读——它们不需要输入通道。
        let requested_permission = if args.click.is_some() {
            permission::CONTROL
        } else {
            permission::VIEW
        };
        let session = Arc::new(
            connect_controller(node, &ticket, caps, requested_permission, None)
                .await
                .map_err(|e| format!("connecting: {e}"))?,
        );
        let connect_done_ns = monotonic_ns();
        // 分解阶段的边界（F6 评审）：decoder_started 紧贴 connect_done——
        // welcome 的读取和它的日志行因此落在 ff_decoder_ms 里，[connect 完
        // 成, 解码器开始] 不再是任何阶段都不管的空档。预建时这一段就是
        // “等一个 t0 之前就开建的构建”的剩余等待。
        let decoder_started_ns = monotonic_ns();

        let welcome = session.welcome();
        tracing::info!(
            codec = ?welcome.codec,
            width = welcome.width,
            height = welcome.height,
            "connected; the controlled side offered its stream"
        );
        let (width, height) = (u32::from(welcome.width), u32::from(welcome.height));

        // 解码器建在窗口所用的那块渲染 GPU 上（一个控制器只有一块 D3D11
        // 设备）。预建可用（协商出的就是 H.264）就直接取预建线程的产物：
        // join 是阻塞调用，丢给 blocking 线程并限时（预建在 t0 之前就开
        // 建，正常此刻早已完成；卡住就按运行失败交回，不留一个没有报告
        // 的子进程）；线程 panic 按错误处理，不是 unwrap。不可用（其他编
        // 解码器）就按协商出的编解码器和尺寸现建——与从前一样；预建句柄
        // 就地丢弃，没有路径等它。
        let decoder = if can_reuse_prebuilt(welcome.codec) {
            tokio::time::timeout(
                PREBUILT_JOIN_TIMEOUT,
                tokio::task::spawn_blocking(move || decoder_build.join()),
            )
            .await
            .map_err(|_| {
                format!(
                    "the decoder pre-build did not finish within {} s",
                    PREBUILT_JOIN_TIMEOUT.as_secs()
                )
            })?
            .map_err(|e| format!("the decoder pre-build join task failed: {e}"))?
            .map_err(|_| "the decoder pre-build thread panicked".to_string())?
            .map_err(|e| format!("building the decoder ahead of the connect: {e}"))?
        } else {
            drop(decoder_build);
            let (codec, w, h) = (welcome.codec, welcome.width, welcome.height);
            let gpu_for_decoder = gpu.clone();
            tokio::task::spawn_blocking(move || {
                controller_decoder_on(&gpu_for_decoder, codec, w, h)
            })
            .await
            .map_err(|e| format!("the decoder build task failed: {e}"))?
            .map_err(|e| format!("building the decoder: {e}"))?
        };
        let decoder_ready_ns = monotonic_ns();

        // 按协商出的编码尺寸调整窗口（窗口先按 1280x720 出来，见
        // build_window）；从会话线程经事件循环调过去。
        let weak_for_resize = weak.clone();
        slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak_for_resize.upgrade() {
                ui.window()
                    .set_size(slint::WindowSize::Physical(slint::PhysicalSize {
                        width,
                        height,
                    }));
            }
        })
        .map_err(|e| format!("resizing the window: {e}"))?;

        // presenter 建在会话线程上（这条路上不碰 UI 对象，present.rs 的
        // 测试走的就是它），设备/队列是界面线程 Slint 渲染用的同一对克隆。
        let presenter = SlintPresenter::new(&gpu, device, queue, width, height, Box::new(view))
            .map_err(|e| format!("building the presenter: {e}"))?;
        let route = presenter.route();

        run_measurement(
            &session,
            decoder,
            presenter,
            Measurement {
                args: &args,
                route,
                weak: &weak,
                t0,
                connect_done_ns,
                decoder_started_ns,
                decoder_ready_ns,
                before_t0_ns,
                entered_ns,
                exclusion_note: &exclusion_note,
            },
        )
        .await
    }
    .await;
    let ui_result = shutdown_ui(ui);
    match result {
        Err(e) => Err(e),
        Ok(()) => ui_result,
    }
}

/// Creates the bench window on the event-loop thread at a fixed 1280x720
/// (the negotiated size is unknown until the welcome; `connect_and_measure`
/// resizes through the event loop then), creates exactly one `VideoView`
/// (the rendering notifier is a single slot per window), and hands the
/// weak handle plus the `UiGlobals.device`/`queue` clones and the view
/// through `products`. The presenter is built later on the session thread.
fn build_window(
    globals: &UiGlobals,
    products: Arc<Mutex<Option<UiProducts>>>,
) -> Result<Box<dyn UiHandle>, String> {
    let ui = BenchControllerWindow::new().map_err(|e| format!("creating the component: {e}"))?;
    // 物理像素：开了每显示器 DPI 感知后逻辑像素和物理像素不相等。
    ui.window()
        .set_size(slint::WindowSize::Physical(slint::PhysicalSize {
            width: 1280,
            height: 720,
        }));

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
    // The overlay has text before the window is shown: t0 waits for the
    // first render, and the first render that draws text is the slow one
    // (see the module header). Left empty, that cost lands on the first
    // video frames instead. The measurement loop replaces it at once.
    ui.set_stats(WAITING_OVERLAY.into());
    ui.show().map_err(|e| format!("showing the window: {e}"))?;

    let video_view = VideoView::new(ui.window(), show_frame, set_stats);
    let first_render = video_view.first_render();
    *products.lock().unwrap_or_else(|e| e.into_inner()) = Some(UiProducts {
        weak: ui.as_weak(),
        device: globals.device.clone(),
        queue: globals.queue.clone(),
        view: video_view,
        first_render,
    });
    Ok(Box::new(BenchWindowHandle { weak: ui.as_weak() }))
}

/// Everything `run_measurement` needs beyond the pipeline pieces; one
/// struct keeps the call readable (and under the argument limit). The
/// `*_ns` fields are the first-frame stage boundaries measured with
/// `monotonic_ns()` (see the module header and `build_report`).
struct Measurement<'a> {
    args: &'a ControllerArgs,
    route: ImportRoute,
    weak: &'a slint::Weak<BenchControllerWindow>,
    t0: u64,
    connect_done_ns: u64,
    decoder_started_ns: u64,
    decoder_ready_ns: u64,
    before_t0_ns: u64,
    entered_ns: u64,
    exclusion_note: &'a str,
}

/// The measurement itself: receive for `--seconds` while sampling the
/// clock and updating the overlay, then stop, join, drain and write the
/// report.
async fn run_measurement(
    session: &Arc<ControllerSession>,
    decoder: yq_platform_windows::decoder::MfDecoder,
    presenter: SlintPresenter,
    m: Measurement<'_>,
) -> Result<(), String> {
    let receiver = run_receiver(
        Arc::clone(session),
        decoder,
        presenter,
        ReceiverConfig::default(),
    )
    .map_err(|_| "run_receiver must be called inside a runtime".to_string())?;
    let receiver_ready_ns = monotonic_ns();

    // --click 时：握手已完成（connect_controller 在 connect_and_measure 里），
    // 测量开始前打开会话唯一的输入流并建好点击器——它经由 InputSender 发
    // 点击，不经过真人按键和 Slint 的事件分发。view-only 场景没有 --click，
    // 不会走到 open_input（它对只读会话本来就会拒绝）。
    let mut clicker = match m.args.click {
        None => None,
        Some(count) => {
            let target = parse_click_target(m.args.click_target.as_deref())?;
            let input = session
                .open_input()
                .await
                .map_err(|e| format!("opening the input stream: {e}"))?;
            Some(Clicker::new(
                count,
                target,
                receiver_ready_ns,
                move |event| {
                    let seq = event.seq;
                    // 拒发意味着输入流没了（会话正在收尾）：不吭声的话，
                    // 冒烟里落空的点击无从查起。
                    if let Err(e) = input.send(event) {
                        tracing::warn!(seq, error = %e, "sending a click failed; the input stream is gone");
                    }
                },
            ))
        }
    };

    let started = Instant::now();
    let duration = Duration::from_secs(m.args.seconds);
    let mut rtt_ms = Samples::new();
    let mut clock_established: Option<Instant> = None;
    // 同一时刻的本进程单调钟读数（ns）：与迹的捕获时刻（换算到本钟）比较用。
    let mut clock_established_ns: Option<u64> = None;
    let mut offset_ns: Option<i64> = None;
    // --click 时的迹在循环里逐轮抽干累进（点击器只看本次点击发出之后捕获
    // 的帧）；没有 --click 时循环里也照样累进，循环结束后不再抽干。
    let mut all_traces: Vec<FrameTrace> = Vec::new();
    // --click 时先武装用户输入看门狗（fix B1 重裁）：两个低级钩子必须装在
    // 本进程里会泵消息的那条线程上——就是 Slint 的 UI 线程（见
    // spawn_ui_thread；点击板线程在另一个子进程里，它的标志到不了这里的点
    // 击器），安装/卸载都经 invoke_from_event_loop 派过去。装不上就按错误
    // 收场，绝不带着缺一只钩子的看门狗开点（fail closed）。武装有界：UI
    // 线程空闲时一个事件循环 turn 内就有回应；等待丢给 blocking 线程，
    // 会话线程不阻塞——此刻点击器还没开点，管道任务各跑各的。
    let watch = if clicker.is_some() {
        let armed = tokio::task::spawn_blocking(crate::click::arm_user_input_watch)
            .await
            .map_err(|e| format!("the watch-arm task failed: {e}"))?;
        Some(armed?)
    } else {
        None
    };
    // 看门狗的裁决备注（fix B1 重裁）：Some = 看门狗看见真人的输入了，
    // 点击器已停，本轮作废；备注跟着子报告走，--check 在它上面判不过。
    let mut user_returned: Option<String> = None;
    loop {
        let clock = session.clock();
        if let Some(rtt) = clock.rtt_ns {
            rtt_ms.push(rtt as f64 / 1e6);
        }
        if clock.offset_ns.is_some() {
            offset_ns = clock.offset_ns;
            if clock_established.is_none() {
                clock_established = Some(Instant::now());
                clock_established_ns = Some(monotonic_ns());
            }
        }
        if started.elapsed() >= duration {
            break;
        }
        let traces = receiver.drain_traces();
        all_traces.extend(traces.iter().copied());
        if let Some(clicker) = clicker.as_mut() {
            // 看门狗（fix B1 重裁）：看门狗的停止位一动就停点，作废本轮；
            // 停下的点击器不再前进，已发出的点击照常记账。
            if user_returned.is_none() && crate::click::user_input_stop_requested() {
                let note = crate::click::user_input_returned_note();
                tracing::warn!(note = %note, "the clicker stops: the run is void");
                user_returned = Some(note);
            }
            if user_returned.is_none() {
                clicker.advance(
                    monotonic_ns(),
                    traces
                        .iter()
                        .map(|t| (t.seq, t.capture_ns, t.render_done_ns)),
                );
            }
        }
        let snapshot = receiver.snapshot.borrow().clone();
        let text = format!(
            "g2g p50 {:.1} ms   fps {:.0}   recv {} dec {} stale {} late {}   seq {}{}",
            snapshot
                .glass_to_glass_p50_ns
                .map_or(0.0, |ns| ns as f64 / 1e6),
            snapshot.fps,
            snapshot.report.received,
            snapshot.report.decoded,
            snapshot.report.dropped_stale,
            snapshot.report.late,
            snapshot.last_seq,
            if snapshot.awaiting_keyframe {
                "   awaiting keyframe"
            } else {
                ""
            },
        );
        let weak = m.weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_stats(text.into());
            }
        });
        // --click 时每 10 ms 一轮：点击的时间分辨率就在循环的步长上（HOLD
        // 8 ms、SETTLE 200 ms 都比 10 ms 粗）；没有 --click 时仍是 100 ms。
        tokio::time::sleep(Duration::from_millis(if clicker.is_some() {
            10
        } else {
            100
        }))
        .await;
    }
    let stopped_at = Instant::now();

    // 看门狗收摊（fix B1 重裁）：点击不再进行，钩子在每个收场路径上都摘掉
    // （循环只在时长到点时退出，之前的错误路径上还没有武装）。卸载有界、
    // 失败只 warn，不影响收场结果。
    let watch_armed = watch.is_some();
    if let Some(watch) = watch
        && let Err(e) =
            tokio::task::spawn_blocking(move || crate::click::disarm_user_input_watch(watch)).await
    {
        tracing::warn!("the user-input watch disarm task failed: {e}");
    }

    // first_frame 是 watch 的一次性值：用 watch API 等它，不轮询。
    let mut first_frame = receiver.first_frame.clone();
    let first_render_ns = wait_first_frame(&mut first_frame, Duration::from_secs(10)).await;

    receiver.stop();
    let receiver_report = receiver.snapshot.borrow().report.clone();
    tokio::time::timeout(Duration::from_secs(45), receiver.join())
        .await
        .map_err(|_| "the receiver join timed out after 45 s".to_string())?
        .map_err(|e| format!("the receiver gave up: {e}"))?;
    tracing::info!(frames = all_traces.len(), "receiver finished");

    let clock = session.clock();
    let clicks = clicker
        .as_ref()
        .map_or(&[][..], |clicker| clicker.records());
    let report = build_report(ReportInput {
        width: session.welcome().width,
        height: session.welcome().height,
        seconds: m.args.seconds,
        t0: m.t0,
        connect_done_ns: m.connect_done_ns,
        decoder_started_ns: m.decoder_started_ns,
        decoder_ready_ns: m.decoder_ready_ns,
        receiver_ready_ns,
        before_t0_ns: m.before_t0_ns,
        entered_ns: m.entered_ns,
        traces: &all_traces,
        first_render_ns,
        offset_ns: offset_ns.or(clock.offset_ns),
        rtt_ms: &rtt_ms,
        clock_established,
        clock_established_ns,
        stopped_at,
        route: m.route,
        exclusion_note: m.exclusion_note,
        receiver_report: &receiver_report,
        clicks,
        user_input_note: user_returned,
        watch_armed,
    });
    write_json(&m.args.report, &report)
        .map_err(|e| format!("writing {}: {e}", m.args.report.display()))?;
    Ok(())
}

/// Waits for the one-shot `first_frame` watch value with the watch API:
/// check the current value, then await `changed()` under a hard cap.
async fn wait_first_frame(
    first_frame: &mut watch::Receiver<Option<u64>>,
    cap: Duration,
) -> Option<u64> {
    let deadline = tokio::time::Instant::now() + cap;
    loop {
        if let Some(render_done_ns) = *first_frame.borrow() {
            return Some(render_done_ns);
        }
        match tokio::time::timeout_at(deadline, first_frame.changed()).await {
            Ok(Ok(())) => continue,
            // Timed out, or the sender is gone (pipeline ended): fall back
            // to whatever the watch carries now.
            _ => return *first_frame.borrow(),
        }
    }
}

/// Everything `build_report` reads; a struct keeps the call readable.
struct ReportInput<'a> {
    width: u16,
    height: u16,
    seconds: u64,
    t0: u64,
    connect_done_ns: u64,
    decoder_started_ns: u64,
    decoder_ready_ns: u64,
    receiver_ready_ns: u64,
    before_t0_ns: u64,
    entered_ns: u64,
    traces: &'a [FrameTrace],
    first_render_ns: Option<u64>,
    /// The last clock offset seen during the run, if any.
    offset_ns: Option<i64>,
    rtt_ms: &'a Samples,
    clock_established: Option<Instant>,
    /// The process-monotonic readout taken at `clock_established` (the two
    /// are recorded at the same moment); capture times are compared against
    /// it after conversion to this clock.
    clock_established_ns: Option<u64>,
    stopped_at: Instant,
    route: ImportRoute,
    exclusion_note: &'a str,
    receiver_report: &'a yq_core::protocol::ReceiverReport,
    /// The clicks the scenario sent (`--click`); empty without it.
    clicks: &'a [ClickRecord],
    /// The user-input watchdog's note when input reached the machine while
    /// the clicker ran; `None` otherwise.
    user_input_note: Option<String>,
    /// Whether the user-input watch was armed for this run (a click run
    /// always reports it armed: the scenario refuses to click otherwise).
    watch_armed: bool,
}

/// A stage that carries exactly one sample (the first-frame breakdown
/// stages: one run, one measurement each).
fn single_sample_stage(name: &str, value_ms: f64) -> StageStat {
    let mut samples = Samples::new();
    samples.push(value_ms);
    StageStat::new(name, "ms", &samples)
}

/// Assembles the child's report: the stream stages plus `first_frame_ms`
/// and its first-frame breakdown stages (the parent picks the scenario's
/// subset; the stream scenario ignores the `ff_*` names) and the fixed
/// note set. Traces whose `glass_to_glass_ns` is `None` (no clock estimate
/// yet, or not rendered within 200 ms) stay out of the clock-dependent
/// stages (`glass_to_glass_ms`, `capture_to_recv_ms`) and are counted in a
/// note.
///
/// The stream stages are the plan's definitions, all from `FrameTrace`:
/// `glass_to_glass_ms` = render done − capture; `capture_to_recv_ms` =
/// payload complete − capture (sender and wire only); `decode_ms` = decode
/// done − payload complete, which includes the time the decode thread
/// still spends on the previous frame; `render_ms` = render done −
/// submitted; `frame_interval_ms` = consecutive submissions.
///
/// The breakdown tiles the interval t0 → first render: `ff_connect_ms`
/// (t0 → connect returned), `ff_decoder_ms` (connect done → decoder ready;
/// with the pre-built decoder this is the remaining wait for a build that
/// began before t0, and the welcome read plus its log line fall inside),
/// `ff_start_ms` (decoder ready → `run_receiver` returned),
/// `ff_stream_ms` (receiver ready → first frame rendered); the four add up
/// to `first_frame_ms` within a 1 ms tolerance — checked by
/// [`breakdown_tiling_gap`], and a violation becomes a note instead of
/// staying silent. `ff_before_t0_ms` (entry of `run` → window rendered
/// once, excluded from capture and cloaked) lies before t0 and must stay
/// outside.
fn build_report(input: ReportInput<'_>) -> Report {
    let mut glass_to_glass = Samples::new();
    let mut capture_to_recv = Samples::new();
    let mut decode = Samples::new();
    let mut render = Samples::new();
    let mut frame_interval = Samples::new();
    let mut clock_included = 0usize;
    for trace in input.traces {
        if let Some(glass) = trace.glass_to_glass_ns {
            clock_included += 1;
            // 负数估计（时钟抖动）按 0 计，与 recv 快照同一约定。
            glass_to_glass.push(glass.max(0) as f64 / 1e6);
            if let Some(offset) = input.offset_ns {
                let ns =
                    (trace.recv_done_ns as i128) - (trace.capture_ns as i128) + (offset as i128);
                capture_to_recv.push((ns.max(0) as f64) / 1e6);
            }
        }
        decode.push(trace.decode_done_ns.saturating_sub(trace.recv_done_ns) as f64 / 1e6);
        if let Some(render_done_ns) = trace.render_done_ns {
            render.push(render_done_ns.saturating_sub(trace.submitted_ns) as f64 / 1e6);
        }
    }
    let mut submitted: Vec<u64> = input.traces.iter().map(|t| t.submitted_ns).collect();
    submitted.sort_unstable();
    for pair in submitted.windows(2) {
        frame_interval.push((pair[1] - pair[0]) as f64 / 1e6);
    }

    let mut stages = vec![
        StageStat::new("glass_to_glass_ms", "ms", &glass_to_glass),
        StageStat::new("capture_to_recv_ms", "ms", &capture_to_recv),
        StageStat::new("decode_ms", "ms", &decode),
        StageStat::new("render_ms", "ms", &render),
        StageStat::new("frame_interval_ms", "ms", &frame_interval),
    ];
    let ms_between =
        |from_ns: u64, to_ns: u64| -> f64 { to_ns.saturating_sub(from_ns) as f64 / 1e6 };
    // 四个分解阶段的边界（见本函数的文档）：首帧存在时它们必须恰好铺满
    // t0 → 首帧。
    let ff_connect_ms = ms_between(input.t0, input.connect_done_ns);
    let ff_decoder_ms = ms_between(input.decoder_started_ns, input.decoder_ready_ns);
    let ff_start_ms = ms_between(input.decoder_ready_ns, input.receiver_ready_ns);
    let ff_stream_ms = input
        .first_render_ns
        .map(|render| ms_between(input.receiver_ready_ns, render));
    let first_frame_ms = input
        .first_render_ns
        .map(|render| ms_between(input.t0, render));
    if let Some(ms) = first_frame_ms {
        let mut first_frame = Samples::new();
        first_frame.push(ms);
        stages.push(StageStat::new("first_frame_ms", "ms", &first_frame));
    }
    stages.push(single_sample_stage("ff_connect_ms", ff_connect_ms));
    stages.push(single_sample_stage("ff_decoder_ms", ff_decoder_ms));
    stages.push(single_sample_stage("ff_start_ms", ff_start_ms));
    if let Some(ms) = ff_stream_ms {
        stages.push(single_sample_stage("ff_stream_ms", ms));
    }
    stages.push(single_sample_stage(
        "ff_before_t0_ms",
        ms_between(input.entered_ns, input.before_t0_ns),
    ));

    let notes = vec![
        format!(
            "source: {}",
            std::env::var("YQ_BENCH_SOURCE").unwrap_or_else(|_| "unknown".to_string())
        ),
        format!("present route: {:?}", input.route),
        format!(
            "present mode: {:?}",
            yq_platform_windows::slint_ui::stream_present_mode()
        ),
        input.exclusion_note.to_string(),
        match input.rtt_ms.percentile(50.0) {
            Some(ms) => format!("clock rtt p50: {ms:.2} ms"),
            None => "clock rtt p50: n/a (no pong)".to_string(),
        },
        clock_offset_note(input.offset_ns),
        format!(
            "receiver report: received={} decoded={} dropped_stale={} late={}",
            input.receiver_report.received,
            input.receiver_report.decoded,
            input.receiver_report.dropped_stale,
            input.receiver_report.late,
        ),
        // `PROFILE` is only exported to build scripts; debug_assertions
        // distinguishes dev from release for this crate the same way.
        format!(
            "build profile: {}",
            if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            }
        ),
        format!("measured_at_system_ms: {}", unix_ms_now()),
        format!(
            "load: {}",
            std::env::var("YQ_BENCH_LOAD_NOTE")
                .unwrap_or_else(|_| "quiet window skipped".to_string())
        ),
        // 显示器是父进程保持亮着的（`display` 模块），父进程把整行备注交过来；
        // 单独运行这个角色时没有人保持。
        std::env::var("YQ_BENCH_DISPLAY_NOTE")
            .unwrap_or_else(|_| "display: not held (this role ran on its own)".to_string()),
        // 用户输入看门狗（fix B1 重裁）是否武装过：点击场景的运行装不上
        // 看门狗根本不会开点（fail closed），所以这里的点击运行一定 armed。
        crate::click::user_input_watch_note(input.watch_armed),
        primary_display_note(),
        "loopback: same-machine run, internal timestamps only \
         (glass-to-glass ends at render completion, no display scan-out)"
            .to_string(),
    ];
    let mut notes = notes;
    // 铺满检查（F6 评审的重要发现）：四个分解阶段之和偏离 first_frame_ms
    // 超过 1 ms 就写进备注，不再沉默。
    if let (Some(first_frame_ms), Some(stream_ms)) = (first_frame_ms, ff_stream_ms)
        && let Some(gap) = breakdown_tiling_gap(
            first_frame_ms,
            ff_connect_ms,
            ff_decoder_ms,
            ff_start_ms,
            stream_ms,
        )
    {
        notes.push(format!(
            "the first-frame breakdown does not tile first_frame_ms: the four \
             stages sum to {:.1} ms but first_frame_ms is {:.1} ms (gap {gap:+.1} ms)",
            ff_connect_ms + ff_decoder_ms + ff_start_ms + stream_ms,
            first_frame_ms,
        ));
    }
    if clock_included != input.traces.len() {
        // 评审 A-M1：被剔除的原因有两个，备注要都说出来。
        notes.push(format!(
            "{} of {} traces excluded from glass_to_glass_ms and capture_to_recv_ms: \
             the clock estimate was missing or the frame was not confirmed rendered \
             within 200 ms",
            input.traces.len() - clock_included,
            input.traces.len(),
        ));
    }
    // 评审 A4：按迹数统计的 fps 只数“捕获时刻不早于时钟估计时刻”的迹
    // （捕获换算到本钟要减 offset；估计时刻之前的迹本就没有可用的时钟
    // 偏移），分母用同一窗口；门槛（--check）引用的是 frame_interval_ms
    // 中位数推出的 fps，两个数都印、各自标明用途。
    notes.push(
        match (
            input.clock_established,
            input.clock_established_ns,
            input.offset_ns,
        ) {
            (Some(established), Some(established_ns), Some(offset))
                if input.stopped_at.duration_since(established).as_secs_f64() >= 0.5 =>
            {
                let secs = input.stopped_at.duration_since(established).as_secs_f64();
                let counted = input
                    .traces
                    .iter()
                    .filter(|trace| {
                        (trace.capture_ns as i128) - (offset as i128) >= established_ns as i128
                    })
                    .count();
                format!(
                    "fps (trace count, captures at/after the clock-estimate instant): \
                     {:.1} ({} traces / {secs:.1} s)",
                    counted as f64 / secs,
                    counted,
                )
            }
            _ => "fps (trace count): n/a (no usable clock estimate window)".to_string(),
        },
    );
    notes.push(match frame_interval.percentile(50.0) {
        Some(ms) if ms > 0.0 => format!(
            "fps (1000 / frame_interval_ms median): {:.1} — the --check gate uses \
             the frame-interval one",
            1000.0 / ms,
        ),
        _ => "fps (frame_interval_ms median): n/a (no frame-interval samples)".to_string(),
    });
    // 一秒内的合成数超过刷新率，说明没有东西给合成器定节拍：显示器没有扫描输出，
    // 或者桌面上有窗口不等垂直空白就呈现（本基准里是 Immediate 下没有隐匿的主控
    // 窗口，它的呈现又被采集拍进去——实测 60 Hz 上出现过一秒 121 次合成；更早的
    // 两次运行按迹数是每秒 89、108 帧，那时报告还不数合成；窗口自修复 F13 起隐
    // 匿）。这样的运行不代表两台机器的会话，门槛（--check）据此判失败；不超过
    // 刷新率本身说明不了什么。
    notes.push(compositor_note(
        busiest_second_of(input.traces),
        primary_display_refresh_hz(),
    ));
    // 看门狗的作废备注（fix B1 重裁）：有就带上，父报告原样携带，
    // --check 在它上面判不过（crate::report）。
    if let Some(note) = input.user_input_note {
        notes.push(note);
    }

    Report {
        title: format!(
            "controller {}x{} loopback {} s",
            input.width, input.height, input.seconds
        ),
        env: collect_env(),
        network_label: NETWORK_LABEL.to_string(),
        stages,
        notes,
        // --click 的子报告用 extra 把点击记录带给父进程；没有点击记录的
        // 运行整个省去这个字段（父进程读到 None，计划 A 的读者不受影响）。
        extra: if input.clicks.is_empty() {
            None
        } else {
            Some(clicks_to_json(input.clicks))
        },
    }
}

/// The start of the report's clock-offset line: the session's estimate in
/// nanoseconds, `controlled − controller` (`yq_core::clock`) — the number
/// every cross-process subtraction needs, and the one the click scenario's
/// parent converts the pad's stamps with
/// (`crate::click::clock_offset_from_notes`, `crate::click::measure`).
pub(crate) const CLOCK_OFFSET_NOTE: &str = "clock offset: ";

/// The report's clock-offset line (pure): the last offset the session saw,
/// or `n/a` when no pong established one.
fn clock_offset_note(offset_ns: Option<i64>) -> String {
    match offset_ns {
        Some(offset) => format!("{CLOCK_OFFSET_NOTE}{offset} ns (controlled − controller)"),
        None => format!("{CLOCK_OFFSET_NOTE}n/a (no pong)"),
    }
}

/// The tiling check for the first-frame breakdown (pure): the four inside
/// stages (connect, decoder, start, stream) must add up to `first_frame_ms`
/// within a 1 ms tolerance — they are millisecond-rounded subtractions of
/// the same monotonic clock, so sub-millisecond float error is expected.
/// Returns `None` when they tile, `Some(gap)` with
/// `first_frame_ms − sum` when they do not (positive: the stages leave a
/// hole in the interval uncovered; negative: they overlap or overshoot).
fn breakdown_tiling_gap(
    first_frame_ms: f64,
    connect_ms: f64,
    decoder_ms: f64,
    start_ms: f64,
    stream_ms: f64,
) -> Option<f64> {
    let sum = connect_ms + decoder_ms + start_ms + stream_ms;
    let gap = first_frame_ms - sum;
    if gap.abs() <= 1.0 { None } else { Some(gap) }
}

/// The start of every `compositor:` line of the report.
pub(crate) const COMPOSITOR_NOTE_PREFIX: &str = "compositor: ";

/// The `compositor:` line for a run in which nothing paced the compositor.
pub(crate) const UNPACED_NOTE: &str = "compositor: UNPACED";

/// The start of the window note of a run started with `--no-window-exclusion`
/// (`stream --no-window-exclusion`, for looking at the picture): its
/// controller window was neither excluded from the capture nor cloaked, so
/// its own frames reach the compositor and can feed the capture. A report
/// carrying this note fails `--check` on that note alone.
pub(crate) const EXCLUSION_SKIPPED_NOTE: &str =
    "controller window excluded from capture: skipped (--no-window-exclusion)";

/// How many compositions over the display's refresh rate one second may
/// hold before the compositor counts as unpaced: the compositor's stamps
/// wobble a few milliseconds around the refresh grid, so a paced second
/// can show one composition more than the display refreshes.
const PACE_SLACK: usize = 2;

/// How many of `stamps_ns` fall into the busiest half-open one-second
/// window `[t, t + 1 s)`, wherever that window starts. The stamps need not
/// be sorted.
fn busiest_second(stamps_ns: &[u64]) -> usize {
    let mut stamps = stamps_ns.to_vec();
    stamps.sort_unstable();
    let mut busiest = 0;
    let mut first = 0;
    for (last, &stamp) in stamps.iter().enumerate() {
        while stamp - stamps[first] >= 1_000_000_000 {
            first += 1;
        }
        busiest = busiest.max(last + 1 - first);
    }
    busiest
}

/// [`busiest_second`] over the compositor stamps of the traced frames;
/// `None` when no trace carries a stamp.
fn busiest_second_of(traces: &[FrameTrace]) -> Option<usize> {
    let stamps: Vec<u64> = traces
        .iter()
        .map(|trace| trace.capture_ns)
        .filter(|&stamp| stamp > 0)
        .collect();
    (!stamps.is_empty()).then(|| busiest_second(&stamps))
}

/// The report's `compositor:` line (pure). More compositions in one second
/// than the display refreshes — plus [`PACE_SLACK`] for the stamps' wobble
/// — means nothing paced the compositor: either the display was not
/// scanning out, or a window on the captured desktop presents without
/// waiting for the vertical blank (on this bench, for example, the
/// controller's own window under `Immediate` when it is not cloaked — with
/// `--no-window-exclusion`, or after a failed cloak, whose own note fails
/// the run first). Either way the numbers are not a two-machine session's.
/// A count inside the refresh proves nothing about the display (a slow
/// controller stays below it too), so the line only states the count. The
/// check errs both ways only where the reported rate is not the real one:
/// a loop that runs no faster than the display refreshes — on a display of
/// 120 Hz or more — stays inside the refresh and is not caught, and on a
/// variable-refresh display that runs above its reported rate a valid run
/// can be flagged. Without a refresh rate the count is reported and not
/// judged.
fn compositor_note(busiest_second: Option<usize>, refresh_hz: Option<u32>) -> String {
    let Some(busiest) = busiest_second else {
        return format!("{COMPOSITOR_NOTE_PREFIX}n/a (no compositor stamps)");
    };
    match refresh_hz {
        Some(hz) if busiest > hz as usize + PACE_SLACK => format!(
            "{UNPACED_NOTE}: {busiest} compositions in one second on a display reported as \
             {hz} Hz — nothing paced the compositor: the display was not scanning out, or a \
             window on the captured desktop presents without waiting for the vertical blank \
             (on this bench, for example, the controller's own window when it is not \
             cloaked); the numbers \
             do not count"
        ),
        Some(hz) => format!(
            "{COMPOSITOR_NOTE_PREFIX}{busiest} compositions in the busiest second on a display \
             reported as {hz} Hz (not more than it refreshes)"
        ),
        None => format!(
            "{COMPOSITOR_NOTE_PREFIX}{busiest} compositions in the busiest second; the \
             display's refresh rate is unknown, so pacing is not judged"
        ),
    }
}

/// The primary display's refresh rate, when the system reports one.
#[cfg(windows)]
fn primary_display_refresh_hz() -> Option<u32> {
    use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
    use windows::core::PCWSTR;

    let mut devmode = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let queried =
        unsafe { EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut devmode) };
    (queried.as_bool() && devmode.dmDisplayFrequency > 1).then_some(devmode.dmDisplayFrequency)
}

#[cfg(not(windows))]
fn primary_display_refresh_hz() -> Option<u32> {
    None
}

/// The primary display's resolution and refresh rate for the notes.
#[cfg(windows)]
fn primary_display_note() -> String {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

    let (cx, cy) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let hz = primary_display_refresh_hz().map_or_else(|| "?".to_string(), |hz| hz.to_string());
    format!("primary display: {cx}x{cy} @ {hz} Hz")
}

#[cfg(not(windows))]
fn primary_display_note() -> String {
    "primary display: unknown".to_string()
}

/// Shuts the UI thread down under a bound: `UiThread::join` itself cannot
/// time out, so it runs on a waiter thread this function polls. The poll
/// blocks this `block_on` thread for up to 10 s — acceptable here and only
/// here (review A-M4) because this is the very end of the run: the
/// receiver is already joined, the report already written, and no async
/// work is pending on this thread, so nothing can be starved by the
/// sleeps; the blocking-wait discipline is not being bent for the steady
/// state.
fn shutdown_ui(ui: UiThread) -> Result<(), String> {
    ui.shutdown();
    let waiter = std::thread::spawn(move || ui.join());
    let deadline = Instant::now() + Duration::from_secs(10);
    while !waiter.is_finished() {
        if Instant::now() >= deadline {
            return Err("the Slint UI thread did not exit within 10 s".to_string());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    waiter
        .join()
        .map_err(|_| "the UI join thread panicked".to_string())?
}

#[cfg(test)]
mod tests {
    use super::{
        CLOCK_OFFSET_NOTE, FrameTrace, UNPACED_NOTE, breakdown_tiling_gap, busiest_second,
        busiest_second_of, clock_offset_note, compositor_note,
    };

    #[test]
    fn a_tiling_breakdown_passes_the_check() {
        assert_eq!(breakdown_tiling_gap(41.0, 5.0, 6.0, 7.0, 23.0), None);
    }

    #[test]
    fn sub_millisecond_rounding_is_not_a_gap() {
        // 各段都是同一单调钟减法的毫秒换算：亚毫秒的舍入不算不铺满。
        assert_eq!(breakdown_tiling_gap(41.0, 5.2, 6.3, 7.1, 22.7), None);
    }

    #[test]
    fn a_non_tiling_breakdown_reports_the_gap() {
        // F6 评审发现的历史缺陷形状：[connect 完成, 解码器开始] 掉在所有
        // 阶段之外——四段之和 36.0，first_frame 41.0，缺口 +5.0。
        let gap = breakdown_tiling_gap(41.0, 5.0, 6.0, 7.0, 18.0).unwrap_or(f64::NAN);
        assert!((gap - 5.0).abs() < 1e-9, "gap is +5.0 ms, got {gap}");
    }

    /// A 60 Hz stream shows sixty compositions in any second. The window is
    /// counted wherever it starts, not per whole second — two bursts
    /// straddling a whole second are both held by the window that spans
    /// them — and the stamps need not arrive sorted.
    #[test]
    fn the_busiest_second_counts_every_one_second_window() {
        assert_eq!(busiest_second(&[]), 0);
        let refreshed = (0..600u64).map(|i| i * 16_666_667).collect::<Vec<_>>();
        assert_eq!(busiest_second(&refreshed), 60);
        let mut straddling: Vec<u64> = (0..120u64).map(|i| 4_600_000_000 + i * 6_700_000).collect();
        straddling.reverse();
        assert_eq!(busiest_second(&straddling), 120);
    }

    /// Only a trace with a compositor stamp counts: one without (zero) is
    /// left out, and no stamped trace at all is no count.
    #[test]
    fn only_traces_with_a_compositor_stamp_are_counted() {
        let trace = |capture_ns: u64| FrameTrace {
            seq: 0,
            capture_ns,
            header_ns: 0,
            recv_done_ns: 0,
            decode_done_ns: 0,
            submitted_ns: 0,
            render_done_ns: None,
            glass_to_glass_ns: None,
        };
        assert_eq!(busiest_second_of(&[]), None);
        assert_eq!(busiest_second_of(&[trace(0), trace(0)]), None);
        let stamped: Vec<FrameTrace> = (1..=70u64).map(|i| trace(i * 10_000_000)).collect();
        assert_eq!(busiest_second_of(&stamped), Some(70));
        let mut mixed = vec![trace(0)];
        mixed.extend(stamped);
        assert_eq!(busiest_second_of(&mixed), Some(70));
    }

    /// The compositor's line states what was counted and judges only one
    /// way: more compositions in a second than the display refreshes (plus
    /// the stamps' wobble) proves that nothing paced the compositor; fewer
    /// proves nothing about the display, so the line does not claim it.
    /// Without a refresh rate the count is reported and not judged.
    #[test]
    fn the_compositor_line_judges_only_an_excess() {
        assert_eq!(
            compositor_note(Some(62), Some(60)),
            "compositor: 62 compositions in the busiest second on a display reported as \
             60 Hz (not more than it refreshes)"
        );
        assert_eq!(
            compositor_note(Some(146), Some(144)),
            "compositor: 146 compositions in the busiest second on a display reported as \
             144 Hz (not more than it refreshes)"
        );
        let unpaced = compositor_note(Some(63), Some(60));
        assert!(unpaced.starts_with(UNPACED_NOTE), "{unpaced}");
        assert!(
            unpaced.contains("63 compositions in one second"),
            "{unpaced}"
        );
        assert!(
            unpaced.contains("not scanning out") && unpaced.contains("controller's own window"),
            "{unpaced}"
        );
        assert_eq!(
            compositor_note(Some(90), None),
            "compositor: 90 compositions in the busiest second; the display's refresh rate \
             is unknown, so pacing is not judged"
        );
        assert_eq!(
            compositor_note(None, Some(60)),
            "compositor: n/a (no compositor stamps)"
        );
    }

    /// The clock-offset line carries the ns number the click scenario's
    /// parent parses (`crate::click::clock_offset_from_notes`), names its
    /// sign convention, and says n/a without a pong — a line the parse
    /// must not mistake for an estimate.
    #[test]
    fn the_clock_offset_line_carries_the_number_the_parent_parses() {
        assert_eq!(
            clock_offset_note(Some(-744_433_000)),
            "clock offset: -744433000 ns (controlled − controller)"
        );
        assert_eq!(
            crate::click::clock_offset_from_notes(&[clock_offset_note(Some(-744_433_000))]),
            Some(-744_433_000)
        );
        assert_eq!(
            crate::click::clock_offset_from_notes(&[clock_offset_note(None)]),
            None
        );
        assert_eq!(
            crate::click::clock_offset_from_notes(&["clock rtt p50: 0.22 ms".to_string()]),
            None
        );
        assert!(CLOCK_OFFSET_NOTE.starts_with("clock offset: "));
    }
}
