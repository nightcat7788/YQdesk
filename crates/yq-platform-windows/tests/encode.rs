//! Hardware-encoder tests for the platform crate, ported from the phase 0
//! `media-loop` spike (`tests/encode.rs`). All ignored by default; run with
//! `cargo test -p yq-platform-windows -- --ignored` on a machine whose GPU
//! ships Media Foundation encoder MFTs.

use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_FLAG, D3D11_RESOURCE_MISC_FLAG};
use yq_core::clock::monotonic_ns;
use yq_core::platform::{CapturedFrame, Encoder};
use yq_core::protocol::{Codec, DisplayInfo};
use yq_platform_windows::encoder::{MfEncoder, list_hardware_encoders};
use yq_platform_windows::gpu::{
    adapter_name, create_bgra_texture, create_nv12_texture, pick_render_gpu, upload_bytes,
};
mod support;

use support::synth::{make_bgra_pattern, make_nv12_pattern};
use yq_platform_windows::texture::WinTexture;

/// Wraps a BGRA texture as the captured frame the [`Encoder`] trait takes.
fn captured_bgra(
    tex: &windows::Win32::Graphics::Direct3D11::ID3D11Texture2D,
    w: u16,
    h: u16,
) -> CapturedFrame {
    CapturedFrame {
        texture: WinTexture::new(tex.clone()).as_video_texture(),
        capture_ns: monotonic_ns(),
        display: DisplayInfo {
            display_id: 0,
            width: w,
            height: h,
        },
    }
}

#[test]
#[ignore = "需要桌面会话和显卡"]
fn lists_hardware_encoders_on_the_render_gpu() {
    let gpu = pick_render_gpu().unwrap();
    let list = list_hardware_encoders(&gpu).unwrap();
    assert!(!list.is_empty());
    assert!(
        list.iter()
            .all(|e| e.adapter_luid == gpu.adapter.AdapterLuid),
        "列到了别的显卡上的编码器"
    );
    assert!(
        list.iter().any(|e| e.codec == Codec::H264),
        "没有 H.264 硬件编码器"
    );
}

#[test]
#[ignore = "需要桌面会话和显卡"]
fn encodes_120_frames_at_about_the_requested_bitrate() {
    let (w, h, n) = (1920u32, 1080u32, 120u32);
    let gpu = pick_render_gpu().unwrap();
    let mut enc = MfEncoder::new(&gpu, Codec::H264, w as u16, h as u16, 6000, 30).unwrap();
    let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
    let tex = create_bgra_texture(&gpu.device, w, h, none, misc).unwrap();
    let mut outs = Vec::new();
    for i in 0..n {
        upload_bytes(
            &gpu.context,
            &tex,
            &make_bgra_pattern(w, h, i),
            (w * 4) as usize,
        )
        .unwrap();
        let out = Encoder::encode(
            &mut enc,
            captured_bgra(&tex, w as u16, h as u16),
            i % 30 == 0,
        )
        .unwrap();
        outs.push(out);
    }
    // trait `encode` 每次提交恰好交回一帧输出（内部会等输出就绪），所以无需
    // spike 末尾的 drain 补齐循环：`outs.len()` 在这里就已经是 120。
    assert!(outs[0].keyframe, "第一帧应是关键帧");
    assert_eq!(outs.len(), n as usize);
    let kbps =
        outs.iter().map(|f| f.data.len() as f64).sum::<f64>() * 8.0 / 1000.0 / (n as f64 / 60.0);
    assert!(
        (1200.0..36000.0).contains(&kbps),
        "实际码率 {kbps} kbps，目标 6000"
    );
}

