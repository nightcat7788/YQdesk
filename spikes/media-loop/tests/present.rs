//! Present-path test: drives the Slint/wgpu presenter with 60 synthetic NV12
//! frames, then screenshots the presenter's own window through WGC. Ignored
//! by default; run with `cargo test -p media-loop -- --ignored wgpu_slint`
//! on a machine with a real display adapter and a desktop session. The test
//! opens a visible window for about a second; that is expected.

use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_FLAG, D3D11_RESOURCE_MISC_FLAG};

#[test]
#[ignore = "需要桌面会话和显卡"]
fn wgpu_slint_shows_frame_and_overlay() {
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let mut p = media_loop::present_wgpu::WgpuSlintPresenter::new(&gpu, 1280, 720).unwrap();
    let tex = media_loop::d3d11::create_nv12_texture(
        &gpu.device,
        1280,
        720,
        D3D11_BIND_FLAG(0),
        D3D11_RESOURCE_MISC_FLAG(0),
    )
    .unwrap();
    let mut timings = Vec::new();
    for i in 0..60u32 {
        media_loop::d3d11::upload_bytes(
            &gpu.context,
            &tex,
            &media_loop::synth::make_nv12_pattern(1280, 720, i),
            1280,
        )
        .unwrap();
        timings.push(p.present(&tex).unwrap());
        p.pump_events();
    }
    let path = std::path::Path::new("target/wgpu-slint.png");
    p.screenshot(path).unwrap();
    assert!(std::fs::metadata(&path).unwrap().len() > 10_000);
    assert_eq!(timings.len(), 60);
    println!("zero_copy = {}", timings[0].zero_copy);
}

#[test]
#[ignore = "需要桌面会话和显卡"]
fn d3d11_presenter_shows_frame() {
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let mut p = media_loop::present_d3d11::D3d11Presenter::new(&gpu, 1280, 720).unwrap();
    let tex = media_loop::d3d11::create_nv12_texture(
        &gpu.device,
        1280,
        720,
        D3D11_BIND_FLAG(0),
        D3D11_RESOURCE_MISC_FLAG(0),
    )
    .unwrap();
    for i in 0..10u32 {
        media_loop::d3d11::upload_bytes(
            &gpu.context,
            &tex,
            &media_loop::synth::make_nv12_pattern(1280, 720, i),
            1280,
        )
        .unwrap();
        assert!(p.present(&tex).unwrap().zero_copy);
        p.pump_events();
    }
    let path = std::path::Path::new("target/d3d11.png");
    p.screenshot(path).unwrap();
    assert!(std::fs::metadata(&path).unwrap().len() > 10_000);
}
