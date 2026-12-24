//! Capture-path tests, ported from the phase 0 `media-loop` spike. All
//! ignored by default; run with `-- --ignored` on an unlocked desktop with
//! a real display adapter.

use std::time::Duration;

use yq_core::clock::monotonic_ns;
use yq_core::platform::Capture;
mod support;

use support::anim_window::AnimWindow;
use yq_platform_windows::capture_dxgi::DxgiCapture;
use yq_platform_windows::capture_wgc::WgcCapture;
use yq_platform_windows::gpu::pick_render_gpu;

#[test]
#[ignore = "需要桌面会话和显卡"]
fn frame_latency_is_sane() {
    let gpu = pick_render_gpu().unwrap();
    let mut win = AnimWindow::new(320, 240).unwrap();
    let mut cap = WgcCapture::new(&gpu, 0).unwrap();
    let mut latencies_ms = Vec::new();
    let mut zero_ms = 0usize;
    let mut stamped_after_receipt = 0usize;
    for i in 0..180u32 {
        win.tick(i);
        win.pump_events();
        if let Some(f) = cap.next_frame(Duration::from_millis(500)).unwrap() {
            // The frame's stamp is on the monotonic_ns() timeline, so the
            // latency is just receive-minus-capture. Saturating on purpose:
            // a stamp that postdates receipt reads as zero, not as a clock
            // error - it is counted below, while a real unit error (x1000)
            // blows the 250ms bound.
            let received = monotonic_ns();
            let stamped_after = f.capture_ns > received;
            let ms = received.saturating_sub(f.capture_ns) as f64 / 1_000_000.0;
            assert!(
                (0.0..250.0).contains(&ms),
                "帧延迟 {ms}ms 不合理，时钟换算错了"
            );
            if ms == 0.0 {
                zero_ms += 1;
            }
            if stamped_after {
                stamped_after_receipt += 1;
            }
            latencies_ms.push(ms);
        }
    }
    assert!(latencies_ms.len() >= 60, "只抓到 {} 帧", latencies_ms.len());
    latencies_ms.sort_by(|a, b| a.total_cmp(b));
    let p50 = latencies_ms[latencies_ms.len() / 2];
    println!(
        "capture latency p50 = {p50:.3}ms, exactly-0 samples = {zero_ms}, \
         stamps after receipt = {stamped_after_receipt}"
    );
}

#[test]
#[ignore = "需要桌面会话和显卡"]
fn dxgi_returns_none_on_static_screen() {
    // 不开动画窗口。屏幕静止时桌面复制不应产帧。屏幕上可能有光标闪烁之类的干扰，所以试 10 次，至少 8 次应是没有帧。
    let gpu = pick_render_gpu().unwrap();
    let mut cap = DxgiCapture::new(&gpu, 0).unwrap();
    let mut none = 0;
    for _ in 0..10 {
        if cap
            .next_frame(Duration::from_millis(200))
            .unwrap()
            .is_none()
        {
            none += 1;
        }
    }
    assert!(none >= 8, "静止画面下 10 次里有 {} 次拿到了帧", 10 - none);
}

#[test]
#[ignore = "需要桌面会话和显卡"]
fn dxgi_pool_keeps_two_frames_valid_and_reuses_textures() {
    // 采集和编码在产品里跑在两个线程上：同时持有两帧时，第二帧绝不能把
    // 第一帧的纹理覆盖掉（撕帧）。这里断言两帧各有一张纹理；两帧都释放
    // 之后再抓两帧，应复用归还的那两张纹理。整个过程中池不应耗尽。
    use core::ffi::c_void;

    use windows::core::Interface as _;
    use yq_core::platform::CapturedFrame;
    use yq_platform_windows::texture::WinTexture;

    /// 一边驱动动画窗口一边轮询，直到拿到一帧，整帧（含池 guard）交给
    /// 调用者持有。
    fn wait_frame(cap: &mut DxgiCapture, win: &mut AnimWindow, tick: u32) -> CapturedFrame {
        for i in 0..100u32 {
            win.tick(tick.wrapping_add(i));
            win.pump_events();
            if let Some(f) = cap.next_frame(Duration::from_millis(500)).unwrap() {
                return f;
            }
        }
        panic!("100 次轮询都没抓到一帧");
    }

    fn texture_ptr(frame: &CapturedFrame) -> *mut c_void {
        WinTexture::from_video(&frame.texture).unwrap().as_raw()
    }

    let gpu = pick_render_gpu().unwrap();
    let mut win = AnimWindow::new(320, 240).unwrap();
    let mut cap = DxgiCapture::new(&gpu, 0).unwrap();

    let frame1 = wait_frame(&mut cap, &mut win, 0);
    let frame2 = wait_frame(&mut cap, &mut win, 1);
    let (ptr1, ptr2) = (texture_ptr(&frame1), texture_ptr(&frame2));
    assert_ne!(ptr1, ptr2, "同时持有的两帧不应共用同一张池纹理");
    assert_eq!(cap.pool_exhausted_skips(), 0);
    drop(frame1);
    drop(frame2);

    let frame3 = wait_frame(&mut cap, &mut win, 2);
    let frame4 = wait_frame(&mut cap, &mut win, 3);
    let (ptr3, ptr4) = (texture_ptr(&frame3), texture_ptr(&frame4));
    assert!(
        ptr3 == ptr1 || ptr3 == ptr2,
        "释放后第三帧应复用归还的池纹理，而不是新建"
    );
    assert!(
        ptr4 == ptr1 || ptr4 == ptr2,
        "释放后第四帧应复用归还的池纹理，而不是新建"
    );
    assert_ne!(ptr3, ptr4, "第四帧不应复用还活着的第三帧的纹理");
    assert_eq!(cap.pool_exhausted_skips(), 0);
}
