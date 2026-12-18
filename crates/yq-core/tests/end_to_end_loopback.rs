//! 核心端到端回环测试：发送与接收管线在真实 iroh 回环上用假平台跑通。
//!
//! 四条测试钉住跨管线才暴露的行为（Review Focus 第 2、3 条的回归测试）：
//! 时钟同步之上的端到端时延与序号单调性、时钟偏移的稳定性、迟到帧的
//! STOP(0) 传导到慢写端、以及 ReceiverReport 的守恒等式到达被控端。
//! 任何一条失败都按管线缺陷上报，不得 weaken 断言。

use std::sync::Arc;
use std::time::Duration;

use yq_core::media::recv::*;
use yq_core::media::send::*;
use yq_core::protocol::{Codec, ControlMessage, FLAG_KEYFRAME, FrameHeader, ReceiverReport};
use yq_core::testutil::*;

#[tokio::test]
async fn fake_platform_streams_300_frames_with_bounded_latency() {
    let (remote, session) = connected_pair().await;
    settle_clock(&session).await; // 先让时钟同步建立
    // 印刷稿的 `FakePresenter { render_delay, ..Default::default() }` 撞上私有
    // 字段 `rendered`（E0451）；按 R30 从 default 出发改公开的 render_delay。
    let mut presenter = FakePresenter::default();
    presenter.render_delay = Duration::ZERO;
    let receiver = run_receiver(
        session.clone(),
        FakeDecoder {
            delay: Duration::ZERO,
        },
        presenter,
        ReceiverConfig::default(),
    )
    .unwrap();
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote,
        capture,
        FakeEncoder {
            delay: Duration::ZERO,
            frame_bytes: 64,
        },
        SenderConfig::default(),
    )
    .unwrap();
    for _ in 0..300 {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(16)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let traces = receiver.drain_traces();
    assert!(
        traces.len() >= 290,
        "only {} frames were presented",
        traces.len()
    );
    for pair in traces.windows(2) {
        assert!(pair[1].seq > pair[0].seq);
    }
    for t in &traces {
        let g2g = t.glass_to_glass_ns.expect("clock sync must be established");
        assert!(g2g < 40_000_000, "frame {} took {g2g} ns", t.seq);
    }
    assert!(session.clock().rtt_ns.unwrap() < 5_000_000);
    sender.stop();
    receiver.stop();
    sender.join().await.unwrap();
    receiver.join().await.unwrap();
}

/// 时钟偏移是近期 8 个样本的中位数：连续两轮 settle 之后两次读数都是 Some，
/// 且相差小于 1ms，否则 glass_to_glass 一类的跨时钟统计都不可信。
#[tokio::test]
async fn clock_offset_stays_stable() {
    let (_remote, session) = connected_pair().await;
    settle_clock(&session).await;
    let first = session
        .clock()
        .offset_ns
        .expect("clock sync must establish an offset");
    settle_clock(&session).await;
    let second = session
        .clock()
        .offset_ns
        .expect("clock sync must keep the offset");
    let drift = (second - first).abs();
    assert!(
        drift < 1_000_000,
        "offset moved by {drift} ns between settles"
    );
}

/// 五条慢写流（payload_len = 262144，分 16 块、块间 20ms）在 30ms 的
/// frame_deadline 下必然全部迟到：3 秒后 `report.late == 5`，每条流被
/// read_payload 的超时 STOP(0)，写端据此在 2 秒内得到信号（stopped()
/// 返回，或 write_payload/finish 报 Err），各任务不 panic。
#[tokio::test]
async fn stopped_writer_finishes_cleanly() {
    let (remote, session) = connected_pair().await;
    let receiver = run_receiver(
        session.clone(),
        FakeDecoder {
            delay: Duration::ZERO,
        },
        FakePresenter::default(),
        ReceiverConfig {
            frame_deadline: Duration::from_millis(30),
            ..ReceiverConfig::default()
        },
    )
    .unwrap();

    let mut writers = Vec::new();
    for seq in 0..5u64 {
        let remote = Arc::clone(&remote);
        let header = FrameHeader {
            seq,
            capture_ns: 0,
            codec: Codec::H264.as_u8(),
            flags: FLAG_KEYFRAME,
            display_id: 0,
            width: 1920,
            height: 1080,
            payload_len: 262_144,
        };
        writers.push(tokio::spawn(async move {
            let mut w = remote
                .open_video(&header)
                .await
                .expect("open_video must succeed on a live loopback session");
            // 262144 = 16 × 16384；每块之间睡 20ms，整条流要写 300ms
            let chunk = vec![0u8; 16_384];
            let mut write_err = false;
            for _ in 0..16 {
                if w.write_payload(&chunk).await.is_err() {
                    write_err = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            // finish(self) 会拿走所有权，所以先在 2 秒限时内问 stopped()
            // 再 finish；finish 按约定把错误当成功，几乎不会 Err。
            let stopped = tokio::time::timeout(Duration::from_secs(2), w.stopped()).await;
            let stopped_ok = matches!(stopped, Ok(Ok(_)));
            let finish_err = w.finish().is_err();
            (write_err, stopped_ok, finish_err)
        }));
    }

    tokio::time::sleep(Duration::from_secs(3)).await;
    let late = receiver.snapshot.borrow().report.late;
    assert_eq!(late, 5, "late = {late}, expected all 5 slow streams");
    for (seq, handle) in writers.into_iter().enumerate() {
        let (write_err, stopped_ok, finish_err) =
            handle.await.expect("the slow writer task panicked");
        assert!(
            write_err || stopped_ok || finish_err,
            "writer {seq} saw neither a stop nor a write error within 2s"
        );
    }
    receiver.stop();
}

/// 1 秒收发、停发送端、再等 300ms 让在途帧走完：被控端的控制广播里最后一条
/// ReceiverReport 必须守恒——每条收到的流要么被解码、要么被更新的挤掉、
/// 要么迟到（假平台回环下没有缺口，late == 0，也没有等关键帧的跳帧）。
#[tokio::test]
async fn receiver_report_reaches_the_sender() {
    let (remote, session) = connected_pair().await;
    // 广播只送达订阅之后发出的消息，订阅必须发生在报告开始流动之前
    let mut reports = remote.subscribe_control();
    let receiver = run_receiver(
        session.clone(),
        FakeDecoder {
            delay: Duration::ZERO,
        },
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote.clone(),
        capture,
        FakeEncoder {
            delay: Duration::ZERO,
            frame_bytes: 64,
        },
        SenderConfig::default(),
    )
    .unwrap();
    for _ in 0..60 {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(16)).await;
    }
    sender.stop();
    sender.join().await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;

    let mut last: Option<ReceiverReport> = None;
    loop {
        match reports.try_recv() {
            Ok(ControlMessage::ReceiverReport(r)) => last = Some(r),
            Ok(_) => {}
            // Lagged 之后还能继续读当前的消息，最后一条仍拿得到
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(_) => break,
        }
    }
    let report = last.expect("no ReceiverReport reached the controlled side");
    assert!(
        report.received > 0,
        "the receiver never counted a frame; report = {report:?}"
    );
    assert_eq!(
        report.received,
        report.decoded + report.dropped_stale + report.late,
        "report does not conserve: {report:?}"
    );
    receiver.stop();
}
