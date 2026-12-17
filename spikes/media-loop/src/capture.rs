//! Capture abstraction shared by every screen source plus the
//! `--mode capture` measurement loop. Sources hand out BGRA D3D11 textures
//! on the render GPU; the numbers this mode reports are what the later
//! convert/encode/present stages are sized against.

use std::error::Error;
use std::time::{Duration, Instant};

use windows::Graphics::Capture::Direct3D11CaptureFrame;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

use spike_common::{Report, Samples, StageStat, collect_env, now_ms, write_json};

use crate::anim_window::AnimWindow;
use crate::args::Args;
use crate::capture_dxgi::DxgiCapture;
use crate::capture_wgc::WgcCapture;
use crate::d3d11;

/// One frame straight from the screen source.
pub struct CapturedFrame {
    /// BGRA texture on the render GPU, as delivered by the capture API.
    /// For WGC the held frame keeps one of the capture pool's buffers
    /// checked out; for DXGI the texture is the owned copy of the
    /// duplicated desktop image (see `capture_dxgi`). Either way a live
    /// `CapturedFrame` pins capture resources - hold at most one at a time.
    pub texture: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
    /// When the source produced the frame, converted onto this process's
    /// `Instant` clock (see `instant_from_qpc_100ns` for the mapping).
    /// Never earlier than the session's creation; may rarely postdate
    /// `received_at`, in which case a saturating latency reads as zero.
    pub captured_at: Instant,
    /// When `next_frame` handed the texture to the caller.
    pub received_at: Instant,
    /// True when `captured_at` is the source's own presentation stamp (WGC
    /// `SystemRelativeTime`, DXGI `LastPresentTime`); false when the stamp
    /// was missing and the receive instant had to stand in.
    pub from_last_present: bool,
    /// The live WinRT capture frame (WGC only). It keeps the pool buffer
    /// that backs `texture` checked out until this `CapturedFrame` is
    /// dropped; DXGI sets `None` because its texture is an owned copy.
    #[allow(dead_code)] // never read; kept for its Drop side effect only
    pub(crate) frame: Option<Direct3D11CaptureFrame>,
}

pub trait Capture {
    fn size(&self) -> (u32, u32);
    fn next_frame(&mut self, timeout: Duration) -> windows::core::Result<Option<CapturedFrame>>;

    /// Stamp clamps seen so far: (stamps that predated session creation and
    /// were clamped to the origin instant, stamps that postdated the receive
    /// instant and therefore read as a saturating zero latency).
    fn stamp_clamp_counts(&self) -> (u64, u64) {
        (0, 0)
    }

    /// Frames that arrived without a presentation stamp (DXGI pointer-only
    /// updates) and were therefore not returned at all.
    fn pointer_only_skips(&self) -> u64 {
        0
    }
}

/// Calibration pair recorded once per capture session: the session's
/// position on this process's `Instant` timeline, and the same moment as a
/// QPC timestamp normalized to 100ns units. Both WGC `SystemRelativeTime`
/// and DXGI `LastPresentTime` count in 100ns units on the QPC clock, so one
/// pair serves both back-ends.
pub type QpcOrigin = (Instant, i128);

/// Reads `QueryPerformanceCounter` paired with `Instant::now()`, back to
/// back, right before a capture session starts. On Windows both clocks
/// share the QPC tick source, so this pair converts every stamp the session
/// produces afterwards onto the process `Instant` timeline.
pub fn qpc_origin_pair() -> windows::core::Result<QpcOrigin> {
    let mut freq = 0i64;
    let mut qpc = 0i64;
    unsafe {
        QueryPerformanceFrequency(&mut freq)?;
        QueryPerformanceCounter(&mut qpc)?;
    }
    let origin_100ns = (qpc as i128) * 10_000_000 / freq as i128;
    Ok((Instant::now(), origin_100ns))
}

/// Converts one capture stamp in QPC 100ns units onto the process `Instant`
/// clock using the session's calibration pair. Returns the instant plus
/// whether it was clamped: a stamp that predates session creation (only
/// possible in the first moments) is clamped to the origin. A stamp that
/// *postdates* receipt is not and cannot be fixed here; downstream
/// `received_at - captured_at` saturates to zero for those, and callers
/// count them in `Capture::stamp_clamp_counts`.
pub fn instant_from_qpc_100ns(origin: QpcOrigin, stamp_100ns: i128) -> (Instant, bool) {
    let delta_100ns = stamp_100ns - origin.1;
    let clamped = delta_100ns < 0;
    let delta_ns = (delta_100ns.max(0) * 100) as u64;
    (origin.0 + Duration::from_nanos(delta_ns), clamped)
}

/// How the measurement loop paces the animation window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickMode {
    /// Tick every 2ms on a fixed schedule (the default).
    Fixed,
    /// One `DwmFlush()` (blocks until the compositor finishes the next
    /// frame), then one animation tick, then polls with a 1ms timeout until
    /// that cycle's frame arrives; DWM itself paces the loop at vsync.
    DwmFlush,
}

