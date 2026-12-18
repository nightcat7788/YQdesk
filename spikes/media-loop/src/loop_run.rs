//! `--mode loop`: the full media chain per frame - capture (or a synthetic
//! NV12 pattern) -> BGRA->NV12 conversion -> hardware encode -> hardware
//! decode -> on-screen present - with six timestamps per frame and the
//! per-stage deltas the conclusions document is built from.
//!
//! Per frame (controller ruling, addendum "What the loop does per frame"):
//! `captured` -> BGRA (owned copy) -> `ColorConverter::bgra_to_nv12` (scaled
//! to the target size) -> `MfEncoder::submit` + `wait_output` (single frame
//! in flight - the Intel MFT accepts one at a time) -> `MfDecoder::decode`
//! (owned NV12 copy) -> `Presenter::present` (NV12 -> BGRA/RGBA + present).
//! With `--source synthetic`, `make_nv12_pattern(w, h, frame_no)` replaces
//! the first two steps and the loop is paced per ruling R24.
//!
//! Pacing (ruling R24): synthetic-source rows pace themselves at 60 fps
//! with an `Instant` deadline - `thread::sleep` for all but the last ~2 ms
//! of each interval, then spin (`thread::sleep` on Windows rounds up and
//! must not be trusted for the last stretch). Real-capture rows are
//! capture-paced: one processed frame per captured frame.

use std::collections::VecDeque;
use std::error::Error;
use std::time::{Duration, Instant};

use spike_common::{Report, Samples, StageStat, collect_env, write_json};
use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_FLAG};

use crate::anim_window::AnimWindow;
use crate::args::Args;
use crate::capture::{Capture, CapturedFrame};
use crate::capture_dxgi::DxgiCapture;
use crate::capture_wgc::WgcCapture;
use crate::color::ColorConverter;
use crate::d3d11;
use crate::decoder::MfDecoder;
use crate::encoder::{Codec, EncoderConfig, MfEncoder};
use crate::gpu_wait::gpu_flush_and_wait;
use crate::present::Presenter;
use crate::present_d3d11::D3d11Presenter;
use crate::present_wgpu::WgpuSlintPresenter;
use crate::synth;

/// One processed frame's six timestamps (plus the capture receive instant),
/// as spans from the run's origin `Instant`. Keeping them as spans makes the
/// stage computation pure and unit-testable; the measurement loop fills them
/// from `Instant::now()` minus the origin.
#[derive(Debug, Clone, Copy)]
pub struct FrameSpans {
    /// t1: when the source produced the frame. Real-capture rows: the
    /// compositor's stamp (DXGI `LastPresentTime` / WGC
    /// `SystemRelativeTime`) mapped onto the process clock. Synthetic rows:
    /// right after the pattern upload's GPU wait completed, i.e. the moment
    /// the frame is available in GPU memory.
    pub captured: Duration,
    /// When the capture handed the frame to this process (real rows only;
    /// equals `captured` for synthetic rows).
    pub received: Duration,
    /// t2: after the BGRA->NV12 conversion was submitted AND its GPU wait
    /// completed (completion-inclusive, like every stage in this crate).
    /// Equals `captured` for synthetic rows (no conversion stage).
    pub convert_submitted: Duration,
    /// t3: just before the encoder MFT's `ProcessInput` for this frame
    /// (the `EncodedFrame::submitted_at` of the frame that comes back).
    pub encode_submitted: Duration,
    /// t4: the coded frame was ready (bytes copied out of the MFT; the
    /// `EncodedFrame::ready_at`).
    pub encode_ready: Duration,
    /// t5: the decoded NV12 texture was handed out (the decoder's own copy
    /// plus its GPU wait complete).
    pub decode_ready: Duration,
    /// t6: after `Presenter::present` returned (conversion blt, GPU wait and
    /// the present submission all done).
    pub present_submitted: Duration,
}

/// The per-stage milliseconds of one frame: deltas of consecutive
/// [`FrameSpans`] timestamps, saturating at zero so an out-of-order stamp
/// (e.g. a WGC stamp that postdates receipt) can never produce a negative.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StageMs {
    /// `received - captured` (real rows only).
    pub capture_latency_ms: f64,
    /// `convert_submitted - captured`.
    pub convert_submit_ms: f64,
    /// `encode_ready - encode_submitted`.
    pub encode_latency_ms: f64,
    /// `decode_ready - encode_ready`.
    pub decode_latency_ms: f64,
    /// `present_submitted - decode_ready`.
    pub present_submit_ms: f64,
    /// `present_submitted - captured` (captured to present submitted).
    pub total_ms: f64,
}

/// Interval pacing period for the synthetic rows: 60 fps.
pub const PACE_PERIOD_60FPS: Duration = Duration::from_micros(16_667);
/// The tail of a pacing interval that is spun through instead of slept:
/// `thread::sleep` on Windows rounds up to the scheduler tick, so the last
/// stretch must not be trusted to it.
pub const SPIN_WINDOW: Duration = Duration::from_millis(2);

