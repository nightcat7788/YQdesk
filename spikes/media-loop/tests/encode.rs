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

/// 负面证明：适配器过滤（`MFTEnum2` + `MFT_ENUM_ADAPTER_LUID`）确实生效。
/// WARP 是软件适配器，其上没有任何硬件编码器 MFT，`list_hardware` 必须返回
/// 空表（Task 7 review Minor 3）。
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
        let gpu = media_loop::d3d11::Gpu {
            device,
            context,
            adapter: desc,
        };
        let list = media_loop::encoder::MfEncoder::list_hardware(&gpu).unwrap();
        assert!(
            list.is_empty(),
            "WARP 适配器 ({}) 上不应列到任何硬件编码器: {:?}",
            media_loop::d3d11::adapter_name(&gpu.adapter),
            list.iter().map(|e| &e.name).collect::<Vec<_>>()
        );
    }
}

/// 管线化提交（`--mode encode-pipeline` 的核心循环）必须保持输出的数量与顺
/// 序：120 帧、深度 4 —— 恰好 120 个输出，`frame_no` 0..119 按提交顺序到达，
/// 第一帧是关键帧。
#[test]
#[ignore = "需要硬件编码器"]
fn pipelined_encode_keeps_order_and_count() {
    use media_loop::encoder::{Codec, EncoderConfig, MfEncoder, encode_pipelined};
    let (w, h, n, depth) = (1920u32, 1080u32, 120u32, 4usize);
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
    // 与测量模式一致的纹理池：深度 8 + 3 备用，共 11 张，先上传后计时。
    let pool: Vec<_> = (0..11)
        .map(|_| media_loop::d3d11::create_nv12_texture(&gpu.device, w, h, none, misc).unwrap())
        .collect();
    for (i, tex) in pool.iter().enumerate() {
        media_loop::d3d11::upload_bytes(
            &gpu.context,
            tex,
            &media_loop::synth::make_nv12_pattern(w, h, i as u32),
            w,
        )
        .unwrap();
    }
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
    let mut seen: Vec<(u64, bool)> = Vec::new();
    let pass = encode_pipelined(
        &mut enc,
        &pool,
        n as usize,
        depth,
        30,
        &mut |_idx, frame| {
            seen.push((frame.frame_no, frame.keyframe));
        },
    )
    .unwrap();
    assert_eq!(pass.outputs, n as usize, "必须恰好输出 120 帧");
    assert_eq!(seen.len(), n as usize);
    assert!(seen[0].1, "第一帧应是关键帧");
    for (idx, (frame_no, _)) in seen.iter().enumerate() {
        assert_eq!(*frame_no, idx as u64, "输出必须按提交顺序 0..119 到达");
    }
}
