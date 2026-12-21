mod common;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use yq_core::media::send::*;
use yq_core::platform::{Capture, CapturedFrame, EncodedBytes, Encoder, PlatformError};
use yq_core::protocol::*;
use yq_core::testutil::*;
use yq_core::transport::controller::FrameStream;

async fn read_frame(stream: FrameStream) -> (FrameHeader, Vec<u8>) {
    // FrameHeader 不带 Copy，直接 move 字段会把 stream 一起部分移走
    let header = stream.header.clone();
    let data = stream
        .read_payload(std::time::Instant::now() + Duration::from_secs(5))
        .await
        .unwrap();
    (header, data)
}

fn marker_of(data: &[u8]) -> u64 {
    u64::from_le_bytes(data[..8].try_into().unwrap())
}

/// 读取至多 `want` 帧：deadline 到点就读到多少算多少，连接结束也提前收手。
async fn read_up_to(
    session: &yq_core::transport::controller::ControllerSession,
    want: usize,
    deadline: tokio::time::Instant,
) -> Vec<(u64, u8)> {
    let mut seqs = Vec::new();
    let mut last_marker = 0u64;
    while seqs.len() < want {
        match tokio::time::timeout_at(deadline, session.next_frame_stream()).await {
            Ok(Ok(Some(stream))) => {
                let (header, data) = read_frame(stream).await;
                let marker = marker_of(&data);
                // 负载下容量 1 的槽会挤掉个别帧（见 keyframes_repeat_at_the_
                // configured_interval 的注释）：帧丢了，捕获标记就跑在发送序号
                // 前面。所以只要求标记严格递增且不小于 seq + 1——重排和倒退
                // 依旧算失败，个别丢帧不再算失败。
                assert!(
                    marker > last_marker,
                    "marker went backwards: {marker} after {last_marker}"
                );
                assert!(
                    marker > header.seq,
                    "marker {marker} behind seq {}: frames were reordered",
                    header.seq
                );
                last_marker = marker;
                seqs.push((header.seq, header.flags));
            }
            // Ok(None)/Err(SessionError)：连接结束；Err(Elapsed)：deadline 到点
            _ => break,
        }
    }
    seqs
}

fn encoder() -> FakeEncoder {
    FakeEncoder {
        delay: Duration::ZERO,
        frame_bytes: 64,
    }
}

/// 推一帧、读到这一帧（有界等待）：一帧一读，读端不落后，容量 1 的槽就
/// 挤不掉帧，序号级的断言才立得住——数帧数的断言在负载下会误报（见
/// `read_up_to` 的注释）。标记沿同一条规则严格递增。
async fn push_read_one(
    control: &FakeCaptureControl,
    session: &yq_core::transport::controller::ControllerSession,
    frames: &mut Vec<(u64, u8)>,
    last_marker: &mut u64,
) {
    control.push_frame();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let Ok(Ok(Some(stream))) = tokio::time::timeout_at(deadline, session.next_frame_stream()).await
    else {
        panic!(
            "the pushed frame did not arrive within 3s ({} frames so far)",
            frames.len()
        );
    };
    let (header, data) = read_frame(stream).await;
    let marker = marker_of(&data);
    assert!(
        marker > *last_marker,
        "marker went backwards: {marker} after {last_marker}"
    );
    assert!(
        marker > header.seq,
        "marker {marker} behind seq {}: frames were reordered",
        header.seq
    );
    *last_marker = marker;
    frames.push((header.seq, header.flags));
}

/// 测试用包装：被包装的对象被丢弃（单元线程退出并释放它）时置位共享标志。
struct Tracked<T> {
    inner: T,
    dropped: Arc<AtomicBool>,
}

