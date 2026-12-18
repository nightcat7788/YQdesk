//! Capture-path tests, ported from the phase 0 `media-loop` spike. All
//! ignored by default; run with `-- --ignored` on an unlocked desktop with
//! a real display adapter.

use std::time::Duration;

use yq_core::clock::monotonic_ns;
use yq_core::platform::Capture;
use yq_platform_windows::anim_window::AnimWindow;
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
