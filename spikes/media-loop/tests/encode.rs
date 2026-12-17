//! Hardware-encoder tests for the media-loop spike. All ignored by default;
//! run with `cargo test -p media-loop -- --ignored` on a machine whose GPU
//! ships Media Foundation encoder MFTs.

use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_FLAG, D3D11_RESOURCE_MISC_FLAG};

#[test]
#[ignore = "需要硬件编码器"]
fn lists_hardware_encoders_on_the_render_gpu() {
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let list = media_loop::encoder::MfEncoder::list_hardware(&gpu).unwrap();
    assert!(!list.is_empty());
    assert!(
        list.iter()
            .all(|e| e.adapter_luid == gpu.adapter.AdapterLuid),
        "列到了别的显卡上的编码器"
    );
    assert!(
        list.iter()
            .any(|e| e.codec == media_loop::encoder::Codec::H264),
        "没有 H.264 硬件编码器"
    );
}

#[test]
#[ignore = "需要硬件编码器"]
fn encodes_120_frames_at_about_the_requested_bitrate() {
    use media_loop::encoder::{Codec, EncoderConfig, MfEncoder};
    let (w, h, n) = (1920u32, 1080u32, 120u32);
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
    let mut enc = MfEncoder::new(
        &gpu,
        &EncoderConfig {
            codec: Codec::H264,
            width: w,
            height: h,
            fps: 60,
            bitrate_kbps: 6000,
            gop: 30,
        },
    )
    .unwrap();
    let tex = media_loop::d3d11::create_nv12_texture(&gpu.device, w, h, none, misc).unwrap();
    let mut outs = Vec::new();
    for i in 0..n {
        media_loop::d3d11::upload_bytes(
            &gpu.context,
            &tex,
            &media_loop::synth::make_nv12_pattern(w, h, i),
            w,
        )
        .unwrap();
        if let Some(f) = enc.encode(&tex, i % 30 == 0).unwrap() {
            outs.push(f);
        }
    }
    while let Some(f) = enc.drain(std::time::Duration::from_secs(2)).unwrap() {
        outs.push(f);
    }
    assert!(outs[0].keyframe, "第一帧应是关键帧");
    assert_eq!(outs.len(), n as usize);
    let kbps =
        outs.iter().map(|f| f.data.len() as f64).sum::<f64>() * 8.0 / 1000.0 / (n as f64 / 60.0);
    assert!(
        (1200.0..36000.0).contains(&kbps),
        "实际码率 {kbps} kbps，目标 6000"
    );
}
