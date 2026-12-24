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
use yq_core::testutil::{FakePresenter, connected_pair, connected_pair_on, settle_clock};
use yq_core::transport::impair::Profile;
mod support;

use support::anim_window::AnimWindow;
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

/// The exit criterion's network (`yq-core`'s `impaired_stream.rs`): 2 %
/// packet loss, a 30 ms round trip, no jitter.
fn loss2() -> Profile {
    Profile {
        loss: 0.02,
        delay: Duration::from_millis(15),
        jitter: Duration::ZERO,
        ..Profile::CLEAN
    }
}

/// The whole media path over the impaired link: 2 % loss, a 30 ms round
/// trip. Same release numbers as the sibling test: in a debug build the
/// hardware encoder takes 35-80 ms per 1080p frame and no pipeline reaches
/// them. The gap bound is the same 10 s stall sentinel the `yq-core`
/// suite pinned: under CUBIC on a lossy link the slow-start overshoot
/// costs a 0.4-1.8 s gap early in the run and 1 s did not hold there.
///
/// 未验证：本任务的验证车道只有 `yq-core`，这条测试没有编译过、没有跑过。
/// 实现后先 `cargo test -p yq-platform-windows --test in_process_loop -j 6`
/// 证明编译并确认两条都 ignored；硬件的正式运行按本文件头的跑法、用户离开
/// 时执行。若真实桌面编码出来的码率灌满了链路导致 10 s 内到不了 100 帧，
/// 这是"源码率超出弱网链路容量"的量测发现，按发现上报，不得悄悄放宽阈值。
#[tokio::test]
#[ignore = "需要桌面会话和显卡"]
async fn in_process_loop_survives_two_percent_loss() {
    let mut anim = AnimWindow::new(320, 240).unwrap();
    let (remote, session, _link) = connected_pair_on(loss2()).await;
    settle_clock(&session).await;

    // 被控端：真实抓屏 + 硬件编码；主控端：硬件解码 + 零延迟假呈现器。
    let media = controlled_media(Codec::H264, 1920, 1080, 8000, 120, 0, false).unwrap();
    let sender = run_sender(
        remote,
        media.capture,
        media.encoder,
        SenderConfig::default(),
    )
    .unwrap();
    let (_gpu, decoder) = controller_decoder(Codec::H264, 1920, 1080).unwrap();
    let receiver = run_receiver(
        session,
        decoder,
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();

    // 跑 10 秒，同兄弟测试：对着第 n 个 16 ms 时刻等待，长期平均 60 Hz。
    let start = tokio::time::Instant::now();
    let mut frame_no = 0u32;
    while start.elapsed() < Duration::from_secs(10) {
        anim.tick(frame_no);
        anim.pump_events();
        frame_no += 1;
        let next = start + Duration::from_millis(16) * frame_no;
        tokio::time::sleep_until(next).await;
    }

    let report = receiver.snapshot.borrow().report.clone();
    let sender_snap = sender.snapshot.borrow().clone();
    let traces = receiver.drain_traces();
    let mut times: Vec<u64> = traces.iter().map(|t| t.submitted_ns).collect();
    times.sort_unstable();
    let longest = times.windows(2).map(|p| p[1] - p[0]).max().unwrap_or(0);
    eprintln!(
        "in-process loop over loss2: {} ticks, {} frames presented, decoded {}, late {}, dropped_stale {}, keyframe_requests {}; longest presentation gap {:.1} ms (bound 10000)",
        frame_no,
        traces.len(),
        report.decoded,
        report.late,
        report.dropped_stale,
        sender_snap.keyframe_requests,
        longest as f64 / 1e6,
    );

    // 有界收尾：请求两条管线停下并限时等待它们结束；不 unwrap 超时结果。
    // 放在断言之前，debug 的提前返回也带着这条收尾。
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

    // 下面两条是 release 界限（10 s 内至少 100 帧；最长上屏间隔够不到 10 s
    // 的哨兵）：debug 里硬件编码器一帧要 35-80 ms，管线无论如何到不了，同
    // synth 测试一样跳过——debug 硬件运行打印完数字就通过。
    if cfg!(debug_assertions) {
        return;
    }
    assert!(
        report.decoded >= 100,
        "only {} frames decoded in 10 s",
        report.decoded
    );
    assert!(
        longest < 10_000_000_000,
        "longest presentation gap {longest} ns reaches the stall sentinel"
    );
}
