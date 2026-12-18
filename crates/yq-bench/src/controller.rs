//! The `_controller` child role: dials the ticket, builds the Slint window
//! the decoded frames are presented into, runs the real receiver pipeline
//! (accept → read → decode → present) for `--seconds`, and writes the
//! measurement report (all stages plus the fixed note set) to `--report`.
//! The parent picks the scenario's stages from that file. Logs go to
//! stderr only.
//!
//! Timing facts (rulings): the window, the GPU and the endpoint are all
//! up before `t0` — `t0` is taken immediately before `connect_controller`,
//! the moment the app's user would click connect — so `first_frame_ms`
//! (`first render_done_ns − t0` from the receiver's `first_frame` watch)
//! covers connect, decoder, presenter/receiver start, stream start and
//! the first render, exactly what the app's FIRST_FRAME covers. The
//! window-ready time before t0 is reported separately as
//! `ff_before_t0_ms` and stays outside `first_frame_ms`. Glass-to-glass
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
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slint::wgpu_30::wgpu;
use tokio::sync::watch;
use yq_core::clock::monotonic_ns;
use yq_core::media::recv::{FrameTrace, ReceiverConfig, run_receiver};
use yq_core::platform::PlatformError;
use yq_core::protocol::{Capabilities, Codec};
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
use yq_platform_windows::slint_ui::{UiGlobals, UiHandle, UiThread, VideoView, spawn_ui_thread};

/// The decoder pre-build thread's handle (`run` starts it before the
/// runtime; `connect_and_measure` joins it through `spawn_blocking` when
/// the negotiated codec can reuse the pre-built decoder, and drops it on
/// every other path — a detached thread destroys its own product, and no
/// exit waits for it).
type PrebuiltDecoderHandle = std::thread::JoinHandle<Result<MfDecoder, PlatformError>>;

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
/// `globals.queue` clones the presenter must be built on, and the
/// `VideoView`. No presenter yet — it is built on the session thread once
/// the negotiated size is known.
struct UiProducts {
    weak: slint::Weak<BenchControllerWindow>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    view: VideoView,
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

/// The session itself: window and exclusion first (both before t0, see the
/// module header), then dial, measure, and shut the UI down. The endpoint
/// is closed bounded by `session_run` after this returns. Every exit path
/// shuts the UI thread down — including a failed connect with the window
/// already shown.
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
    let ui = spawn_ui_thread(&gpu, move |globals: &UiGlobals| {
        build_window(globals, products_for_build)
    })?;

    let result = async {
        ui.wait_started(Duration::from_secs(30))?;
        let UiProducts {
            weak,
            device,
            queue,
            view,
        } = products
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .ok_or("the UI build did not hand back the window products")?;

        // 窗口已出来：把自己从抓屏里排除（除非明确要求不排除）；失败写进备
        // 注，不中止测量。查找有 2 s 的等待余量：HWND 是事件循环起来之后的
        // 一轮才真正创建的（见 capture_exclude 的模块注释）。
        let exclusion_note = if args.no_window_exclusion {
            "controller window excluded from capture: skipped (--no-window-exclusion)".to_string()
        } else {
            match crate::capture_exclude::exclude_window_from_capture(
                "YQbench controller",
                Duration::from_secs(2),
            ) {
                Ok(()) => "controller window excluded from capture".to_string(),
                Err(e) => format!("controller window excluded from capture: failed: {e}"),
            }
        };
        let before_t0_ns = monotonic_ns();

        // t0 紧贴 connect_controller：此刻窗口、GPU、端点都已就绪——与应用
        // 使用者点下“连接”的那一刻同一时刻。
        let t0 = monotonic_ns();
        let session = Arc::new(
            connect_controller(node, &ticket, caps, 0, None)
                .await
                .map_err(|e| format!("connecting: {e}"))?,
        );
        let connect_done_ns = monotonic_ns();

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
        // join 是阻塞调用，丢给 blocking 线程；线程 panic 按错误处理，不是
        // unwrap。不可用（其他编解码器）就按协商出的编解码器和尺寸现建——
        // 与从前一样；预建句柄就地丢弃，没有路径等它。
        let decoder_started_ns = monotonic_ns();
        let decoder = if can_reuse_prebuilt(welcome.codec) {
            tokio::task::spawn_blocking(move || decoder_build.join())
                .await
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
            ui.window().request_redraw();
        }
    };
    let weak = ui.as_weak();
    let set_stats = move |text: String| {
        if let Some(ui) = weak.upgrade() {
            ui.set_stats(text.into());
        }
    };
    ui.show().map_err(|e| format!("showing the window: {e}"))?;