impl<T> Drop for Tracked<T> {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

impl<C: Capture> Capture for Tracked<C> {
    fn display(&self) -> DisplayInfo {
        self.inner.display()
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>, PlatformError> {
        self.inner.next_frame(timeout)
    }
}

impl<E: Encoder> Encoder for Tracked<E> {
    fn encode(
        &mut self,
        frame: CapturedFrame,
        force_keyframe: bool,
    ) -> Result<EncodedBytes, PlatformError> {
        self.inner.encode(frame, force_keyframe)
    }
}

#[tokio::test]
async fn dropping_the_handle_stops_the_units() {
    let (remote, _session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let dropped = Arc::new(AtomicBool::new(false));
    let sender = run_sender(
        remote,
        Tracked {
            inner: capture,
            dropped: Arc::clone(&dropped),
        },
        Tracked {
            inner: encoder(),
            dropped: Arc::clone(&dropped),
        },
        SenderConfig::default(),
    )
    .unwrap();
    // 推两帧：让五个单元真正跑起来（采集、编码、写出都过手）
    for _ in 0..2 {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(16)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    // 不调用 stop()：句柄被丢弃本身就该发出停止信号（panic 展开走的也是
    // 这条路），采集/编码线程至多一个 POLL 周期内退出并释放各自的对象
    drop(sender);
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while !dropped.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        dropped.load(Ordering::SeqCst),
        "the capture/encoder objects were never released after the handle was dropped"
    );
}

#[tokio::test]
async fn frames_flow_in_order_and_the_first_is_a_keyframe() {
    let (remote, session) = connected_pair().await;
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
    for _ in 0..30 {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(16)).await;
    }
    // 之后的 3 秒内能读到多少读多少：并行跑测试时机器偶尔卡一下会挤掉一两帧，不算失败
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut seqs = Vec::new();
    let mut last_marker = 0u64;
    // 印刷稿上的 .unwrap() 会在 deadline 到点时 panic（外层 Err(Elapsed)）：
    // 连接还开着，next_frame_stream 永远等不到下一帧。到点就退出循环去做断言。
    while let Ok(Some(stream)) = tokio::time::timeout_at(deadline, session.next_frame_stream())
        .await
        .unwrap_or(Ok(None))
    {
        let (header, data) = read_frame(stream).await;
        // 丢帧让标记跑在序号前面（见 read_up_to 的注释）：只要求标记严格
        // 递增且不小于 seq + 1。
        let marker = marker_of(&data);
        assert!(
            marker > last_marker,
            "marker went backwards: {marker} after {last_marker}"
        );
        assert!(
            marker > header.seq,
            "marker {marker} behind seq {}: frames were reordered",
            header.seq
        );
        last_marker = marker;
        seqs.push((header.seq, header.flags));
    }
    assert!(seqs.len() >= 28, "only {} frames arrived", seqs.len());
    assert!(
        seqs.windows(2).all(|p| p[1].0 > p[0].0),
        "out of order: {seqs:?}"
    );
    assert_eq!(seqs[0], (0, FLAG_KEYFRAME));
    sender.stop();
    sender.join().await.unwrap();
}

#[tokio::test]
async fn keyframes_repeat_at_the_configured_interval() {
    let interval = 10u64;
    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote,
        capture,
        encoder(),
        SenderConfig {
            keyframe_interval: interval,
            ..SenderConfig::default()
        },
    )
    .unwrap();
    for _ in 0..25 {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(16)).await;
    }
    // 读到 deadline 为止：负载下容量 1 的槽会挤掉个别帧（与裁决 R6 同类），
    // 25 帧一帧不少的断言在并发编译的机器上会误报。只要求 25 帧里至少
    // 到了 20 帧——少了说明发出侧真的丢帧过多。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let seqs = read_up_to(&session, 25, deadline).await;
    assert!(
        seqs.len() >= 20,
        "only {} of the 25 frames arrived",
        seqs.len()
    );
    // 看到的每一帧里，恰有序号是配置间隔倍数的那些带 FLAG_KEYFRAME。
    for (seq, flags) in &seqs {
        let expect_key = seq.is_multiple_of(interval);
        assert_eq!(
            flags & FLAG_KEYFRAME != 0,
            expect_key,
            "seq {seq}: keyframe flag does not match the interval rule"
        );
    }
    sender.stop();
    sender.join().await.unwrap();
}

#[tokio::test]
async fn static_screen_does_not_spin_or_stall() {
    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(remote, capture, encoder(), SenderConfig::default()).unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    for _ in 0..3 {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(16)).await;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let seqs = read_up_to(&session, 3, deadline).await;
    assert_eq!(seqs.len(), 3, "only {} frames arrived", seqs.len());
    // 收到第 3 帧时的轮询次数：600ms 空转约 6 次（100ms 一轮）+ 3 帧，
    // 机器偶尔卡顿会多出一两轮，4..12 之间说明既没空转卡死也没烧 CPU
    let polls = control.polls();
    assert!((4..=12).contains(&polls), "capture polled {polls} times");
    sender.stop();
    sender.join().await.unwrap();
}

