//! Rate-control facts for [`MfEncoder`], pinned one per test (plan C Task 4).
//! All ignored by default; run one at a time on a desktop session with a
//! GPU: `cargo test -p yq-platform-windows --test encoder_rate <name> -- \
//! --ignored --nocapture`.
//!
//! Everything below was measured on the reference machine (Intel Arc 130T,
//! H.264 MFT "Intel® Quick Sync Video H.264 Encoder MF") in the plan C
//! probe; the assertions pin those numbers with bands wide enough to be
//! stable and tight enough to mean something. The plain source is the
//! repository's `synth::make_nv12_pattern` (cheap: its settled CBR frames
//! sit exactly on the padding budget, which makes the budget readable
//! straight off the frame sizes); the rich source is the deterministic
//! scrolling checker + LCG noise pattern below (demands ~9-10 Mbit/s at
//! 1080p60, far above both test targets). HEVC behaves the same in the
//! probe but is not pinned here.

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_RESOURCE_MISC_FLAG, ID3D11Texture2D,
};
use yq_core::platform::{Encoder, RateControl};
use yq_core::protocol::Codec;
use yq_platform_windows::encoder::{EncodedFrame, MfEncoder};
use yq_platform_windows::gpu::{
    Gpu, adapter_name, create_nv12_texture, pick_render_gpu, upload_bytes,
};
use yq_platform_windows::gpu_wait::gpu_flush_and_wait;
mod support;

use support::synth::make_nv12_pattern;

/// Segment length: 180 frames = 3 s at the 60 fps cadence the encoder is
/// configured for.
const SEGMENT: u64 = 180;
/// Encoder GOP (2 s at 60 fps).
const GOP: u32 = 120;
const W: u32 = 1920;
const H: u32 = 1080;
/// Rotating encode-input textures, one more than the encoder's own pool, so
/// an upload never overwrites a texture the MFT may still be reading.
const POOL: usize = 4;

/// A rich 1080p NV12 test frame: unlike `synth::make_nv12_pattern` (a static
/// gradient plus one 64x64 moving block - far below both test targets), this
/// scrolls a 2x2 checkerboard over the whole frame, moves two per-frame LCG
/// noise blocks (incompressible) and a chroma noise band through the picture,
/// so the encoder really has motion and texture to spend a target on.
/// Deterministic in `frame_no`.
fn rich_nv12(w: u32, h: u32, frame_no: u32) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let f = frame_no as usize;
    let mut buf = vec![0u8; w * h * 3 / 2];
    // Y plane: horizontal gradient plus a diagonally scrolling 4x4 checker.
    for (y, row) in buf[..w * h].chunks_exact_mut(w).enumerate() {
        for (x, px) in row.iter_mut().enumerate() {
            let grad = ((x * 255) / w.saturating_sub(1).max(1)) as u8;
            let checker = ((((x >> 2) + f) ^ ((y >> 2) + f)) & 1) * 40;
            *px = grad.saturating_add(checker as u8);
        }
    }
    // Two moving noise blocks: fresh LCG noise on every frame.
    let noise = |bx: usize, by: usize, bw: usize, bh: usize, mut s: u64, out: &mut [u8]| {
        for yy in by..(by + bh).min(h) {
            let row = yy * w;
            for xx in bx..(bx + bw).min(w) {
                s = s
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                out[row + xx] = (s >> 33) as u8;
            }
        }
    };
    let (bw1, bh1) = (96, 54);
    let bx1 = (f * 37) % (w - bw1).max(1);
    let by1 = (f * 23) % (h - bh1).max(1);
    noise(bx1, by1, bw1, bh1, (f as u64) | 1, &mut buf[..w * h]);
    let (bw2, bh2) = (56, 56);
    let bx2 = (w - bw2).saturating_sub((f * 19) % (w - bw2).max(1));
    let by2 = (h - bh2).saturating_sub((f * 29) % (h - bh2).max(1));
    noise(
        bx2,
        by2,
        bw2,
        bh2,
        (f as u64) ^ 0x5DEECE66D,
        &mut buf[..w * h],
    );
    // UV plane: per-frame shifting gradient plus a moving noise band.
    let (uw, uh) = (w, h / 2);
    let uv = &mut buf[w * h..];
    for (y, row) in uv.chunks_exact_mut(uw).enumerate() {
        for (x, px) in row.iter_mut().enumerate() {
            *px = (((x * 255) / uw.saturating_sub(1).max(1)) as u8).wrapping_add((y + f) as u8);
        }
    }
    let band_w = 32usize;
    let band_x = (f * 53) % (uw - band_w).max(1);
    let mut s = (f as u64).wrapping_mul(0x2545F4914F6CDD1D) | 1;
    for y in 0..uh {
        let row = y * uw;
        for x in band_x..band_x + band_w {
            s = s
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            uv[row + x] = (s >> 33) as u8;
        }
    }
    buf
}

