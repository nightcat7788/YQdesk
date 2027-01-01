//! Offline hardware text regression measurement. Run tools/measure-static-text.ps1.
//! The atlas contains 32 grayscale glyphs each at 12 and 14 physical px.
//! Measure recognition against known cell boundaries, not general OCR. Times in
//! the refinement schedule are virtual; resume latency is encoder wall time.

#![cfg(windows)]

use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_FLAG, ID3D11Texture2D,
};
use yq_core::media::refine::{StaticRefineConfig, StaticRefiner};
use yq_core::platform::{CapturedFrame, CodedFrame, Decoder, Encoder, VideoTexture};
use yq_core::protocol::{Codec, DisplayInfo, FLAG_KEYFRAME, FrameHeader};
use yq_platform_windows::color::ColorConverter;
use yq_platform_windows::decoder::MfDecoder;
use yq_platform_windows::encoder::MfEncoder;
use yq_platform_windows::flutter_present::HdTextPass;
use yq_platform_windows::gpu::{
    Gpu, create_bgra_texture, pick_render_gpu, readback_bytes, upload_bytes,
};
use yq_platform_windows::gpu_wait::gpu_flush_and_wait;
use yq_platform_windows::texture::WinTexture;

const CELL: usize = 20;
const AREA: usize = CELL * CELL;
const CHARS: usize = 32;
const MOTION: usize = 16;
const STEP_NS: u64 = 16_666_667;

// Alternating sizes, evenly populated character set. Vary the row phase
// to avoid making a whole vertical strip of repeated glyphs.
fn glyph(row: usize, col: usize) -> usize {
    let block = row * 11 + col / CHARS;
    let start = (block * 351 + block * block * 29) >> 3;
    (row % 2) * CHARS + (start + col * (2 * row + 1)) % CHARS
}

fn page(atlas: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut pixels = vec![255; 4 * w * h];
    for (y, line) in pixels.chunks_exact_mut(w * 4).enumerate() {
        // A dense spreadsheet over the test strip. Pack the 20px cells
        // into 16px columns; repeat a tinted heading every six rows.
        let dense = y < h - 3 * CELL;
        let pitch = if dense { 16 } else { CELL };
        let row = y / CELL;
        for (x, cell) in line.chunks_exact_mut(pitch * 4).enumerate() {
            let offset = glyph(row, x) * AREA + (y % CELL) * CELL + (CELL - pitch) / 2;
            let header = dense && row.is_multiple_of(6);
            for (pixel, gray) in cell.as_chunks_mut::<4>().0.iter_mut().zip(&atlas[offset..]) {
                if header {
                    let ink = 255 - gray;
                    pixel[0] = ink.max(132);
                    pixel[1] = ink.max(79);
                    pixel[2] = ink.max(41);
                } else {
                    pixel[..3].fill(*gray);
                }
            }
        }
    }
    pixels
}

// Cover the same aligned patch on every pass. Compare against every glyph
// at that font size and retain the pixel error to the actual source as well.
fn score(atlas: &[u8], pixels: &[u8], stride: usize, stop_row: usize, size: usize) -> (usize, f64) {
    let mut wrong = 0;
    let mut sse = 0u64;
    let row = pixels.len() / stride / CELL - 2 + size;
    for col in 0..CHARS {
        let mut sample = [0; AREA];
        for (y, line) in sample.as_chunks_mut::<CELL>().0.iter_mut().enumerate() {
            let start = (row * CELL + y) * stride + col * CELL * 4;
            for (dst, src) in line.iter_mut().zip(pixels[start..].iter().step_by(4)) {
                *dst = *src;
            }
        }
        let target = glyph(stop_row + row, col);
        let mut best = (u32::MAX, 0);
        for i in size * CHARS..(size + 1) * CHARS {
            let diff: u32 = sample
                .iter()
                .zip(&atlas[i * AREA..])
                .map(|(a, b)| (i32::from(*a) - i32::from(*b)).unsigned_abs().pow(2))
                .sum();
            best = best.min((diff, i));
            if i == target {
                sse += u64::from(diff);
            }
        }
        wrong += usize::from(best.1 != target);
    }
    (wrong, (sse as f64 / (CHARS * AREA) as f64).sqrt())
}

