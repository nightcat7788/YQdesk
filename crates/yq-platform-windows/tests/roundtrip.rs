//! Encode -> decode round-trip quality, ported from the phase 0 `media-loop`
//! spike (`tests/roundtrip.rs`): 60 BGRA frames encoded by the hardware
//! encoder through the [`Encoder`] trait, decoded by the hardware decoder
//! through the [`Decoder`] trait, and compared against the original after the
//! decoded NV12 lands back in BGRA. Ignored by default; run with
//! `cargo test -p yq-platform-windows -- --ignored` on a machine whose GPU
//! ships Media Foundation encoder and decoder MFTs.

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_FLAG, ID3D11Texture2D,
};
use yq_core::clock::monotonic_ns;
use yq_core::platform::{CapturedFrame, CodedFrame, Decoder, Encoder, VideoTexture};
use yq_core::protocol::{Codec, DisplayInfo, FLAG_KEYFRAME, FrameHeader};
use yq_platform_windows::color::ColorConverter;
use yq_platform_windows::decoder::MfDecoder;
use yq_platform_windows::encoder::MfEncoder;
use yq_platform_windows::gpu::{
    create_bgra_texture, pick_render_gpu, readback_bytes, upload_bytes,
};
use yq_platform_windows::gpu_wait::gpu_flush_and_wait;
use yq_platform_windows::synth::make_bgra_pattern;
use yq_platform_windows::texture::WinTexture;

#[test]
#[ignore = "需要桌面会话和显卡"]
fn encode_decode_round_trip_quality_is_reasonable() {
    let (w, h, n) = (1920u32, 1080u32, 60u32);
    let gpu = pick_render_gpu().unwrap();
    let conv = ColorConverter::new(&gpu).unwrap();
    // `windows` 0.101 has no D3D11_BIND_RENDER_ATTACHMENT; D3D11_BIND_RENDER_TARGET
    // carries the same value and is what the video output view needs.
    let (none, render, misc) = (
        D3D11_BIND_FLAG(0),
        D3D11_BIND_RENDER_TARGET,
        D3D11_RESOURCE_MISC_FLAG(0),
    );
    // 比较统一在 BGRA 上做：原图（BGRA，即采集交付的格式）读回一次存下来，
    // 之后每个解码输出（NV12）也转成 BGRA 再比。
    let src = create_bgra_texture(&gpu.device, w, h, none, misc).unwrap();
    let bgra = create_bgra_texture(&gpu.device, w, h, render, misc).unwrap();
    let to_bgra = |nv12: &ID3D11Texture2D| -> Vec<u8> {
        conv.nv12_to_bgra(&gpu.context, nv12, &bgra, w, h).unwrap();
        gpu_flush_and_wait(&gpu.context).unwrap();
        readback_bytes(&gpu.context, &bgra, (w * 4) as usize, h as usize).unwrap()
    };
    upload_bytes(
        &gpu.context,
        &src,
        &make_bgra_pattern(w, h, 0),
        (w * 4) as usize,
    )
    .unwrap();
    let original = readback_bytes(&gpu.context, &src, (w * 4) as usize, h as usize).unwrap();
    let mut enc = MfEncoder::new(&gpu, Codec::H264, w as u16, h as u16, 10000, 30).unwrap();
    let mut dec = MfDecoder::new(&gpu, Codec::H264, w as u16, h as u16).unwrap();
    // trait `encode` 每次交回一帧；trait `decode` 对还没就绪的帧返回 None
    //（尾巴在下面的 drain 循环里补齐），和 spike 的 `if let Some` 一致。
    let mut psnrs = Vec::new();
    let psnr_of = |tex: &VideoTexture, psnrs: &mut Vec<f64>| {
        let nv12 = WinTexture::from_video(tex).unwrap();
        psnrs.push(yq_platform_windows::imgutil::psnr_db(
            &original,
            &to_bgra(nv12),
        ));
    };
    for i in 0..n {
        let capture_ns = monotonic_ns();
        let frame = CapturedFrame {
            texture: WinTexture::new(src.clone()).as_video_texture(),
            capture_ns,
            display: DisplayInfo {
                display_id: 0,
                width: w as u16,
                height: h as u16,
            },
        };
        let out = Encoder::encode(&mut enc, frame, i % 30 == 0).unwrap();
        let coded = CodedFrame {
            header: FrameHeader {
                seq: i as u64,
                capture_ns,
                codec: out.codec.as_u8(),
                flags: if out.keyframe { FLAG_KEYFRAME } else { 0 },
                display_id: 0,
                width: out.width,
                height: out.height,
                payload_len: out.data.len() as u32,
            },
            data: out.data,
        };
        if let Some(tex) = Decoder::decode(&mut dec, &coded).unwrap() {
            psnr_of(&tex, &mut psnrs);
        }
    }
    while let Some(out) = enc.drain(std::time::Duration::from_secs(2)).unwrap() {
        let coded = CodedFrame {
            header: FrameHeader {
                seq: u64::MAX,
                capture_ns: 0,
                codec: Codec::H264.as_u8(),
                flags: if out.keyframe { FLAG_KEYFRAME } else { 0 },
                display_id: 0,
                width: w as u16,
                height: h as u16,
                payload_len: out.data.len() as u32,
            },
            data: out.data,
        };
        if let Some(tex) = Decoder::decode(&mut dec, &coded).unwrap() {
            psnr_of(&tex, &mut psnrs);
        }
    }
    while let Some(tex) = dec.drain(std::time::Duration::from_secs(2)).unwrap() {
        psnr_of(&tex, &mut psnrs);
    }
    assert_eq!(psnrs.len(), n as usize);
    assert!(psnrs[0] >= 28.0, "关键帧 PSNR {} dB", psnrs[0]);
    let avg = psnrs.iter().sum::<f64>() / psnrs.len() as f64;
    assert!(avg >= 24.0, "平均 PSNR {avg} dB");
}