/// Test rig: the render GPU plus the rotating NV12 input textures.
struct Rig<'a> {
    gpu: &'a Gpu,
    pool: [ID3D11Texture2D; POOL],
}

impl<'a> Rig<'a> {
    fn new(gpu: &'a Gpu) -> Rig<'a> {
        Self {
            gpu,
            pool: core::array::from_fn(|_| {
                create_nv12_texture(
                    &gpu.device,
                    W,
                    H,
                    D3D11_BIND_FLAG(0),
                    D3D11_RESOURCE_MISC_FLAG(0),
                )
                .unwrap()
            }),
        }
    }

    /// Feeds `range` frames of the plain synthetic source (`make_nv12_pattern`)
    /// and collects the outputs that come back, tagged with the stream frame
    /// number the MFT echoes (`seg_base + EncodedFrame::frame_no`; a rebuilt
    /// encoder numbers its stream from 0 again).
    fn feed_plain(
        &self,
        enc: &mut MfEncoder,
        range: core::ops::Range<u64>,
        seg_base: u64,
        out: &mut Vec<(u64, EncodedFrame)>,
    ) {
        for i in range {
            let tex = &self.pool[(i as usize) % POOL];
            upload_bytes(
                &self.gpu.context,
                tex,
                &make_nv12_pattern(W, H, i as u32),
                W as usize,
            )
            .unwrap();
            gpu_flush_and_wait(&self.gpu.context).unwrap();
            if let Some(frame) = enc.encode_nv12(tex, false).unwrap() {
                out.push((seg_base + frame.frame_no, frame));
            }
        }
    }

    /// Feeds `range` frames of the rich pattern, otherwise like
    /// [`Rig::feed_plain`].
    fn feed_rich(
        &self,
        enc: &mut MfEncoder,
        range: core::ops::Range<u64>,
        seg_base: u64,
        out: &mut Vec<(u64, EncodedFrame)>,
    ) {
        for i in range {
            let tex = &self.pool[(i as usize) % POOL];
            upload_bytes(
                &self.gpu.context,
                tex,
                &rich_nv12(W, H, i as u32),
                W as usize,
            )
            .unwrap();
            gpu_flush_and_wait(&self.gpu.context).unwrap();
            if let Some(frame) = enc.encode_nv12(tex, false).unwrap() {
                out.push((seg_base + frame.frame_no, frame));
            }
        }
    }

    /// Drains every outstanding output of `enc` into `out`.
    fn drain(enc: &mut MfEncoder, seg_base: u64, out: &mut Vec<(u64, EncodedFrame)>) {
        while let Some(frame) = enc.drain(std::time::Duration::from_secs(2)).unwrap() {
            out.push((seg_base + frame.frame_no, frame));
        }
    }
}

/// Mean size of the non-keyframe outputs whose stream numbers fall in `lo..hi`
/// (the padding budget reads directly off the plain content's settled frame
/// sizes).
fn mean_p_bytes(all: &[(u64, EncodedFrame)], lo: u64, hi: u64) -> usize {
    let p: Vec<usize> = all
        .iter()
        .filter(|(no, f)| *no >= lo && *no < hi && !f.keyframe)
        .map(|(_, f)| f.data.len())
        .collect();
    assert!(
        !p.is_empty(),
        "no non-keyframe outputs in {lo}..{hi} (collected {} frames)",
        all.len()
    );
    p.iter().sum::<usize>() / p.len()
}

/// Total bytes over `lo..hi` converted to an implied bitrate in Mbit/s at the
/// 60 fps cadence.
fn implied_mbit(all: &[(u64, EncodedFrame)], lo: u64, hi: u64) -> f64 {
    let frames: Vec<&(u64, EncodedFrame)> =
        all.iter().filter(|(no, _)| *no >= lo && *no < hi).collect();
    assert_eq!(
        frames.len() as u64,
        hi - lo,
        "missing outputs in {lo}..{hi}"
    );
    let bytes: usize = frames.iter().map(|(_, f)| f.data.len()).sum();
    bytes as f64 * 8.0 / ((hi - lo) as f64 / 60.0) / 1_000_000.0
}

/// (a) A mid-stream `set_bitrate_kbps(2000)` on an encoder built at 8000 kbps
/// is *accepted but not followed*: the trait contract answers `Ok(false)` and
/// the plain frames keep being padded to the constructed budget (8000 kbps at
/// 60 fps = 16666 B/frame). Probe measured 16664/16666 B on every frame of
/// the switched segment; the pinned band is 16666 ±1.6% mean, far from the
/// 4166 B the requested budget would produce.
#[test]
#[ignore = "需要桌面会话和显卡"]
fn set_bitrate_kbps_is_accepted_but_not_followed() {
    let gpu = pick_render_gpu().unwrap();
    println!("render adapter: {}", adapter_name(&gpu.adapter));
    let mut enc = MfEncoder::new(&gpu, Codec::H264, W as u16, H as u16, 8000, GOP).unwrap();
    let rig = Rig::new(&gpu);
    let mut all: Vec<(u64, EncodedFrame)> = Vec::new();
    rig.feed_plain(&mut enc, 0..SEGMENT, 0, &mut all);

    let followed = enc.set_bitrate_kbps(2000).unwrap();
    assert!(
        !followed,
        "the reference MFT reads its bitrate only at construction, so the \
         contract must answer Ok(false)"
    );
    rig.feed_plain(&mut enc, SEGMENT..2 * SEGMENT, 0, &mut all);
    Rig::drain(&mut enc, 0, &mut all);

    let mean = mean_p_bytes(&all, SEGMENT, 2 * SEGMENT);
    println!(
        "mid-stream 8000 -> 2000 kbps request: non-keyframe frames of the \
         switched segment average {mean} B (constructed budget 16666 B, \
         requested budget would be 4166 B)"
    );
    assert!(
        (16300..=17000).contains(&mean),
        "the padding budget must stay at the constructed 16666 B/frame after a \
         mid-stream 2000 kbps request, got a mean of {mean} B"
    );
}

/// Decode the exact same hardware samples with and without transport
/// compaction. Compare every displayed pixel, including the warm-up and IDRs.
fn compare_stream_pixels(codec: Codec) {
    use std::time::Duration;
    use windows::Win32::Graphics::Direct3D11::D3D11_BIND_RENDER_TARGET;
    use yq_core::platform::{CodedFrame, Decoder, VideoTexture};
    use yq_core::protocol::{FLAG_KEYFRAME, FrameHeader};
    use yq_platform_windows::color::ColorConverter;
    use yq_platform_windows::decoder::MfDecoder;
    use yq_platform_windows::gpu::{create_bgra_texture, readback_bytes};
    use yq_platform_windows::texture::WinTexture;

    let gpu = pick_render_gpu().unwrap();
    let mut enc = MfEncoder::new(&gpu, codec, W as u16, H as u16, 8000, GOP).unwrap();
    let rig = Rig::new(&gpu);
    let mut samples = Vec::new();
    rig.feed_plain(&mut enc, 0..SEGMENT, 0, &mut samples);
    Rig::drain(&mut enc, 0, &mut samples);
    drop(enc);

    let mut original = MfDecoder::new(&gpu, codec, W as u16, H as u16).unwrap();
    let mut compact = MfDecoder::new(&gpu, codec, W as u16, H as u16).unwrap();
    let conv = ColorConverter::new(&gpu).unwrap();
    let bgra = create_bgra_texture(
        &gpu.device,
        W,
        H,
        D3D11_BIND_RENDER_TARGET,
        D3D11_RESOURCE_MISC_FLAG(0),
    )
    .unwrap();
    let pixels = |video: &VideoTexture| {
        let nv12 = WinTexture::from_video(video).unwrap();
        conv.nv12_to_bgra(&gpu.context, nv12, &bgra, W, H).unwrap();
        gpu_flush_and_wait(&gpu.context).unwrap();
        readback_bytes(&gpu.context, &bgra, W as usize * 4, H as usize).unwrap()
    };
    let mut compared = 0;
    let mut compare = |a: Option<VideoTexture>, b: Option<VideoTexture>| match (a, b) {
        (Some(left), Some(right)) => {
            assert!(
                pixels(&left) == pixels(&right),
                "pixel mismatch at frame {compared}"
            );
            compared += 1;
        }
        (None, None) => (),
        _ => panic!("different decoder output counts at frame {compared}"),
    };

    let (mut raw_bytes, mut wire_bytes) = (0, 0);
    for (seq, sample) in samples {
        let mut frame = CodedFrame {
            header: FrameHeader {
                seq,
                capture_ns: seq * 16_666_667,
                codec: codec.as_u8(),
                flags: if sample.keyframe { FLAG_KEYFRAME } else { 0 },
                display_id: 0,
                width: W as u16,
                height: H as u16,
                payload_len: sample.data.len() as u32,
            },
            data: sample.data.clone(),
        };
        let left = original.decode(&frame).unwrap();
        raw_bytes += frame.data.len();
        frame.data = sample.into_stream_bytes(codec);
        frame.header.payload_len = frame.data.len() as u32;
        wire_bytes += frame.data.len();
        compare(left, compact.decode(&frame).unwrap());
    }
    let wait = Duration::from_secs(2);
    loop {
        let a = original.drain(wait).unwrap();
        let b = compact.drain(wait).unwrap();
        if a.is_none() && b.is_none() {
            break;
        }
        compare(a, b);
    }
    println!(
        "{codec:?} {compared} identical frames: {raw_bytes} encoded, {wire_bytes} transmitted payload bytes"
    );
    assert_eq!(compared, SEGMENT);
    assert!(wire_bytes <= raw_bytes);
}

#[test]
#[ignore = "需要 H.264 硬件编解码"]
fn h264_transport_compaction_preserves_pixels() {
    compare_stream_pixels(Codec::H264);
}

#[test]
#[ignore = "需要 HEVC 硬件编解码"]
fn hevc_transport_compaction_preserves_pixels() {
    compare_stream_pixels(Codec::Hevc);
}

/// Independent software decode for PCs that have an HEVC encoder but no
/// decoder MFT. Set YQ_TEST_FFMPEG to the local FFmpeg executable.
#[test]
#[ignore = "需要 HEVC 硬件编码及本地 FFmpeg"]
fn hevc_transport_compaction_matches_software_decode() {
    use std::process::Command;
    let ffmpeg = std::env::var_os("YQ_TEST_FFMPEG").expect("set YQ_TEST_FFMPEG");
    let dir = tempfile::tempdir().unwrap();
    let decode = |name: &str, bytes: &[u8]| {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        let output = Command::new(&ffmpeg)
            .args(["-nostdin", "-v", "error", "-xerror", "-f", "hevc", "-i"])
            .arg(path)
            .args([
                "-fps_mode",
                "passthrough",
                "-f",
                "framehash",
                "-hash",
                "sha256",
                "-",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let hashes = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            hashes.lines().filter(|line| line.starts_with("0,")).count(),
            SEGMENT as usize
        );
        hashes
    };
    let gpu = pick_render_gpu().unwrap();
    let rig = Rig::new(&gpu);
    for rich in [false, true] {
        let mut enc = MfEncoder::new(&gpu, Codec::Hevc, W as u16, H as u16, 8000, GOP).unwrap();
        let mut samples = Vec::new();
        if rich {
            rig.feed_rich(&mut enc, 0..SEGMENT, 0, &mut samples);
        } else {
            rig.feed_plain(&mut enc, 0..SEGMENT, 0, &mut samples);
        }
        Rig::drain(&mut enc, 0, &mut samples);
        drop(enc);
        assert_eq!(samples.len(), SEGMENT as usize);
        let (mut raw, mut wire) = (Vec::new(), Vec::new());
        let (mut padded, mut trimmed) = (0, 0);
        for (_, sample) in samples {
            padded += usize::from(sample.data.ends_with(&[0; 64]));
            let n = sample.data.len();
            raw.extend_from_slice(&sample.data);
            let bytes = sample.into_stream_bytes(Codec::Hevc);
            trimmed += usize::from(bytes.len() < n);
            wire.extend_from_slice(&bytes);
        }
        println!(
            "HEVC rich={rich}: {SEGMENT} frames, {padded} padded, {trimmed} trimmed, {} encoded, {} wire",
            raw.len(),
            wire.len()
        );
        assert!(
            decode("encoded.hevc", &raw) == decode("wire.hevc", &wire),
            "HEVC frame mismatch, rich={rich}"
        );
    }
}

/// Exercise the fixed-tier downshift and both recovery steps on the real MFT.
/// This checks the encoder's settled padding budget, independently of the
/// feedback loop and independently of network throughput.
#[test]
#[ignore = "需要桌面会话和显卡"]
fn fixed_tier_recovery_restores_the_hardware_budget_and_keyframe() {
    let gpu = pick_render_gpu().unwrap();
    let mut enc = MfEncoder::new(&gpu, Codec::H264, W as u16, H as u16, 4000, GOP).unwrap();
    let rig = Rig::new(&gpu);
    let mut means = Vec::new();
    for kbps in [4000, 2000, 3000, 4000] {
        if !means.is_empty() {
            enc.rebuild_at(kbps).unwrap();
        }
        let mut frames = Vec::new();
        rig.feed_plain(&mut enc, 0..2 * SEGMENT, 0, &mut frames);
        Rig::drain(&mut enc, 0, &mut frames);
        assert!(
            frames.iter().any(|(n, f)| *n == 0 && f.keyframe),
            "missing initial keyframe at {kbps} kbps"
        );
        let lo = 2 * u64::from(GOP) + 1;
        let hi = 2 * SEGMENT;
        let count = frames
            .iter()
            .filter(|(n, f)| (lo..hi).contains(n) && !f.keyframe)
            .count();
        assert!(count >= 110, "only {count} settled P frames at {kbps} kbps");
        let mean = mean_p_bytes(&frames, lo, hi);
        let expected = kbps as usize * 1000 / 8 / 60;
        println!("fixed tier {kbps} kbps: keyframe at 0, {count} settled P frames, {mean} B/frame");
        assert!(
            mean.abs_diff(expected) <= expected / 16,
            "expected {expected} B/frame, got {mean}"
        );
        means.push(mean);
    }
    assert!(means[1] < means[2] && means[2] < means[3]);
    assert!(means[0].abs_diff(means[3]) <= means[0] / 16);
}

/// (b) `rebuild_at(2000)` moves the padding budget: the plain frames of the
/// fresh stream settle on the 2000 kbps budget (4166 B/frame; probe measured
/// 4166/4168 B), and the first frame of the fresh stream is a keyframe
/// (`rebuild_at` forces it; the probe additionally saw the fresh MFT emit
/// it unprompted). The settled band is pinned on the last full GOP of the
/// fresh stream, well past the ~1.5 s the budget window needs to fill.
#[test]
#[ignore = "需要桌面会话和显卡"]
fn rebuild_at_moves_the_padding_budget_and_starts_on_a_keyframe() {
    let gpu = pick_render_gpu().unwrap();
    let mut enc = MfEncoder::new(&gpu, Codec::H264, W as u16, H as u16, 8000, GOP).unwrap();
    let rig = Rig::new(&gpu);
    let mut before: Vec<(u64, EncodedFrame)> = Vec::new();
    rig.feed_plain(&mut enc, 0..SEGMENT, 0, &mut before);
    Rig::drain(&mut enc, 0, &mut before);

    enc.rebuild_at(2000).unwrap();
    // The rebuilt encoder numbers its stream from 0 again, so its outputs
    // are collected apart from the old stream's (both use the numbers
    // 0..; outputs may lag a frame or two behind the feed).
    let mut after: Vec<(u64, EncodedFrame)> = Vec::new();
    rig.feed_plain(&mut enc, 0..2 * SEGMENT, 0, &mut after);
    Rig::drain(&mut enc, 0, &mut after);

    let first = after
        .iter()
        .find(|(no, _)| *no == 0)
        .expect("the rebuilt stream's frame 0 must come back");
    assert!(
        first.1.keyframe,
        "the first frame after the rebuild must be a keyframe (its size was \
         {} B)",
        first.1.data.len()
    );
    println!(
        "first frame after rebuild_at(2000): keyframe, {} B",
        first.1.data.len()
    );

    // The budget window fills over the first ~100 frames; the settled band
    // is pinned on the last full GOP of the fresh stream, with the whole
    // tail printed for the record.
    let (lo, hi) = (2 * GOP as u64 + 1, 2 * SEGMENT);
    let mean = mean_p_bytes(&after, lo, hi);
    println!(
        "after rebuild_at(2000): non-keyframe frames of the settled last GOP \
         ({lo}..{hi}) average {mean} B (new budget 4166 B, old budget would \
         be 16666 B)"
    );
    assert!(
        (3950..=4400).contains(&mean),
        "the rebuilt encoder must pad to the 2000 kbps budget (4166 B/frame), \
         got a settled mean of {mean} B"
    );
}

/// (c) `RateControl::UnconstrainedVbr` pads nothing: the plain frames stay at
/// their coded size (a few hundred bytes) at both constructions. Probe
/// measured a non-keyframe mean of 445 B at 8000 kbps (implied 0.245 Mbit/s)
/// and 301 B at 2000 kbps (0.151 Mbit/s); both bands are pinned far below the
/// CBR budgets (16666/4166 B).
#[test]
#[ignore = "需要桌面会话和显卡"]
fn unconstrained_vbr_pads_nothing_at_either_bitrate() {
    let gpu = pick_render_gpu().unwrap();
    let rig = Rig::new(&gpu);

    let mut all8k: Vec<(u64, EncodedFrame)> = Vec::new();
    let mut enc8k = MfEncoder::with_rate_control(
        &gpu,
        Codec::H264,
        W as u16,
        H as u16,
        8000,
        GOP,
        RateControl::UnconstrainedVbr,
    )
    .unwrap();
    rig.feed_plain(&mut enc8k, 0..SEGMENT, 0, &mut all8k);
    Rig::drain(&mut enc8k, 0, &mut all8k);
    drop(enc8k);
    let mean8k = mean_p_bytes(&all8k, 0, SEGMENT);
    println!(
        "UnconstrainedVbr @ 8000 kbps, plain source: non-keyframe frames \
         average {mean8k} B (CBR budget would be 16666 B)"
    );
    assert!(
        (100..=900).contains(&mean8k),
        "UnconstrainedVbr must not pad (measured mean 445 B), got {mean8k} B"
    );

    let mut all2k: Vec<(u64, EncodedFrame)> = Vec::new();
    let mut enc2k = MfEncoder::with_rate_control(
        &gpu,
        Codec::H264,
        W as u16,
        H as u16,
        2000,
        GOP,
        RateControl::UnconstrainedVbr,
    )
    .unwrap();
    rig.feed_plain(&mut enc2k, 0..SEGMENT, 0, &mut all2k);
    Rig::drain(&mut enc2k, 0, &mut all2k);
    drop(enc2k);
    let mean2k = mean_p_bytes(&all2k, 0, SEGMENT);
    println!(
        "UnconstrainedVbr @ 2000 kbps, plain source: non-keyframe frames \
         average {mean2k} B (CBR budget would be 4166 B)"
    );
    assert!(
        (100..=700).contains(&mean2k),
        "UnconstrainedVbr must not pad (measured mean 301 B), got {mean2k} B"
    );
}

/// (d) Neither rate-control mode holds rich content to the bitrate: the same
/// ~9-10 Mbit/s-demanding source comes out at ~9.1 Mbit/s through a 2000 kbps
/// construction, in CBR (padding budget is no cap) and in UnconstrainedVBR
/// (nothing constrains anything). Probe measured 9.120 and 9.104 Mbit/s;
/// pinned at >= 7.5 Mbit/s, i.e. 3.75x the requested target.
#[test]
#[ignore = "需要桌面会话和显卡"]
fn rich_content_is_not_held_to_the_bitrate_in_either_mode() {
    let gpu = pick_render_gpu().unwrap();
    let rig = Rig::new(&gpu);

    let mut all: Vec<(u64, EncodedFrame)> = Vec::new();
    let mut cbr = MfEncoder::new(&gpu, Codec::H264, W as u16, H as u16, 2000, GOP).unwrap();
    rig.feed_rich(&mut cbr, 0..SEGMENT, 0, &mut all);
    Rig::drain(&mut cbr, 0, &mut all);
    drop(cbr);
    let mbit_cbr = implied_mbit(&all, 0, SEGMENT);
    println!("rich source, Cbr @ 2000 kbps: implied {mbit_cbr:.3} Mbit/s");

    let base = SEGMENT;
    let mut vbr = MfEncoder::with_rate_control(
        &gpu,
        Codec::H264,
        W as u16,
        H as u16,
        2000,
        GOP,
        RateControl::UnconstrainedVbr,
    )
    .unwrap();
    rig.feed_rich(&mut vbr, 0..SEGMENT, base, &mut all);
    Rig::drain(&mut vbr, base, &mut all);
    let mbit_vbr = implied_mbit(&all, base, base + SEGMENT);
    println!("rich source, UnconstrainedVbr @ 2000 kbps: implied {mbit_vbr:.3} Mbit/s");

    for (what, mbit) in [("Cbr", mbit_cbr), ("UnconstrainedVbr", mbit_vbr)] {
        assert!(
            mbit >= 7.5,
            "rich content must not be held to the 2000 kbps target in {what} \
             mode (measured ~9.1 Mbit/s), got {mbit:.3} Mbit/s"
        );
    }
}

/// (e) Determinism: two encoders built the same way, fed the same 120 plain
/// frames, emit identical bytes, keyframe flags and frame numbers. `new`
/// *is* `with_rate_control(…, Cbr)`, so the two spellings here are one
/// construction and byte-identity cannot detect a rate-control regression —
/// the CBR pinning lives in (a)'s 16666 B band and (c)'s UnconstrainedVbr
/// bands. What this pins instead: the encode path is deterministic on this
/// hardware, so a future byte-level difference here is a real change, not
/// encoder noise.
#[test]
#[ignore = "需要桌面会话和显卡"]
fn two_encoders_built_alike_emit_identical_bytes() {
    let gpu = pick_render_gpu().unwrap();
    let rig = Rig::new(&gpu);
    let mut enc_a = MfEncoder::new(&gpu, Codec::H264, W as u16, H as u16, 8000, GOP).unwrap();
    let mut enc_b = MfEncoder::with_rate_control(
        &gpu,
        Codec::H264,
        W as u16,
        H as u16,
        8000,
        GOP,
        RateControl::Cbr,
    )
    .unwrap();

    let mut outs_a: Vec<(u64, EncodedFrame)> = Vec::new();
    let mut outs_b: Vec<(u64, EncodedFrame)> = Vec::new();
    for i in 0..120u64 {
        let tex = &rig.pool[(i as usize) % POOL];
        upload_bytes(
            &gpu.context,
            tex,
            &make_nv12_pattern(W, H, i as u32),
            W as usize,
        )
        .unwrap();
        gpu_flush_and_wait(&gpu.context).unwrap();
        if let Some(f) = enc_a.encode_nv12(tex, false).unwrap() {
            outs_a.push((f.frame_no, f));
        }
    }
    Rig::drain(&mut enc_a, 0, &mut outs_a);
    for i in 0..120u64 {
        let tex = &rig.pool[(i as usize) % POOL];
        upload_bytes(
            &gpu.context,
            tex,
            &make_nv12_pattern(W, H, i as u32),
            W as usize,
        )
        .unwrap();
        gpu_flush_and_wait(&gpu.context).unwrap();
        if let Some(f) = enc_b.encode_nv12(tex, false).unwrap() {
            outs_b.push((f.frame_no, f));
        }
    }
    Rig::drain(&mut enc_b, 0, &mut outs_b);

    assert_eq!(outs_a.len(), 120, "encoder A must deliver all 120 outputs");
    assert_eq!(outs_b.len(), 120, "encoder B must deliver all 120 outputs");
    for (i, (no_a, a)) in outs_a.iter().enumerate() {
        let (no_b, b) = &outs_b[i];
        assert_eq!(
            no_a, no_b,
            "output {i} came from different input frames \
             ({no_a} vs {no_b})"
        );
        assert_eq!(
            a.keyframe, b.keyframe,
            "output {i} (frame {no_a}) has different keyframe flags"
        );
        assert!(
            a.data == b.data,
            "output {i} (frame {no_a}) differs between MfEncoder::new and \
             with_rate_control(Cbr): {} vs {} bytes",
            a.data.len(),
            b.data.len()
        );
    }
}
