use media_loop::capture::Capture;

#[test]
#[ignore = "需要桌面会话和显卡"]
fn frame_latency_is_sane() {
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let mut win = media_loop::anim_window::AnimWindow::new(320, 240).unwrap();
    let mut cap = media_loop::capture_wgc::WgcCapture::new(&gpu, 0).unwrap();
    let mut latency = spike_common::Samples::new();
    let mut zero_ms = 0usize;
    let mut stamped_after_receipt = 0usize;
    for i in 0..180u32 {
        win.tick(i);
        win.pump_events();
        if let Some(f) = cap
            .next_frame(std::time::Duration::from_millis(500))
            .unwrap()
        {
            // Saturating on purpose: a compositor stamp that postdates
            // receipt is a zero latency, not a clock error - it is counted
            // below, while a real unit error (x1000) blows the 250ms bound.
            let stamped_after = f.received_at < f.captured_at;
            let ms = f
                .received_at
                .saturating_duration_since(f.captured_at)
                .as_secs_f64()
                * 1000.0;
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
            latency.push(ms);
        }
    }
    assert!(latency.len() >= 60, "只抓到 {} 帧", latency.len());
    println!(
        "capture latency p50 = {:?}, exactly-0 samples = {zero_ms}, \
         stamps after receipt = {stamped_after_receipt}",
        latency.percentile(50.0)
    );
}

#[test]
#[ignore = "需要桌面会话和显卡"]
fn dxgi_returns_none_on_static_screen() {
    // 不开动画窗口。屏幕静止时桌面复制不应产帧。屏幕上可能有光标闪烁之类的干扰，所以试 10 次，至少 8 次应是没有帧。
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let mut cap = media_loop::capture_dxgi::DxgiCapture::new(&gpu, 0).unwrap();
    let mut none = 0;
    for _ in 0..10 {
        if cap
            .next_frame(std::time::Duration::from_millis(200))
            .unwrap()
            .is_none()
        {
            none += 1;
        }
    }
    assert!(none >= 8, "静止画面下 10 次里有 {} 次拿到了帧", 10 - none);
}
