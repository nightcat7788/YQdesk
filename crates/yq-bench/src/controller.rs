//! The `_controller` child role: dials the ticket, builds the Slint window
//! the decoded frames are presented into, runs the real receiver pipeline
//! (accept → read → decode → present) for `--seconds`, and writes the
//! measurement report (all stages plus the fixed note set) to `--report`.
//! The parent picks the scenario's stages from that file. Logs go to
//! stderr only.
//!
//! Timing facts (rulings): `t0` is taken immediately before
//! `connect_controller`; `first_frame_ms` is `first render_done_ns − t0`
//! from the receiver's `first_frame` watch; glass-to-glass uses the
//! trace's own `glass_to_glass_ns` (`render_done − capture + clock
//! offset`, same convention as `yq_core::media::recv`). The presenter gets
//! the same wgpu device/queue clones Slint renders with, handed out of the
//! UI `build` closure through a shared cell; the overlay text is updated
//! through `slint::invoke_from_event_loop` every 100 ms because the
//! `VideoView` is consumed by value.

use std::io::ErrorKind;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use yq_core::clock::monotonic_ns;
use yq_core::media::recv::{FrameTrace, ReceiverConfig, run_receiver};
use yq_core::protocol::{Capabilities, Codec};
use yq_core::stats::{Samples, StageStat};
use yq_core::ticket::Ticket;
use yq_core::transport::controller::{ControllerSession, connect_controller};
use yq_core::transport::{EndpointConfig, NodeEndpoint, RelayOpt, build_endpoint};
use yq_platform_windows::dpi::enable_per_monitor_v2;
use yq_platform_windows::gpu::Gpu;
use yq_platform_windows::media::controller_decoder;
use yq_platform_windows::present::{ImportRoute, SlintPresenter};
use yq_platform_windows::slint_ui::{UiGlobals, UiHandle, UiThread, VideoView, spawn_ui_thread};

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
/// handle for the overlay, and the presenter together with its selected
/// import route.
struct UiProducts {
    weak: slint::Weak<BenchControllerWindow>,
    presenter: SlintPresenter,
    route: ImportRoute,
}

