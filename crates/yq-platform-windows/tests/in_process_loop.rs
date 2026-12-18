//! The whole media path in one process over loopback: real desktop capture,
//! hardware encode, the `yq-core` sender/receiver pipelines, hardware decode
//! and a fake presenter, measured end to end. Needs an unlocked desktop with
//! a real display adapter, so it is ignored by default.
//!
//! A release test: its two numbers (at least 200 frames in 5 s, glass-to-glass
//! p50 under 30 ms) are release numbers. In a debug build the real encoder
//! takes 35-80 ms per 1080p frame on the reference machine and no pipeline can
//! reach them. Run with
//! `cargo test --release -p yq-platform-windows --test in_process_loop -- --ignored --nocapture`.

use std::time::Duration;

use yq_core::media::recv::{ReceiverConfig, run_receiver};
use yq_core::media::send::{SenderConfig, run_sender};
use yq_core::protocol::Codec;
use yq_core::testutil::{FakePresenter, connected_pair, settle_clock};
use yq_platform_windows::anim_window::AnimWindow;
use yq_platform_windows::media::{controlled_media, controller_decoder};

#[tokio::test]
#[ignore = "需要桌面会话和显卡"]
async fn real_media_loop_over_loopback() {
    // 桌面只在内容变化时才产帧：先在测试线程上建一个置顶的动画窗口，
    // 两条管线运行期间由同一线程每 16 ms 驱动一次。
    let mut anim = AnimWindow::new(320, 240).unwrap();

    // 两条回环会话；先把时钟同步建立起来，glass-to-glass 才有偏移可用。
    let (remote, session) = connected_pair().await;
    settle_clock(&session).await;

    // 被控端：真实抓屏 + 硬件编码，抓屏、转换、编码共用同一块显卡。
    let media = controlled_media(Codec::H264, 1920, 1080, 8000, 120, 0, false).unwrap();
    let sender = run_sender(
        remote,
        media.capture,
        media.encoder,
        SenderConfig::default(),
    )
    .unwrap();

    // 主控端：硬件解码 + 零延迟假呈现器（render_delay 字段私有，结构体
    // 字面量带 ..Default::default() 编译不过（E0451）；default() 本身就是
    // 零延迟，直接用）。
    let (_gpu, decoder) = controller_decoder(Codec::H264, 1920, 1080).unwrap();
    let receiver = run_receiver(
        session,
        decoder,
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();

    // 跑 5 秒：tick 同步重绘让桌面内容一直在变，采集端才有帧可抓。
    // 每次 sleep(16ms) 会在 Windows 上落到下一个系统时钟节拍（实测约 29 ms，
    // 只能驱动 34 Hz）；对着第 n 个 16 ms 时刻等待，长期平均才是 60 Hz。
    let start = tokio::time::Instant::now();
    let mut frame_no = 0u32;
    while start.elapsed() < Duration::from_secs(5) {
        anim.tick(frame_no);
        anim.pump_events();
        frame_no += 1;
        let next = start + Duration::from_millis(16) * frame_no;
        tokio::time::sleep_until(next).await;
    }
    eprintln!("in-process loop: {frame_no} animation ticks in 5 s");

    let traces = receiver.drain_traces();
    assert!(traces.len() >= 200, "only {} frames in 5 s", traces.len());
    let mut g2g: Vec<i64> = traces
        .iter()
        .map(|t| t.glass_to_glass_ns.unwrap())
        .collect();
    g2g.sort_unstable();
    let p50 = g2g[g2g.len() / 2];
    eprintln!(
        "in-process loop: {} frames, glass-to-glass p50 {:.2} ms",
        traces.len(),
        p50 as f64 / 1e6
    );
    assert!(p50 < 30_000_000);

    // 有界收尾：请求两条管线停下并限时等待它们结束；不 unwrap 超时结果，
    // 也不强杀任何东西。
    receiver.stop();
    sender.stop();
    let stopped = tokio::time::timeout(Duration::from_secs(10), async {
        if let Err(why) = sender.join().await {
            eprintln!("sender pipeline ended with: {why}");
        }
        if let Err(why) = receiver.join().await {
            eprintln!("receiver pipeline ended with: {why}");
        }
    })
    .await;
    assert!(stopped.is_ok(), "the pipelines did not stop within 10 s");
}