/// 负面证明：适配器过滤（`MFTEnum2` + `MFT_ENUM_ADAPTER_LUID`）确实生效。
/// WARP 是软件适配器，其上没有任何硬件编码器 MFT，`list_hardware_encoders`
/// 必须返回空表（Task 7 review Minor 3）。
#[test]
#[ignore = "需要构造 WARP 适配器的 D3D11 设备"]
fn warp_adapter_lists_no_hardware_encoders() {
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_CREATE_DEVICE_FLAG, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
        ID3D11DeviceContext,
    };
    use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIAdapter1, IDXGIDevice};
    use windows::core::Interface;
    use yq_platform_windows::gpu::Gpu;

    unsafe {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut level = Default::default();
        let no_adapter: Option<&IDXGIAdapter> = None;
        D3D11CreateDevice(
            no_adapter,
            D3D_DRIVER_TYPE_WARP,
            Default::default(),
            D3D11_CREATE_DEVICE_FLAG(0),
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            Some(&mut level),
            Some(&mut context),
        )
        .unwrap();
        let device = device.unwrap();
        let context = context.unwrap();
        let dxgi: IDXGIDevice = device.cast().unwrap();
        let adapter_base: IDXGIAdapter = dxgi.GetAdapter().unwrap();
        let adapter: IDXGIAdapter1 = adapter_base.cast().unwrap();
        let desc = adapter.GetDesc1().unwrap();
        let gpu = Gpu {
            device,
            context,
            adapter: desc,
        };
        let list = list_hardware_encoders(&gpu).unwrap();
        assert!(
            list.is_empty(),
            "WARP 适配器 ({}) 上不应列到任何硬件编码器: {:?}",
            adapter_name(&gpu.adapter),
            list.iter().map(|e| &e.name).collect::<Vec<_>>()
        );
    }
}

/// 管线化提交（spike `--mode encode-pipeline` 的核心循环）必须保持输出的数量
/// 与顺序：120 帧、深度 4 —— 恰好 120 个输出，`frame_no` 0..119 按提交顺序
/// 到达，第一帧是关键帧。
#[test]
#[ignore = "需要桌面会话和显卡"]
fn pipelined_encode_keeps_order_and_count() {
    let (w, h, n, depth) = (1920u32, 1080u32, 120u32, 4usize);
    const POOL: usize = 11; // 深度 8 + 3 备用，与测量模式一致
    let gpu = pick_render_gpu().unwrap();
    let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
    let pool: Vec<_> = (0..POOL)
        .map(|_| create_nv12_texture(&gpu.device, w, h, none, misc).unwrap())
        .collect();
    for (i, tex) in pool.iter().enumerate() {
        upload_bytes(
            &gpu.context,
            tex,
            &make_nv12_pattern(w, h, i as u32),
            w as usize,
        )
        .unwrap();
    }
    let mut enc = MfEncoder::new(&gpu, Codec::H264, w as u16, h as u16, 6000, 30).unwrap();
    let mut seen: Vec<(u64, bool)> = Vec::new();
    // 提交规则与 spike 的 encode_pipelined 相同：未取回的不足 depth 就提交
    // 一帧（submit 内部会把就绪的输出一并带回），到了上限就先取一个输出。
    let mut submitted = 0usize;
    while seen.len() < n as usize {
        if submitted < n as usize && submitted - seen.len() < depth {
            for frame in enc
                .submit(
                    &pool[submitted % POOL],
                    (submitted as u32).is_multiple_of(30),
                )
                .unwrap()
            {
                seen.push((frame.frame_no, frame.keyframe));
            }
            submitted += 1;
        } else {
            let frame = enc
                .wait_output(std::time::Duration::from_secs(5))
                .unwrap()
                .expect("编码器停滞：输出少于提交的帧数");
            seen.push((frame.frame_no, frame.keyframe));
        }
    }
    assert_eq!(seen.len(), n as usize, "必须恰好输出 120 帧");
    assert!(seen[0].1, "第一帧应是关键帧");
    // 注意：这条顺序断言只在 MFT 回显输入时间戳（`EncodedFrame::frame_no`
    // 由 sample time / frame_ticks 换算）的机器上才有意义。MFT 不回显时间
    // 戳时，`frame_no` 回退为顺序输出计数，它天然 0..119 递增——断言仍然
    // 通过，但只是空洞地证明了计数器在自增，并没有证明真实的输出顺序。
    for (idx, (frame_no, _)) in seen.iter().enumerate() {
        assert_eq!(*frame_no, idx as u64, "输出必须按提交顺序 0..119 到达");
    }
}