fn parse_tick_mode(value: &str) -> Result<TickMode, String> {
    match value {
        "fixed" => Ok(TickMode::Fixed),
        "dwmflush" => Ok(TickMode::DwmFlush),
        other => Err(format!(
            "unknown --tick value {other:?}; use fixed or dwmflush"
        )),
    }
}

/// `--mode capture`: capture the chosen monitor for `--seconds` while an
/// `AnimWindow` keeps the screen changing, and report how often frames
/// arrive and how late each one is when we get it.
pub fn run_capture(args: &Args) -> Result<(), Box<dyn Error>> {
    let tick_mode = parse_tick_mode(&args.tick)?;
    let gpu = d3d11::pick_render_gpu()?;
    let adapter_name = d3d11::adapter_name(&gpu.adapter);
    println!("render gpu: {adapter_name}");

    let mut cap: Box<dyn Capture> = match args.source.as_str() {
        "wgc" => Box::new(WgcCapture::new(&gpu, args.monitor)?),
        "dxgi" => Box::new(DxgiCapture::new(&gpu, args.monitor)?),
        other => return Err(format!("unknown capture source {other:?}").into()),
    };
    run_capture_loop(args, &gpu, &adapter_name, tick_mode, cap.as_mut())
}

/// Aggregated per-call measurements of one capture run.
#[derive(Default)]
struct CaptureStats {
    frame_interval: Samples,
    capture_latency: Samples,
    capture_poll: Samples,
    capture_poll_hit: Samples,
    poll_expiries: usize,
    size_mismatches: usize,
    prev_captured: Option<Instant>,
}

impl CaptureStats {
    /// One timed `next_frame` call: pushes the poll block time for every
    /// call (expired or not) and the interval/latency numbers for returned
    /// frames. Returns whether a frame arrived.
    fn measure(
        &mut self,
        cap: &mut dyn Capture,
        expected_size: (u32, u32),
        timeout: Duration,
    ) -> windows::core::Result<bool> {
        let t0 = Instant::now();
        let frame = cap.next_frame(timeout)?;
        let poll_ms = now_ms(t0);
        // The brief's capture_poll_ms is the block time of EVERY
        // next_frame call, timed out or not; capture_poll_hit_ms keeps the
        // returned-a-frame view alongside it.
        self.capture_poll.push(poll_ms);
        let Some(f) = frame else {
            self.poll_expiries += 1;
            return Ok(false);
        };
        self.capture_poll_hit.push(poll_ms);
        if (f.width, f.height) != expected_size {
            self.size_mismatches += 1;
        }
        if let Some(prev) = self.prev_captured {
            self.frame_interval
                .push((f.captured_at - prev).as_secs_f64() * 1000.0);
        }
        self.prev_captured = Some(f.captured_at);
        // Saturating on purpose: a compositor stamp can postdate receipt.
        // Such frames record as zero latency instead of panicking, and
        // `stamp_clamp_counts` reports how many.
        self.capture_latency.push(
            f.received_at
                .saturating_duration_since(f.captured_at)
                .as_secs_f64()
                * 1000.0,
        );
        Ok(true)
    }
}