/// How long to `thread::sleep` for a pacing wait with `remaining` time
/// left: `Some(remaining - SPIN_WINDOW)` when that is positive (the spin
/// covers the tail), `None` when the whole remainder is spin-only.
pub fn sleep_for(remaining: Duration) -> Option<Duration> {
    remaining
        .checked_sub(SPIN_WINDOW)
        .filter(|sleep| !sleep.is_zero())
}

/// The per-stage milliseconds of one frame: consecutive-timestamp deltas,
/// each saturating at zero so an out-of-order stamp (WGC stamps can postdate
/// receipt) never produces a negative sample.
pub fn compute_stage_ms(s: &FrameSpans) -> StageMs {
    let d =
        |later: Duration, earlier: Duration| later.saturating_sub(earlier).as_secs_f64() * 1000.0;
    StageMs {
        capture_latency_ms: d(s.received, s.captured),
        convert_submit_ms: d(s.convert_submitted, s.captured),
        encode_latency_ms: d(s.encode_ready, s.encode_submitted),
        decode_latency_ms: d(s.decode_ready, s.encode_ready),
        present_submit_ms: d(s.present_submitted, s.decode_ready),
        total_ms: d(s.present_submitted, s.captured),
    }
}

/// The report file stem for one matrix row, e.g.
/// `loop-dxgi-wgpu-slint-h264-1080p`: `loop-` + source tag (`synthetic`
/// shortens to `syn`) + present tag + codec + resolution tag.
pub fn report_file_stem(source: &str, present: &str, codec: &str, w: u32, h: u32) -> String {
    let source_tag = match source {
        "synthetic" => "syn",
        other => other,
    };
    let res_tag = match (w, h) {
        (1920, 1080) => "1080p",
        (3072, 1920) => "3k",
        (3840, 2160) => "4k",
        _ => &format!("{w}x{h}"),
    };
    format!("loop-{source_tag}-{present}-{codec}-{res_tag}")
}

/// Returns a load note for the report's `load:` line (quiet-window label).
/// `MEDIA_LOOP_LOAD_NOTE` overrides the default for a run that could not
/// get a quiet window (`measured under concurrent load`).
pub fn load_note() -> String {
    std::env::var("MEDIA_LOOP_LOAD_NOTE").unwrap_or_else(|_| {
        "quiet window checked by the operator via tasklist before the run \
         (this program does not verify it)"
            .to_string()
    })
}

// ---------------------------------------------------------------------------
// `--mode loop`: measurement driver.
// ---------------------------------------------------------------------------

/// Parses the `--codec` CLI value (the encoder's private `Codec::parse`,
/// mirrored locally like `decoder.rs`'s `parse_codec`).
fn parse_codec(s: &str) -> Option<Codec> {
    match s.to_ascii_lowercase().as_str() {
        "h264" | "h.264" | "avc" => Some(Codec::H264),
        "hevc" | "h.265" | "h265" => Some(Codec::Hevc),
        "av1" => Some(Codec::Av1),
        _ => None,
    }
}

/// How long the loop waits for the encoder's coded frame before giving up.
const ENCODE_WAIT: Duration = Duration::from_secs(5);
/// How long the loop waits for one decoded frame (already submitted) before
/// treating it as a warm-up skip.
const DECODE_WAIT: Duration = Duration::from_secs(2);
/// `next_frame` poll timeout for the capture-paced rows (a short timeout
/// keeps the anim window ticking on its 2 ms cadence while blocking inside
/// DXGI/WGC until the next compositor frame).
const POLL_TIMEOUT: Duration = Duration::from_millis(2);
/// How often the anim window repaints on the capture-paced rows.
const TICK_EVERY: Duration = Duration::from_millis(2);
/// Rotating NV12 textures so conversion for frame n+1 cannot overwrite a
/// texture the encoder MFT may still be reading (3, like `--mode encode`).
const NV12_POOL: usize = 3;
/// Synthetic rows (R28): 11 pre-generated, pre-uploaded patterns cycled
/// (`make_nv12_pattern(w, h, i)` uploaded once before the timed loop), the
/// same pool shape Task 7b's pipelined encoder used. A texture is reused
/// every 11 frames (~183 ms at 60 fps), so the MFT never holds one while it
/// is rewritten.
const SYN_PATTERN_POOL: usize = 11;

/// The pool texture frame `frame_no` uses: `frame_no % pool_len`. Extracted
/// for the unit test; consecutive frames always take different textures
/// (pool_len > 1), so a texture is never rewritten while the MFT may still
/// hold the previous one.
fn pool_index(frame_no: u64, pool_len: usize) -> usize {
    (frame_no % pool_len.max(1) as u64) as usize
}

/// The stamps of an encoded frame whose decoded texture has not surfaced
/// yet. The decoder hands out outputs in input order, so when a texture
/// surfaces it belongs to the oldest in-flight entry.
struct Inflight {
    captured: Instant,
    received: Instant,
    convert_submitted: Instant,
    encode_submitted: Instant,
    encode_ready: Instant,
}