/// Entry point of the `_controller` child role.
pub(crate) fn run(args: ControllerArgs) -> Result<(), String> {
    crate::install_child_tracing();
    // DPI 感知必须发生在任何窗口创建之前。
    enable_per_monitor_v2().map_err(|e| format!("enabling per-monitor-v2 DPI: {e}"))?;

    let ticket_text = wait_for_ticket(&args.ticket_file, Duration::from_secs(60))?;
    let ticket = Ticket::decode_from_string(&ticket_text)
        .map_err(|e| format!("decoding the ticket: {e}"))?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;
    rt.block_on(session_run(ticket, args))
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

async fn session_run(ticket: Ticket, args: ControllerArgs) -> Result<(), String> {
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
    let outcome = connect_and_measure(&node, ticket, args).await;
    crate::close_endpoint(&node).await;
    outcome
}

/// The session itself: dial, measure, shut the UI down. The endpoint is
/// closed bounded by `session_run` after this returns.
async fn connect_and_measure(
    node: &NodeEndpoint,
    ticket: Ticket,
    args: ControllerArgs,
) -> Result<(), String> {
    let caps = Capabilities {
        codecs: vec![Codec::H264.as_u8()],
        max_width: 3840,
        max_height: 2160,
    };
    let t0 = monotonic_ns();
    let session = Arc::new(
        connect_controller(node, &ticket, caps, 0, None)
            .await
            .map_err(|e| format!("connecting: {e}"))?,
    );

    let welcome = session.welcome();
    tracing::info!(
        codec = ?welcome.codec,
        width = welcome.width,
        height = welcome.height,
        "connected; the controlled side offered its stream"
    );
    let (width, height) = (u32::from(welcome.width), u32::from(welcome.height));

    let (gpu, decoder) = {
        let (codec, w, h) = (welcome.codec, welcome.width, welcome.height);
        tokio::task::spawn_blocking(move || controller_decoder(codec, w, h))
            .await
            .map_err(|e| format!("the decoder build task failed: {e}"))?
            .map_err(|e| format!("building the decoder: {e}"))?
    };

    // UI products travel from the event-loop thread through this cell.
    let products: Arc<Mutex<Option<UiProducts>>> = Arc::new(Mutex::new(None));
    let products_for_build = Arc::clone(&products);
    let gpu_for_build = gpu.clone();
    let ui = spawn_ui_thread(&gpu, move |globals: &UiGlobals| {
        build_window(&gpu_for_build, globals, width, height, products_for_build)
    })?;
    ui.wait_started(Duration::from_secs(30))?;
    let products = products
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .ok_or("the UI build did not hand back the presenter")?;
    let UiProducts {
        weak,
        presenter,
        route,
    } = products;

    // 窗口已出来：把自己从抓屏里排除（除非明确要求不排除）；失败写进备注，
    // 不中止测量。
    let exclusion_note = if args.no_window_exclusion {
        "controller window excluded from capture: skipped (--no-window-exclusion)".to_string()
    } else {
        match crate::capture_exclude::exclude_window_from_capture("YQbench controller") {
            Ok(()) => "controller window excluded from capture".to_string(),
            Err(e) => format!("controller window excluded from capture: failed: {e}"),
        }
    };

    let result = run_measurement(
        &session,
        decoder,
        presenter,
        Measurement {
            args: &args,
            route,
            weak: &weak,
            t0,
            exclusion_note: &exclusion_note,
        },
    )
    .await;
    let ui_result = shutdown_ui(ui);
    match result {
        Err(e) => Err(e),
        Ok(()) => ui_result,
    }
}

/// Creates the bench window on the event-loop thread: physical-pixel size
/// equal to the encoded size, exactly one `VideoView` (the rendering
/// notifier is a single slot per window), and the presenter built with the
/// same `UiGlobals.device`/`queue` clones Slint renders with. The products
/// leave through `products` because `SlintPresenter` must move to the
/// decode thread and the weak handle to the session loop.
fn build_window(
    gpu: &Gpu,
    globals: &UiGlobals,
    width: u32,
    height: u32,
    products: Arc<Mutex<Option<UiProducts>>>,
) -> Result<Box<dyn UiHandle>, String> {
    let ui = BenchControllerWindow::new().map_err(|e| format!("creating the component: {e}"))?;
    // 物理像素：开了每显示器 DPI 感知后逻辑像素和物理像素不相等。
    ui.window()
        .set_size(slint::WindowSize::Physical(slint::PhysicalSize {
            width,
            height,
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
    let presenter = SlintPresenter::new(
        gpu,
        globals.device.clone(),
        globals.queue.clone(),
        width,
        height,
        Box::new(video_view),
    )
    .map_err(|e| format!("building the presenter: {e}"))?;
    let route = presenter.route();
    *products.lock().unwrap_or_else(|e| e.into_inner()) = Some(UiProducts {
        weak: ui.as_weak(),
        presenter,
        route,
    });
    Ok(Box::new(BenchWindowHandle { weak: ui.as_weak() }))
}

/// Everything `run_measurement` needs beyond the pipeline pieces; one
/// struct keeps the call readable (and under the argument limit).
struct Measurement<'a> {
    args: &'a ControllerArgs,
    route: ImportRoute,
    weak: &'a slint::Weak<BenchControllerWindow>,
    t0: u64,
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

/// Assembles the child's report: the stream stages plus `first_frame_ms`
/// (the parent picks the scenario's subset) and the fixed note set.
/// Traces whose `glass_to_glass_ns` is `None` (no clock estimate yet, or
/// not rendered within 200 ms) stay out of the clock-dependent stages
/// (`glass_to_glass_ms`, `capture_to_recv_ms`) and are counted in a note.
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
    if let Some(first_render_ns) = input.first_render_ns {
        let ms = ((first_render_ns as i128) - (input.t0 as i128)).max(0) as f64 / 1e6;
        let mut first_frame = Samples::new();
        first_frame.push(ms);
        stages.push(StageStat::new("first_frame_ms", "ms", &first_frame));
    }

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