fn measure(
    gpu: &Gpu,
    atlas: &[u8],
    page: &[u8],
    display: DisplayInfo,
    kbps: u32,
    cfg: StaticRefineConfig,
    label: &str,
) {
    let (w, h) = (u32::from(display.width), u32::from(display.height));
    let stride = w as usize * 4;
    // The last window of the page is reserved for the resume sample.
    let stop_row = (page.len() / stride - h as usize) / CELL - 1;
    let src = create_bgra_texture(
        &gpu.device,
        w,
        h,
        D3D11_BIND_FLAG(0),
        D3D11_RESOURCE_MISC_FLAG(0),
    )
    .unwrap();
    let codec = match std::env::var("YQ_STATIC_CODEC").as_deref() {
        Ok("Hevc") => Codec::Hevc,
        Ok("Av1") => Codec::Av1,
        _ => Codec::H264,
    };
    let mut enc = MfEncoder::new(gpu, codec, display.width, display.height, kbps, 600).unwrap();
    let mut frames = Vec::new();
    let mut encode = |frame: CapturedFrame| {
        let seq = frames.len() as u64;
        let capture_ns = frame.capture_ns;
        let start = Instant::now();
        let out = enc.encode(frame, seq == 0).unwrap();
        let micros = start.elapsed().as_micros();
        let len = out.data.len();
        frames.push(CodedFrame {
            header: FrameHeader {
                seq,
                capture_ns,
                codec: out.codec.as_u8(),
                flags: if out.keyframe { FLAG_KEYFRAME } else { 0 },
                display_id: 0,
                width: out.width,
                height: out.height,
                payload_len: len as u32,
            },
            data: out.data,
        });
        (len, micros)
    };
    let scroll = |i: usize, capture_ns| {
        upload_bytes(&gpu.context, &src, &page[stride * CELL * i..], stride).unwrap();
        CapturedFrame {
            texture: WinTexture::new(src.clone()).as_video_texture(),
            capture_ns,
            display: display.clone(),
        }
    };
    let mut refiner = StaticRefiner::new(cfg);
    for i in 0..=MOTION {
        let now = i as u64 * STEP_NS;
        let frame = scroll(if i == MOTION { stop_row } else { i }, now);
        encode(frame.clone());
        refiner.on_motion(frame, now);
    }
    let stop = MOTION as u64 * STEP_NS;
    let mut bytes = vec![0usize];
    let mut now = stop;
    let resume = stop + 1_000_000_000;
    while now < resume {
        now += refiner
            .next_poll_timeout(now, Duration::from_secs(1))
            .as_nanos() as u64;
        if now >= resume {
            break;
        }
        let frame = refiner.poll_refine(now).unwrap();
        let (len, _) = encode(frame);
        bytes.push(bytes.last().unwrap() + len);
        refiner.on_refine_encoded(len, now);
    }
    let (_, resume_us) = encode(scroll(stop_row + 1, resume));
    drop(enc);

    let conv = ColorConverter::new(gpu).unwrap();
    let bgra = create_bgra_texture(
        &gpu.device,
        w,
        h,
        D3D11_BIND_RENDER_TARGET,
        D3D11_RESOURCE_MISC_FLAG(0),
    )
    .unwrap();
    let compare_filter = std::env::var_os("YQ_STATIC_HD_TEXT").is_some();
    let mut filter = if compare_filter {
        HdTextPass::new(&gpu.device, w, h).unwrap()
    } else {
        None
    };
    let mut dec = MfDecoder::new(gpu, codec, display.width, display.height).unwrap();
    let mut decoded = 0;
    let mut compare = |tex: VideoTexture| {
        let i = decoded;
        decoded += 1;
        if i < MOTION || i >= MOTION + bytes.len() {
            return;
        }
        let pass = i - MOTION;
        let nv12 = WinTexture::from_video(&tex).unwrap();
        let raw = filter.as_ref().map_or(&bgra, HdTextPass::input);
        conv.nv12_to_bgra(&gpu.context, nv12, raw, w, h).unwrap();
        gpu_flush_and_wait(&gpu.context).unwrap();
        let report = |label: &str, surface: &ID3D11Texture2D, filter_us: u128| {
            let pixels = readback_bytes(&gpu.context, surface, stride, h as usize).unwrap();
            let (e12, rms12) = score(atlas, &pixels, stride, stop_row, 0);
            let (e14, rms14) = score(atlas, &pixels, stride, stop_row, 1);
            let ms = (frames[i].header.capture_ns - stop) / 1_000_000;
            let extra = if compare_filter {
                format!(",{filter_us}")
            } else {
                String::new()
            };
            println!(
                "text,{label},{w},{kbps},{pass},{ms},{},{e12},{e14},{rms12:.2},{rms14:.2},{resume_us}{extra}",
                bytes[pass]
            );
        };
        report(label, raw, 0);
        if compare_filter {
            // Pair on the *same decoded surface*, without re-encoding or
            // changing the timing/byte budget. Only the bench reads it back.
            let mut elapsed = 0;
            if let Some(filter) = &mut filter {
                let start = Instant::now();
                filter.draw(&gpu.context, &bgra).unwrap();
                gpu_flush_and_wait(&gpu.context).unwrap();
                elapsed = start.elapsed().as_micros();
            }
            report(&label.replace("baseline", "candidate"), &bgra, elapsed);
        }
    };
    for frame in &frames {
        if let Some(tex) = dec.decode(frame).unwrap() {
            compare(tex);
        }
    }
    while let Some(tex) = dec.drain(Duration::from_secs(2)).unwrap() {
        compare(tex);
    }
    assert_eq!(
        decoded,
        frames.len(),
        "decoder must return one picture per input"
    );
}

