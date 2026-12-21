//! The synthetic capture source, through the hardware encoder (plan C
//! Task 9). Ignored by default; run on a desktop session with a GPU:
//! `cargo test -p yq-platform-windows --test synth_capture <name> -- \
//! --ignored --nocapture`.
//!
//! The reference machine has one 3072x1920 60 Hz panel (design section 4),
//! so 4K can only come from a synthetic source. What this pins is the
//! synth -> encode half of the chain at 3840x2160: frames arrive at the
//! requested cadence, carry the requested size, and the H.264 MFT encodes
//! them inside a 60 fps frame budget (the design's latency budget: colour
//! conversion 1-3 ms, encode 3-8 ms). Decode and present at 4K are
//! exercised by the bench's `stream --source synth` scenario; that scenario
//! opens windows, so its formal runs are user-away measurements.

use std::time::{Duration, Instant};

use yq_core::platform::{Capture, Encoder};
use yq_core::protocol::Codec;
use yq_platform_windows::encoder::MfEncoder;
use yq_platform_windows::gpu::{adapter_name, pick_render_gpu, readback_bytes};
use yq_platform_windows::synth_capture::{SynthCapture, SynthDetail};
use yq_platform_windows::texture::WinTexture;

/// Segment length: two seconds at the requested cadence.
const SEGMENT_FRAMES: usize = 120;
const W: u32 = 3840;
const H: u32 = 2160;
const FPS: u32 = 60;
/// The construction bitrate for synthetic 4K: the middle of the design's
/// M8 band (4K60 desktop content 50-150 Mbit/s). The MFT reads it once as
/// a padding budget only (plan C probe / Task 4); rich content is not
/// held to it.
const BITRATE_KBPS: u32 = 80_000;
/// `next_frame` timeout per call: well above one frame interval, well
/// below the test's patience.
const FRAME_WAIT: Duration = Duration::from_millis(200);
/// Frames the MFT gets to warm up before anything is measured. Its first
/// outputs at 4K pay a fixed ~300 ms (first run below: both a 60-frame and
/// a 120-frame segment carried the same ~290 ms of extra time - a startup
/// cost, not a per-frame one); every formal measurement on this machine
/// excludes the warm-up the same way.
const WARM_UP_FRAMES: usize = 24;