#[tokio::test]
async fn slow_reader_drops_the_oldest_unsent() {
    let (remote, _session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote,
        capture,
        FakeEncoder {
            delay: Duration::ZERO,
            // 大于 iroh 默认每流接收窗口 1,250,000 字节，写端才会停在流控上
            frame_bytes: 2 * 1024 * 1024,
        },
        SenderConfig::default(),
    )
    .unwrap();
    for _ in 0..3 {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // 写端停在流控上、丢帧判定随之出现，都要等传输走完；机器慢时来得晚，
    // 固定睡 2 秒在负载下会误报。有界地等条件本身：等满 5 秒还没丢就带着
    // 计数失败——丢帧逻辑坏了这条测试照样红，只是不再看墙钟脸色。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let dropped = sender.snapshot.borrow().stats.dropped_unsent;
        if dropped >= 1 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "dropped_unsent stayed {dropped} within 5s"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // 只 stop、不 join：写任务卡在流控上，等测试运行时结束随连接一起消失
    sender.stop();
}

#[tokio::test]
async fn keyframe_request_forces_the_next_frame_key() {
    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote,
        capture,
        encoder(),
        // 间隔 10：强制窗口清除后，能观察到周期关键帧在下一个整十序号恢复
        SenderConfig {
            keyframe_interval: 10,
            ..SenderConfig::default()
        },
    )
    .unwrap();
    let mut frames: Vec<(u64, u8)> = Vec::new();
    let mut last_marker = 0u64;
    for _ in 0..6 {
        push_read_one(&control, &session, &mut frames, &mut last_marker).await;
    }
    // 请求锚在读到的最后一个序号上，不数帧数：负载下数帧数的断言会误报
    // （见 read_up_to 的注释），一帧一读之下序号才是靠得住的锚点。
    let anchor = frames.last().expect("frames arrived").0;
    session
        .send_control(ControlMessage::KeyframeRequest { after_seq: anchor })
        .await
        .unwrap();
    // 请求要走控制流到发送端，先让路一下，下一帧才落在强制窗口里。
    tokio::time::sleep(Duration::from_millis(100)).await;
    // 请求后的第一帧是强制关键帧；中间的帧都不带（窗口只覆盖一帧）；
    // forced 之后的下一个整十序号上，周期关键帧恢复——force_key_from 已清除。
    let forced = anchor + 1;
    let periodic = (forced / 10 + 1) * 10;
    while frames.last().expect("frames arrived").0 < periodic {
        push_read_one(&control, &session, &mut frames, &mut last_marker).await;
    }
    let flags = |seq: u64| {
        frames
            .iter()
            .find(|(s, _)| *s == seq)
            .unwrap_or_else(|| panic!("frame {seq} arrived"))
            .1
    };
    assert!(
        flags(forced) & FLAG_KEYFRAME != 0,
        "frame {forced}, the first after the request, must carry FLAG_KEYFRAME"
    );
    for (seq, f) in &frames {
        if *seq > forced && *seq < periodic {
            assert!(
                f & FLAG_KEYFRAME == 0,
                "frame {seq} must not be a keyframe: the forced window covers one frame"
            );
        }
    }
    assert!(
        flags(periodic) & FLAG_KEYFRAME != 0,
        "frame {periodic} must be the periodic keyframe"
    );
    sender.stop();
    sender.join().await.unwrap();
}

#[tokio::test]
async fn sender_stats_reach_the_controller() {
    let (remote, session) = connected_pair().await;
    // 顺带走一遍 settle_clock 辅助（Task 10/11 起会大量用到）
    settle_clock(&session).await;
    let (capture, _control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(remote, capture, encoder(), SenderConfig::default()).unwrap();
    let mut rx = session.subscribe_control();
    let stats = tokio::time::timeout(Duration::from_millis(300), async {
        loop {
            match rx.recv().await {
                Ok(ControlMessage::SenderStats(stats)) => break stats,
                Ok(_) => continue,
                Err(e) => panic!("control broadcast failed: {e}"),
            }
        }
    })
    .await
    .expect("no SenderStats within 300ms");
    assert_eq!(stats.target_bitrate_kbps, 8000);
    sender.stop();
    sender.join().await.unwrap();
}
