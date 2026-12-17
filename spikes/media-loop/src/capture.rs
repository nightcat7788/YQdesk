//! Capture abstraction shared by every screen source plus the
//! `--mode capture` measurement loop. Sources hand out BGRA D3D11 textures
//! on the render GPU; the numbers this mode reports are what the later
//! convert/encode/present stages are sized against.

use std::error::Error;
use std::time::{Duration, Instant};

use windows::Graphics::Capture::Direct3D11CaptureFrame;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;

use spike_common::{Report, Samples, StageStat, collect_env, now_ms, write_json};

use crate::anim_window::AnimWindow;
use crate::args::Args;
use crate::capture_wgc::WgcCapture;
use crate::d3d11;

/// One frame straight from the screen source.
pub struct CapturedFrame {
    /// BGRA texture on the render GPU, as delivered by the capture API.
    /// Valid only while this `CapturedFrame` is alive: the held frame keeps
    /// one of the capture pool's buffers checked out, so a live
    /// `CapturedFrame` occupies one pool buffer - hold at most one at a
    /// time (the pool has two; holding two stalls `next_frame`).
    pub texture: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
    /// When the compositor produced the frame, converted onto this
    /// process's `Instant` clock (see `capture_wgc` for the mapping).
    /// Never earlier than the session's creation; may rarely postdate
    /// `received_at`, in which case a saturating latency reads as zero.
    pub captured_at: Instant,
    /// When `next_frame` handed the texture to the caller.
    pub received_at: Instant,
    /// The live WinRT capture frame. It keeps the pool buffer that backs
    /// `texture` checked out until this `CapturedFrame` is dropped.
    #[allow(dead_code)] // never read; kept for its Drop side effect only
    pub(crate) frame: Direct3D11CaptureFrame,
}

pub trait Capture {
    fn size(&self) -> (u32, u32);
    fn next_frame(&mut self, timeout: Duration) -> windows::core::Result<Option<CapturedFrame>>;
}

/// `--mode capture`: capture the chosen monitor for `--seconds` while an
/// `AnimWindow` keeps the screen changing, and report how often frames
/// arrive and how late each one is when we get it.
pub fn run_capture(args: &Args) -> Result<(), Box<dyn Error>> {
    match args.source.as_str() {
        "wgc" => run_wgc(args),
        // DXGI desktop duplication lands with Task 5.
        "dxgi" => Err("capture source dxgi arrives with Task 5; use --source wgc".into()),
        other => Err(format!("unknown capture source {other:?}").into()),
    }
}

fn run_wgc(args: &Args) -> Result<(), Box<dyn Error>> {
    let gpu = d3d11::pick_render_gpu()?;
    let adapter_name = d3d11::adapter_name(&gpu.adapter);
    println!("render gpu: {adapter_name}");

    let mut win = AnimWindow::new(320, 240)?;
    let mut cap = WgcCapture::new(&gpu, args.monitor)?;
    let (cap_w, cap_h) = cap.size();
    println!("capturing monitor {} at {cap_w}x{cap_h}", args.monitor);

    let mut frame_interval = Samples::new();
    let mut capture_latency = Samples::new();
    let mut capture_poll = Samples::new();
    let mut capture_poll_hit = Samples::new();

    let started = Instant::now();
    let total = Duration::from_secs(args.seconds as u64);
    // Tick the animation on a fixed sub-vsync cadence instead of once per
    // received frame: a paint phase-locked to frame arrival only refreshes
    // every other compositor frame (30Hz captures on a 60Hz screen). Many
    // ticks per vsync keep the compositor supplied with fresh content. The
    // same bound on each poll keeps the loop on its tick schedule.
    let tick_every = Duration::from_millis(2);
    let poll_timeout = Duration::from_millis(2);
    let mut next_tick = started;
    let mut prev_captured: Option<Instant> = None;
    let mut poll_expiries = 0usize;
    let mut size_mismatches = 0usize;
    let mut tick = 0u32;
    loop {
        if started.elapsed() >= total {
            break;
        }
        if Instant::now() >= next_tick {
            win.tick(tick);
            tick += 1;
            next_tick += tick_every;
        }
        win.pump_events();

        let t0 = Instant::now();
        let frame = cap.next_frame(poll_timeout)?;
        let poll_ms = now_ms(t0);
        // The brief's capture_poll_ms is the block time of EVERY
        // next_frame call, timed out or not; capture_poll_hit_ms keeps the
        // returned-a-frame view alongside it.
        capture_poll.push(poll_ms);
        match frame {
            Some(f) => {
                capture_poll_hit.push(poll_ms);
                if (f.width, f.height) != (cap_w, cap_h) {
                    size_mismatches += 1;
                }
                if let Some(prev) = prev_captured {
                    frame_interval.push((f.captured_at - prev).as_secs_f64() * 1000.0);
                }
                prev_captured = Some(f.captured_at);
                // Saturating on purpose: a compositor stamp can postdate
                // receipt. Such frames record as zero latency instead of
                // panicking, and `stamp_clamp_counts` reports how many.
                capture_latency.push(
                    f.received_at
                        .saturating_duration_since(f.captured_at)
                        .as_secs_f64()
                        * 1000.0,
                );
            }
            None => poll_expiries += 1,
        }
    }

    let (origin_clamps, after_receipt) = cap.stamp_clamp_counts();

    let stages = vec![
        StageStat::new("frame_interval_ms", "ms", &frame_interval),
        StageStat::new("capture_latency_ms", "ms", &capture_latency),
        StageStat::new("capture_poll_ms", "ms", &capture_poll),
        StageStat::new("capture_poll_hit_ms", "ms", &capture_poll_hit),
    ];
    let env = collect_env();
    let on_ac = env.get("on_ac").and_then(|v| v.as_bool()).unwrap_or(false);
    let notes = vec![
        format!(
            "source: wgc, monitor: {}, capture size: {cap_w}x{cap_h}",
            args.monitor
        ),
        format!(
            "anim window: 320x240 logical (process is not DPI-aware), ticked \
             every {}ms so every compositor frame carries fresh content",
            tick_every.as_millis()
        ),
        format!(
            "duration: {}s, next_frame timeout: {}ms, poll calls that expired \
             without a frame: {poll_expiries}",
            args.seconds,
            poll_timeout.as_millis()
        ),
        format!(
            "captured_at clamps: {origin_clamps} stamps predated session \
             creation (clamped to the origin instant), {after_receipt} \
             stamps postdated receipt (their latency saturates to 0)"
        ),
        format!("frames whose size differs from the capture size: {size_mismatches}"),
        format!(
            "render adapter: {adapter_name} (vendor 0x{:04x})",
            gpu.adapter.VendorId
        ),
        format!("power: {}", if on_ac { "AC" } else { "battery or unknown" }),
        format!(
            "build profile: {}",
            if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            }
        ),
        "frame_interval_ms: delta of consecutive captured_at stamps; \
         capture_latency_ms: received_at - captured_at computed with \
         saturating_duration_since, so stamps that postdate receipt read as \
         zero (counted in the clamp note above); capture_poll_ms: time \
         blocked inside every next_frame call, timeouts included; \
         capture_poll_hit_ms: same, calls that returned a frame only"
            .to_string(),
    ];
    let report = Report {
        title: format!("media-loop capture wgc {cap_w}x{cap_h}"),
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
    println!("report: {}", args.out.display());
    Ok(())
}
