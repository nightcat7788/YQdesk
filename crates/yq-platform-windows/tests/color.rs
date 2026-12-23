//! Colour-conversion tests for the platform crate, ported from the phase 0
//! `media-loop` spike. Ignored by default; run with
//! `-- --ignored bgra_to_nv12` on a machine with a real display adapter.

// windows 0.101 names the render-target bind flag `D3D11_BIND_RENDER_TARGET`
// (0x20); newer SDKs alias it as D3D11_BIND_RENDER_ATTACHMENT.
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_FLAG,
};

use yq_platform_windows::color::{ColorConverter, bt709_limited_y};
use yq_platform_windows::gpu::{
    create_bgra_texture, create_nv12_texture, pick_render_gpu, readback_bytes, upload_bytes,
};
use yq_platform_windows::gpu_wait::gpu_flush_and_wait;

#[test]
#[ignore = "需要桌面会话和显卡"]
fn bgra_to_nv12_matches_bt709_on_color_blocks() {
    // 256×256 的 BGRA，横排四块纯色：黑、白、红、蓝（每块 64 像素宽），
    // 正中再盖一块 128 灰（x、y 都在 96–160 之间）。
    let (w, h) = (256u32, 256u32);
    let blocks: [(u8, u8, u8); 4] = [(0, 0, 0), (255, 255, 255), (255, 0, 0), (0, 0, 255)];
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    for y in 0..h as usize {
        for x in 0..w as usize {
            let (r, g, b) = if (96..160).contains(&x) && (96..160).contains(&y) {
                (128, 128, 128)
            } else {
                blocks[x / 64]
            };
            let i = (y * w as usize + x) * 4;
            bgra[i..i + 3].copy_from_slice(&[b, g, r]);
        }
    }
    let gpu = pick_render_gpu().unwrap();
    let (none, render, misc) = (
        D3D11_BIND_FLAG(0),
        D3D11_BIND_RENDER_TARGET,
        D3D11_RESOURCE_MISC_FLAG(0),
    );
    let src = create_bgra_texture(&gpu.device, w, h, none, misc).unwrap();
    upload_bytes(&gpu.context, &src, &bgra, (w * 4) as usize).unwrap();
    let dst = create_nv12_texture(&gpu.device, w, h, render, misc).unwrap();
    let conv = ColorConverter::new(&gpu).unwrap();
    conv.bgra_to_nv12(&gpu.context, &src, &dst, w, h).unwrap();
    gpu_flush_and_wait(&gpu.context).unwrap();
    let nv12 = readback_bytes(&gpu.context, &dst, w as usize, (h * 3 / 2) as usize).unwrap();
    // NV12：先是 w×h 的 Y 平面，后面是交错的 UV 平面，每行 w 字节。
    let (y_plane, uv) = nv12.split_at((w * h) as usize);
    let uv_at = |x: usize, y: usize| {
        (
            uv[(y / 2) * w as usize + (x / 2) * 2],
            uv[(y / 2) * w as usize + (x / 2) * 2 + 1],
        )
    };
    // 取样点都避开中间的灰块。
    for (x, (r, g, b)) in [
        (32usize, blocks[0]),
        (80, blocks[1]),
        (176, blocks[2]),
        (224, blocks[3]),
        (128, (128, 128, 128)),
    ] {
        let actual = y_plane[128 * w as usize + x] as f64;
        assert!(
            (actual - bt709_limited_y(r, g, b)).abs() <= 4.0,
            "x={x} 的亮度 {actual}"
        );
    }
    let (gu, gv) = uv_at(128, 128);
    assert!(
        gu.abs_diff(128) <= 4 && gv.abs_diff(128) <= 4,
        "灰块的色度应居中：U={gu} V={gv}"
    );
    assert!(uv_at(176, 128).1 >= 200, "红的 V 应很大");
    assert!(uv_at(224, 128).0 >= 200, "蓝的 U 应很大");
}