    let video_view = VideoView::new(ui.window(), show_frame, set_stats);
    *products.lock().unwrap_or_else(|e| e.into_inner()) = Some(UiProducts {
        weak: ui.as_weak(),
        device: globals.device.clone(),
        queue: globals.queue.clone(),
        view: video_view,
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
    let receiver_started_ns = monotonic_ns();
    let receiver = run_receiver(
        Arc::clone(session),
        decoder,
        presenter,
        ReceiverConfig::default(),
    )
    .map_err(|_| "run_receiver must be called inside a runtime".to_string())?;
    let receiver_ready_ns = monotonic_ns();

    let started = Instant::now();
    let duration = Duration::from_secs(m.args.seconds);
    let mut rtt_ms = Samples::new();
    let mut clock_established: Option<Instant> = None;
    // 同一时刻的本进程单调钟读数（ns）：与迹的捕获时刻（换算到本钟）比较用。
    let mut clock_established_ns: Option<u64> = None;
    let mut offset_ns: Option<i64> = None;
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
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let stopped_at = Instant::now();

    // first_frame 是 watch 的一次性值：用 watch API 等它，不轮询。
    let mut first_frame = receiver.first_frame.clone();
    let first_render_ns = wait_first_frame(&mut first_frame, Duration::from_secs(10)).await;

    receiver.stop();
    let traces = receiver.drain_traces();
    let receiver_report = receiver.snapshot.borrow().report.clone();
    tokio::time::timeout(Duration::from_secs(45), receiver.join())
        .await
        .map_err(|_| "the receiver join timed out after 45 s".to_string())?
        .map_err(|e| format!("the receiver gave up: {e}"))?;
    tracing::info!(frames = traces.len(), "receiver finished");

    let clock = session.clock();
    let report = build_report(ReportInput {
        width: session.welcome().width,
        height: session.welcome().height,
        seconds: m.args.seconds,
        t0: m.t0,
        connect_done_ns: m.connect_done_ns,
        decoder_started_ns: m.decoder_started_ns,
        decoder_ready_ns: m.decoder_ready_ns,
        receiver_started_ns,
        receiver_ready_ns,
        before_t0_ns: m.before_t0_ns,
        entered_ns: m.entered_ns,
        traces: &traces,
        first_render_ns,
        offset_ns: offset_ns.or(clock.offset_ns),
        rtt_ms: &rtt_ms,
        clock_established,
        clock_established_ns,
        stopped_at,
        route: m.route,
        exclusion_note: m.exclusion_note,
        receiver_report: &receiver_report,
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
    receiver_started_ns: u64,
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
/// The breakdown tiles the interval t0 → first render: `ff_connect_ms`
/// (t0 → connect returned), `ff_decoder_ms` (decoder build started →
/// ready), `ff_start_ms` (decoder ready → `run_receiver` returned),
/// `ff_stream_ms` (receiver started → first frame rendered); the four add
/// up to `first_frame_ms`. `ff_before_t0_ms` (entry of `run` → window
/// shown and excluded) lies before t0 and must stay outside.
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
    let ff_stream_ms = input
        .first_render_ns
        .map(|render| ms_between(input.receiver_started_ns, render));
    if let Some(first_render_ns) = input.first_render_ns {
        let ms = ms_between(input.t0, first_render_ns);
        let mut first_frame = Samples::new();
        first_frame.push(ms);
        stages.push(StageStat::new("first_frame_ms", "ms", &first_frame));
    }
    stages.push(single_sample_stage(
        "ff_connect_ms",
        ms_between(input.t0, input.connect_done_ns),
    ));
    stages.push(single_sample_stage(
        "ff_decoder_ms",
        ms_between(input.decoder_started_ns, input.decoder_ready_ns),
    ));
    stages.push(single_sample_stage(
        "ff_start_ms",
        ms_between(input.decoder_ready_ns, input.receiver_ready_ns),
    ));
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
        input.exclusion_note.to_string(),
        match input.rtt_ms.percentile(50.0) {
            Some(ms) => format!("clock rtt p50: {ms:.2} ms"),
            None => "clock rtt p50: n/a (no pong)".to_string(),
        },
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
        primary_display_note(),
        "loopback: same-machine run, internal timestamps only \
         (glass-to-glass ends at render completion, no display scan-out)"
            .to_string(),
    ];
    let mut notes = notes;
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

    Report {
        title: format!(
            "controller {}x{} loopback {} s",
            input.width, input.height, input.seconds
        ),
        env: collect_env(),
        network_label: NETWORK_LABEL.to_string(),
        stages,
        notes,
    }
}

/// The primary display's resolution and refresh rate for the notes.
#[cfg(windows)]
fn primary_display_note() -> String {
    use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    use windows::core::PCWSTR;

    let (cx, cy) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let mut devmode = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let queried =
        unsafe { EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut devmode) };
    let hz = if queried.as_bool() && devmode.dmDisplayFrequency > 1 {
        devmode.dmDisplayFrequency.to_string()
    } else {
        "?".to_string()
    };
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
