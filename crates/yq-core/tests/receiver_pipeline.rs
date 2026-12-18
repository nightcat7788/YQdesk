mod common;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use yq_core::clock::monotonic_ns;
use yq_core::media::recv::*;
use yq_core::platform::{CodedFrame, Decoder, PlatformError, VideoTexture};
use yq_core::protocol::*;
use yq_core::testutil::*;

fn header(seq: u64, key: bool, len: u32) -> FrameHeader {
    FrameHeader {
        seq,
        capture_ns: monotonic_ns(),
        codec: 0,
        flags: if key { FLAG_KEYFRAME } else { 0 },
        display_id: 0,
        width: 1920,
        height: 1080,
        payload_len: len,
    }
}

async fn send(
    remote: &std::sync::Arc<yq_core::transport::controlled::ControlledSession>,
    seq: u64,
    key: bool,
) {
    let mut w = remote.open_video(&header(seq, key, 8)).await.unwrap();
    w.write_payload(&(seq + 1).to_le_bytes()).await.unwrap();
    w.finish().unwrap();
}

fn decoder() -> FakeDecoder {
    FakeDecoder {
        delay: Duration::ZERO,
    }
}

/// 测试用包装：被包装的解码器被丢弃（解码线程退出并释放它）时置位共享标志。
struct Tracked<D> {
    inner: D,
    dropped: Arc<AtomicBool>,
}

impl<D> Drop for Tracked<D> {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

impl<D: Decoder> Decoder for Tracked<D> {
    fn decode(&mut self, frame: &CodedFrame) -> Result<Option<VideoTexture>, PlatformError> {
        self.inner.decode(frame)
    }
}

#[tokio::test]
async fn dropping_the_handle_stops_the_units() {
    let (remote, session) = connected_pair().await;
    let dropped = Arc::new(AtomicBool::new(false));
    let receiver = run_receiver(
        session.clone(),
        Tracked {
            inner: decoder(),
            dropped: Arc::clone(&dropped),
        },
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    // 发两帧：让解码线程真正拿到过帧、跑起来
    send(&remote, 0, true).await;
    send(&remote, 1, false).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    // 不调用 stop()：句柄被丢弃本身就该发出停止信号（panic 展开走的也是
    // 这条路），解码线程至多一个 POLL 周期内退出并释放解码器
    drop(receiver);
    let deadline = Instant::now() + Duration::from_secs(3);
    while !dropped.load(Ordering::SeqCst) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        dropped.load(Ordering::SeqCst),
        "the decoder object was never released after the handle was dropped"
    );
}

/// 在限时内从被控端的控制广播里找出第一条 KeyframeRequest 的 after_seq。
/// 广播只送达订阅之后发出的消息，所以订阅必须发生在发帧之前。
/// 印刷稿的 .unwrap() 在 deadline 到点时会 panic（外层 Err(Elapsed)），所以
/// 到点返回哨兵值 u64::MAX 去做断言。
async fn first_keyframe_request(
    rx: &mut tokio::sync::broadcast::Receiver<ControlMessage>,
    within: Duration,
) -> u64 {
    tokio::time::timeout(within, async {
        loop {
            match rx.recv().await {
                Ok(ControlMessage::KeyframeRequest { after_seq }) => return after_seq,
                Ok(_) => continue,
                Err(e) => panic!("control broadcast failed: {e}"),
            }
        }
    })
    .await
    .unwrap_or(u64::MAX)
}

#[tokio::test]
async fn late_frame_is_stopped_and_counted() {
    let (remote, session) = connected_pair().await;
    let mut requests = remote.subscribe_control();
    // 开一条声称 100 字节负载的视频流，但不写任何负载：deadline 一到就该放弃
    let mut w = remote.open_video(&header(0, true, 100)).await.unwrap();
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig {
            frame_deadline: Duration::from_millis(50),
            ..ReceiverConfig::default()
        },
    )
    .unwrap();
    tokio::time::sleep_until((Instant::now() + Duration::from_millis(400)).into()).await;
    let late = receiver.snapshot.borrow().report.late;
    assert_eq!(late, 1, "late = {late}");
    let after = first_keyframe_request(&mut requests, Duration::from_secs(1)).await;
    assert_eq!(after, 0, "expected KeyframeRequest {{ after_seq: 0 }}");
    // 迟到的那条流被 STOP(0)：写端在 2 秒内看到流被叫停
    let stopped = tokio::time::timeout(Duration::from_secs(2), w.stopped())
        .await
        .unwrap_or(Err(yq_core::transport::controlled::SessionError::Closed));
    assert!(
        stopped.is_ok(),
        "the late stream was never stopped: {stopped:?}"
    );
    receiver.stop();
}