/// Percentile of a sorted slice, nearest-rank.
fn percentile(sorted: &[f64], pct: f64) -> f64 {
    let index = ((pct / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[index.clamp(1, sorted.len()) - 1]
}

/// One texel of the plain background (the same gradients and 64-px
/// checker `SynthDetail::Plain` draws), for the pixel assertions below.
fn plain_texel(x: u32, y: u32) -> [u8; 4] {
    let b = ((x as usize * 255) / (W as usize - 1)) as u8;
    let g = ((y as usize * 255) / (H as usize - 1)) as u8;
    let r = if ((x >> 6) ^ (y >> 6)) & 1 == 1 {
        90u8
    } else {
        30
    };
    [b, g, r, 255]
}

/// The plain block's top-left corner for `frame_no` (the same recipe the
/// capture draws with; 4K is past the block's 64-px clamp, so the block
/// is 64x64 here).
fn block_at(frame_no: u64) -> (u32, u32) {
    let x = frame_no.wrapping_mul(13) % u64::from(W - 64 + 1);
    let y = frame_no.wrapping_mul(7) % u64::from(H - 64 + 1);
    (x as u32, y as u32)
}

#[test]
#[ignore = "需要桌面会话和显卡"]
fn synth_4k_frames_arrive_at_the_requested_cadence_and_encode() {
    let gpu = pick_render_gpu().unwrap();
    println!("render adapter: {}", adapter_name(&gpu.adapter));
    let mut capture = SynthCapture::new(&gpu, W, H, FPS, SynthDetail::Rich).unwrap();
    let display = capture.display();
    assert_eq!(u32::from(display.width), W, "the synth display size");
    assert_eq!(u32::from(display.height), H, "the synth display size");

    let mut enc = MfEncoder::new(&gpu, Codec::H264, W as u16, H as u16, BITRATE_KBPS, 120).unwrap();

    let warm = warm_up(&mut capture, &mut enc);
    println!("warm-up: {WARM_UP_FRAMES} frames in {warm:.2?}");

    let started = Instant::now();
    let mut gen_us: Vec<f64> = Vec::new();
    let mut encode_ms: Vec<f64> = Vec::new();
    let mut bytes = 0u64;
    let mut keyframes = 0usize;
    while encode_ms.len() < SEGMENT_FRAMES {
        let frame = capture
            .next_frame(FRAME_WAIT)
            .unwrap()
            .expect("the synthetic source must deliver within the wait");
        assert_eq!(u32::from(frame.display.width), W);
        assert_eq!(u32::from(frame.display.height), H);
        gen_us.push(capture.last_generate_ns() as f64 / 1_000.0);
        let t0 = Instant::now();
        let out = Encoder::encode(&mut enc, frame, false).unwrap();
        encode_ms.push(t0.elapsed().as_micros() as f64 / 1_000.0);
        bytes += out.data.len() as u64;
        if out.keyframe {
            keyframes += 1;
        }
    }
    let elapsed = started.elapsed();
    let fps_measured = encode_ms.len() as f64 / elapsed.as_secs_f64();
    let mbit = bytes as f64 * 8.0 / elapsed.as_secs_f64() / 1_000_000.0;

    gen_us.sort_by(|a, b| a.total_cmp(b));
    encode_ms.sort_by(|a, b| a.total_cmp(b));
    let (gen_p50, gen_max) = (percentile(&gen_us, 50.0), gen_us[gen_us.len() - 1]);
    let (enc_p50, enc_p99) = (percentile(&encode_ms, 50.0), percentile(&encode_ms, 99.0));
    println!(
        "synth {W}x{H}@{FPS} rich: {len} frames in {elapsed:.2?} = {fps_measured:.1} fps, \
         {mbit:.1} Mbit/s; generate µs/frame p50 {gen_p50:.0} max {gen_max:.0}; \
         encode ms/frame p50 {enc_p50:.2} p99 {enc_p99:.2}; keyframes {keyframes}",
        len = encode_ms.len(),
    );

    // Counts and sizes hold in every build; timing bands are release-only
    // (R47): a debug build's unoptimized pattern generation and pipeline
    // scheduling cannot meet a 16.7 ms budget, and must not fail for it.
    assert_eq!(encode_ms.len(), SEGMENT_FRAMES);
    assert!(
        (0..=2).contains(&keyframes),
        "at most the segment's GOP keyframe: got {keyframes}"
    );
    if cfg!(debug_assertions) {
        return;
    }
    // Cadence: 60 fps ±5% over the measured segment, warm-up excluded.
    // The pacing spins to its due time (thread::sleep rounds up ~2 ms,
    // tokio timers run a system tick late - head constraint), so the
    // residual jitter is the encoder's.
    assert!(
        (57.0..=63.0).contains(&fps_measured),
        "a 60 fps synthetic source delivered {fps_measured:.1} fps over the segment"
    );
    // Generation budget: the GPU-side copy plus one flush must stay inside
    // half a frame interval so capture never becomes the bottleneck (a
    // full-frame CPU upload would be ~16 ms at this machine's ~2 GB/s).
    assert!(
        gen_max <= 8_300.0,
        "generating one 4K frame took {gen_max:.0} µs at worst (budget 8.33 ms)"
    );
    // Encode budget: the hard bound is the 16.7 ms frame budget at 60 fps.
    // The design's own stage numbers for 4K60 (conversion 1-3 ms + encode
    // 3-8 ms, section 7.5) top out at 11 ms p50; this machine's steady
    // state sits above that band and inside the frame budget - measured,
    // printed, and recorded in the plan, not widened away. A p50 past
    // 16.7 ms would mean 4K60 is beyond this hardware: a measurement
    // finding, reported as such.
    assert!(
        enc_p50 <= 16.7,
        "encoding one 4K frame took {enc_p50:.2} ms p50 (frame budget 16.7 ms)"
    );
}

/// Feeds `count` frames to the encoder without measuring anything; returns
/// the wall time it took (printed for the record).
fn warm_up(capture: &mut SynthCapture, enc: &mut MfEncoder) -> Duration {
    let started = Instant::now();
    for _ in 0..WARM_UP_FRAMES {
        let frame = capture
            .next_frame(FRAME_WAIT)
            .unwrap()
            .expect("the synthetic source must deliver within the wait");
        let _ = Encoder::encode(enc, frame, false).unwrap();
    }
    started.elapsed()
}

/// The plain path (`--detail plain`): same machinery, a 64x64 moving block
/// on a static background instead of the scroll + noise. The same
/// two-second measured segment through the same encoder, warm-up excluded;
/// counts hold in every build, the cadence band is release-only.
#[test]
#[ignore = "需要桌面会话和显卡"]
fn synth_plain_4k_frames_stay_on_cadence_and_encode() {
    let gpu = pick_render_gpu().unwrap();
    let mut capture = SynthCapture::new(&gpu, W, H, FPS, SynthDetail::Plain).unwrap();
    assert_eq!(u32::from(capture.display().width), W);
    let mut enc = MfEncoder::new(&gpu, Codec::H264, W as u16, H as u16, BITRATE_KBPS, 120).unwrap();

    let warm = warm_up(&mut capture, &mut enc);
    let started = Instant::now();
    let mut keyframes = 0usize;
    for _ in 0..SEGMENT_FRAMES {
        let frame = capture
            .next_frame(FRAME_WAIT)
            .unwrap()
            .expect("the synthetic source must deliver within the wait");
        assert_eq!(u32::from(frame.display.height), H);
        let out = Encoder::encode(&mut enc, frame, false).unwrap();
        if out.keyframe {
            keyframes += 1;
        }
    }
    let elapsed = started.elapsed();
    let fps_measured = SEGMENT_FRAMES as f64 / elapsed.as_secs_f64();
    println!(
        "synth {W}x{H}@{FPS} plain: warm-up {warm:.2?}; {SEGMENT_FRAMES} frames in \
         {elapsed:.2?} = {fps_measured:.1} fps; keyframes {keyframes}"
    );
    assert!(
        (0..=1).contains(&keyframes),
        "at most the segment's GOP keyframe: got {keyframes}"
    );
    // Pixel semantics (a correctness check, so it holds in every build):
    // the texture pool holds four frames (see the capture's module
    // header), so this frame's texture carried the block four frames ago
    // and this frame erased it from the untouched background before
    // drawing its own. A texel the block left must equal the background's
    // texel there, and a texel inside the current block must not.
    let frame = capture
        .next_frame(FRAME_WAIT)
        .unwrap()
        .expect("the synthetic source must deliver within the wait");
    let texture = WinTexture::from_video(&frame.texture).unwrap();
    let plane = readback_bytes(&gpu.context, texture, W as usize * 4, H as usize).unwrap();
    let texel = |x: u32, y: u32| {
        let at = (y as usize * W as usize + x as usize) * 4;
        [plane[at], plane[at + 1], plane[at + 2], plane[at + 3]]
    };
    let f = (WARM_UP_FRAMES + SEGMENT_FRAMES) as u64;
    let current = block_at(f);
    let mut left = None;
    for k in 1..=8u64 {
        let (x, y) = block_at(f - 4 * k);
        let (tx, ty) = (x + 2, y + 2);
        let inside_current =
            tx >= current.0 && tx < current.0 + 64 && ty >= current.1 && ty < current.1 + 64;
        if !inside_current {
            left = Some((tx, ty));
            break;
        }
    }
    let (lx, ly) = left.expect("an earlier block on this texture must clear the current one");
    assert_eq!(
        texel(lx, ly),
        plain_texel(lx, ly),
        "the texel the moving block left must be restored to the background at ({lx}, {ly})"
    );
    let (ix, iy) = (current.0 + 32, current.1 + 32);
    assert_ne!(
        texel(ix, iy),
        plain_texel(ix, iy),
        "the texel inside the moving block must not show the background at ({ix}, {iy})"
    );
    if cfg!(debug_assertions) {
        return;
    }
    // Same band as the rich segment: the segment is two seconds so that
    // one desktop hiccup does not fail it - the band stays where it is.
    assert!(
        (57.0..=63.0).contains(&fps_measured),
        "a 60 fps plain synthetic source delivered {fps_measured:.1} fps over the segment"
    );
}
