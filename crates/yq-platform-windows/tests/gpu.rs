//! GPU-backed tests for the platform crate, ported from the phase 0
//! `media-loop` spike. All except the Send/Sync assertion are ignored by
//! default; run with `-- --ignored` on a machine with a real display
//! adapter and an unlocked desktop session.

fn assert_send_sync<T: Send + Sync>() {}

mod support;

#[test]
fn win_texture_is_send_and_sync() {
    assert_send_sync::<yq_platform_windows::texture::WinTexture>();
}

#[test]
#[ignore = "需要桌面会话和显卡"]
fn pick_render_gpu_matches_primary_monitor() {
    let gpu = yq_platform_windows::gpu::pick_render_gpu().unwrap();
    let name = yq_platform_windows::gpu::adapter_name(&gpu.adapter);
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
#[ignore = "需要桌面会话和显卡"]
fn upload_then_readback_round_trips() {
    use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_FLAG, D3D11_RESOURCE_MISC_FLAG};

    let (w, h) = (256u32, 256u32);
    let gpu = yq_platform_windows::gpu::pick_render_gpu().unwrap();
    let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
    let tex = yq_platform_windows::gpu::create_nv12_texture(&gpu.device, w, h, none, misc).unwrap();
    let data = support::synth::make_nv12_pattern(w, h, 0);
    yq_platform_windows::gpu::upload_bytes(&gpu.context, &tex, &data, w as usize).unwrap();
    yq_platform_windows::gpu_wait::gpu_flush_and_wait(&gpu.context).unwrap();
    let back = yq_platform_windows::gpu::readback_bytes(
        &gpu.context,
        &tex,
        w as usize,
        (h * 3 / 2) as usize,
    )
    .unwrap();
    assert_eq!(back.len(), data.len());
    assert!(back.iter().zip(&data).all(|(a, b)| a.abs_diff(*b) <= 1));
}

#[test]
#[ignore = "需要桌面会话和显卡"]
fn gpu_flush_and_wait_actually_waits() {
    use std::mem::size_of;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_BIND_FLAG, D3D11_QUERY_DESC, D3D11_QUERY_EVENT,
        D3D11_RESOURCE_MISC_FLAG,
    };
    use windows::core::BOOL;

    // 连续做 64 次 4K NV12 纹理之间的拷贝（约 800 MB），然后等。断言两件事：
    // 1) 只量等待本身：64 次拷贝在安静时约需 8-22ms，不可能在 0.5ms 内完成，
    //    所以 wait_ms > 0.5 能抓住"没等 GPU 就返回"的实现；
    // 2) 队列清空后的空等必须明显更快，抓住"固定睡一段时间"的实现。
    //    空等取 5 次的最小值（间隔 10ms）：共享 GPU 的桌面上偶发的
    //    第三方负载卡顿可能拖慢其中一次，但拖不满五次。
    let gpu = yq_platform_windows::gpu::pick_render_gpu().unwrap();
    let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
    let a =
        yq_platform_windows::gpu::create_nv12_texture(&gpu.device, 3840, 2160, none, misc).unwrap();
    let b =
        yq_platform_windows::gpu::create_nv12_texture(&gpu.device, 3840, 2160, none, misc).unwrap();
    let mut probe_query = None;
    unsafe {
        gpu.device
            .CreateQuery(
                &D3D11_QUERY_DESC {
                    Query: D3D11_QUERY_EVENT,
                    MiscFlags: 0,
                },
                Some(&mut probe_query),
            )
            .unwrap();
    }
    let probe_query = probe_query.unwrap();
    let t_enqueue = std::time::Instant::now();
    // SAFETY: both textures are valid NV12 resources of the same device.
    for _ in 0..64 {
        unsafe {
            gpu.context.CopyResource(&b, &a);
        }
    }
    unsafe {
        gpu.context.End(&probe_query);
    }
    let enqueue_ms = t_enqueue.elapsed().as_secs_f64() * 1000.0;
    // Time ONLY the wait: the enqueues have returned, the 64 copies are
    // still queued inside the GPU.
    let t_wait = std::time::Instant::now();
    yq_platform_windows::gpu_wait::gpu_flush_and_wait(&gpu.context).unwrap();
    let wait_ms = t_wait.elapsed().as_secs_f64() * 1000.0;
    // Immediately after flush_and_wait returns, an event query ended prior to
    // the wait must already report BOOL(1) (TRUE) on the very first GetData.
    let mut done = BOOL(0);
    unsafe {
        gpu.context
            .GetData(
                &probe_query,
                Some((&mut done as *mut BOOL).cast()),
                size_of::<BOOL>() as u32,
                D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
            )
            .unwrap();
    }
    assert!(
        done.as_bool(),
        "GetData must read BOOL(1) immediately after flush_and_wait returns"
    );
    // Five idle waits with nothing pending, spaced 10 ms apart; one desktop
    // stall cannot cover all five, so the minimum reflects the real cost.
    let mut idle_samples = Vec::new();
    for _ in 0..5 {
        std::thread::sleep(std::time::Duration::from_millis(10));
        let t_idle = std::time::Instant::now();
        yq_platform_windows::gpu_wait::gpu_flush_and_wait(&gpu.context).unwrap();
        idle_samples.push(t_idle.elapsed().as_secs_f64() * 1000.0);
    }
    let idle_ms = idle_samples.iter().copied().fold(f64::INFINITY, f64::min);

    println!(
        "enqueue_ms={enqueue_ms:.3} wait_ms={wait_ms:.3} idle_ms_min={idle_ms:.3} idle_samples={idle_samples:.3?}"
    );
    assert!(
        wait_ms > 0.5,
        "wait_ms={wait_ms:.3} 未超过 0.5ms：64 次 4K NV12 拷贝不可能这么快完成，gpu_flush_and_wait 可能没等 GPU"
    );
    // 本机 Intel 驱动上，紧跟拷贝突发之后的"空等"也要 0.5-3.5ms
    // 才能拿到事件信号（稳态空队列实测只有 ~0.14ms），所以判别"固定睡一段
    // 时间"的实现不能卡 wait/4：正确实现的比例实测 0.11-0.31，会被 /4 误伤。
    // 固定睡眠的作弊实现每次等待耗时几乎相同（比例 ≈ 1），/2 有充分余量。
    assert!(
        idle_ms < wait_ms / 2.0,
        "idle_ms={idle_ms:.3} 未明显小于 wait_ms={wait_ms:.3}：实现可能只是固定睡一段时间"
    );
}
