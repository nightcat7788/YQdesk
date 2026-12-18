//! Encode -> decode round-trip quality: 60 synthetic NV12 frames encoded by
//! the Task 7 hardware encoder, decoded by the Task 8 hardware decoder, and
//! compared against the original frame after both directions land in BGRA.
//! Ignored by default; run with `cargo test -p media-loop -- --ignored` on a
//! machine whose GPU ships Media Foundation encoder and decoder MFTs.

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_FLAG, ID3D11Texture2D,
};

#[test]
#[ignore = "需要硬件编解码器"]
fn encode_decode_round_trip_quality_is_reasonable() {
    use media_loop::encoder::{Codec, EncoderConfig, MfEncoder};
    let (w, h, n) = (1920u32, 1080u32, 60u32);
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let conv = media_loop::color::ColorConverter::new(&gpu).unwrap();
    // `windows` 0.101 has no D3D11_BIND_RENDER_ATTACHMENT; D3D11_BIND_RENDER_TARGET
    // carries the same value and is what the video output view needs.
    let (none, render, misc) = (
        D3D11_BIND_FLAG(0),
        D3D11_BIND_RENDER_TARGET,
        D3D11_RESOURCE_MISC_FLAG(0),
    );
    let src = media_loop::d3d11::create_nv12_texture(&gpu.device, w, h, none, misc).unwrap();
    let bgra = media_loop::d3d11::create_bgra_texture(&gpu.device, w, h, render, misc).unwrap();
    // 比较统一在 BGRA 上做：原图转一次 BGRA 存下来，之后每个解码输出也转成 BGRA 再比。
    let to_bgra = |nv12: &ID3D11Texture2D| -> Vec<u8> {
        conv.nv12_to_bgra(&gpu.context, nv12, &bgra, w, h).unwrap();
        media_loop::gpu_wait::gpu_flush_and_wait(&gpu.context).unwrap();
        media_loop::d3d11::readback_bytes(&gpu.context, &bgra, w * 4, h).unwrap()
    };
    media_loop::d3d11::upload_bytes(
        &gpu.context,
        &src,
        &media_loop::synth::make_nv12_pattern(w, h, 0),
        w,
    )
    .unwrap();
    let original = to_bgra(&src);
    let mut enc = MfEncoder::new(
        &gpu,
        &EncoderConfig {
            codec: Codec::H264,
            width: w,
            height: h,
            fps: 60,
            bitrate_kbps: 10000,
            gop: 30,
        },
    )
    .unwrap();
    let mut dec = media_loop::decoder::MfDecoder::new(&gpu, Codec::H264, w, h).unwrap();
    let mut psnrs = Vec::new();
    for i in 0..n {
        if let Some(out) = enc.encode(&src, i % 30 == 0).unwrap() {
            if let Some(tex) = dec.decode(&out.data, out.keyframe).unwrap() {
                psnrs.push(media_loop::imgutil::psnr_db(&original, &to_bgra(&tex)));
            }
        }
    }
    while let Some(out) = enc.drain(std::time::Duration::from_secs(2)).unwrap() {
        if let Some(tex) = dec.decode(&out.data, out.keyframe).unwrap() {
            psnrs.push(media_loop::imgutil::psnr_db(&original, &to_bgra(&tex)));
        }
    }
    while let Some(tex) = dec.drain(std::time::Duration::from_secs(2)).unwrap() {
        psnrs.push(media_loop::imgutil::psnr_db(&original, &to_bgra(&tex)));
    }
    assert_eq!(psnrs.len(), n as usize);
    assert!(psnrs[0] >= 28.0, "关键帧 PSNR {} dB", psnrs[0]);
    let avg = psnrs.iter().sum::<f64>() / psnrs.len() as f64;
    assert!(avg >= 24.0, "平均 PSNR {avg} dB");
}
