use media_loop::capture::Capture;

#[test]
#[ignore = "需要桌面会话和显卡"]
fn frame_latency_is_sane() {
    let gpu = media_loop::d3d11::pick_render_gpu().unwrap();
    let mut win = media_loop::anim_window::AnimWindow::new(320, 240).unwrap();
    let mut cap = media_loop::capture_wgc::WgcCapture::new(&gpu, 0).unwrap();
    let mut latency = spike_common::Samples::new();
    for i in 0..180u32 {
        win.tick(i);
        win.pump_events();
        if let Some(f) = cap
            .next_frame(std::time::Duration::from_millis(500))
            .unwrap()
        {
            let ms = (f.received_at - f.captured_at).as_secs_f64() * 1000.0;
            assert!(
                (0.0..1000.0).contains(&ms),
                "帧延迟 {ms}ms 不合理，时钟换算错了"
            );
            latency.push(ms);
        }
    }
    assert!(latency.len() >= 60, "只抓到 {} 帧", latency.len());
    println!("capture latency p50 = {:?}", latency.percentile(50.0));
}