/// The measurement loop both capture sources share: keep the screen
/// changing at the chosen pacing, poll the source, and aggregate the three
/// brief metrics plus the poll block time.
fn run_capture_loop(
    args: &Args,
    gpu: &d3d11::Gpu,
    adapter_name: &str,
    tick_mode: TickMode,
    cap: &mut dyn Capture,
) -> Result<(), Box<dyn Error>> {
    let source = args.source.as_str();
    let mut win = AnimWindow::new(320, 240)?;
    let (cap_w, cap_h) = cap.size();
    println!(
        "capturing monitor {} at {cap_w}x{cap_h} (source: {source}, tick: {tick_mode:?})",
        args.monitor
    );

    let mut stats = CaptureStats::default();

    let started = Instant::now();
    let total = Duration::from_secs(args.seconds as u64);
    // Fixed mode ticks the animation on a sub-vsync cadence instead of once
    // per received frame: a paint phase-locked to frame arrival only
    // refreshes every other compositor frame (30Hz captures on a 60Hz
    // screen). Many ticks per vsync keep the compositor supplied with fresh
    // content. The same bound on each poll keeps the loop on its tick
    // schedule. DwmFlush mode polls with a short timeout so the DwmFlush
    // call itself stays the pacer.
    let tick_every = Duration::from_millis(2);
    let poll_timeout = match tick_mode {
        TickMode::Fixed => Duration::from_millis(2),
        TickMode::DwmFlush => Duration::from_millis(1),
    };
    // DwmFlush-mode safety bound: stop polling a cycle that produced no
    // frame after a few vsync periods and go back to flushing, so a stuck
    // source cannot hang the run.
    let dwm_cycle_bound = Duration::from_millis(50);
    let mut next_tick = started;
    let mut tick = 0u32;
    'run: loop {
        if started.elapsed() >= total {
            break 'run;
        }
        match tick_mode {
            TickMode::Fixed => {
                if Instant::now() >= next_tick {
                    win.tick(tick);
                    tick += 1;
                    next_tick += tick_every;
                }
                win.pump_events();
                stats.measure(cap, (cap_w, cap_h), poll_timeout)?;
            }
            TickMode::DwmFlush => {
                // Blocks until the compositor finishes the next frame; the
                // call itself paces the loop at the display's refresh rate.
                unsafe { DwmFlush() }.map_err(|e| format!("DwmFlush failed: {e}"))?;
                win.tick(tick);
                tick += 1;
                win.pump_events();
                let flush_at = Instant::now();
                while flush_at.elapsed() < dwm_cycle_bound {
                    if started.elapsed() >= total {
                        break 'run;
                    }
                    if stats.measure(cap, (cap_w, cap_h), poll_timeout)? {
                        break;
                    }
                }
            }
        }
    }

    let (origin_clamps, after_receipt) = cap.stamp_clamp_counts();
    let pointer_only = cap.pointer_only_skips();

    let stages = vec![
        StageStat::new("frame_interval_ms", "ms", &stats.frame_interval),
        StageStat::new("capture_latency_ms", "ms", &stats.capture_latency),
        StageStat::new("capture_poll_ms", "ms", &stats.capture_poll),
        StageStat::new("capture_poll_hit_ms", "ms", &stats.capture_poll_hit),
    ];
    let env = collect_env();
    let on_ac = env.get("on_ac").and_then(|v| v.as_bool()).unwrap_or(false);
    let anim_note = match tick_mode {
        TickMode::Fixed => format!(
            "anim window: 320x240 logical (process is not DPI-aware), ticked \
             every {}ms so every compositor frame carries fresh content",
            tick_every.as_millis()
        ),
        TickMode::DwmFlush => format!(
            "anim window: 320x240 logical (process is not DPI-aware), one tick \
             immediately after each DwmFlush() completes (one tick per \
             compositor frame), then polled with a {}ms timeout until that \
             cycle's frame arrives or {}ms elapse",
            poll_timeout.as_millis(),
            dwm_cycle_bound.as_millis()
        ),
    };
    let mut notes = vec![
        format!(
            "source: {source}, tick mode: {tick_mode:?}, monitor: {}, capture \
             size: {cap_w}x{cap_h}",
            args.monitor
        ),
        anim_note,
        format!(
            "duration: {}s, next_frame timeout: {}ms, poll calls that expired \
             without a frame: {}",
            args.seconds,
            poll_timeout.as_millis(),
            stats.poll_expiries
        ),
        format!(
            "captured_at clamps: {origin_clamps} stamps predated session \
             creation (clamped to the origin instant), {after_receipt} \
             stamps postdated receipt (their latency saturates to 0)"
        ),
        format!(
            "frames whose size differs from the capture size: {}",
            stats.size_mismatches
        ),
        format!(
            "measured under concurrent load: other phase 0 agents were \
             building and measuring on this machine in parallel"
        ),
    ];
    if source == "dxgi" {
        notes.push(format!(
            "pointer-only updates skipped: {pointer_only} AcquireNextFrame \
             calls returned LastPresentTime=0 (cursor or metadata-only \
             change); they are released and dropped, so every counted frame \
             carries the compositor's stamp (from_last_present = true)"
        ));
        notes.push(
            "dxgi capture_latency_ms includes the per-frame safety CopyResource \
             into an owned texture plus a full GPU wait (the duplicated image \
             is only valid until ReleaseFrame), so it runs a little above the \
             WGC path by that copy cost"
                .to_string(),
        );
    }
    notes.push(format!(
        "render adapter: {adapter_name} (vendor 0x{:04x})",
        gpu.adapter.VendorId
    ));
    notes.push(format!(
        "power: {}",
        if on_ac { "AC" } else { "battery or unknown" }
    ));
    notes.push(format!(
        "build profile: {}",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }
    ));
    notes.push(
        "frame_interval_ms: delta of consecutive captured_at stamps; \
         capture_latency_ms: received_at - captured_at computed with \
         saturating_duration_since, so stamps that postdate receipt read as \
         zero (counted in the clamp note above); capture_poll_ms: time \
         blocked inside every next_frame call, timeouts included; \
         capture_poll_hit_ms: same, calls that returned a frame only"
            .to_string(),
    );
    let report = Report {
        title: format!("media-loop capture {source} {cap_w}x{cap_h}"),
        env,
        network_label: "none".to_string(),
        stages,
        notes,
    };
    if let Some(parent) = args.out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_json(&args.out, &report)?;

    for s in &report.stages {
        println!(
            "{:<22} n={} p50={:.3?}ms p95={:.3?}ms mean={:.3?}ms",
            s.name, s.count, s.p50, s.p95, s.mean
        );
    }
    println!(
        "captured_at clamps: {origin_clamps} stamps before session creation, \
         {after_receipt} stamps after receipt (latency recorded as 0)"
    );
    if source == "dxgi" {
        println!("pointer-only updates skipped: {pointer_only}");
    }
    println!("report: {}", args.out.display());
    Ok(())
}