#[test]
#[ignore = "requires Windows video hardware and the generated glyphs, run tools/measure-static-text.ps1"]
fn scroll_then_refine() {
    let atlas = std::fs::read(std::env::var_os("YQ_STATIC_GLYPHS").unwrap()).unwrap();
    assert_eq!(atlas.len(), 2 * CHARS * AREA);
    let pairs: usize = std::env::var("YQ_STATIC_PAIRS").unwrap().parse().unwrap();
    let gpu = pick_render_gpu().unwrap();
    let hd_text = std::env::var_os("YQ_STATIC_HD_TEXT").is_some();
    let extra = if hd_text { ",filter_us" } else { "" };
    println!(
        "text,scenario,pair,profile,width,kbps,pass,elapsed_ms,cumulative_bytes,wrong12,wrong14,rmse12,rmse14,resume_encode_us{extra}"
    );
    let mut resolutions = vec![(1920, 1080), (3840, 2160)];
    if hd_text {
        resolutions.push((2560, 1440));
    }
    for (width, height) in resolutions {
        let display = DisplayInfo {
            display_id: 0,
            width,
            height,
        };
        // Last scroll moves one line or nine. Within each pair both codecs
        // start fresh and receive the identical sequence of source textures.
        for (scenario, stop_row) in [("scroll", MOTION), ("jump", MOTION + 8)] {
            let sheet = page(
                &atlas,
                width as usize,
                height as usize + CELL * (stop_row + 1),
            );
            let stride = 4 * width as usize;
            let source = &sheet[stride * stop_row * CELL..sheet.len() - stride * CELL];
            for size in 0..2 {
                assert_eq!(score(&atlas, source, stride, stop_row, size), (0, 0.0));
            }
            for kbps in [4000, 8000] {
                let baseline = StaticRefineConfig::desktop_default();
                let candidate = baseline.for_text(u32::from(width), u32::from(height), kbps);
                for pair in 1..=pairs {
                    if hd_text {
                        let label = format!("{scenario},{pair},baseline");
                        measure(
                            &gpu,
                            &atlas,
                            &sheet,
                            display.clone(),
                            kbps,
                            baseline,
                            &label,
                        );
                        continue;
                    }
                    let mut runs = [("baseline", baseline), ("candidate", candidate)];
                    if pair.is_multiple_of(2) {
                        runs.reverse();
                    }
                    for (profile, cfg) in runs {
                        let label = format!("{scenario},{pair},{profile}");
                        measure(&gpu, &atlas, &sheet, display.clone(), kbps, cfg, &label);
                    }
                }
            }
        }
    }
}