/// 60 fps pacer for the synthetic rows (ruling R24): an `Instant` deadline
/// per frame; `thread::sleep` for all but the last [`SPIN_WINDOW`], then
/// spin. A frame that starts late does not sleep at all; deadlines advance
/// by exactly one period each frame (no skipping), so a persistent
/// shortfall shows up as enlarged frame intervals instead of hidden
/// catch-up.
struct Pacer {
    period: Duration,
    next: Option<Instant>,
}

impl Pacer {
    fn new(period: Duration) -> Self {
        Self { period, next: None }
    }

    /// Blocks until the current deadline and returns it plus how late the
    /// call already was (zero when it waited).
    fn wait(&mut self) -> (Instant, Duration) {
        let target = match self.next {
            None => {
                let start = Instant::now();
                self.next = Some(start + self.period);
                start
            }
            Some(t) => t,
        };
        let late = match Instant::now().checked_duration_since(target) {
            // Already past the deadline: no sleep, report the lateness.
            Some(late) => late,
            None => {
                let remaining = target.duration_since(Instant::now());
                if let Some(sleep) = sleep_for(remaining) {
                    std::thread::sleep(sleep);
                }
                while Instant::now() < target {
                    std::hint::spin_loop();
                }
                Duration::ZERO
            }
        };
        self.next = Some(target + self.period);
        (target, late)
    }
}

/// The frame source for one iteration: either the capture's `CapturedFrame`
/// (which pins capture resources until dropped) or the synthetic marker
/// (its pattern is uploaded straight into the pool texture).
enum SourceFrame {
    Captured(CapturedFrame),
    Synthetic,
}

