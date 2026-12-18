//! Regression test for fix F7 (part a): the decoder follows the stream's
//! size when its output type is renegotiated.
//!
//! A decoder built at one size must decode a stream of another size at the
//! stream's own size: every decoded texture carries the stream's dimensions
//! and the picture is the frame's own source (PSNR against the source
//! pattern that was encoded into THAT frame, so a top-left crop of a larger
//! stream cannot pass, and neither can a decoder that plays the wrong
//! frame's content). Real hardware `MfEncoder` at the stream size encodes
//! synthetic frames, keyframe first; a real `MfDecoder` built at the
//! scenario's built size decodes them.
//!
//! Covers the start-up diagnostic's defects D1/D2
//! (`.superpowers/sdd/2026-12-17-phase1a-stream/diag-startup-report.md`):
//! before the fix a stream smaller than the built size errored on every
//! frame, and a larger stream decoded "successfully" but came out silently
//! cropped to the built size.
//!
//! Run (desktop unlocked):
//! `timeout 600 cargo test --release -p yq-platform-windows --test \
//!  decoder_size -- --ignored --nocapture`

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_FLAG, D3D11_TEXTURE2D_DESC,
};
use yq_core::clock::monotonic_ns;
use yq_core::platform::{CapturedFrame, CodedFrame, Decoder, EncodedBytes, Encoder};
use yq_core::protocol::{Codec, DisplayInfo, FLAG_KEYFRAME, FrameHeader};
use yq_platform_windows::color::ColorConverter;
use yq_platform_windows::decoder::MfDecoder;
use yq_platform_windows::encoder::MfEncoder;
use yq_platform_windows::gpu::{
    Gpu, create_bgra_texture, pick_render_gpu, readback_bytes, upload_bytes,
};
use yq_platform_windows::gpu_wait::gpu_flush_and_wait;
use yq_platform_windows::imgutil::psnr_db;
use yq_platform_windows::synth::make_bgra_pattern;
use yq_platform_windows::texture::WinTexture;

const FRAMES: u32 = 10;

/// Floor for "the picture is the frame's own source", picked from measured
/// values with margin: on this machine the correct decodes measured
/// 22.5 dB (720p), 23.1 dB (1366x768), 25.9 dB (1080p) and 28.7 dB
/// (2560x1600) minima at 8000 kbps - measured in fix F7 (a) against the
/// stream's full source (pattern 0), while this test compares each frame
/// against its own source pattern; the two differ only in the moved 64x64
/// white square, so the per-frame values sit in the same range - while the
/// unfixed crop comparisons measured 15.3-16.4 dB. Anything below 20 dB
/// means a wrong or broken picture, not codec loss.
const PSNR_FLOOR_DB: f64 = 20.0;

struct Scenario {
    tag: &'static str,
    /// The size the decoder under test is built for.
    build: (u16, u16),
    /// The size the stream is encoded at.
    stream: (u16, u16),
}

fn coded(out: EncodedBytes, seq: u64) -> CodedFrame {
    CodedFrame {
        header: FrameHeader {
            seq,
            capture_ns: 0,
            codec: Codec::H264.as_u8(),
            flags: if out.keyframe { FLAG_KEYFRAME } else { 0 },
            display_id: 0,
            width: out.width,
            height: out.height,
            payload_len: out.data.len() as u32,
        },
        data: out.data,
    }
}

