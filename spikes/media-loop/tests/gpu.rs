//! GPU-backed tests for the media-loop spike. All ignored by default;
//! run with `cargo test -p media-loop -- --ignored` on a machine with a
//! real display adapter.

use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_FLAG, D3D11_RESOURCE_MISC_FLAG};

#[test]
#[ignore = "需要真实显卡"]
fn pick_render_gpu_matches_primary_monitor() {
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let name = String::from_utf16_lossy(&gpu.adapter.Description);
    assert!(
        !name.contains("Basic Render") && !name.contains("Virtual"),
        "选中了 {name}"
    );
    assert_eq!(
        gpu.adapter.VendorId, 0x8086,
        "这台开发机上应是 Intel 核显，选中了 {name}"
    );
}

#[test]
#[ignore = "需要真实显卡"]
fn upload_then_readback_round_trips() {
    let (w, h) = (256u32, 256u32);
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
    let tex = media_loop::d3d11::create_nv12_texture(&gpu.device, w, h, none, misc).unwrap();
    let data = media_loop::synth::make_nv12_pattern(w, h, 0);
    media_loop::d3d11::upload_bytes(&gpu.context, &tex, &data, w).unwrap();
    media_loop::gpu_wait::gpu_flush_and_wait(&gpu.context).unwrap();
    let back = media_loop::d3d11::readback_bytes(&gpu.context, &tex, w, h * 3 / 2).unwrap();
    assert_eq!(back.len(), data.len());
    assert!(back.iter().zip(&data).all(|(a, b)| a.abs_diff(*b) <= 1));
}

#[test]
#[ignore = "需要真实显卡"]
fn gpu_flush_and_wait_actually_waits() {
    // 连续做 32 次 4K NV12 纹理之间的拷贝，然后等。等的耗时应明显大于 0。
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
    let a = media_loop::d3d11::create_nv12_texture(&gpu.device, 3840, 2160, none, misc).unwrap();
    let b = media_loop::d3d11::create_nv12_texture(&gpu.device, 3840, 2160, none, misc).unwrap();
    let t0 = std::time::Instant::now();
    // SAFETY: both textures are valid NV12 resources of the same device.
    for _ in 0..32 {
        unsafe {
            gpu.context.CopyResource(&b, &a);
        }
    }
    media_loop::gpu_wait::gpu_flush_and_wait(&gpu.context).unwrap();
    assert!(t0.elapsed().as_secs_f64() * 1000.0 > 0.05);
}