#[tokio::test]
async fn slow_decoder_never_queues_more_than_one_frame() {
    let (remote, session) = connected_pair().await;
    let receiver = run_receiver(
        session.clone(),
        FakeDecoder {
            delay: Duration::from_millis(50),
        },
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    settle_clock(&session).await;
    for seq in 0..40 {
        send(&remote, seq, seq == 0).await;
        tokio::time::sleep(Duration::from_millis(16)).await;
    }
    tokio::time::sleep(Duration::from_millis(2000)).await;
    let snapshot = receiver.snapshot.borrow();
    assert!(
        snapshot.report.dropped_stale >= 10,
        "dropped_stale = {}",
        snapshot.report.dropped_stale
    );
    drop(snapshot);
    let traces = receiver.drain_traces();
    assert!(!traces.is_empty(), "no traces recorded");
    for trace in &traces {
        let gtg = trace.glass_to_glass_ns.expect("glass_to_glass_ns missing");
        assert!(
            (0..150_000_000).contains(&gtg),
            "seq {} glass_to_glass_ns = {gtg}",
            trace.seq
        );
    }
    assert!(
        traces.windows(2).all(|p| p[1].seq > p[0].seq),
        "sequence not strictly increasing: {:?}",
        traces.iter().map(|t| t.seq).collect::<Vec<_>>()
    );
    receiver.stop();
}

#[tokio::test]
async fn gap_requests_keyframe_and_skips_until_the_next_keyframe() {
    let (remote, session) = connected_pair().await;
    let mut requests = remote.subscribe_control();
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    settle_clock(&session).await;
    // 0（关键）、1、3、4、5（关键）：1→3 之间有一个序号缺口
    for (seq, key) in [(0, true), (1, false), (3, false), (4, false), (5, true)] {
        send(&remote, seq, key).await;
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let seqs: Vec<u64> = receiver.drain_traces().iter().map(|t| t.seq).collect();
    assert_eq!(seqs, [0, 1, 5], "decoded {seqs:?}");
    let after = first_keyframe_request(&mut requests, Duration::from_secs(1)).await;
    assert_eq!(after, 1, "expected KeyframeRequest {{ after_seq: 1 }}");
    assert!(
        !receiver.snapshot.borrow().awaiting_keyframe,
        "the keyframe did not clear awaiting_keyframe"
    );
    receiver.stop();
}

#[tokio::test]
async fn first_frame_signal_fires_once() {
    let (remote, session) = connected_pair().await;
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    settle_clock(&session).await;
    send(&remote, 0, true).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let t = *receiver.first_frame.borrow();
    assert!(t.is_some(), "first_frame never fired");
    send(&remote, 1, false).await;
    send(&remote, 2, false).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(*receiver.first_frame.borrow(), t, "first_frame changed");
    receiver.stop();
}

#[tokio::test]
async fn render_done_feeds_glass_to_glass() {
    let (remote, session) = connected_pair().await;
    // FakePresenter 的 rendered 字段私有，功能更新语法过不了编译：
    // 从 default 出发改公开的 render_delay 一个字段
    let mut presenter = FakePresenter::default();
    presenter.render_delay = Duration::from_millis(5);
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        presenter,
        ReceiverConfig::default(),
    )
    .unwrap();
    settle_clock(&session).await;
    send(&remote, 0, true).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let traces = receiver.drain_traces();
    assert_eq!(traces.len(), 1, "traces: {traces:?}");
    let trace = traces[0];
    let submitted = trace.submitted_ns;
    let render_done = trace.render_done_ns.expect("render_done_ns missing");
    assert!(
        render_done.saturating_sub(submitted) >= 4_000_000,
        "render_done_ns − submitted_ns = {}",
        render_done.saturating_sub(submitted)
    );
    let gtg = trace.glass_to_glass_ns.expect("glass_to_glass_ns missing");
    assert!(
        gtg >= render_done.saturating_sub(submitted) as i64,
        "glass_to_glass_ns {gtg} < render_done_ns − submitted_ns"
    );
    receiver.stop();
}

#[tokio::test]
async fn stop_and_join_return_on_an_open_idle_connection() {
    let (remote, session) = connected_pair().await;
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    // 两帧之后静音：连接一直开着，accept 任务会停在等下一条流上
    send(&remote, 0, true).await;
    send(&remote, 1, false).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(receiver.running(), "running() must be true before stop()");
    receiver.stop();
    // 不 .unwrap() 外层 timeout：到点是 Err(Elapsed)，unwrap 会 panic
    match tokio::time::timeout(Duration::from_secs(3), receiver.join()).await {
        Ok(result) => assert_eq!(result, Ok(()), "join reported: {result:?}"),
        Err(_) => panic!("receiver.join() did not return within 3s on an idle open connection"),
    }
}

#[tokio::test]
async fn stop_flips_running_to_false() {
    let (_remote, session) = connected_pair().await;
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    assert!(receiver.running(), "a fresh pipeline must report running()");
    receiver.stop();
    // running 翻 false 与单元停下来是同一件事（signal_stop 里置位）；
    // join 在限时内返回 Ok 才算干净收场。
    let flipped = tokio::time::timeout(Duration::from_secs(1), async {
        while receiver.running() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(flipped.is_ok(), "running() stayed true after stop()");
    match tokio::time::timeout(Duration::from_secs(3), receiver.join()).await {
        Ok(result) => assert_eq!(result, Ok(()), "join reported: {result:?}"),
        Err(_) => panic!("receiver.join() did not return within 3s after stop()"),
    }
}

/// 永远失败的解码器（测试文件本地定义，不动 testutil 的公共假件）。
struct FailingDecoder;

impl yq_core::platform::Decoder for FailingDecoder {
    fn decode(
        &mut self,
        _frame: &yq_core::platform::CodedFrame,
    ) -> Result<Option<yq_core::platform::VideoTexture>, yq_core::platform::PlatformError> {
        Err(yq_core::platform::PlatformError::Other(
            "decoder failed on purpose".into(),
        ))
    }
}

#[tokio::test]
async fn decoder_give_up_stops_the_pipeline_and_join_names_the_reason() {
    let (remote, session) = connected_pair().await;
    let receiver = run_receiver(
        session.clone(),
        FailingDecoder,
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    // 30 连败止损：全是关键帧（没有缺口、没有关键帧等待），10ms 一帧地喂，
    // 直到 running() 翻 false 或 10 秒到点为止。机器负载高时个别帧会变
    // 迟到/过期、到不了解码器，30 次失败要攒一会儿——所以不能发固定帧数
    // 就断言（集成分支上吃过这个亏）。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut seq = 0u64;
    while receiver.running() && tokio::time::Instant::now() < deadline {
        send(&remote, seq, true).await;
        seq += 1;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        !receiver.running(),
        "running() stayed true although the decoder failed on every frame for 10s"
    );
    match tokio::time::timeout(Duration::from_secs(3), receiver.join()).await {
        Ok(Err(reason)) => {
            assert!(
                reason.contains("decoder gave up"),
                "join must name the give-up reason, got: {reason}"
            );
        }
        Ok(Ok(())) => panic!("join returned Ok although the decoder gave up"),
        Err(_) => panic!("receiver.join() did not return within 3s after the give-up"),
    }
}
