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

/// 在限时内轮询轨迹缓冲，把每次 drain 到的轨迹按顺序累积进 `seen`（drain
/// 会清空缓冲，续等时必须把上一轮的结果带回来），直到期望的序号全部出现
/// （或限时到点）；断言留给调用方，到点绝不 panic。
async fn wait_for_traces(
    receiver: &ReceiverHandle,
    within: Duration,
    mut seen: Vec<u64>,
    expected: &[u64],
) -> Vec<u64> {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        for trace in receiver.drain_traces() {
            seen.push(trace.seq);
        }
        if expected.iter().all(|seq| seen.contains(seq)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    seen
}

/// 第一 decode 调用阻塞到测试放行为止的解码器：把解码线程停在一帧里，制造
/// "槽里的帧被下一帧挤掉"的场景。放行通过 mpsc；等待有界（10 秒到点自动
/// 放行），测试失败也不会吊死解码线程。之后的调用跟 FakeDecoder 一样立即返回。
struct GatedDecoder {
    inner: FakeDecoder,
    entered_tx: std::sync::mpsc::Sender<u64>,
    release_rx: std::sync::mpsc::Receiver<()>,
    gated: bool,
}

impl yq_core::platform::Decoder for GatedDecoder {
    fn decode(&mut self, frame: &CodedFrame) -> Result<Option<VideoTexture>, PlatformError> {
        if self.gated {
            self.gated = false;
            let _ = self.entered_tx.send(frame.header.seq);
            let _ = self.release_rx.recv_timeout(Duration::from_secs(10));
        }
        self.inner.decode(frame)
    }
}

/// 每次 decode 都阻塞到测试放行为止的解码器：逐步驱赶解码线程，制造"关键帧
/// 在解码途中被挤掉"的精确时序。进入 decode 时在 entered 通道上报序号；放行
/// 走 mpsc，等待有界（10 秒到点自动放行），测试失败也不会吊死解码线程。
struct BlockingDecoder {
    inner: FakeDecoder,
    entered_tx: std::sync::mpsc::Sender<u64>,
    release_rx: std::sync::mpsc::Receiver<()>,
}

impl yq_core::platform::Decoder for BlockingDecoder {
    fn decode(&mut self, frame: &CodedFrame) -> Result<Option<VideoTexture>, PlatformError> {
        let _ = self.entered_tx.send(frame.header.seq);
        let _ = self.release_rx.recv_timeout(Duration::from_secs(10));
        self.inner.decode(frame)
    }
}

/// 等解码线程进入 decode(seq)：轮询 mpsc，每次让出运行时——current_thread
/// 运行时里用 recv_timeout 阻塞等待会把 accept/report 任务一起饿死。限时
/// 到点返回 false，绝不无限等待。
async fn wait_entered(
    entered_rx: &std::sync::mpsc::Receiver<u64>,
    want: u64,
    within: Duration,
) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if let Ok(seq) = entered_rx.try_recv() {
            return seq == want;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 在限时内等一条 after_seq == wanted 的 KeyframeRequest；其余消息（报告、
/// 其它断点的请求、广播落后）按 R35b 都可能合法出现，跳过。到点返回 false，
/// 绝不 panic。
async fn wait_for_request(
    rx: &mut tokio::sync::broadcast::Receiver<ControlMessage>,
    wanted: u64,
    within: Duration,
) -> bool {
    let arrived = tokio::time::timeout(within, async {
        loop {
            match rx.recv().await {
                Ok(ControlMessage::KeyframeRequest { after_seq }) if after_seq == wanted => break,
                Ok(_) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(err) => panic!("control broadcast failed: {err}"),
            }
        }
    })
    .await;
    arrived.is_ok()
}

/// 在限时内等下一条 KeyframeRequest（任何断点），带它到达的时刻；其余消息
/// （报告、账目）跳过。到点返回 None，绝不 panic。
async fn next_keyframe_request(
    rx: &mut tokio::sync::broadcast::Receiver<ControlMessage>,
    within: Duration,
) -> Option<(u64, Instant)> {
    tokio::time::timeout(within, async {
        loop {
            match rx.recv().await {
                Ok(ControlMessage::KeyframeRequest { after_seq }) => {
                    return (after_seq, Instant::now());
                }
                Ok(_) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(err) => panic!("control broadcast failed: {err}"),
            }
        }
    })
    .await
    .ok()
}

/// 在限时内等一份满足 `ok` 的 `StreamReport`（计划 3A：接收端随每份
/// ReceiverReport 发出的流级账目）；其余消息跳过。到点返回 None，绝不 panic。
async fn wait_for_stream_report(
    rx: &mut tokio::sync::broadcast::Receiver<ControlMessage>,
    within: Duration,
    ok: impl Fn(&StreamReport) -> bool,
) -> Option<StreamReport> {
    tokio::time::timeout(within, async {
        loop {
            match rx.recv().await {
                Ok(ControlMessage::StreamReport(report)) if ok(&report) => return report,
                Ok(_) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(err) => panic!("control broadcast failed: {err}"),
            }
        }
    })
    .await
    .ok()
}

/// 距限时到点还剩多久（已到点为零）。
fn remaining(deadline: Instant) -> Duration {
    deadline
        .checked_duration_since(Instant::now())
        .unwrap_or_default()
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
    // 这条流的头部带关键帧标志：默认的关键帧时限是 1 秒，本条测试靠的是
    // 帧时限一到就作废，所以 keyframe_deadline 也压到 50ms——钉的仍是
    // 被叫停的流怎样收尾，与关键帧的耐心无关
    // 开一条声称 100 字节负载的视频流，但不写任何负载：deadline 一到就该放弃
    let mut w = remote.open_video(&header(0, true, 100)).await.unwrap();
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig {
            frame_deadline: Duration::from_millis(50),
            keyframe_deadline: Duration::from_millis(50),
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

/// R35b（对 round 1 遗留冲突的裁决）：50ms 解码器配 16ms 帧距，合法地退化成
/// 只解关键帧。预期形状：每条关键帧的 50ms 解码都跨过两个帧距，跟在它后面
/// 的帧还在槽里就被下一帧挤掉，断点推进，report 任务要一条新关键帧；测试端
/// 像真实发送端的 force_key_from 一样，见到请求就把下一帧发成关键帧。于是
/// 只有关键帧会被解码，槽里永远不积压（glass-to-glass 只含一次解码）。
#[tokio::test]
async fn slow_decoder_resyncs_through_requested_keyframes_and_never_queues() {
    let (remote, session) = connected_pair().await;
    let mut requests = remote.subscribe_control();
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
    // 见到 KeyframeRequest 就把下一帧发成关键帧；收割限时于发送循环本身
    //（40 × 16ms ≈ 640ms）
    let mut force_key = false;
    let mut requests_seen = 0;
    for seq in 0..40 {
        loop {
            match requests.try_recv() {
                Ok(ControlMessage::KeyframeRequest { .. }) => {
                    force_key = true;
                    requests_seen += 1;
                }
                Ok(_) => continue,
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
        send(&remote, seq, force_key).await;
        force_key = false;
        tokio::time::sleep(Duration::from_millis(16)).await;
    }
    assert!(
        requests_seen >= 1,
        "no KeyframeRequest arrived while the 40 frames were being sent"
    );
    // 在途关键帧解完、报告刷新
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let snapshot = receiver.snapshot.borrow();
    assert!(
        snapshot.report.dropped_stale >= 1,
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
async fn sampled_echo_requires_injection_and_a_new_capture_on_the_same_receiver() {
    let (host, client) = connected_pair_announcing(permission::CONTROL, 0, 0).await;
    let (injector, task) = start_fake_input(&host);
    let input = client.open_input().await.unwrap();
    let mut rx = run_receiver(
        client.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    send(&host, 0, true).await;
    assert_eq!(
        wait_for_traces(&rx, Duration::from_secs(2), vec![], &[0]).await,
        [0]
    );
    let mut control = client.subscribe_control();
    let mut features = host.subscribe_peer_features();
    // Activity just before opting in cannot use up the first 500 ms sample.
    input
        .send(InputEvent {
            seq: 0,
            t_ns: monotonic_ns(),
            kind: InputKind::Text("中".into()),
        })
        .unwrap();
    wait_events(&injector, 1).await;
    client
        .send_control(ControlMessage::Features {
            flags: FEATURE_INPUT_ECHO,
        })
        .await
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(2),
        features.wait_for(|f| f.has(FEATURE_INPUT_ECHO)),
    )
    .await
    .unwrap()
    .unwrap();
    let sent = monotonic_ns();
    input
        .send(InputEvent {
            seq: 1,
            t_ns: sent,
            kind: InputKind::KeyDown {
                scan: 30,
                extended: false,
            },
        })
        .unwrap();
    wait_events(&injector, 2).await;
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let ControlMessage::InputApplied { sent_ns, .. } = control.recv().await.unwrap() {
                assert_eq!(sent_ns, sent);
                break;
            }
        }
    })
    .await
    .unwrap();
    let acknowledged = tokio::time::timeout(
        Duration::from_secs(2),
        rx.snapshot.wait_for(|s| s.input_ack_rtt_ns.is_some()),
    )
    .await
    .unwrap()
    .unwrap()
    .input_ack_rtt_ns
    .unwrap();
    assert!(acknowledged <= monotonic_ns() - sent);
    assert_eq!(rx.snapshot.borrow().input_echo_ns, None);
    // A static pass is re-stamped after the injection but still carries old pixels.
    let mut cached = header(1, false, 8);
    cached.flags |= FLAG_STATIC_REFINE;
    let mut writer = host.open_video(&cached).await.unwrap();
    writer.write_payload(&1_u64.to_le_bytes()).await.unwrap();
    writer.finish().unwrap();
    let idle = tokio::time::timeout(
        Duration::from_secs(2),
        rx.snapshot.wait_for(|s| s.report.decoded >= 2),
    )
    .await
    .unwrap()
    .unwrap()
    .clone();
    assert_eq!(idle.input_echo_ns, None);
    assert_eq!(idle.input_ack_rtt_ns, Some(acknowledged));
    assert_eq!(idle.submit_interval_samples, 0);
    assert!(idle.last_submit_ns.is_some());
    send(&host, 2, false).await;
    let seen = tokio::time::timeout(
        Duration::from_secs(2),
        rx.snapshot.wait_for(|s| s.input_echo_ns.is_some()),
    )
    .await
    .unwrap()
    .unwrap()
    .input_echo_ns
    .unwrap();
    assert!((1..=monotonic_ns() - sent).contains(&seen));
    assert_eq!(rx.snapshot.borrow().input_ack_rtt_ns, Some(acknowledged));
    assert_eq!(rx.snapshot.borrow().submit_interval_samples, 1);
    assert!(rx.snapshot.borrow().last_submit_ns > idle.last_submit_ns);
    // Closing the monitor must stop receipts without stopping remote input.
    client
        .send_control(ControlMessage::Features { flags: 0 })
        .await
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(2),
        features.wait_for(|f| !f.has(FEATURE_INPUT_ECHO)),
    )
    .await
    .unwrap()
    .unwrap();
    tokio::time::sleep(Duration::from_millis(510)).await;
    input
        .send(InputEvent {
            seq: 2,
            t_ns: monotonic_ns(),
            kind: InputKind::Text("a".into()),
        })
        .unwrap();
    wait_events(&injector, 3).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(150), async {
            loop {
                if matches!(
                    control.recv().await.unwrap(),
                    ControlMessage::InputApplied { .. }
                ) {
                    return;
                }
            }
        })
        .await
        .is_err()
    );
    drop(input);
    task.await.unwrap().unwrap();
    rx.stop();
    rx.join().await.unwrap();
}

#[tokio::test]
async fn failed_last_delta_requests_repair_without_another_update() {
    struct BadDelta;
    impl Decoder for BadDelta {
        fn decode(&mut self, frame: &CodedFrame) -> Result<Option<VideoTexture>, PlatformError> {
            if frame.header.seq == 1 {
                return Err(PlatformError::Other("lost reference".into()));
            }
            decoder().decode(frame)
        }
    }
    let (host, client) = connected_pair().await;
    let mut requests = host.subscribe_control();
    let rx = run_receiver(
        client,
        BadDelta,
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    send(&host, 0, true).await;
    assert_eq!(
        wait_for_traces(&rx, Duration::from_secs(2), vec![], &[0]).await,
        [0]
    );
    send(&host, 1, false).await;
    assert_eq!(
        first_keyframe_request(&mut requests, Duration::from_secs(2)).await,
        1
    );
    send(&host, 2, true).await;
    assert_eq!(
        wait_for_traces(&rx, Duration::from_secs(2), vec![], &[2]).await,
        [2]
    );
    rx.stop();
    rx.join().await.unwrap();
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

/// R35：接收端从 run_receiver 起就处于等待关键帧状态。起步的 P 帧既不解码
/// 也不计数，快照的 awaiting_keyframe 为 true，直到第一条关键帧解码成功。
#[tokio::test]
async fn a_requested_key_is_acknowledged_as_a_pair_before_the_next_tick() {
    // In the second case a newer break has already superseded the request
    // this in-flight key could answer. Still release the sender's old gate.
    for first_delta in [0, 6] {
        check_recovery_ack(first_delta).await;
    }
}

async fn check_recovery_ack(first_delta: u64) {
    let (remote, session) = connected_pair().await;
    let mut messages = remote.subscribe_control();
    let receiver = run_receiver(
        session,
        decoder(),
        FakePresenter::default(),
        ReceiverConfig {
            report_interval: Duration::from_secs(5),
            ..ReceiverConfig::default()
        },
    )
    .unwrap();
    // Drain the immediate startup tick before inducing a broken reference.
    tokio::time::timeout(Duration::from_secs(1), async {
        while !matches!(
            messages.recv().await.unwrap(),
            ControlMessage::StreamReport(_)
        ) {}
    })
    .await
    .unwrap();
    send(&remote, first_delta, false).await;
    assert_eq!(
        first_keyframe_request(&mut messages, Duration::from_secs(1)).await,
        first_delta.saturating_sub(1)
    );
    send(&remote, 1, true).await;
    tokio::time::timeout(Duration::from_millis(500), async {
        let mut decoded = None;
        loop {
            match messages.recv().await.unwrap() {
                ControlMessage::ReceiverReport(rr) => decoded = Some(rr.last_decoded_seq),
                ControlMessage::StreamReport(sr) => {
                    assert_eq!(decoded, Some(1));
                    assert_eq!(sr.last_keyframe_seq, 1);
                    break;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("the raw frame gate is waiting for this ACK");
    receiver.stop();
}

#[tokio::test]
async fn starts_awaiting_a_keyframe() {
    let (remote, session) = connected_pair().await;
    // 广播只送达订阅之后发出的消息：先订阅再做任何事
    let mut requests = remote.subscribe_control();
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    // 起步两帧都是 P 帧：等待关键帧期间必须被跳过
    send(&remote, 0, false).await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    send(&remote, 1, false).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let snapshot = receiver.snapshot.borrow();
    assert_eq!(
        snapshot.report.decoded, 0,
        "decoded = {}, P-frames must not be decoded while awaiting",
        snapshot.report.decoded
    );
    assert!(
        snapshot.awaiting_keyframe,
        "the receiver must start awaiting a keyframe"
    );
    drop(snapshot);
    assert!(
        receiver.drain_traces().is_empty(),
        "frames skipped while awaiting must leave no traces"
    );
    // R35b 第 3 条：流的开头不是关键帧——一开始就要一条（after_seq 0）
    let after = first_keyframe_request(&mut requests, Duration::from_secs(1)).await;
    assert_eq!(
        after, 0,
        "expected KeyframeRequest {{ after_seq: 0 }} for a keyframe-less stream start, got {after}"
    );
    // 关键帧 2 重新同步，P 帧 3 跟着解码
    send(&remote, 2, true).await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    send(&remote, 3, false).await;
    let traces = wait_for_traces(&receiver, Duration::from_secs(2), Vec::new(), &[2, 3]).await;
    assert_eq!(traces, [2, 3], "decoded {traces:?}");
    // 快照按 report_interval 刷新：限时内等到等待标志清除
    let deadline = Instant::now() + Duration::from_secs(1);
    while receiver.snapshot.borrow().awaiting_keyframe && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !receiver.snapshot.borrow().awaiting_keyframe,
        "the keyframe did not clear awaiting_keyframe"
    );
    receiver.stop();
}

/// R35：槽里的帧在解码前被挤掉也算失步。解码线程停在关键帧 0 的 decode 里，
/// P 帧 1 还没被取走就被 P 帧 2 挤掉——断点记为 1，并发一条 KeyframeRequest
/// { after_seq: 1 }。比断点旧的关键帧 0 不得清除等待：P 帧 3 继续跳过，直到
/// 比断点新的关键帧 4 到来才重新同步。等待期间后续挤帧不再重复发请求。
#[tokio::test]
async fn evicted_frame_breaks_sync_and_requests_a_keyframe() {
    let (remote, session) = connected_pair().await;
    let mut requests = remote.subscribe_control();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let receiver = run_receiver(
        session.clone(),
        GatedDecoder {
            inner: decoder(),
            entered_tx,
            release_rx,
            gated: true,
        },
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    // 关键帧 0 进了解码器并在 decode 里停住：解码线程此刻被占住
    send(&remote, 0, true).await;
    assert!(
        wait_entered(&entered_rx, 0, Duration::from_secs(5)).await,
        "the decoder never entered decode(seq 0) within 5s"
    );
    // 解码线程停着：1 进槽，2 把还没解码的 1 挤掉
    send(&remote, 1, false).await;
    send(&remote, 2, false).await;
    let after = first_keyframe_request(&mut requests, Duration::from_secs(1)).await;
    assert_eq!(after, 1, "expected KeyframeRequest {{ after_seq: 1 }}");
    // 放行关键帧 0：它比断点 1 旧，不得清除等待标志
    release_tx
        .send(())
        .expect("the decoder's release channel was closed unexpectedly");
    let traces = wait_for_traces(&receiver, Duration::from_secs(2), Vec::new(), &[0]).await;
    assert_eq!(traces.first(), Some(&0), "traces: {traces:?}");
    // 给解码线程一个 POLL 周期把槽里更旧的帧取走跳过，再喂 P 帧 3：必须被跳过
    tokio::time::sleep(Duration::from_millis(300)).await;
    send(&remote, 3, false).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    // 关键帧 4 比断点新：重新同步；P 帧 5 跟着解码
    send(&remote, 4, true).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    send(&remote, 5, false).await;
    // 续等要把上一轮已 drain 到的轨迹带回（缓冲已被取空）
    let traces = wait_for_traces(&receiver, Duration::from_secs(2), traces, &[0, 4, 5]).await;
    assert_eq!(traces, [0, 4, 5], "decoded {traces:?}");
    // 快照按 report_interval 刷新：限时内等到等待标志清除
    let deadline = Instant::now() + Duration::from_secs(1);
    while receiver.snapshot.borrow().awaiting_keyframe && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !receiver.snapshot.borrow().awaiting_keyframe,
        "the keyframe newer than the break point did not clear awaiting_keyframe"
    );
    // R35b：第一条请求恰为 1（上面断言过）；此后的请求——断点推进的即时
    // 请求或等待重试——可能继续到来，但没有任何一条会指向比第一个断点更老
    // 的位置
    tokio::time::sleep(Duration::from_millis(600)).await;
    loop {
        match requests.try_recv() {
            Ok(ControlMessage::KeyframeRequest { after_seq }) => {
                assert!(
                    after_seq >= 1,
                    "a request asked for {after_seq}, older than the first break point 1"
                );
            }
            Ok(_) => continue,
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
            Err(_) => break,
        }
    }
    receiver.stop();
}

/// R35b 堵住的洞：等待中的接收端在断点推进时必须再要一条。关键帧 3 被请求
/// 之后，会在解码途中被挤掉——断点推进到它之后，必须有 {2}、随后 {4} 这样的
/// 新请求，哪怕解码线程还卡在 decode(0)/decode(3) 里（round 1 在这两处都
/// 不发，画面黑到下一个 GOP 关键帧）。
#[tokio::test]
async fn an_evicted_frame_waited_for_is_requested_again() {
    let (remote, session) = connected_pair().await;
    let mut requests = remote.subscribe_control();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let receiver = run_receiver(
        session.clone(),
        BlockingDecoder {
            inner: decoder(),
            entered_tx,
            release_rx,
        },
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    // 1. 关键帧 0 停在 decode(0) 里
    send(&remote, 0, true).await;
    assert!(
        wait_entered(&entered_rx, 0, Duration::from_secs(5)).await,
        "the decoder never entered decode(seq 0) within 5s"
    );
    // 2. 1 进槽、被 2 挤掉：第一条请求 {1}；槽里是 2
    send(&remote, 1, false).await;
    send(&remote, 2, false).await;
    let after = first_keyframe_request(&mut requests, Duration::from_secs(1)).await;
    assert_eq!(after, 1, "expected KeyframeRequest {{ after_seq: 1 }}");
    // 3. 关键帧 3 挤掉 2——断点推进到 2，{2} 的请求跟着来；decode(0) 还卡着，
    //    3 只能在槽里等。计划 3A 的退避：断点换了也要等上一条请求之后的当前
    //    间隔（第一档 400 ms），所以限时放到 2 秒
    tokio::time::sleep(Duration::from_millis(80)).await;
    send(&remote, 3, true).await;
    assert!(
        wait_for_request(&mut requests, 2, Duration::from_secs(2)).await,
        "no KeyframeRequest {{ after_seq: 2 }} within 2s of the break advancing to 2"
    );
    // 4. 放行 decode(0)：0 不比断点 2 新，仍在等待；解码线程取走 3，卡进 decode(3)
    release_tx
        .send(())
        .expect("the decoder's release channel was closed unexpectedly");
    assert!(
        wait_entered(&entered_rx, 3, Duration::from_secs(5)).await,
        "the decoder never entered decode(seq 3) within 5s"
    );
    // 5. 4、5 连来：4 在关键帧 3 解码途中被挤掉——断点推进到 4，必须有 {4} 的
    //    请求（round 1 从不发的那条），且此刻 decode(3) 还卡着；退避的第二档是
    //    800 ms，所以限时放到 2 秒
    tokio::time::sleep(Duration::from_millis(80)).await;
    send(&remote, 4, false).await;
    send(&remote, 5, false).await;
    assert!(
        wait_for_request(&mut requests, 4, Duration::from_secs(2)).await,
        "no KeyframeRequest {{ after_seq: 4 }} while decode(3) was still blocked"
    );
    // 6. 放行 decode(3)：3 不比断点 4 新；发关键帧 6（顺带挤掉还在槽里的 5，
    //    P 帧不推进断点），解码线程卡进 decode(6)，放行——6 > 4，重新同步
    release_tx
        .send(())
        .expect("the decoder's release channel was closed unexpectedly");
    send(&remote, 6, true).await;
    assert!(
        wait_entered(&entered_rx, 6, Duration::from_secs(5)).await,
        "the decoder never entered decode(seq 6) within 5s"
    );
    release_tx
        .send(())
        .expect("the decoder's release channel was closed unexpectedly");
    // 7. P 帧 7 照常解码
    send(&remote, 7, false).await;
    assert!(
        wait_entered(&entered_rx, 7, Duration::from_secs(5)).await,
        "the decoder never entered decode(seq 7) within 5s"
    );
    release_tx
        .send(())
        .expect("the decoder's release channel was closed unexpectedly");
    let traces =
        wait_for_traces(&receiver, Duration::from_secs(2), Vec::new(), &[0, 3, 6, 7]).await;
    assert_eq!(traces, [0, 3, 6, 7], "decoded {traces:?}");
    // 快照按 report_interval 刷新：限时内等到等待标志清除
    let deadline = Instant::now() + Duration::from_secs(1);
    while receiver.snapshot.borrow().awaiting_keyframe && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !receiver.snapshot.borrow().awaiting_keyframe,
        "keyframe 6 did not clear awaiting_keyframe"
    );
    receiver.stop();
}

/// R35b 的节奏：断点在一串挤帧里连跳时（1→2→…→5），report 任务的第一次
/// 评估只发一个点（逐条唤醒就是第一个断点 1，整串合并评估就直接是最新断
/// 点 5——都合法），后续推进被请求下限压住；下限过后收敛到最新断点 5，
/// 被跳过的中间点 2、3、4 绝不会在第一条之后出现。
#[tokio::test]
async fn requests_wait_for_the_floor_and_then_ask_for_the_newest_point() {
    let (remote, session) = connected_pair().await;
    let mut requests = remote.subscribe_control();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let receiver = run_receiver(
        session.clone(),
        BlockingDecoder {
            inner: decoder(),
            entered_tx,
            release_rx,
        },
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    send(&remote, 0, true).await;
    assert!(
        wait_entered(&entered_rx, 0, Duration::from_secs(5)).await,
        "the decoder never entered decode(seq 0) within 5s"
    );
    // 1..=6 连发：每一帧都把前一帧挤掉，断点在几毫秒内推进到 5
    for seq in 1..=6 {
        send(&remote, seq, false).await;
    }
    // 第一次评估看到的断点取决于 report 任务何时被调度：唤醒逐条处理时是 1，
    // 整串推进合并成一次评估时直接就是 5——都合法；2/3/4 只可能作为第一次
    // 评估的结果出现一次。
    let first = first_keyframe_request(&mut requests, Duration::from_secs(1)).await;
    assert!(
        (1..=5).contains(&first),
        "the first request must be one of the burst's break points 1..=5, got {first}"
    );
    // 700ms 内断点收敛到最新点 5：第一条之后到达的每一条请求都必须是 5，
    // 且距第一条至少 40ms（下限的模块实值 50ms，留抖动余量）——中间点在
    // 第一条之后再出现就是节奏坏了。计划 3A 的退避把第二条推到第一条之后
    // 的第一档（400 ms）再加至多一个报告拍，所以窗口从 300ms 放到 700ms。
    let mut rest: Vec<(u64, Instant)> = Vec::new();
    let first_seen = Instant::now();
    let deadline = first_seen + Duration::from_millis(700);
    while Instant::now() < deadline {
        match tokio::time::timeout(remaining(deadline), requests.recv()).await {
            Ok(Ok(ControlMessage::KeyframeRequest { after_seq })) => {
                rest.push((after_seq, Instant::now()));
            }
            Ok(Ok(_)) => continue,
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(err)) => panic!("control broadcast failed: {err}"),
            Err(_) => break, // 到点
        }
    }
    assert!(
        rest.iter().any(|(seq, _)| *seq == 5),
        "no KeyframeRequest {{ after_seq: 5 }} within 700ms; collected {rest:?}"
    );
    for (after_seq, at) in &rest {
        assert_eq!(
            *after_seq, 5,
            "a request after the first carried the middle point {after_seq}"
        );
        let gap = at.checked_duration_since(first_seen).unwrap_or_default();
        assert!(
            gap >= Duration::from_millis(40),
            "a request arrived {gap:?} after the first — below the 40ms stand-in for KEYFRAME_REQUEST_FLOOR"
        );
    }
    // 放行 decode(0) 再 stop：解码线程先退出循环，join 才能干净返回
    release_tx
        .send(())
        .expect("the decoder's release channel was closed unexpectedly");
    receiver.stop();
    match tokio::time::timeout(Duration::from_secs(3), receiver.join()).await {
        Ok(result) => assert_eq!(result, Ok(()), "join reported: {result:?}"),
        Err(_) => panic!("receiver.join() did not return within 3s after stop()"),
    }
}

/// R35b 的重试：断点之后的关键帧迟迟不来时，会一而再地要同一个点。计划 3A
/// 起间隔按次翻倍（200 → 400 → 800 ms…），同点的重试也在其中，1 秒内仍有
/// 至少两条。该常量是模块私有的，测试里按“至少 40ms”断言两条请求的间距
///（下限的实值 50ms，留出 Instant 抖动余量）——挨得比这更近就是节奏坏了。
#[tokio::test]
async fn a_waiting_receiver_asks_again_until_a_keyframe_arrives() {
    let (remote, session) = connected_pair().await;
    let mut requests = remote.subscribe_control();
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    send(&remote, 0, true).await; // 解码、入同步
    tokio::time::sleep(Duration::from_millis(100)).await;
    send(&remote, 1, false).await;
    send(&remote, 3, false).await; // 1→3 缺口：断点 1，请求 {1}；此后测试不再发帧
    // 收集 1 秒内的请求（限时；到点停止收集，绝不吊住）
    let mut seen: Vec<(u64, Instant)> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        match tokio::time::timeout(remaining(deadline), requests.recv()).await {
            Ok(Ok(ControlMessage::KeyframeRequest { after_seq })) => {
                seen.push((after_seq, Instant::now()));
            }
            Ok(Ok(_)) => continue,
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(err)) => panic!("control broadcast failed: {err}"),
            Err(_) => break, // 到点
        }
    }
    assert!(
        seen.len() >= 2,
        "expected at least two requests in 1s, got {}",
        seen.iter().map(|(s, _)| *s).collect::<Vec<_>>().len()
    );
    for (after_seq, _) in &seen {
        assert_eq!(
            *after_seq, 1,
            "every retry must ask for the same point 1, got {after_seq}"
        );
    }
    for pair in seen.windows(2) {
        let gap = pair[1]
            .1
            .checked_duration_since(pair[0].1)
            .unwrap_or_default();
        assert!(
            gap >= Duration::from_millis(40),
            "two requests {gap:?} apart — below the 40ms stand-in for KEYFRAME_REQUEST_FLOOR"
        );
    }
    receiver.stop();
}

/// R35b 第 3 条：流的开头不是关键帧（首条头无关键帧标志）也要立刻记断点，
/// 让请求路径要一条关键帧——之后来的关键帧解除等待。
#[tokio::test]
async fn a_stream_that_does_not_open_with_a_keyframe_gets_one_requested() {
    let (remote, session) = connected_pair().await;
    let mut requests = remote.subscribe_control();
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    // 开头两帧都是 P：全部跳过，且立刻要一条关键帧（after_seq 0）
    send(&remote, 0, false).await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    send(&remote, 1, false).await;
    let after = first_keyframe_request(&mut requests, Duration::from_secs(1)).await;
    assert_eq!(
        after, 0,
        "expected KeyframeRequest {{ after_seq: 0 }} for a keyframe-less stream start, got {after}"
    );
    let snapshot = receiver.snapshot.borrow();
    assert_eq!(
        snapshot.report.decoded, 0,
        "decoded = {}, P-frames must not be decoded while awaiting",
        snapshot.report.decoded
    );
    drop(snapshot);
    // 关键帧 2 解除等待，P 帧 3 跟着解码
    send(&remote, 2, true).await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    send(&remote, 3, false).await;
    let traces = wait_for_traces(&receiver, Duration::from_secs(2), Vec::new(), &[2, 3]).await;
    assert_eq!(traces, [2, 3], "decoded {traces:?}");
    receiver.stop();
}

/// 报告的阶段从"负载收齐"起算（计划第 16 个任务）：`capture_to_recv_ms` 是
/// 负载收齐减采集，`decode_ms` 是解码完成减负载收齐。解码线程停在关键帧 0 的
/// decode 里时，关键帧 2 的负载已经收齐并挤掉了 P 帧 1（请求 {1} 为证）——
/// 2 的 `recv_done_ns` 必须是收齐那一刻，早于测试放行 decode(0) 的时刻。记成
/// 解码线程取走它的时刻，会把上一帧的解码和上屏算进"采集到收到"（实测多出
/// 约 10 ms），看起来像发送端变慢了。
#[tokio::test]
async fn recv_done_is_stamped_when_the_payload_arrives_not_when_decode_takes_it() {
    let (remote, session) = connected_pair().await;
    // 广播只送达订阅之后发出的消息：先订阅再做任何事
    let mut requests = remote.subscribe_control();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let receiver = run_receiver(
        session.clone(),
        BlockingDecoder {
            inner: decoder(),
            entered_tx,
            release_rx,
        },
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    // 1. 关键帧 0 停在 decode(0) 里：解码线程被占住
    send(&remote, 0, true).await;
    assert!(
        wait_entered(&entered_rx, 0, Duration::from_secs(5)).await,
        "the decoder never entered decode(seq 0) within 5s"
    );
    // 2. 1 进槽，被关键帧 2 挤掉：请求 {1} 到达时，2 的负载已经收齐，
    //    而解码线程还卡在 decode(0)
    send(&remote, 1, false).await;
    send(&remote, 2, true).await;
    let after = first_keyframe_request(&mut requests, Duration::from_secs(1)).await;
    assert_eq!(after, 1, "expected KeyframeRequest {{ after_seq: 1 }}");
    let release_at = monotonic_ns();
    // 3. 放行 decode(0)：0 比断点 1 旧，不清除等待；解码线程这才取走 2
    release_tx
        .send(())
        .expect("the decoder's release channel was closed unexpectedly");
    assert!(
        wait_entered(&entered_rx, 2, Duration::from_secs(5)).await,
        "the decoder never entered decode(seq 2) within 5s"
    );
    release_tx
        .send(())
        .expect("the decoder's release channel was closed unexpectedly");
    // 4. 取出 2 的轨迹：限时内轮询，到点绝不 panic
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut trace_2 = None;
    while trace_2.is_none() && Instant::now() < deadline {
        trace_2 = receiver
            .drain_traces()
            .into_iter()
            .find(|trace| trace.seq == 2);
        if trace_2.is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    let trace = trace_2.expect("no trace for the keyframe 2 within 2s");
    assert!(
        trace.recv_done_ns <= release_at,
        "recv_done_ns must be the payload's arrival (before the release at {release_at}), \
         got {} - {} ns later: the decode thread's take was stamped instead",
        trace.recv_done_ns,
        trace.recv_done_ns.saturating_sub(release_at)
    );
    assert!(
        trace.header_ns <= trace.recv_done_ns
            && trace.recv_done_ns <= trace.decode_done_ns
            && trace.decode_done_ns <= trace.submitted_ns,
        "the stamps must be ordered: header {} <= recv {} <= decode {} <= submit {}",
        trace.header_ns,
        trace.recv_done_ns,
        trace.decode_done_ns,
        trace.submitted_ns
    );
    receiver.stop();
}

#[tokio::test]
async fn snapshot_carries_stage_medians_and_bitrate() {
    let (remote, session) = connected_pair().await;
    settle_clock(&session).await;
    let mut presenter = FakePresenter::default();
    presenter.render_delay = Duration::from_millis(1);
    let receiver = run_receiver(
        session,
        FakeDecoder {
            delay: Duration::from_millis(2),
        },
        presenter,
        ReceiverConfig::default(),
    )
    .unwrap();
    // 与邻居一样按 16 ms 一帧地喂：洪发会把开头的关键帧在解码线程第一次取帧
    // 之前挤掉（槽容量 1），此后再无关键帧，快照永远填不上。
    send(&remote, 1, true).await;
    tokio::time::sleep(Duration::from_millis(16)).await;
    for seq in 2..=40u64 {
        send(&remote, seq, false).await;
        tokio::time::sleep(Duration::from_millis(16)).await;
    }
    // 报告任务每 100 ms 刷一次快照；等到分环延迟和码率都填上为止，最多 5 秒。
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snap = receiver.snapshot.borrow().clone();
        let ready = snap.capture_to_recv_p50_ns.is_some()
            && snap.decode_p50_ns.is_some()
            && snap.render_p50_ns.is_some()
            && snap.decoded_bytes_per_sec > 0;
        if ready {
            assert!(snap.decode_p50_ns.unwrap() >= 2_000_000, "decode: {snap:?}");
            assert!(snap.render_p50_ns.unwrap() >= 1_000_000, "render: {snap:?}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the snapshot never filled in: {snap:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    receiver.stop();
    tokio::time::timeout(Duration::from_secs(10), receiver.join())
        .await
        .expect("the receiver did not stop")
        .unwrap();
}

/// 断流在接收端计一次冻结（M4 的口径：相邻两次上屏的间隔超过阈值，冻结
/// 时长记整个间隔）：250ms 的断流报出一次冻结，之后的第二次（350ms）继续
/// 计入——计数不会停。快照由报告任务每 100ms 折叠一次，冻结要等断流闭合
/// 后的那次上屏才会被记进计量器：忙机器上报告拍会迟到，所以两次读快照都
/// 改成限时轮询（等折叠落进快照为止，上限 10s），第一次轮询整个发生在第
/// 二次断流的静默里（不发帧），断流之间不留会自成第三个间隔的等待；轮询
/// 拉长的断流 2 的跨度实际量出来，最长间隔的上界跟着它走，不再用固定窗。
/// 每一帧都带关键帧标志：容量 1 的槽在机器忙时有挤帧竞态，被挤掉的帧记
/// 断点、让后面的 P 帧全部跳过——全是关键帧时下一帧立刻重新同步，上屏
/// 节奏不受影响。阈值的下限是 50ms，调试构建里发送与解码的调度延迟有
/// 几十 ms，带的宽裕量按实测（250ms 的间隔量出 266-282ms）放大。
#[tokio::test]
async fn a_stall_in_the_stream_counts_as_a_freeze() {
    let (remote, session) = connected_pair().await;
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    // 稳定段：约 10ms 一帧推 27 帧（实际 18-33ms 一帧），上一秒的帧率把
    // 冻结阈值压在 max(3 × 帧间隔, 50ms) 的低位；序号连续，不触发关键帧
    // 请求（挤帧竞态例外，见上）
    for seq in 0..27u64 {
        send(&remote, seq, true).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // 第一次断流 250ms；闭合后立刻续一小段常速流——两次断流之间不留
    // 静默，否则它自己会变成第三个间隔
    tokio::time::sleep(Duration::from_millis(250)).await;
    for seq in 27..41u64 {
        send(&remote, seq, true).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // 第二次断流开始；第一个冻结的折叠发生在断流 1 闭合后的那次上屏之后
    // 的第一个报告拍上，忙机器上那一拍会迟到——在限时内轮询快照等它落进
    // 来。轮询期间断流 2 保持静默（不发帧），折叠到 1 之后才闭合断流 2。
    let stall2_opened = Instant::now();
    tokio::time::sleep(Duration::from_millis(350)).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let snap = receiver.snapshot.borrow().clone();
        if snap.freeze.freeze_count >= 1 {
            assert_eq!(
                snap.freeze.freeze_count, 1,
                "exactly the 250ms stall counts: {:?}",
                snap.freeze
            );
            assert!(
                (230..=700).contains(&snap.freeze.frozen_ms),
                "the whole gap counts as frozen time: {:?}",
                snap.freeze
            );
            assert!(
                (230..=700).contains(&(snap.longest_gap_ns / 1_000_000)),
                "longest_gap_ns = {}",
                snap.longest_gap_ns
            );
            println!(
                "first fold seen mid second stall: freeze {:?}, longest_gap {} ms, presented {}",
                snap.freeze,
                snap.longest_gap_ns / 1_000_000,
                snap.presented
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the 250ms stall's freeze never reached the snapshot within 10s: {:?}",
            snap.freeze
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // 断流 2 闭合：计数继续到 2，最长的间隔跟着更新。轮询和断流期间的调度
    // 会拉长断流 2 的实际跨度，最长间隔的上界跟着实测的跨度与帧 41 呈现的
    // 等待走——固定的 900ms 上窗在拉长的断流下会假失败；下界仍然钉住
    // “350ms 的断流要计入最长间隔”。
    send(&remote, 41, true).await;
    let sent41_at = Instant::now();
    let deadline = Instant::now() + Duration::from_secs(10);
    let snap = loop {
        let snap = receiver.snapshot.borrow().clone();
        if snap.freeze.freeze_count >= 2 {
            assert_eq!(
                snap.freeze.freeze_count, 2,
                "the meter must keep counting after the first freeze: {:?}",
                snap.freeze
            );
            println!(
                "after second stall closed: freeze {:?}, longest_gap {} ms, presented {}",
                snap.freeze,
                snap.longest_gap_ns / 1_000_000,
                snap.presented
            );
            break snap;
        }
        assert!(
            Instant::now() < deadline,
            "the second stall's freeze never reached the snapshot within 10s: {:?}",
            snap.freeze
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let longest_ms = snap.longest_gap_ns / 1_000_000;
    let stall2_span_ms = stall2_opened.elapsed().as_millis() as u64;
    let waited41_ms = sent41_at.elapsed().as_millis() as u64;
    assert!(
        longest_ms >= 320,
        "longest_gap_ns = {} must track the 350ms stall",
        snap.longest_gap_ns
    );
    assert!(
        longest_ms <= stall2_span_ms + waited41_ms + 400,
        "longest_gap_ns = {} exceeds the second stall's real span \
         {stall2_span_ms} ms plus the {waited41_ms} ms it took its presentation to show",
        snap.longest_gap_ns
    );
    assert!(
        snap.presented >= 38,
        "presented = {}, every presented frame must be counted",
        snap.presented
    );
    receiver.stop();
    match tokio::time::timeout(Duration::from_secs(3), receiver.join()).await {
        Ok(result) => assert_eq!(result, Ok(()), "join reported: {result:?}"),
        Err(_) => panic!("receiver.join() did not return within 3s after stop()"),
    }
}

/// 接收端把自己发出的关键帧请求计数：快照的 keyframe_requests 与控制广播
/// 里能看到的请求条数完全一致。开头无关键帧（断点 0）加上序号缺口（断点
/// 1），等待期间同点按重试节奏反复要——计数把每一条都算上。
#[tokio::test]
async fn keyframe_requests_are_counted_at_the_receiver() {
    let (remote, session) = connected_pair().await;
    // 广播只送达订阅之后发出的消息：先订阅再启动接收端
    let mut requests = remote.subscribe_control();
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    send(&remote, 0, false).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    send(&remote, 1, false).await;
    send(&remote, 3, false).await; // 1→3 缺口：断点 1
    // 收 700ms：下限 50ms、同点重试 200ms，能攒出好几条请求
    tokio::time::sleep(Duration::from_millis(700)).await;
    receiver.stop();
    // 单元至多一个 POLL 周期内停工，之后不再有新的请求发出
    tokio::time::sleep(Duration::from_millis(250)).await;
    // join 会拿走句柄：先比对计数与广播，再收尾。stop 之后两边都停稳，
    // 计数与广播里看到的条数必须完全一致
    let mut seen = 0u64;
    loop {
        match requests.try_recv() {
            Ok(ControlMessage::KeyframeRequest { .. }) => seen += 1,
            Ok(_) => {}
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(_) => break,
        }
    }
    let snap = receiver.snapshot.borrow();
    println!(
        "keyframe_requests {} ({} seen on the wire)",
        snap.keyframe_requests, seen
    );
    assert!(
        snap.keyframe_requests >= 2,
        "keyframe_requests = {}, expected at least the two break points' requests",
        snap.keyframe_requests
    );
    assert_eq!(
        snap.keyframe_requests, seen,
        "the counter must equal the requests that left the receiver"
    );
    drop(snap);
    match tokio::time::timeout(Duration::from_secs(3), receiver.join()).await {
        Ok(result) => assert_eq!(result, Ok(()), "join reported: {result:?}"),
        Err(_) => panic!("receiver.join() did not return within 3s after stop()"),
    }
}

/// 计划 3A：没人回答的关键帧请求按次翻倍间隔（200 → 400 → 800 → 封顶
/// 1600 ms）。对端只发 P 帧，接收端一直在等：第一条请求之后的几条落在
/// 400、1200、2800、4400、6000 ms——2.5 秒内 3 条，6 秒内至多 6 条。上界
/// 放宽一档，调试构建和忙碌的机器都成立；下界钉住请求确实还在发。
#[tokio::test]
async fn unanswered_requests_back_off_doubling_to_the_cap() {
    let (remote, session) = connected_pair().await;
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    let started = Instant::now();
    // 流以 P 帧开头：立刻记断点 0，此后对端再不发任何东西
    send(&remote, 0, false).await;
    tokio::time::sleep_until((started + Duration::from_millis(2500)).into()).await;
    let by_2500 = receiver.snapshot.borrow().keyframe_requests;
    tokio::time::sleep_until((started + Duration::from_millis(6000)).into()).await;
    let by_6000 = receiver.snapshot.borrow().keyframe_requests;
    println!("unanswered requests: {by_2500} by 2.5s, {by_6000} by 6s");
    assert!(
        by_2500 >= 2,
        "only {by_2500} requests by 2.5s: the receiver stopped asking for a keyframe"
    );
    assert!(
        by_2500 <= 4,
        "{by_2500} requests by 2.5s: the interval does not double"
    );
    assert!(
        by_6000 <= 6,
        "{by_6000} requests by 6s: the interval is not capped at 1600ms"
    );
    receiver.stop();
}

/// 计划 3A：关键帧一解码，退避回到 200 ms。等到间隔翻过一倍（相邻两条请求
/// 相距至少 350 ms，第一档 400 ms），再过 300 ms——离下一档（800 ms）还远——
/// 送来一条比断点新的关键帧；它一解码就制造新断点，新请求 200 ms 内就到，
/// 不再等翻倍过的间隔。
#[tokio::test]
async fn a_keyframe_decoding_resets_the_backoff() {
    let (remote, session) = connected_pair().await;
    // 广播只送达订阅之后发出的消息：先订阅再启动接收端
    let mut requests = remote.subscribe_control();
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    send(&remote, 0, true).await; // 解码、入同步
    tokio::time::sleep(Duration::from_millis(100)).await;
    send(&remote, 1, false).await;
    send(&remote, 3, false).await; // 1→3 缺口：断点 1；此后没有关键帧，请求按次翻倍
    // 等到相邻两条请求相距至少 350 ms；限时 3 秒，到点绝不吊住
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut last: Option<Instant> = None;
    let mut backed_off = false;
    while !backed_off && Instant::now() < deadline {
        let Some((_, at)) = next_keyframe_request(&mut requests, remaining(deadline)).await else {
            break;
        };
        if let Some(prev) = last
            && at.checked_duration_since(prev).unwrap_or_default() >= Duration::from_millis(350)
        {
            backed_off = true;
        }
        last = Some(at);
    }
    assert!(
        backed_off,
        "two requests never drew apart to 350ms within 3s"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    // 关键帧 5 比断点新：解码即重新同步，退避随之归位
    send(&remote, 5, true).await;
    let traces = wait_for_traces(&receiver, Duration::from_secs(2), Vec::new(), &[5]).await;
    assert_eq!(traces.last(), Some(&5), "decoded {traces:?}");
    // 新断点（6→8 缺口）：200 ms 内要有 {6}
    send(&remote, 6, false).await;
    send(&remote, 8, false).await;
    let asked = tokio::time::timeout(Duration::from_millis(200), async {
        loop {
            match requests.recv().await {
                Ok(ControlMessage::KeyframeRequest { after_seq }) => break after_seq,
                Ok(_) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(err) => panic!("control broadcast failed: {err}"),
            }
        }
    })
    .await;
    assert_eq!(
        asked,
        Ok(6),
        "no request for the new break point within 200ms of a keyframe decoding"
    );
    receiver.stop();
}

/// 计划 3A：断点前进不缩短间隔——那条间隔是上一场失败教出来的。等到退避
/// 到封顶（相邻两条请求相距至少 1500 ms，实值 1600 ms）后让断点前进，下一
/// 条请求距上一条仍不少于 1500 ms，且要的是新断点。
#[tokio::test]
async fn a_new_breakpoint_does_not_shorten_the_interval() {
    let (remote, session) = connected_pair().await;
    let mut requests = remote.subscribe_control();
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    send(&remote, 0, true).await; // 解码、入同步
    tokio::time::sleep(Duration::from_millis(100)).await;
    send(&remote, 1, false).await;
    send(&remote, 3, false).await; // 1→3 缺口：断点 1
    // 收到相邻两条相距 1500 ms 的那一条为止；限时 5 秒，到点绝不吊住
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut last: Option<Instant> = None;
    let mut capped_at: Option<Instant> = None;
    while capped_at.is_none() && Instant::now() < deadline {
        let Some((_, at)) = next_keyframe_request(&mut requests, remaining(deadline)).await else {
            break;
        };
        if let Some(prev) = last
            && at.checked_duration_since(prev).unwrap_or_default() >= Duration::from_millis(1500)
        {
            capped_at = Some(at);
        }
        last = Some(at);
    }
    let Some(previous) = capped_at else {
        panic!("the requests never reached the 1600ms step within 5s");
    };
    // 断点前进：3→10 缺口。没有关键帧解码，间隔不许缩
    send(&remote, 10, false).await;
    let next = next_keyframe_request(&mut requests, Duration::from_secs(3)).await;
    let Some((after_seq, at)) = next else {
        panic!("no request for the advanced break point within 3s");
    };
    assert_eq!(after_seq, 3, "the request must ask for the new break point");
    let gap = at.checked_duration_since(previous).unwrap_or_default();
    assert!(
        gap >= Duration::from_millis(1500),
        "a new break point shortened the interval: the next request came {gap:?} after the previous one"
    );
    receiver.stop();
}

/// 计划 3A：截止弃帧按形状分两类。一条流写完头部和正好一半的载荷后停住
///（洞：丢包形状，后面的字节被挡住），另一条只写不到一半（饥饿：容量形状，
/// 数据还没到）。截止之后被控端收到的 `StreamReport` 里 late_holed == 1 且
/// late_starved == 1；两帧都计迟到、都被叫停。
#[tokio::test]
async fn a_half_readable_frame_is_holed_and_a_stalled_one_is_starved() {
    let (remote, session) = connected_pair().await;
    // 广播只送达订阅之后发出的消息：先订阅再启动接收端
    let mut control = remote.subscribe_control();
    // 两种时限都压到 50ms：钉的是截止时的分类，与关键帧的耐心无关
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig {
            frame_deadline: Duration::from_millis(50),
            keyframe_deadline: Duration::from_millis(50),
            ..ReceiverConfig::default()
        },
    )
    .unwrap();
    // 关键帧 0：声称 100 字节，写 50 字节（正好一半）后停住；写端留着不丢
    let mut half = remote.open_video(&header(0, true, 100)).await.unwrap();
    half.write_payload(&[0xAA; 50]).await.unwrap();
    // P 帧 1：只写 10 字节
    let mut tenth = remote.open_video(&header(1, false, 100)).await.unwrap();
    tenth.write_payload(&[0xBB; 10]).await.unwrap();
    let report = wait_for_stream_report(&mut control, Duration::from_secs(3), |report| {
        report.late_holed == 1 && report.late_starved == 1
    })
    .await
    .unwrap_or_else(|| panic!("no StreamReport carried one holed and one starved frame within 3s"));
    assert_eq!((report.late_holed, report.late_starved), (1, 1));
    for writer in [&mut half, &mut tenth] {
        let stopped = tokio::time::timeout(Duration::from_secs(2), writer.stopped())
            .await
            .unwrap_or(Err(yq_core::transport::controlled::SessionError::Closed));
        assert!(
            stopped.is_ok(),
            "a late stream was never stopped: {stopped:?}"
        );
    }
    // 两帧都按迟到计
    let deadline = Instant::now() + Duration::from_secs(1);
    while receiver.snapshot.borrow().report.late < 2 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let late = receiver.snapshot.borrow().report.late;
    assert_eq!(late, 2, "late = {late}");
    receiver.stop();
}

/// 计划 3A：`StreamReport` 与 `ReceiverReport` 同拍发送，字段是会话累计值。
/// 关键帧 0、P 帧 1、关键帧 2、P 帧 3 各 8 字节：每一份 ReceiverReport 后面都
/// 紧跟一份 StreamReport；四帧收齐后的第一份里 completed_bytes == 32、
/// last_keyframe_seq == 2，之后的每一拍都原样重发（累计值，不归零）。
#[tokio::test]
async fn the_stream_report_rides_with_every_receiver_report() {
    let (remote, session) = connected_pair().await;
    // 广播只送达订阅之后发出的消息：先订阅再启动接收端
    let mut control = remote.subscribe_control();
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    for (seq, key) in [(0, true), (1, false), (2, true), (3, false)] {
        send(&remote, seq, key).await;
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    // 收 1 秒：按到达次序记下每份报告后面跟的是什么
    #[derive(Debug, PartialEq)]
    enum Seen {
        Receiver,
        Stream(StreamReport),
    }
    let mut seen: Vec<Seen> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        match tokio::time::timeout(remaining(deadline), control.recv()).await {
            Ok(Ok(ControlMessage::ReceiverReport(_))) => seen.push(Seen::Receiver),
            Ok(Ok(ControlMessage::StreamReport(report))) => seen.push(Seen::Stream(report)),
            Ok(Ok(_)) => continue,
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(err)) => panic!("control broadcast failed: {err}"),
            Err(_) => break, // 到点
        }
    }
    // 窗口可能恰好关在一份 ReceiverReport 与它的账目之间：末尾那份不算
    if matches!(seen.last(), Some(Seen::Receiver)) {
        seen.pop();
    }
    let receiver_reports = seen.iter().filter(|s| **s == Seen::Receiver).count();
    assert!(
        receiver_reports >= 5,
        "only {receiver_reports} ReceiverReports in 1s: {seen:?}"
    );
    // 每一份 ReceiverReport 后面紧跟一份 StreamReport：没有落单的
    for pair in seen.windows(2) {
        assert!(
            !(pair[0] == Seen::Receiver && pair[1] == Seen::Receiver),
            "a ReceiverReport was not followed by a StreamReport: {seen:?}"
        );
    }
    // 四帧收齐后的账目：32 字节、最新关键帧 2；此后每拍原样
    let first = seen
        .iter()
        .position(
            |s| matches!(s, Seen::Stream(r) if r.completed_bytes == 32 && r.last_keyframe_seq == 2),
        )
        .unwrap_or_else(|| panic!("no StreamReport carried 32 bytes and keyframe 2: {seen:?}"));
    // 只比账目：中间夹着的 ReceiverReport 不在这一串里
    let steady: Vec<&StreamReport> = seen[first..]
        .iter()
        .filter_map(|s| match s {
            Seen::Stream(report) => Some(report),
            Seen::Receiver => None,
        })
        .collect();
    assert!(
        steady.len() >= 3,
        "only {} StreamReports after the last frame: {seen:?}",
        steady.len()
    );
    for report in &steady[1..] {
        assert_eq!(
            report, &steady[0],
            "the account is not cumulative across reports: {seen:?}"
        );
    }
    // 账目只增不减
    let mut previous = 0;
    for s in &seen {
        if let Seen::Stream(r) = s {
            assert!(
                r.completed_bytes >= previous,
                "completed_bytes went from {previous} down to {}: {seen:?}",
                r.completed_bytes
            );
            previous = r.completed_bytes;
        }
    }
    receiver.stop();
}

async fn send_sender_stats(
    remote: &yq_core::transport::controlled::ControlledSession,
    sent_fps: f32,
) {
    remote
        .send_control(ControlMessage::SenderStats(
            yq_core::protocol::SenderStats {
                target_bitrate_kbps: 8000,
                encode_us_p50: 0,
                queue_us_p50: 0,
                sent_fps,
                dropped_unsent: 0,
                uni_open_waits: 0,
            },
        ))
        .await
        .unwrap();
}

/// A gap is measured between presentations. A single initial keyframe can be
/// superseded before decode, leaving no baseline at all. Keep the same frame
/// count and cadence, sending independent frames until the first presentation.
async fn present_before_gap(
    remote: &Arc<yq_core::transport::controlled::ControlledSession>,
    receiver: &ReceiverHandle,
    frames: u64,
) {
    for seq in 0..frames {
        let needs_keyframe = receiver.first_frame.borrow().is_none();
        send(remote, seq, needs_keyframe).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        receiver.first_frame.borrow().is_some(),
        "no frame was presented before the gap"
    );
}

/// 计划 3A Task 7：发送端持续报告 `sent_fps == 0.0` 时，静止画面的间隙不计冻结。
#[tokio::test]
async fn an_idle_screen_is_not_a_freeze() {
    let (remote, session) = connected_pair().await;
    let receiver = run_receiver(
        session,
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    present_before_gap(&remote, &receiver, 20).await;
    for _ in 0..10 {
        send_sender_stats(&remote, 0.0).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    send(&remote, 20, true).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let snap = receiver.snapshot.borrow().clone();
    receiver.stop();
    let _ = receiver.join().await;
    assert_eq!(snap.report.last_decoded_seq, 20, "missing recovery frame");
    assert!(snap.presented >= 2, "the gap needs two presentations");
    assert_eq!(
        snap.freeze.freeze_count, 0,
        "idle screen must not count as freeze: {snap:?}"
    );
}

/// 统计断流（> 500 ms 无新 SenderStats）后，静止判据作废，间隙仍计为冻结。
#[tokio::test]
async fn a_dead_link_still_counts_freezes() {
    let (remote, session) = connected_pair().await;
    let receiver = run_receiver(
        session,
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    present_before_gap(&remote, &receiver, 10).await;
    for _ in 0..3 {
        send_sender_stats(&remote, 0.0).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // 超过 STATS_STALE_NS 不再发统计，让静止判据作废。
    tokio::time::sleep(Duration::from_millis(900)).await;
    send(&remote, 10, true).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let snap = receiver.snapshot.borrow().clone();
    receiver.stop();
    let _ = receiver.join().await;
    assert_eq!(snap.report.last_decoded_seq, 10, "missing recovery frame");
    assert!(snap.presented >= 2, "the gap needs two presentations");
    assert!(
        snap.freeze.freeze_count >= 1,
        "stale stats must count freeze: {snap:?}"
    );
}

/// 发送端仍在报 `sent_fps == 60.0` 时的空窗照常计为冻结。
#[tokio::test]
async fn a_gap_with_frames_sent_is_still_a_freeze() {
    let (remote, session) = connected_pair().await;
    let receiver = run_receiver(
        session,
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    present_before_gap(&remote, &receiver, 10).await;
    for _ in 0..8 {
        send_sender_stats(&remote, 60.0).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    send(&remote, 10, true).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let snap = receiver.snapshot.borrow().clone();
    receiver.stop();
    let _ = receiver.join().await;
    assert_eq!(snap.report.last_decoded_seq, 10, "missing recovery frame");
    assert!(snap.presented >= 2, "the gap needs two presentations");
    assert!(
        snap.freeze.freeze_count >= 1,
        "active gap must count freeze: {snap:?}"
    );
}

/// Each lone recovery frame closes a stall. Its 1 fps report must not
/// make the next stall look like normal frame spacing.
#[tokio::test]
async fn a_lone_recovery_frame_does_not_hide_the_next_stall() {
    let (remote, session) = connected_pair().await;
    let receiver = run_receiver(
        session,
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    let mut snapshots = receiver.snapshot.clone();
    for seq in 0..=2 {
        if seq > 0 {
            // Age the previous frame out of the one-second FPS window
            // while the sender continues to report an active stream.
            for _ in 0..10 {
                send_sender_stats(&remote, 60.0).await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        send(&remote, seq, true).await;
        let snap = tokio::time::timeout(
            Duration::from_secs(10),
            snapshots.wait_for(|s| {
                s.presented == seq + 1 && s.fps == 1.0 && s.freeze.freeze_count >= seq
            }),
        )
        .await
        .expect("the isolated frame and its completed stall must reach the same report")
        .unwrap();
        assert_eq!(snap.freeze.freeze_count, seq, "{snap:?}");
        assert!(snap.freeze.frozen_ms >= seq * 1_000, "{snap:?}");
        assert_eq!(
            snap.freeze.longest_freeze_ms,
            snap.longest_gap_ns / 1_000_000
        );
    }
    receiver.stop();
    let _ = receiver.join().await;
}

#[tokio::test]
async fn out_of_order_p_frame_completion_breaks_sync_instead_of_decoding() {
    let (remote, session) = connected_pair().await;
    let mut requests = remote.subscribe_control();
    let receiver = run_receiver(
        session.clone(),
        decoder(),
        FakePresenter::default(),
        ReceiverConfig {
            frame_deadline: Duration::from_secs(2),
            keyframe_deadline: Duration::from_secs(2),
            ..ReceiverConfig::default()
        },
    )
    .unwrap();

    // Keyframe 0 decodes cleanly and establishes last_decoded = Some(0).
    send(&remote, 0, true).await;
    let traces = wait_for_traces(&receiver, Duration::from_secs(2), Vec::new(), &[0]).await;
    assert_eq!(traces, [0]);

    // Open seq 1 (P-frame) header first so accept_task sees no gap, but hold its
    // payload while seq 2 (P-frame) opens and completes first.
    let mut held_p1 = remote.open_video(&header(1, false, 8)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    send(&remote, 2, false).await;

    // decode_loop must refuse seq 2 (2 > 0 + 1) and break_sync(0), requesting a keyframe.
    let after = first_keyframe_request(&mut requests, Duration::from_secs(2)).await;
    assert_eq!(after, 0, "expected KeyframeRequest {{ after_seq: 0 }}");

    // Even if seq 1 finishes now, we are awaiting a keyframe so it is skipped.
    held_p1.write_payload(&2u64.to_le_bytes()).await.unwrap();
    held_p1.finish().unwrap();
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        receiver.drain_traces().is_empty(),
        "out-of-order P-frames must not be decoded"
    );

    // Keyframe 3 resyncs and P-frame 4 decodes normally.
    send(&remote, 3, true).await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    send(&remote, 4, false).await;
    let traces = wait_for_traces(&receiver, Duration::from_secs(2), Vec::new(), &[3, 4]).await;
    assert_eq!(traces, [3, 4]);
    receiver.stop();
}

#[tokio::test]
async fn expected_codec_skips_stale_mismatched_frames_without_tripping_decode_limit() {
    struct CountingBadCodecDecoder {
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl Decoder for CountingBadCodecDecoder {
        fn decode(&mut self, frame: &CodedFrame) -> Result<Option<VideoTexture>, PlatformError> {
            self.calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if frame.header.codec != Codec::Yuv444.as_u8() {
                return Err(PlatformError::Other("unexpected codec".into()));
            }
            Ok(Some(VideoTexture::new(frame.header.seq)))
        }
    }

    let (remote, session) = connected_pair().await;
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let receiver = run_receiver(
        session.clone(),
        CountingBadCodecDecoder {
            calls: Arc::clone(&calls),
        },
        FakePresenter::default(),
        ReceiverConfig {
            expected_codec: Some(Codec::Yuv444),
            ..ReceiverConfig::default()
        },
    )
    .unwrap();

    // Send 35 stale H.264 frames (> MAX_CONSECUTIVE_FAILURES = 30).
    for seq in 0..35u64 {
        let h = FrameHeader {
            seq,
            capture_ns: seq,
            codec: Codec::H264.as_u8(),
            flags: if seq == 0 { FLAG_KEYFRAME } else { 0 },
            display_id: 0,
            width: 1920,
            height: 1080,
            payload_len: 4,
        };
        let mut w = remote.open_video(&h).await.unwrap();
        w.write_payload(&[1, 2, 3, 4]).await.unwrap();
        w.finish().unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    tokio::time::sleep(Duration::from_millis(120)).await;
    assert!(
        receiver.running(),
        "stale mismatched-codec frames must not trip MAX_CONSECUTIVE_FAILURES"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "decoder.decode must never be called on mismatched-codec frames"
    );

    // Now send a valid Yuv444 keyframe (seq 35) and verify it decodes and presents.
    let h = FrameHeader {
        seq: 35,
        capture_ns: 35,
        codec: Codec::Yuv444.as_u8(),
        flags: FLAG_KEYFRAME,
        display_id: 0,
        width: 1920,
        height: 1080,
        payload_len: 4,
    };
    let mut w = remote.open_video(&h).await.unwrap();
    w.write_payload(&[9, 8, 7, 6]).await.unwrap();
    w.finish().unwrap();

    let traces = wait_for_traces(&receiver, Duration::from_secs(2), Vec::new(), &[35]).await;
    assert_eq!(traces, [35]);
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 1);
    receiver.stop();
    receiver.join().await.unwrap();
}

#[tokio::test]
async fn expected_codec_ignores_stale_high_seq_frames_on_live_codec_switch_reset() {
    // Reproduces live Yuv444 -> H264 codec switch where the controlled side
    // rebuilds run_sender (resetting seq to 0) while stale high-seq Yuv444
    // frames remain in flight and arrive on the new H264 receiver.
    async fn send_codec(
        remote: &Arc<yq_core::transport::controlled::ControlledSession>,
        codec: Codec,
        seq: u64,
        key: bool,
    ) {
        let mut h = header(seq, key, 4);
        h.codec = codec.as_u8();
        let mut w = remote.open_video(&h).await.unwrap();
        w.write_payload(&[1, 2, 3, 4]).await.unwrap();
        w.finish().unwrap();
    }

    // Case 1: stale Yuv444 P-frame (seq=50) arrives BEFORE new H264 keyframe (seq=0).
    let (remote, session) = connected_pair().await;
    let receiver = run_receiver(
        session,
        decoder(),
        FakePresenter::default(),
        ReceiverConfig {
            expected_codec: Some(Codec::H264),
            ..ReceiverConfig::default()
        },
    )
    .unwrap();

    send_codec(&remote, Codec::Yuv444, 50, false).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    for (seq, kf) in [(0, true), (1, false), (2, false), (3, false)] {
        send_codec(&remote, Codec::H264, seq, kf).await;
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let traces1 =
        wait_for_traces(&receiver, Duration::from_secs(1), Vec::new(), &[0, 1, 2, 3]).await;
    receiver.stop();
    receiver.join().await.unwrap();
    assert_eq!(
        traces1,
        [0, 1, 2, 3],
        "stale Yuv444 seq=50 before H264 seq=0 must not trap sync_state and drop H264 P-frames 1..=3"
    );

    // Case 2: stale Yuv444 frame (seq=50) arrives AFTER new H264 keyframe (seq=0).
    let (remote2, session2) = connected_pair().await;
    let receiver2 = run_receiver(
        session2,
        decoder(),
        FakePresenter::default(),
        ReceiverConfig {
            expected_codec: Some(Codec::H264),
            ..ReceiverConfig::default()
        },
    )
    .unwrap();

    send_codec(&remote2, Codec::H264, 0, true).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    send_codec(&remote2, Codec::Yuv444, 50, false).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    for seq in 1..=3u64 {
        send_codec(&remote2, Codec::H264, seq, false).await;
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let traces2 = wait_for_traces(
        &receiver2,
        Duration::from_secs(1),
        Vec::new(),
        &[0, 1, 2, 3],
    )
    .await;
    receiver2.stop();
    receiver2.join().await.unwrap();
    assert_eq!(
        traces2,
        [0, 1, 2, 3],
        "delayed stale Yuv444 seq=50 after H264 seq=0 must not break sync_state for H264 P-frames 1..=3"
    );
}

#[tokio::test]
async fn discard_queued_video_stops_old_streams_and_preserves_a_fresh_seq_zero_idr() {
    let (remote, session) = connected_pair().await;
    let start = || {
        run_receiver(
            Arc::clone(&session),
            decoder(),
            FakePresenter::default(),
            ReceiverConfig::default(),
        )
        .unwrap()
    };
    let old = start();
    send(&remote, 0, true).await;
    let bound = Duration::from_secs(3);
    assert_eq!(wait_for_traces(&old, bound, vec![], &[0]).await, [0]);
    old.stop();
    old.join().await.unwrap();

    // Only the headers have arrived. Draining must not wait for payloads,
    // and both the ordinary frame and FEC stripe must return stream credit.
    let mut frame = remote.open_raw_uni(StreamKind::Video as u8).await.unwrap();
    frame
        .write_all(&header(80, true, 8).encode())
        .await
        .unwrap();
    let mut stripe = remote
        .open_raw_uni(StreamKind::VideoShard as u8)
        .await
        .unwrap();
    let plan = FramePlan::for_payload(2048, 8, 1).unwrap();
    stripe
        .write_all(&header(81, true, 2048).encode())
        .await
        .unwrap();
    stripe
        .write_all(&plan.header(0, 1, 2048).encode())
        .await
        .unwrap();
    tokio::time::timeout(bound, async {
        // The dispatcher can route headers in either order.
        let mut total = 0;
        while total < 2 {
            total += session.discard_queued_video();
            tokio::task::yield_now().await;
        }
        assert_eq!(total, 2);
        assert_eq!(session.discard_queued_video(), 0);
        assert!(frame.stopped().await.unwrap().is_some());
        assert!(stripe.stopped().await.unwrap().is_some());
    })
    .await
    .expect("stale streams were not stopped");

    let fresh = start();
    send(&remote, 0, true).await;
    assert_eq!(wait_for_traces(&fresh, bound, vec![], &[0]).await, [0]);
    send(&remote, 1, false).await;
    assert_eq!(wait_for_traces(&fresh, bound, vec![], &[1]).await, [1]);
    fresh.stop();
    fresh.join().await.unwrap();
}

#[tokio::test]
async fn discard_queued_video_rejects_late_plain_and_fec_headers_across_seq_zero() {
    let (remote, session) = connected_pair().await;
    let bound = Duration::from_secs(3);
    // Both pairs were captured by the old sender. Their headers are still
    // in flight when the controller drains its queues.
    let stale = [
        (header(164, false, 8), header(165, false, 2048)),
        (header(166, true, 8), header(167, true, 2048)),
    ];
    let plan = FramePlan::for_payload(2048, 8, 1).unwrap();
    assert_eq!(session.discard_queued_video(), 0);
    let receiver = run_receiver(
        session,
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();

    for (seq, (plain, fec)) in stale.into_iter().enumerate() {
        // The first pair arrives before the new IDR, the next after that IDR
        // is visible. STOP acknowledgments make the order deterministic.
        let mut frame = remote.open_raw_uni(StreamKind::Video as u8).await.unwrap();
        frame.write_all(&plain.encode()).await.unwrap();
        let mut stripe = remote
            .open_raw_uni(StreamKind::VideoShard as u8)
            .await
            .unwrap();
        stripe.write_all(&fec.encode()).await.unwrap();
        stripe
            .write_all(&plan.header(0, 1, 2048).encode())
            .await
            .unwrap();
        tokio::time::timeout(bound, async {
            assert!(frame.stopped().await.unwrap().is_some());
            assert!(stripe.stopped().await.unwrap().is_some());
        })
        .await
        .expect("a retired stream held the new receiver open");

        let seq = seq as u64;
        send(&remote, seq, seq == 0).await;
        assert_eq!(
            wait_for_traces(&receiver, bound, vec![], &[seq]).await,
            [seq]
        );
    }

    let mut snapshots = receiver.snapshot.clone();
    tokio::time::timeout(bound, async {
        while snapshots.borrow_and_update().report.decoded < 2 {
            snapshots.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    let snap = snapshots.borrow().clone();
    assert_eq!(snap.last_seq, 1, "{snap:?}");
    assert_eq!(snap.report.last_decoded_seq, 1);
    assert_eq!(snap.report.received, 2);
    assert!(!snap.awaiting_keyframe);
    receiver.stop();
    receiver.join().await.unwrap();
}

#[tokio::test]
async fn discard_queued_video_skips_an_active_reader() {
    let (remote, session) = connected_pair().await;
    let mut reader = std::pin::pin!(session.next_frame_stream());
    tokio::select! {
        biased;
        _ = &mut reader => panic!("no frames sent yet"),
        _ = std::future::ready(()) => {}
    }
    assert_eq!(session.discard_queued_video(), 0);
    send(&remote, 42, true).await;
    let frame = tokio::time::timeout(Duration::from_secs(3), reader)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(frame.header.seq, 42);
}

#[tokio::test]
async fn reordered_headers_recover_in_the_existing_decode_window() {
    let (remote, session) = connected_pair().await;
    let receiver = run_receiver(
        session,
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    send(&remote, 0, true).await;
    assert_eq!(
        wait_for_traces(&receiver, Duration::from_secs(1), Vec::new(), &[0]).await,
        [0]
    );
    send(&remote, 2, false).await;
    tokio::time::sleep(Duration::from_millis(10)).await;
    send(&remote, 1, false).await;
    assert_eq!(
        wait_for_traces(&receiver, Duration::from_secs(1), Vec::new(), &[1, 2]).await,
        [1, 2]
    );
    receiver.stop();
    receiver.join().await.unwrap();
}

#[tokio::test]
async fn an_old_delta_deadline_cannot_undo_a_presented_keyframe() {
    let (remote, session) = connected_pair().await;
    let receiver = run_playback_receiver(
        session,
        decoder(),
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    send(&remote, 0, true).await;
    assert_eq!(
        wait_for_traces(&receiver, Duration::from_secs(1), Vec::new(), &[0]).await,
        [0]
    );
    let _stalled = remote.open_video(&header(1, false, 8)).await.unwrap();
    send(&remote, 2, true).await;
    assert_eq!(
        wait_for_traces(&receiver, Duration::from_secs(1), Vec::new(), &[2]).await,
        [2]
    );
    tokio::time::timeout(Duration::from_secs(1), async {
        while receiver.snapshot.borrow().report.late == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    send(&remote, 3, false).await;
    assert_eq!(
        wait_for_traces(&receiver, Duration::from_secs(1), Vec::new(), &[3]).await,
        [3]
    );
    receiver.stop();
    receiver.join().await.unwrap();
}
