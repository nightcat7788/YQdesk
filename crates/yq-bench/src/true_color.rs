//! The `true-color` scenario (Stage 4A): verifies YUV 4:4:4 lossless-text
//! fidelity against BT.709 4:2:0 (`NV12`) chroma subsampling on synthetic
//! `1920x1080` 1px colored IDE text, and benchmarks `120Hz` (`8.33 ms`) /
//! `144Hz` (`6.94 ms`) `FramePacer` + `Yuv444Encoder`/`Yuv444Decoder` loop
//! throughput over dirty-tile desktop frames.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::Serialize;
use yq_core::media::pacer::{FramePacer, PacerDecision};
use yq_core::media::yuv444::{Yuv444Decoder, Yuv444Encoder};

pub const WIDTH: u16 = 1920;
pub const HEIGHT: u16 = 1080;
pub const BUDGET_120HZ_MS: f64 = 1000.0 / 120.0;
pub const BUDGET_144HZ_MS: f64 = 1000.0 / 144.0;

#[derive(Debug, Clone)]
pub struct TrueColorOpts {
    pub frames: usize,
    pub out: Option<PathBuf>,
    pub check: bool,
}

impl Default for TrueColorOpts {
    fn default() -> Self {
        Self {
            frames: 144,
            out: None,
            check: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FidelitySummary {
    pub width: u16,
    pub height: u16,
    pub yuv444_keyframe_bytes: usize,
    pub yuv444_max_abs_error: u8,
    pub yuv444_psnr: String,
    pub yuv444_is_lossless: bool,
    pub nv12_full_max_abs_error: u8,
    pub nv12_full_psnr_db: f64,
    pub nv12_text_edge_max_abs_error: u8,
    pub nv12_text_edge_psnr_db: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct HighFpsLoopSummary {
    pub target_hz: u16,
    pub budget_ms: f64,
    pub pacer_10s_source240_releases: usize,
    pub frames_measured: usize,
    pub keyframe_roundtrip_ms: f64,
    pub p50_ms: f64,
    pub p99_ms: f64,
    pub mean_ms: f64,
    pub throughput_fps: f64,
    pub avg_delta_bytes: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrueColorReport {
    pub label: &'static str,
    pub fidelity: FidelitySummary,
    pub loop_120hz: HighFpsLoopSummary,
    pub loop_144hz: HighFpsLoopSummary,
}

#[inline]
fn set_px_bgra(buf: &mut [u8], width: usize, x: usize, y: usize, r: u8, g: u8, b: u8) {
    let off = (y * width + x) * 4;
    buf[off] = b;
    buf[off + 1] = g;
    buf[off + 2] = r;
    buf[off + 3] = 255;
}

/// Builds a synthetic `1920x1080` dark-mode IDE frame with 1px red-on-black,
/// blue-on-dark, and subpixel RGB text strokes, plus a boolean mask marking
/// the colored 1px text/edge pixels for targeted chroma-bleed inspection.
fn build_synthetic_ide_frame(width: u16, height: u16) -> (Vec<u8>, Vec<bool>) {
    let w = usize::from(width);
    let h = usize::from(height);
    let mut bgra = vec![0u8; w * h * 4];
    let mut text_mask = vec![false; w * h];

    // Dark IDE editor background (#12141A).
    for y in 0..h {
        for x in 0..w {
            set_px_bgra(&mut bgra, w, x, y, 18, 20, 26);
        }
    }

    // Pure-black inset panel for high-contrast red-on-black 1px strokes.
    for y in 80..360 {
        for x in 80..920 {
            set_px_bgra(&mut bgra, w, x, y, 0, 0, 0);
        }
    }
    // 1px red-on-black horizontal/vertical syntax strokes & fine glyph rungs.
    for row in (100..340).step_by(12) {
        for x in 100..900 {
            if (x % 9) != 0 {
                set_px_bgra(&mut bgra, w, x, row, 255, 0, 0);
                text_mask[row * w + x] = true;
            }
        }
        for dx in (102..890).step_by(18) {
            for dy in 1..6 {
                set_px_bgra(&mut bgra, w, dx, row + dy, 255, 24, 24);
                text_mask[(row + dy) * w + dx] = true;
            }
        }
    }

    // Blue-on-dark IDE terminal/pane (16, 20, 28) with 1px bright blue text.
    for y in 400..760 {
        for x in 80..1200 {
            set_px_bgra(&mut bgra, w, x, y, 16, 20, 28);
        }
    }
    for row in (420..740).step_by(14) {
        for x in 100..1180 {
            if (x % 7) < 5 {
                set_px_bgra(&mut bgra, w, x, row, 48, 128, 255);
                text_mask[row * w + x] = true;
            }
        }
    }

    // Subpixel RGB vertical 1px fringes (ClearType-style R/G/B adjacent columns)
    // and cyan/magenta 1px diagnostic underlines.
    for y in 120..720 {
        for col in (1280..1800).step_by(12) {
            set_px_bgra(&mut bgra, w, col, y, 255, 32, 32);
            set_px_bgra(&mut bgra, w, col + 1, y, 32, 255, 32);
            set_px_bgra(&mut bgra, w, col + 2, y, 32, 64, 255);
            text_mask[y * w + col] = true;
            text_mask[y * w + col + 1] = true;
            text_mask[y * w + col + 2] = true;
        }
    }
    for x in 120..1800 {
        set_px_bgra(&mut bgra, w, x, 820, 0, 230, 255);
        set_px_bgra(&mut bgra, w, x, 840, 255, 40, 220);
        text_mask[820 * w + x] = true;
        text_mask[840 * w + x] = true;
    }

    (bgra, text_mask)
}

/// Simulates BT.709 limited-range 4:2:0 (`NV12`) chroma subsampling +
/// reconstruction so the chroma bleed on 1px colored text is quantified
/// deterministically on the exact same synthetic frame.
fn simulate_bt709_420_roundtrip(bgra: &[u8], width: usize, height: usize) -> Vec<u8> {
    let n = width * height;
    let mut y_plane = vec![0u8; n];
    let mut cb_full = vec![0.0f64; n];
    let mut cr_full = vec![0.0f64; n];

    for (i, px) in bgra.as_chunks::<4>().0.iter().enumerate() {
        let r = f64::from(px[2]);
        let g = f64::from(px[1]);
        let b = f64::from(px[0]);
        // BT.709 studio-range coefficients matching `yq-platform-windows/src/color.rs`.
        let y = 16.0 + (0.2126 * r + 0.7152 * g + 0.0722 * b) * 219.0 / 255.0;
        let cb = 128.0 + (-0.114572 * r - 0.385428 * g + 0.500000 * b) * 224.0 / 255.0;
        let cr = 128.0 + (0.500000 * r - 0.454153 * g - 0.045847 * b) * 224.0 / 255.0;
        y_plane[i] = y.round().clamp(0.0, 255.0) as u8;
        cb_full[i] = cb;
        cr_full[i] = cr;
    }

    let cw = width / 2;
    let ch = height / 2;
    let mut cb_sub = vec![128u8; cw * ch];
    let mut cr_sub = vec![128u8; cw * ch];
    for cy in 0..ch {
        for cx in 0..cw {
            let x0 = cx * 2;
            let y0 = cy * 2;
            let idx00 = y0 * width + x0;
            let idx01 = idx00 + 1;
            let idx10 = idx00 + width;
            let idx11 = idx10 + 1;
            let cb_avg = (cb_full[idx00] + cb_full[idx01] + cb_full[idx10] + cb_full[idx11]) * 0.25;
            let cr_avg = (cr_full[idx00] + cr_full[idx01] + cr_full[idx10] + cr_full[idx11]) * 0.25;
            cb_sub[cy * cw + cx] = cb_avg.round().clamp(16.0, 240.0) as u8;
            cr_sub[cy * cw + cx] = cr_avg.round().clamp(16.0, 240.0) as u8;
        }
    }

    let mut out = vec![0u8; n * 4];
    for y in 0..height {
        let cy = (y / 2).min(ch - 1);
        for x in 0..width {
            let cx = (x / 2).min(cw - 1);
            let idx = y * width + x;
            let yv = (f64::from(y_plane[idx]) - 16.0) * 255.0 / 219.0;
            let cb = (f64::from(cb_sub[cy * cw + cx]) - 128.0) * 255.0 / 224.0;
            let cr = (f64::from(cr_sub[cy * cw + cx]) - 128.0) * 255.0 / 224.0;
            let r = (yv + 1.5748 * cr).round().clamp(0.0, 255.0) as u8;
            let g = (yv - 0.187324 * cb - 0.468124 * cr)
                .round()
                .clamp(0.0, 255.0) as u8;
            let b = (yv + 1.8556 * cb).round().clamp(0.0, 255.0) as u8;
            let off = idx * 4;
            out[off] = b;
            out[off + 1] = g;
            out[off + 2] = r;
            out[off + 3] = 255;
        }
    }
    out
}

fn error_metrics(reference: &[u8], test: &[u8], mask: Option<&[bool]>) -> (u8, f64) {
    let mut max_err = 0u8;
    let mut sq_sum = 0u64;
    let mut channel_count = 0u64;
    for (idx, (a, b)) in reference
        .as_chunks::<4>()
        .0
        .iter()
        .zip(test.as_chunks::<4>().0.iter())
        .enumerate()
    {
        if let Some(m) = mask
            && !m[idx]
        {
            continue;
        }
        for c in 0..3 {
            let diff = a[c].abs_diff(b[c]);
            max_err = max_err.max(diff);
            sq_sum += u64::from(diff) * u64::from(diff);
            channel_count += 1;
        }
    }
    if sq_sum == 0 {
        return (0, f64::INFINITY);
    }
    let mse = sq_sum as f64 / channel_count as f64;
    let psnr = 10.0 * ((255.0 * 255.0) / mse).log10();
    (max_err, psnr)
}

fn pacer_10s_releases_from_240hz(target_hz: u64) -> usize {
    let step_ns = 1_000_000_000 / 240;
    let total_ns = 10 * 1_000_000_000;
    let mut pacer = FramePacer::new(Duration::from_nanos(1_000_000_000 / target_hz));
    let mut releases = 0usize;
    let mut now = 0u64;
    while now < total_ns {
        if pacer.on_frame(now) == PacerDecision::Release {
            releases += 1;
        }
        now += step_ns;
    }
    releases
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Applies realistic desktop dirty-tile updates (moving cursor/caret + scrolling
/// status stripe across 4 tiles) to `frame` in-place.
fn apply_dirty_desktop_tick(frame: &mut [u8], width: usize, tick: usize) {
    let cursor_x = 120 + (tick * 23) % (width - 200);
    let cursor_y = 200 + (tick * 13) % 600;
    for dy in 0..16 {
        for dx in 0..12 {
            let color = if dx < 2 || dy < 2 { 255 } else { 40 };
            set_px_bgra(frame, width, cursor_x + dx, cursor_y + dy, color, 220, 96);
        }
    }
    // Typing caret blink in the blue terminal pane.
    let caret_x = 260 + (tick % 40) * 8;
    let caret_val = if tick.is_multiple_of(2) { 255 } else { 16 };
    for dy in 0..12 {
        set_px_bgra(frame, width, caret_x, 520 + dy, caret_val, caret_val, 255);
    }
}

fn benchmark_high_fps_loop(
    base_frame: &[u8],
    target_hz: u16,
    frames: usize,
) -> Result<HighFpsLoopSummary, String> {
    let count = frames.max(10);
    let mut enc = Yuv444Encoder::new();
    let mut dec = Yuv444Decoder::new();
    let mut payload = Vec::with_capacity(512 * 1024);
    let mut work_frame = base_frame.to_vec();

    // Frame 0: intra keyframe.
    let t_k0 = Instant::now();
    enc.encode_bgra_into(&work_frame, WIDTH, HEIGHT, true, &mut payload)
        .map_err(|e| e.to_string())?;
    let (_, _, decoded_k) = dec.decode_to_bgra(&payload).map_err(|e| e.to_string())?;
    if decoded_k != work_frame.as_slice() {
        return Err("yuv444 keyframe decode mismatch during high-fps loop".into());
    }
    let keyframe_roundtrip_ms = t_k0.elapsed().as_secs_f64() * 1000.0;

    let mut frame_times_ms = Vec::with_capacity(count);
    let mut total_delta_bytes = 0usize;
    let loop_start = Instant::now();

    for tick in 1..=count {
        apply_dirty_desktop_tick(&mut work_frame, usize::from(WIDTH), tick);
        let t0 = Instant::now();
        enc.encode_bgra_into(&work_frame, WIDTH, HEIGHT, false, &mut payload)
            .map_err(|e| e.to_string())?;
        let (_, _, decoded) = dec.decode_to_bgra(&payload).map_err(|e| e.to_string())?;
        if decoded.len() != work_frame.len() {
            return Err("yuv444 decoded length mismatch".into());
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        frame_times_ms.push(elapsed_ms);
        total_delta_bytes += payload.len();
    }
    let total_secs = loop_start.elapsed().as_secs_f64().max(1e-9);

    let mean_ms = frame_times_ms.iter().sum::<f64>() / frame_times_ms.len() as f64;
    frame_times_ms.sort_by(f64::total_cmp);
    let p50_ms = percentile(&frame_times_ms, 0.50);
    let p99_ms = percentile(&frame_times_ms, 0.99);
    let throughput_fps = count as f64 / total_secs;

    Ok(HighFpsLoopSummary {
        target_hz,
        budget_ms: 1000.0 / f64::from(target_hz),
        pacer_10s_source240_releases: pacer_10s_releases_from_240hz(u64::from(target_hz)),
        frames_measured: count,
        keyframe_roundtrip_ms,
        p50_ms,
        p99_ms,
        mean_ms,
        throughput_fps,
        avg_delta_bytes: total_delta_bytes / count,
    })
}

pub fn run_true_color(opts: TrueColorOpts) -> Result<TrueColorReport, String> {
    let (frame, text_mask) = build_synthetic_ide_frame(WIDTH, HEIGHT);

    let mut enc = Yuv444Encoder::new();
    let mut dec = Yuv444Decoder::new();
    let (encoded, is_kf) = enc
        .encode_bgra(&frame, WIDTH, HEIGHT, true)
        .map_err(|e| e.to_string())?;
    if !is_kf {
        return Err("expected keyframe on initial Yuv444 encode".into());
    }
    let (_, _, decoded_444) = dec.decode_to_bgra(&encoded).map_err(|e| e.to_string())?;
    let (y444_err, y444_psnr) = error_metrics(&frame, decoded_444, None);

    let nv12_sim = simulate_bt709_420_roundtrip(&frame, usize::from(WIDTH), usize::from(HEIGHT));
    let (nv12_full_err, nv12_full_psnr) = error_metrics(&frame, &nv12_sim, None);
    let (nv12_edge_err, nv12_edge_psnr) = error_metrics(&frame, &nv12_sim, Some(&text_mask));

    let fidelity = FidelitySummary {
        width: WIDTH,
        height: HEIGHT,
        yuv444_keyframe_bytes: encoded.len(),
        yuv444_max_abs_error: y444_err,
        yuv444_psnr: if y444_psnr.is_infinite() {
            "inf".to_string()
        } else {
            format!("{y444_psnr:.2}")
        },
        yuv444_is_lossless: y444_err == 0 && y444_psnr.is_infinite(),
        nv12_full_max_abs_error: nv12_full_err,
        nv12_full_psnr_db: nv12_full_psnr,
        nv12_text_edge_max_abs_error: nv12_edge_err,
        nv12_text_edge_psnr_db: nv12_edge_psnr,
    };

    let loop_120hz = benchmark_high_fps_loop(&frame, 120, opts.frames)?;
    let loop_144hz = benchmark_high_fps_loop(&frame, 144, opts.frames)?;

    let report = TrueColorReport {
        label: "Stage 4A: 4:4:4 true-color lossless-text & 120/144Hz pacing",
        fidelity,
        loop_120hz,
        loop_144hz,
    };

    if let Some(path) = &opts.out {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| format!("create_dir_all: {e}"))?;
        }
        let json = serde_json::to_string_pretty(&report)
            .map_err(|e| format!("serialize true_color report: {e}"))?;
        std::fs::write(path, json).map_err(|e| format!("write {}: {e}", path.display()))?;
    }

    Ok(report)
}

pub fn check_true_color(report: &TrueColorReport) -> Result<(), Vec<String>> {
    let mut misses = Vec::new();
    if report.fidelity.yuv444_max_abs_error != 0 || !report.fidelity.yuv444_is_lossless {
        misses.push(format!(
            "yuv444 round-trip must be bit-exact (max_abs_error=0, psnr=inf), got err={} psnr={}",
            report.fidelity.yuv444_max_abs_error, report.fidelity.yuv444_psnr
        ));
    }
    if report.fidelity.nv12_text_edge_max_abs_error == 0 {
        misses
            .push("expected BT.709 4:2:0 reference to exhibit non-zero 1px text edge error".into());
    }
    if !(1199..=1201).contains(&report.loop_120hz.pacer_10s_source240_releases) {
        misses.push(format!(
            "120Hz FramePacer 10s releases out of range: {}",
            report.loop_120hz.pacer_10s_source240_releases
        ));
    }
    if !(1439..=1441).contains(&report.loop_144hz.pacer_10s_source240_releases) {
        misses.push(format!(
            "144Hz FramePacer 10s releases out of range: {}",
            report.loop_144hz.pacer_10s_source240_releases
        ));
    }
    if report.loop_120hz.p50_ms > BUDGET_120HZ_MS {
        misses.push(format!(
            "120Hz loop p50 {:.3} ms exceeds {:.3} ms frame budget",
            report.loop_120hz.p50_ms, BUDGET_120HZ_MS
        ));
    }
    if report.loop_144hz.p50_ms > BUDGET_144HZ_MS {
        misses.push(format!(
            "144Hz loop p50 {:.3} ms exceeds {:.3} ms frame budget",
            report.loop_144hz.p50_ms, BUDGET_144HZ_MS
        ));
    }
    if misses.is_empty() {
        Ok(())
    } else {
        Err(misses)
    }
}

pub fn print_report(report: &TrueColorReport) {
    println!("yq-bench true-color — {}", report.label);
    println!(
        "  1920x1080 Yuv444 (4:4:4): max_abs_err={}, psnr={}, keyframe_bytes={}",
        report.fidelity.yuv444_max_abs_error,
        report.fidelity.yuv444_psnr,
        report.fidelity.yuv444_keyframe_bytes
    );
    println!(
        "  1920x1080 BT.709 (4:2:0): full_max_err={} (psnr={:.2} dB), 1px_text_max_err={} (psnr={:.2} dB)",
        report.fidelity.nv12_full_max_abs_error,
        report.fidelity.nv12_full_psnr_db,
        report.fidelity.nv12_text_edge_max_abs_error,
        report.fidelity.nv12_text_edge_psnr_db
    );
    for l in [&report.loop_120hz, &report.loop_144hz] {
        println!(
            "  {}Hz (budget {:.2} ms): pacer_10s={}, kf={:.2} ms, p50={:.3} ms, p99={:.3} ms, throughput={:.1} fps, avg_delta={} B",
            l.target_hz,
            l.budget_ms,
            l.pacer_10s_source240_releases,
            l.keyframe_roundtrip_ms,
            l.p50_ms,
            l.p99_ms,
            l.throughput_fps,
            l.avg_delta_bytes
        );
    }
}