/// Encodes `FRAMES` frames at the stream size, decodes them with a decoder
/// built at the built size, and checks that every decoded texture has the
/// stream's dimensions and carries the source picture. `Err` carries the
/// concrete findings (decode errors, off-size outputs, PSNR).
fn run_scenario(gpu: &Gpu, conv: &ColorConverter, sc: &Scenario) -> Result<(), String> {
    let (sw, sh) = (u32::from(sc.stream.0), u32::from(sc.stream.1));
    let tag = sc.tag;

    let (render, misc) = (D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_FLAG(0));

    // Encode FRAMES frames at the stream size with the real hardware
    // encoder, keyframe first.
    let mut enc =
        MfEncoder::new(gpu, Codec::H264, sc.stream.0, sc.stream.1, 8000, 30).map_err(|e| {
            format!(
                "{tag}: the encoder refuses {}x{}: {e}",
                sc.stream.0, sc.stream.1
            )
        })?;
    let tex = create_bgra_texture(&gpu.device, sw, sh, render, misc)
        .map_err(|e| format!("{tag}: create encode texture: {e}"))?;
    let mut codeds = Vec::new();
    for i in 0..FRAMES {
        upload_bytes(
            &gpu.context,
            &tex,
            &make_bgra_pattern(sw, sh, i + 1),
            (sw * 4) as usize,
        )
        .map_err(|e| format!("{tag}: upload frame {i}: {e}"))?;
        let frame = CapturedFrame {
            texture: WinTexture::new(tex.clone()).as_video_texture(),
            capture_ns: monotonic_ns(),
            display: DisplayInfo {
                display_id: 0,
                width: sc.stream.0,
                height: sc.stream.1,
            },
        };
        let out = Encoder::encode(&mut enc, frame, i == 0)
            .map_err(|e| format!("{tag}: encode frame {i}: {e}"))?;
        codeds.push(coded(out, u64::from(i)));
    }
    drop(enc);

    // The decoder under test, built at the scenario's build size. Every
    // wait below is bounded inside `MfDecoder` (`decode` waits at most
    // OUTPUT_WAIT per frame), so the whole scenario is bounded.
    let mut dec = MfDecoder::new(gpu, Codec::H264, sc.build.0, sc.build.1)
        .map_err(|e| format!("{tag}: decoder build: {e}"))?;

    let mut dims = Vec::new();
    let mut psnrs = Vec::new();
    let mut errors = Vec::new();
    let bgra_out = create_bgra_texture(&gpu.device, sw, sh, render, misc)
        .map_err(|e| format!("{tag}: create compare texture: {e}"))?;
    for (i, cf) in codeds.iter().enumerate() {
        match Decoder::decode(&mut dec, cf) {
            Ok(Some(vtex)) => {
                let nv12 = WinTexture::from_video(&vtex)
                    .map_err(|e| format!("{tag}: frame {i}: unwrap video texture: {e}"))?;
                let mut d = D3D11_TEXTURE2D_DESC::default();
                unsafe { nv12.GetDesc(&mut d) };
                dims.push((d.Width, d.Height));
                // Picture check in the BGRA domain, against the frame's OWN
                // source: frame i was encoded from pattern i+1, so the
                // expected picture is that pattern regenerated (the patterns
                // are deterministic). Comparing every frame against one
                // fixed pattern would miss a decoder that plays the wrong
                // frame's content.
                let expected = make_bgra_pattern(sw, sh, i as u32 + 1);
                conv.nv12_to_bgra(&gpu.context, nv12, &bgra_out, sw, sh)
                    .map_err(|e| format!("{tag}: frame {i}: nv12_to_bgra: {e}"))?;
                gpu_flush_and_wait(&gpu.context)
                    .map_err(|e| format!("{tag}: frame {i}: flush: {e}"))?;
                let got = readback_bytes(&gpu.context, &bgra_out, (sw * 4) as usize, sh as usize)
                    .map_err(|e| format!("{tag}: frame {i}: read back: {e}"))?;
                psnrs.push(psnr_db(&expected, &got));
            }
            Ok(None) => errors.push(format!("frame {i}: no output within the bounded wait")),
            Err(e) => errors.push(format!("frame {i}: {e}")),
        }
    }

    let min_psnr = psnrs.iter().cloned().fold(f64::INFINITY, f64::min);

    let mut problems = Vec::new();
    if !errors.is_empty() {
        problems.push(format!(
            "{}/{} frames did not decode: {}",
            errors.len(),
            codeds.len(),
            errors.join("; ")
        ));
    }
    let mut wrong_dims: Vec<(u32, u32)> = dims.iter().copied().filter(|d| *d != (sw, sh)).collect();
    wrong_dims.sort_unstable();
    wrong_dims.dedup();
    if !wrong_dims.is_empty() {
        problems.push(format!(
            "every decoded texture must be {sw}x{sh} (the stream's size), got off-size {wrong_dims:?}"
        ));
    }
    if psnrs.len() == codeds.len() && min_psnr < PSNR_FLOOR_DB {
        problems.push(format!(
            "picture is not the source: min PSNR {min_psnr:.2} dB < floor {PSNR_FLOOR_DB} dB"
        ));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{} (built {}x{} -> stream {}x{}): {}",
            tag,
            sc.build.0,
            sc.build.1,
            sc.stream.0,
            sc.stream.1,
            problems.join(" | ")
        ))
    }
}

#[test]
#[ignore = "需要桌面会话和显卡"]
fn decoder_follows_stream_size_after_renegotiation() {
    let gpu = pick_render_gpu().unwrap();
    let conv = ColorConverter::new(&gpu).unwrap();
    let scenarios = [
        Scenario {
            tag: "control_matched",
            build: (1920, 1080),
            stream: (1920, 1080),
        },
        Scenario {
            tag: "smaller_stream",
            build: (1920, 1080),
            stream: (1280, 720),
        },
        Scenario {
            tag: "larger_stream_1600p",
            build: (1920, 1080),
            stream: (2560, 1600),
        },
        Scenario {
            tag: "larger_stream_1080p",
            build: (1280, 720),
            stream: (1920, 1080),
        },
        Scenario {
            tag: "odd_size_stream",
            build: (1920, 1080),
            stream: (1366, 768),
        },
    ];
    // Run every scenario even when some fail, so one run reports each
    // defect separately.
    let mut failures = Vec::new();
    for sc in &scenarios {
        if let Err(msg) = run_scenario(&gpu, &conv, sc) {
            failures.push(msg);
        }
    }
    assert!(
        failures.is_empty(),
        "the decoder must follow the stream's size:\n{}",
        failures.join("\n-----\n")
    );
}
