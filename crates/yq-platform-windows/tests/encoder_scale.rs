//! Hardware encoder scaled-rebuild and gradual intra-refresh tests.
//!
//! Both tests are `#[ignore]`d because they require a live Windows desktop
//! session and a hardware video encoder GPU.
//!
//! Match the SDR DXGI capture pool. A shader-resource-only texture is not a
//! valid CreateVideoProcessorInputView source. Zero bind flags are valid.

use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_FLAG, D3D11_RESOURCE_MISC_FLAG};
use yq_core::platform::{CapturedFrame, Encoder, ScaleTier};
use yq_core::protocol::{Codec, DisplayInfo};
use yq_platform_windows::encoder::MfEncoder;
use yq_platform_windows::gpu::{create_bgra_texture, pick_render_gpu};
use yq_platform_windows::texture::WinTexture;

fn sample_frame(tex: &WinTexture, capture_ns: u64) -> CapturedFrame {
    CapturedFrame {
        texture: tex.as_video_texture(),
        capture_ns,
        display: DisplayInfo {
            display_id: 0,
            width: 1920,
            height: 1080,
        },
    }
}

#[test]
#[ignore = "需要桌面会话和显卡；证明缩放重建的尺寸契约（输出尺寸为缩放档且首帧为关键帧）"]
fn a_scaled_rebuild_produces_a_keyframe_at_the_scaled_size() {
    let gpu = pick_render_gpu().expect("pick render GPU");
    let raw = create_bgra_texture(
        &gpu.device,
        1920,
        1080,
        D3D11_BIND_FLAG(0),
        D3D11_RESOURCE_MISC_FLAG(0),
    )
    .expect("create source texture");
    let frame_tex = WinTexture::new(raw);
    let mut enc = MfEncoder::new(&gpu, Codec::H264, 1920, 1080, 6000, 120).expect("new encoder");
    enc.rebuild_scaled(2000, ScaleTier::S50)
        .expect("rebuild scaled to S50");
    let out = enc
        .encode(sample_frame(&frame_tex, 0), false)
        .expect("encode first frame after scaled rebuild");
    assert_eq!((out.width, out.height), (960, 540));
    assert!(out.keyframe, "first frame after rebuild must be a keyframe");
}

#[test]
#[ignore = "需要桌面会话和显卡；证明渐进刷新能力探测与开关不报错并记录逐帧字节数"]
fn intra_refresh_claims_and_sets_without_failing() {
    let gpu = pick_render_gpu().expect("pick render GPU");
    let raw = create_bgra_texture(
        &gpu.device,
        1920,
        1080,
        D3D11_BIND_FLAG(0),
        D3D11_RESOURCE_MISC_FLAG(0),
    )
    .expect("create source texture");
    let frame_tex = WinTexture::new(raw);
    let mut enc = MfEncoder::new(&gpu, Codec::H264, 1920, 1080, 6000, 120).expect("new encoder");
    let caps = enc.capabilities();
    eprintln!("encoder capabilities: {caps:?}");
    let accepted = enc
        .set_intra_refresh(Some(60))
        .expect("set_intra_refresh must degrade, not fail");
    eprintln!("set_intra_refresh(Some(60)) -> {accepted}");
    let mut sizes = Vec::with_capacity(30);
    for i in 0..30u64 {
        let out = enc
            .encode(sample_frame(&frame_tex, i * 16_666_667), false)
            .expect("encode frame with intra refresh");
        sizes.push((out.data.len(), out.keyframe));
    }
    eprintln!("frame sizes (bytes, keyframe): {sizes:?}");
}