/// `--mode loop`: run the full media chain for `--seconds` and write the
/// per-stage report. Real-capture rows are capture-paced (one processed
/// frame per captured frame, an anim window keeps the screen changing);
/// `--source synthetic` replaces capture and conversion with
/// `make_nv12_pattern` and paces the loop at 60 fps. The presenter's window
/// opens for the duration of the run and closes when the report is written;
/// a user-closed window ends the run early and says so in the notes.
pub fn run_loop(args: &Args) -> Result<(), Box<dyn Error>> {
    let (w, h) = (args.width, args.height);
    let source = args.source.to_ascii_lowercase();
    let codec = parse_codec(&args.codec)
        .ok_or_else(|| format!("unknown codec {:?} (expected h264|hevc|av1)", args.codec))?;
    if !matches!(source.as_str(), "wgc" | "dxgi" | "synthetic") {
        return Err(format!("unknown source {source:?}; use wgc, dxgi or synthetic").into());
    }
    let synthetic = source == "synthetic";
    let fps = 60u32;
    let gop = args.gop.max(1);

    let gpu = d3d11::pick_render_gpu()?;
    let adapter_name = d3d11::adapter_name(&gpu.adapter);
    println!(
        "render gpu: {adapter_name} (vendor 0x{:04x}, device 0x{:04x})",
        gpu.adapter.VendorId, gpu.adapter.DeviceId
    );

    // Fallible media construction before any window exists, so the HEVC
    // attempt (whose decoder is missing on this machine) fails without
    // leaving a window behind.
    let converter = if synthetic {
        None
    } else {
        Some(ColorConverter::new(&gpu).map_err(|e| format!("ColorConverter: {e}"))?)
    };
    let mut cap: Option<Box<dyn Capture>> = match source.as_str() {
        "wgc" => Some(Box::new(WgcCapture::new(&gpu, args.monitor)?)),
        "dxgi" => Some(Box::new(DxgiCapture::new(&gpu, args.monitor)?)),
        _ => None,
    };
    let mut anim = if synthetic {
        None
    } else {
        Some(AnimWindow::new(320, 240)?)
    };
    let mut encoder = MfEncoder::new(
        &gpu,
        &EncoderConfig {
            codec,
            width: w,
            height: h,
            fps,
            bitrate_kbps: args.bitrate_kbps,
            gop,
        },
    )?;
    let mut decoder = MfDecoder::new(&gpu, codec, w, h)?;

    // Presenter last: its window must not outlive a construction failure.
    let (mut presenter, route_note, clamp_note) = match args.present.as_str() {
        "wgpu-slint" => {
            let p = WgpuSlintPresenter::new(&gpu, w, h)?;
            let route = p.import_route();
            let detail = p.route_detail();
            let note = format!(
                "import route: {:?}{}",
                route,
                if detail.is_empty() {
                    String::new()
                } else {
                    format!(" (hal route blocked by: {detail})")
                }
            );
            (Presenter::WgpuSlint(p), note, None)
        }
        "d3d11" => {
            let p = D3d11Presenter::new(&gpu, w, h)?;
            let note = "present route: D3D11 flip-model swap chain, \
                 NV12->BGRA video-processor blt into the back buffer, \
                 Present1(0, 0), zero-copy"
                .to_string();
            let clamp = p.clamped_client().map(|(cw, ch)| {
                format!(
                    "window client area clamped by the screen to {cw}x{ch}; the \
                     swap chain keeps {w}x{h} and DXGI_SCALING_STRETCH fits it"
                )
            });
            (Presenter::D3d11(p), note, clamp)
        }
        other => {
            return Err(
                format!("unknown --present {other:?}; supported: wgpu-slint, d3d11").into(),
            );
        }
    };

    let misc = D3D11_RESOURCE_MISC_FLAG(0);
    // Real-capture rows convert each frame into a 3-texture pool (rotation,
    // like `--mode encode`). Synthetic rows run R28: a pool of
    // SYN_PATTERN_POOL textures, each pre-loaded once before the timed loop
    // with `make_nv12_pattern(w, h, i)`; frame i uses texture i % pool, so
    // the timed loop contains no per-frame CPU synthesis or upload (that
    // alternative costs ~41 ms per 4K frame on this CPU - measured, see the
    // conclusions document).
    let pool_size = if synthetic {
        SYN_PATTERN_POOL
    } else {
        NV12_POOL
    };
    let pool: Vec<_> = (0..pool_size)
        .map(|_| d3d11::create_nv12_texture(&gpu.device, w, h, D3D11_BIND_RENDER_TARGET, misc))
        .collect::<windows::core::Result<_>>()?;
    if synthetic {
        for (i, tex) in pool.iter().enumerate() {
            let pattern = synth::make_nv12_pattern(w, h, i as u32);
            d3d11::upload_bytes(&gpu.context, tex, &pattern, w)?;
        }
        gpu_flush_and_wait(&gpu.context)?;
    }

    let capture_size = cap.as_ref().map(|c| c.size());
    let (cap_w, cap_h) = capture_size.unwrap_or((w, h));
    println!(
        "loop: source {source}, present {}, codec {codec:?}, chain {w}x{h}, \
         capture {cap_w}x{cap_h}, {}s, pace {}",
        args.present,
        args.seconds,
        if synthetic {
            "60 fps deadline (R24)"
        } else {
            "capture-paced"
        }
    );

    let started = Instant::now();
    let total = Duration::from_secs(args.seconds as u64);
    let mut pacer = Pacer::new(PACE_PERIOD_60FPS);
    let mut next_progress = started + Duration::from_secs(5);

    let mut frame_interval = Samples::new();
    let mut capture_latency = Samples::new();
    let mut convert_submit = Samples::new();
    let mut encode_latency = Samples::new();
    let mut decode_latency = Samples::new();
    let mut present_submit = Samples::new();
    let mut total_stage = Samples::new();

    let mut inflight: VecDeque<Inflight> = VecDeque::new();
    let mut enc_q: VecDeque<crate::encoder::EncodedFrame> = VecDeque::new();
    let mut prev_captured: Option<Instant> = None;
    let mut next_tick = started;

    let mut processed = 0u64; // frames fed to the encoder
    let mut presented = 0u64; // frames whose decoded texture reached present
    let mut poll_no_frame = 0u64; // next_frame timeouts (capture-paced rows)
    let mut warmup_skips = 0u64; // decode had no texture yet, nothing to present
    let mut late_frames = 0u64; // pacer started past its deadline (>1 ms)
    let mut max_late_ms = 0f64;
    let mut closed_early = false;
    let mut end_reason: Option<String> = None;
    let mut zero_copy_violation: Option<u64> = None;

    'run: while started.elapsed() < total {
        // ---- frame source ----
        // t1 ("captured") is the moment the frame enters the chain: the
        // compositor's stamp on real-capture rows, the pacer's frame-start
        // instant on synthetic rows (R28).
        let (src, t1, received) = if synthetic {
            let (_target, late) = pacer.wait();
            if late > Duration::from_millis(1) {
                late_frames += 1;
                max_late_ms = max_late_ms.max(late.as_secs_f64() * 1000.0);
            }
            // R28: the frame handed to the chain is pool texture
            // `processed % pool` (pre-uploaded, see the pool setup).
            let start = Instant::now();
            (SourceFrame::Synthetic, start, start)
        } else {
            let cap = cap.as_mut().ok_or("capture source vanished")?;
            let anim = anim.as_mut().ok_or("anim window vanished")?;
            let frame = 'poll: loop {
                if started.elapsed() >= total {
                    break 'run;
                }
                if Instant::now() >= next_tick {
                    anim.tick(processed as u32);
                    next_tick += TICK_EVERY;
                }
                anim.pump_events();
                match cap.next_frame(POLL_TIMEOUT)? {
                    Some(f) => break 'poll f,
                    None => {
                        poll_no_frame += 1;
                        continue;
                    }
                }
            };
            let (t1, received) = (frame.captured_at, frame.received_at);
            (SourceFrame::Captured(frame), t1, received)
        };
        // frame_interval_ms: delta of consecutive source stamps, recorded
        // for every delivered frame (independent of later present skips).
        if let Some(prev) = prev_captured {
            frame_interval.push(t1.saturating_duration_since(prev).as_secs_f64() * 1000.0);
        }
        prev_captured = Some(t1);
        if !synthetic {
            capture_latency.push(received.saturating_duration_since(t1).as_secs_f64() * 1000.0);
        }

        // ---- convert: BGRA -> NV12, scaled onto the target size. The
        // stamp is taken after the GPU wait, so the stage is
        // completion-inclusive like every other stage in this crate.
        let t2 = match (&src, &converter) {
            (SourceFrame::Captured(f), Some(conv)) => {
                conv.bgra_to_nv12(
                    &gpu.context,
                    &f.texture,
                    &pool[pool_index(processed, pool.len())],
                    w,
                    h,
                )
                .map_err(|e| format!("bgra_to_nv12: {e}"))?;
                gpu_flush_and_wait(&gpu.context)?;
                Instant::now()
            }
            _ => t1,
        };

        // ---- encode: submit this frame, then wait for its coded frame
        // (one frame in flight; outputs arrive in submission order, so
        // anything already queued plus the next wait_output pairs up).
        let nv12 = &pool[pool_index(processed, pool.len())];
        let force_key = processed % u64::from(gop) == 0;
        for out in encoder.submit(nv12, force_key)? {
            enc_q.push_back(out);
        }
        let enc = match enc_q.pop_front() {
            Some(out) => out,
            None => encoder
                .wait_output(ENCODE_WAIT)?
                .ok_or_else(|| "encoder stalled: no coded frame for a submitted frame")?,
        };
        let (t3, t4) = (enc.submitted_at, enc.ready_at);

        // ---- decode: submit this frame's coded bytes, then wait for the
        // decoded texture inside the same iteration (`decode` returns as
        // soon as the MFT accepts the input; the async decoder posts
        // `HaveOutput` ~2 ms later, so without the wait the texture would
        // only surface at the next call, one frame interval later). The
        // handed-out texture belongs to the oldest in-flight frame (decoder
        // outputs are in input order) - in steady state this very frame.
        let mut decoded = decoder.decode(&enc.data, enc.keyframe)?;
        if decoded.is_none() {
            decoded = decoder.wait_output(DECODE_WAIT)?;
        }
        inflight.push_back(Inflight {
            captured: t1,
            received,
            convert_submitted: t2,
            encode_submitted: t3,
            encode_ready: t4,
        });
        processed += 1;

        let Some(tex) = decoded else {
            warmup_skips += 1;
            if !presenter.pump_events() {
                closed_early = true;
            }
            continue;
        };
        let entry = inflight
            .pop_front()
            .ok_or("internal: decoded texture with no in-flight frame")?;
        // The texture belongs to `entry`'s frame; in steady state that is
        // this iteration's frame, during decoder warm-up it is an older one.
        let t5 = Instant::now();

        // ---- present
        let timing = match presenter.present(&tex) {
            Ok(t) => t,
            Err(e) => {
                // Window closed (or the UI thread is gone): end the run
                // early and keep the samples collected so far.
                end_reason = Some(format!(
                    "present() failed at processed frame {processed}: {e}"
                ));
                break 'run;
            }
        };
        let t6 = Instant::now();
        if !timing.zero_copy && zero_copy_violation.is_none() {
            zero_copy_violation = Some(processed);
        }
        if !presenter.pump_events() {
            closed_early = true;
        }
        presented += 1;

        // ---- record the row (entry's stamps, not this iteration's: during
        // decoder warm-up the presented texture is an older frame's)
        let spans = FrameSpans {
            captured: entry.captured.saturating_duration_since(started),
            received: entry.received.saturating_duration_since(started),
            convert_submitted: entry.convert_submitted.saturating_duration_since(started),
            encode_submitted: entry.encode_submitted.saturating_duration_since(started),
            encode_ready: entry.encode_ready.saturating_duration_since(started),
            decode_ready: t5.saturating_duration_since(started),
            present_submitted: t6.saturating_duration_since(started),
        };
        let st = compute_stage_ms(&spans);
        convert_submit.push(st.convert_submit_ms);
        encode_latency.push(st.encode_latency_ms);
        decode_latency.push(st.decode_latency_ms);
        present_submit.push(st.present_submit_ms);
        total_stage.push(st.total_ms);

        if Instant::now() >= next_progress {
            println!(
                "loop: {:>2}s processed {processed} presented {presented} \
                 skips {warmup_skips}",
                started.elapsed().as_secs()
            );
            presenter.set_stats(format!(
                "{w}x{h} {source} frame {processed} presented {presented}"
            ));
            next_progress += Duration::from_secs(5);
        }

        if closed_early {
            end_reason = Some(format!(
                "the presenter window was closed by the user at processed \
                 frame {processed}"
            ));
            break 'run;
        }
    }
    // Clamp/skip counters from the capture source (real rows only), read
    // before the capture session is dropped.
    let (origin_clamps, after_receipt) = cap
        .as_ref()
        .map(|c| c.stamp_clamp_counts())
        .unwrap_or((0, 0));
    let pointer_only = cap.as_ref().map(|c| c.pointer_only_skips()).unwrap_or(0);

    drop(presenter); // close the window before the report is written
    drop(anim);
    drop(cap);

    let elapsed_s = started.elapsed().as_secs_f64();
    let cadence = if presented > 1 {
        Some(presented as f64 / elapsed_s)
    } else {
        None
    };

    // ---- stages (brief order) ----
    let mut stages = vec![StageStat::new("frame_interval_ms", "ms", &frame_interval)];
    if !synthetic {
        stages.push(StageStat::new("capture_latency_ms", "ms", &capture_latency));
        stages.push(StageStat::new("convert_submit_ms", "ms", &convert_submit));
    }
    stages.push(StageStat::new("encode_latency_ms", "ms", &encode_latency));
    stages.push(StageStat::new("decode_latency_ms", "ms", &decode_latency));
    stages.push(StageStat::new("present_submit_ms", "ms", &present_submit));
    stages.push(StageStat::new("total_ms", "ms", &total_stage));

    // ---- notes ----
    let env = collect_env();
    let on_ac = env.get("on_ac").and_then(|v| v.as_bool()).unwrap_or(false);
    let zero_copy_all = zero_copy_violation.is_none();
    let mut notes = vec![
        format!(
            "command: {}",
            std::env::args().collect::<Vec<_>>().join(" ")
        ),
        format!(
            "chain: {w}x{h} {codec:?} at {fps} fps timestamps, target bitrate \
             {} kbit/s CBR, gop {gop}; frame source: {source}{}",
            args.bitrate_kbps,
            match capture_size {
                Some((cw, ch)) => format!(" ({cw}x{ch}, scaled to {w}x{h} by the conversion)"),
                None => format!(
                    " (synthetic: {SYN_PATTERN_POOL} pre-generated, \
                     pre-uploaded patterns cycled, no capture, no conversion)"
                ),
            }
        ),
        {
            let r28 = "synthetic source: 11 pre-generated, pre-uploaded \
                 patterns cycled; no per-frame CPU work";
            let per_frame_alt = "the per-frame alternative (make_nv12_pattern \
                 + upload every frame) was measured in a smoke run at \
                 ~41 ms per 4K frame end to end (~24 fps) - a cost of the \
                 test source, not of the media chain, which is why the pool \
                 replaced it (ruling R28)";
            format!("R28: {r28}; {per_frame_alt}")
        },
        format!(
            "pacing: {}{}",
            if synthetic {
                format!(
                    "60 fps deadline per R24 (16.667 ms per frame; \
                     thread::sleep except the last ~2 ms, then spin); frames \
                     started more than 1 ms past their deadline: {late_frames} \
                     (max {max_late_ms:.3} ms); deadlines advance one period \
                     per frame, a persistent shortfall shows as enlarged \
                     frame_interval_ms"
                )
            } else {
                "capture-paced: one processed frame per captured frame; the \
                 anim window (320x240, topmost) repaints every 2 ms so the \
                 compositor always has fresh content"
                    .to_string()
            },
            match cadence {
                Some(c) => format!("; observed chain cadence {c:.1} fps over {elapsed_s:.1} s"),
                None => String::new(),
            }
        ),
        format!(
            "six timestamps per frame: captured (t1: compositor stamp on real \
             rows, the 60 fps pacer's frame-start instant on synthetic rows), \
             convert submitted (t2, after the BGRA->NV12 GPU wait; = t1 on \
             synthetic rows), encode submitted (t3, before the MFT \
             ProcessInput), encode ready (t4, coded bytes copied out), \
             decode ready (t5, decoded texture handed out after its GPU \
             wait), present submitted (t6, after Presenter::present \
             returned); stage deltas saturate at zero so an out-of-order \
             stamp is never negative"
        ),
        {
            let stage_names = if synthetic {
                "encode_latency_ms = t4-t3, decode_latency_ms = t5-t4, \
                 present_submit_ms = t6-t5, total_ms = t6-t1; \
                 capture_latency_ms and convert_submit_ms are omitted on \
                 synthetic rows (no capture, no conversion)"
            } else {
                "capture_latency_ms = received-t1, convert_submit_ms = t2-t1, \
                 encode_latency_ms = t4-t3, decode_latency_ms = t5-t4, \
                 present_submit_ms = t6-t5, total_ms = t6-t1"
            };
            format!("stage definitions: {stage_names}")
        },
        format!(
            "frames: processed {processed} (fed to the encoder), presented \
             {presented} (completed the chain), decode warm-up skips \
             {warmup_skips} (decoded texture not yet surfaced, presented one \
             iteration later), next_frame no-frame polls {poll_no_frame}"
        ),
        load_note(),
        route_note,
    ];
    if let Some(clamp) = clamp_note {
        notes.push(clamp);
    }
    if zero_copy_all {
        notes.push(if synthetic {
            "zero_copy=true for the measured chain (encode -> decode -> \
             present): no full-frame CPU readback or upload anywhere in it; \
             the only CPU copies are the coded bitstream out of the encoder \
             MFT and the compressed bytes into the decoder MFT, which design \
             7.5 allows. The synthetic source lives in GPU memory before the \
             timed loop starts (R28 pool), so no CPU pixel copy runs inside \
             a frame"
                .to_string()
        } else {
            "zero_copy=true: no full-frame CPU readback or upload anywhere in \
             the chain (capture copies GPU->GPU, conversion, encode, decode \
             and present are all GPU-side); the only CPU copies are the coded \
             bitstream out of the encoder MFT and the compressed bytes into \
             the decoder MFT, which design 7.5 allows"
                .to_string()
        });
    } else {
        notes.push(format!(
            "zero_copy=false: the presenter reported a CPU round trip at \
             processed frame {} (import route detail above names the stage)",
            zero_copy_violation.unwrap_or(0)
        ));
    }
    notes.push(format!(
        "encode_latency_ms spans the MFT's own submitted_at -> ready_at (one \
         coded frame per submitted frame, one frame in flight); \
         decode_latency_ms spans encode ready -> the decoded texture being \
         handed out; both include their stage's GPU wait"
    ));
    if source == "dxgi" {
        notes.push(format!(
            "dxgi capture: every returned frame carries the compositor's \
             LastPresentTime (pointer-only updates skipped: {pointer_only}); \
             capture_latency_ms includes the per-frame safety CopyResource \
             into an owned texture plus a full GPU wait"
        ));
    }
    if source == "wgc" {
        notes.push(
            "wgc capture caveat: SystemRelativeTime cannot serve as a capture \
             timestamp on this machine (most stamps postdate receipt, so \
             capture_latency_ms saturates to 0 and total_ms starts from a \
             stamp taken at/after receive); this row is the cadence \
             comparison row, not a latency record"
                .to_string(),
        );
    }
    notes.push(format!(
        "captured_at clamps: {origin_clamps} stamps predated session creation \
         (clamped to the origin instant), {after_receipt} stamps postdated \
         receipt (their latency saturates to 0)"
    ));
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
    if let Some(reason) = end_reason {
        notes.push(format!("run ended early: {reason}"));
    }

    let report = Report {
        title: format!(
            "media-loop loop {source} {} {codec:?} {w}x{h}",
            args.present
        ),
        env,
        network_label: "none".to_string(),
        stages,
        notes,
    };
    let out = args.out.clone();
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    write_json(&out, &report)?;

    for s in &report.stages {
        println!(
            "{:<20} n={} p50={:.3}{} p95={:.3}{} mean={:.3}{}",
            s.name,
            s.count,
            s.p50.unwrap_or(0.0),
            s.unit,
            s.p95.unwrap_or(0.0),
            s.unit,
            s.mean.unwrap_or(0.0),
            s.unit
        );
    }
    println!("report: {}", out.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// Timestamps in microseconds.
    fn spans(
        captured: u64,
        received: u64,
        convert: u64,
        enc_submit: u64,
        enc_ready: u64,
        dec_ready: u64,
        present: u64,
    ) -> FrameSpans {
        let d = Duration::from_micros;
        FrameSpans {
            captured: d(captured),
            received: d(received),
            convert_submitted: d(convert),
            encode_submitted: d(enc_submit),
            encode_ready: d(enc_ready),
            decode_ready: d(dec_ready),
            present_submitted: d(present),
        }
    }

    #[test]
    fn stage_deltas_are_consecutive_differences() {
        // captured at t=0, received +1ms, convert +2ms, encode submitted
        // +2.5ms, encode ready +10ms, decode ready +12ms, present +13ms.
        let s = spans(0, 1_000, 2_000, 2_500, 10_000, 12_000, 13_000);
        let st = compute_stage_ms(&s);
        assert_eq!(st.capture_latency_ms, 1.0);
        assert_eq!(st.convert_submit_ms, 2.0);
        assert_eq!(st.encode_latency_ms, 7.5);
        assert_eq!(st.decode_latency_ms, 2.0);
        assert_eq!(st.present_submit_ms, 1.0);
        assert_eq!(st.total_ms, 13.0);
    }

    #[test]
    fn total_is_present_submitted_minus_captured() {
        let s = spans(5_000, 6_000, 7_000, 8_000, 9_000, 10_000, 30_000);
        let st = compute_stage_ms(&s);
        assert_eq!(st.total_ms, 25.0);
    }

    #[test]
    fn no_stage_is_ever_negative() {
        // An out-of-order WGC stamp: captured postdates received, and every
        // later stamp is out of order too. Saturating, not negative.
        let s = spans(10_000, 5_000, 4_000, 3_000, 2_000, 1_000, 0);
        let st = compute_stage_ms(&s);
        for (name, v) in [
            ("capture_latency_ms", st.capture_latency_ms),
            ("convert_submit_ms", st.convert_submit_ms),
            ("encode_latency_ms", st.encode_latency_ms),
            ("decode_latency_ms", st.decode_latency_ms),
            ("present_submit_ms", st.present_submit_ms),
            ("total_ms", st.total_ms),
        ] {
            assert!(v >= 0.0, "{name} = {v} must not be negative");
        }
        assert_eq!(st.capture_latency_ms, 0.0);
        assert_eq!(st.total_ms, 0.0);
    }

    #[test]
    fn synthetic_spans_carry_zero_capture_and_convert() {
        // Synthetic rows stamp captured right after the upload wait; the
        // receive/convert stamps equal it (their stages read as zero).
        let s = spans(3_000, 3_000, 3_000, 4_000, 12_000, 14_000, 15_000);
        let st = compute_stage_ms(&s);
        assert_eq!(st.capture_latency_ms, 0.0);
        assert_eq!(st.convert_submit_ms, 0.0);
        assert_eq!(st.encode_latency_ms, 8.0);
        assert_eq!(st.decode_latency_ms, 2.0);
        assert_eq!(st.present_submit_ms, 1.0);
        assert_eq!(st.total_ms, 12.0);
    }

    #[test]
    fn pacing_period_is_sixty_fps() {
        assert_eq!(PACE_PERIOD_60FPS, Duration::from_micros(16_667));
    }

    #[test]
    fn pool_index_cycles_and_never_repeats_consecutively() {
        // R28 synthetic pool: frame i takes texture i % 11.
        for i in 0u64..40 {
            assert_eq!(
                pool_index(i, SYN_PATTERN_POOL),
                (i as usize) % SYN_PATTERN_POOL
            );
            assert!(
                pool_index(i, SYN_PATTERN_POOL) != pool_index(i + 1, SYN_PATTERN_POOL),
                "consecutive frames must take different textures"
            );
        }
        // Wraps exactly at the pool length.
        assert_eq!(pool_index(10, SYN_PATTERN_POOL), 10);
        assert_eq!(pool_index(11, SYN_PATTERN_POOL), 0);
        // Real-capture rotation pool.
        assert_eq!(pool_index(7, NV12_POOL), 1);
        // Degenerate pool still yields a valid index.
        assert_eq!(pool_index(5, 0), 0);
        // A texture is reused only after pool_len frames (11 frames at 60 fps
        // = ~183 ms, far beyond any MFT hold).
        assert_eq!(
            pool_index(2, SYN_PATTERN_POOL),
            pool_index(2 + SYN_PATTERN_POOL as u64, SYN_PATTERN_POOL)
        );
    }

    #[test]
    fn pacing_deadlines_are_start_plus_period_times_frame() {
        let start = Instant::now();
        let frame_target = |n: u32| start + PACE_PERIOD_60FPS * n;
        assert_eq!(frame_target(0), start);
        assert_eq!(frame_target(1), start + Duration::from_micros(16_667));
        assert_eq!(
            frame_target(2),
            start + Duration::from_micros(33_334),
            "deadline arithmetic must not drift: target(n) = start + n*period"
        );
    }

    #[test]
    fn sleep_covers_all_but_the_spin_window() {
        // A full interval minus the 2ms spin tail is slept.
        assert_eq!(
            sleep_for(Duration::from_micros(16_667)),
            Some(Duration::from_micros(14_667))
        );
        // Within the spin window: no sleep at all, spin only.
        assert_eq!(sleep_for(SPIN_WINDOW), None);
        assert_eq!(sleep_for(Duration::from_micros(1_999)), None);
        assert_eq!(sleep_for(Duration::ZERO), None);
        // Just over the boundary: a tiny sleep plus spin.
        assert_eq!(
            sleep_for(Duration::from_micros(2_001)),
            Some(Duration::from_micros(1))
        );
    }

    #[test]
    fn report_file_names_match_the_matrix() {
        let name = |source: &str, present: &str, codec: &str, w: u32, h: u32| {
            format!("{}.json", report_file_stem(source, present, codec, w, h))
        };
        // Addendum matrix rows 1-8, in order.
        assert_eq!(
            name("dxgi", "wgpu-slint", "h264", 1920, 1080),
            "loop-dxgi-wgpu-slint-h264-1080p.json"
        );
        assert_eq!(
            name("dxgi", "d3d11", "h264", 1920, 1080),
            "loop-dxgi-d3d11-h264-1080p.json"
        );
        assert_eq!(
            name("dxgi", "wgpu-slint", "h264", 3072, 1920),
            "loop-dxgi-wgpu-slint-h264-3k.json"
        );
        assert_eq!(
            name("dxgi", "d3d11", "h264", 3072, 1920),
            "loop-dxgi-d3d11-h264-3k.json"
        );
        assert_eq!(
            name("synthetic", "wgpu-slint", "h264", 3840, 2160),
            "loop-syn-wgpu-slint-h264-4k.json"
        );
        assert_eq!(
            name("synthetic", "d3d11", "h264", 3840, 2160),
            "loop-syn-d3d11-h264-4k.json"
        );
        assert_eq!(
            name("wgc", "d3d11", "h264", 1920, 1080),
            "loop-wgc-d3d11-h264-1080p.json"
        );
        assert_eq!(
            name("synthetic", "d3d11", "hevc", 3840, 2160),
            "loop-syn-d3d11-hevc-4k.json"
        );
    }

    #[test]
    fn unknown_resolution_spells_itself_out() {
        assert_eq!(
            report_file_stem("dxgi", "d3d11", "h264", 2560, 1600),
            "loop-dxgi-d3d11-h264-2560x1600"
        );
    }
}
