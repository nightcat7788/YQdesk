use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use yq_core::media::refine::StaticRefineConfig;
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

#[tokio::test]
async fn requested_idle_keyframe_repairs_the_last_image_and_yields_to_paced_motion() {
    for paced in [false, true] {
        let (remote, session) = connected_pair().await;
        let (capture, control) = FakeCapture::new(1920, 1080);
        let sender = run_sender_with_refine(
            remote,
            capture,
            encoder(),
            SenderConfig {
                max_fps: if paced { 4 } else { 60 },
                ..Default::default()
            },
            StaticRefineConfig {
                prioritize_motion: true,
                repair_on_request: true,
                start_delay_ns: 2_000_000_000,
                ..StaticRefineConfig::desktop_default()
            },
        )
        .unwrap();
        let next = || async {
            let stream =
                tokio::time::timeout(Duration::from_millis(900), session.next_frame_stream())
                    .await
                    .unwrap()
                    .unwrap()
                    .unwrap();
            let (header, data) = read_frame(stream).await;
            (header.seq, header.flags, marker_of(&data))
        };
        control.push_frame();
        assert_eq!(next().await, (0, FLAG_KEYFRAME, 1));
        if paced {
            control.push_frame();
        }
        session
            .send_control(ControlMessage::KeyframeRequest { after_seq: 0 })
            .await
            .unwrap();
        let flags = FLAG_KEYFRAME | if paced { 0 } else { FLAG_STATIC_REFINE };
        assert_eq!(next().await, (1, flags, if paced { 2 } else { 1 }));
        // The small payload converges after one idle pass. Another request
        // cannot resurrect the released texture.
        if !paced {
            session
                .send_control(ControlMessage::KeyframeRequest { after_seq: 1 })
                .await
                .unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(150), session.next_frame_stream())
                    .await
                    .is_err()
            );
        }
        sender.stop();
        sender.join().await.unwrap();
    }
}

#[tokio::test]
async fn pending_motion_preempts_an_old_static_pass_without_spending_a_sequence() {
    for prioritize_motion in [false, true] {
        let (remote, session) = connected_pair().await;
        let (capture, control) = FakeCapture::new(1920, 1080);
        let sender = run_sender_with_refine(
            remote,
            capture,
            encoder(),
            SenderConfig {
                max_fps: 2,
                ..Default::default()
            },
            StaticRefineConfig {
                prioritize_motion,
                ..StaticRefineConfig::desktop_default()
            },
        )
        .unwrap();
        let next = || async {
            let stream = tokio::time::timeout(Duration::from_secs(3), session.next_frame_stream())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let (header, data) = read_frame(stream).await;
            (header.seq, marker_of(&data))
        };
        control.push_frame();
        assert_eq!(next().await, (0, 1));
        // Frame 2 has been captured but the cap holds it for 500 ms.
        control.push_frame();
        if !prioritize_motion {
            assert_eq!(next().await, (1, 1));
        }
        let motion_seq = if prioritize_motion { 1 } else { 2 };
        assert_eq!(next().await, (motion_seq, 2));
        // When movement stops the new image still gets its own refinement.
        assert_eq!(next().await, (motion_seq + 1, 2));
        sender.stop();
        sender.join().await.unwrap();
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
    // 轮询窗口从管线起动量到读数为止：忙机器上空转与收帧都会把窗口拉长，
    // 固定的次数窗（4..=12）量到的就是窗口长度而不是采集线程的节奏——
    // 上界按实测窗口折算，轮询数对窗口的比率才是要钉的东西
    let window_started = std::time::Instant::now();
    tokio::time::sleep(Duration::from_millis(600)).await;
    for _ in 0..3 {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(16)).await;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let seqs = read_up_to(&session, 3, deadline).await;
    assert_eq!(seqs.len(), 3, "only {} frames arrived", seqs.len());
    // 静默时采集线程每 100ms 的 POLL 至多轮询一轮，三帧至多各加一轮：
    // 轮询数落在窗口折算轮数 + 少量定时器抖动之内 = 没烧 CPU；比折算
    // 轮数少超过 2 秒的份额 = 采集线程停摆（真卡死的线程连三帧都交不
    // 出来，上面那条已经在它之前红）。下界的 2 秒饥饿余量给忙机器。
    let polls = control.polls();
    let window_ms = window_started.elapsed().as_millis() as u64;
    let idle_rounds = window_ms / 100;
    assert!(
        polls + 20 >= idle_rounds,
        "the capture thread stalled: {polls} polls in {window_ms} ms"
    );
    assert!(
        idle_rounds + 8 >= polls,
        "the capture thread spun: {polls} polls in {window_ms} ms \
         (one poll per 100ms POLL plus the 3 frames is the ceiling)"
    );
    sender.stop();
    sender.join().await.unwrap();
}

#[tokio::test]
async fn slow_reader_frames_are_dropped_at_the_write_bound() {
    let (remote, _session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote,
        capture,
        FakeEncoder {
            delay: Duration::ZERO,
            // 大于 iroh 默认每流接收窗口 1,250,000 字节：对端不读时写端必
            // 然卡在载荷上，直到写界限（STREAM_WRITE_BOUND）到点丢帧
            frame_bytes: 2 * 1024 * 1024,
        },
        SenderConfig::default(),
    )
    .unwrap();
    for _ in 0..3 {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // 传输拿不走的帧在写界限上丢掉（最新一帧优先），写单元继续往下走，
    // 队列不再倒灌——所以这里的判定数是 write_bound_drops，不再是
    // dropped_unsent（三帧的规模下挤没挤掉旧帧是竞速，不是机制）。有界
    // 地等条件本身：等满 5 秒还没丢就带着计数失败——丢帧逻辑坏了这条
    // 测试照样红，只是不看墙钟脸色。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let dropped = sender.snapshot.borrow().write_bound_drops;
        if dropped >= 1 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "write_bound_drops stayed {dropped} within 5s"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // 写任务的两段等待都有界，不再停在流控上；这里只 stop、不 join，
    // 保持测试只关心丢帧计数。
    sender.stop();
}

/// 关键帧的写界限更长（KEYFRAME_STREAM_WRITE_BOUND = 1 s，对齐接收端
/// `keyframe_deadline` 的"关键帧绝不因为大而被弃"）。没人读流，载荷大于
/// 每流窗口（1,250,000 B），每次写都会停住直到它的界限到点——界限的
/// 差别就直接体现在丢帧时刻上：seq 0 恒为关键帧，它的丢必须等过 P 帧
/// 界限（300 ms 之下绝不丢），而 seq 1 的 P 帧仍在短界限上丢。
#[tokio::test]
async fn the_keyframe_write_gets_the_longer_bound() {
    let (remote, _session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote,
        capture,
        FakeEncoder {
            delay: Duration::ZERO,
            frame_bytes: 2 * 1024 * 1024,
        },
        // 间隔拉满：除了恒为关键帧的 seq 0，序列里没有别的关键帧。
        SenderConfig {
            keyframe_interval: u64::MAX,
            ..SenderConfig::default()
        },
    )
    .unwrap();

    // seq 0（关键帧）：丢帧必须发生在关键帧界限上。忙机器上丢帧事件到
    // 快照可见之间隔着 100ms 的报告节奏加调度迟到，限时和上界都按界限
    // 的数倍放宽；真卡死的写在限时上先红。
    let key_started = std::time::Instant::now();
    control.push_frame();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        if sender.snapshot.borrow().write_bound_drops >= 1 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the keyframe's write did not resolve within 6s"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let key_elapsed = key_started.elapsed();
    assert!(
        key_elapsed > Duration::from_millis(300),
        "the keyframe dropped after {key_elapsed:?} — that is the P-frame bound; \
         a keyframe must wait for the keyframe bound (1 s)"
    );
    assert!(
        key_elapsed < Duration::from_millis(4500),
        "the keyframe dropped after {key_elapsed:?} — past its own bound"
    );

    // seq 1（P 帧）：仍在短界限上丢。两个 elapsed 带着同一份调度迟到
    // （common-mode），差值钉住界限之差：P 帧的丢必须比关键帧的丢早出
    // 300ms 以上——若 P 帧也拿了关键帧界限（回归），两者几乎同时落，
    // 这条就红。固定的 600ms 上界在忙机器上量到的是迟到而不是界限，
    // 故以差值断言替代。
    let p_started = std::time::Instant::now();
    control.push_frame();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        if sender.snapshot.borrow().write_bound_drops >= 2 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the P frame's write did not resolve within 6s"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let p_elapsed = p_started.elapsed();
    assert!(
        p_elapsed + Duration::from_millis(300) < key_elapsed,
        "the P frame dropped after {p_elapsed:?}, the keyframe after \
         {key_elapsed:?} — the bounds must differ (100 ms vs 1 s)"
    );

    sender.stop();
    let joined = tokio::time::timeout(Duration::from_secs(8), sender.join())
        .await
        .expect("stop+join land within their bound");
    joined.expect("the writer did not give up");
}

/// 接收端的 STOP 是它自己的主动丢帧（帧截止/弃读/跳帧，code 0），不能算
/// 写单元的连续失败：这里把超过 MAX_CONSECUTIVE_FAILURES（30）的帧逐条
/// 弃掉——每条流一出现就 abandon——写单元的 join 必须还是 Ok，且每一帧
/// 都记在某一个"主动丢帧"计数里，没有一个走到 30 连败给停。
#[tokio::test]
async fn stopped_frames_never_give_the_writer_up() {
    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote,
        capture,
        FakeEncoder {
            delay: Duration::ZERO,
            // 大于每流窗口：写停在窗口上，STOP 随后到——这条链路上写以
            // 界限或 Stopped 收场，两种都算主动丢帧。
            frame_bytes: 2 * 1024 * 1024,
        },
        SenderConfig::default(),
    )
    .unwrap();

    // 有界地逐条弃流：流一出现就 abandon()（STOP(0)）。每次等待 1 s，
    // 流源干了（推送停了、积压写完）就收手。
    let abandoner = tokio::spawn({
        let session = Arc::clone(&session);
        async move {
            let mut abandoned = 0u32;
            loop {
                let next =
                    tokio::time::timeout(Duration::from_secs(1), session.next_frame_stream())
                        .await
                        .ok();
                match next {
                    Some(Ok(Some(stream))) => {
                        stream.abandon();
                        abandoned += 1;
                    }
                    _ => break,
                }
                if abandoned >= 60 {
                    break;
                }
            }
            abandoned
        }
    });

    // 60 帧、每 120 ms 一帧：慢于写的界限周期，槽不积压，每一帧都成为
    // 一次写。60 > 2 × 30：就算头一帧恒为关键帧、按关键帧界限走，后面
    // 的 P 帧也远超 30 连败的红线。
    for _ in 0..60 {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(120)).await;
    }
    let abandoned = abandoner.await.expect("the abandoner did not panic");
    assert!(abandoned >= 30, "only {abandoned} frames were abandoned");

    // 句柄随 join 一起 move：计数从克隆出来的 watch 接收端读终值。
    let snapshot = sender.snapshot.clone();
    sender.stop();
    let joined = tokio::time::timeout(Duration::from_secs(10), sender.join())
        .await
        .expect("stop+join land within their bound");
    joined.expect("30+ deliberately dropped frames must not give the writer up");

    // 每一帧都记在某个主动丢帧计数里（STOP 浮出的记 stopped_writes，界限
    // 到点的记 write_bound_drops），没有一个算成传输失败。
    let snap = snapshot.borrow().clone();
    assert!(
        snap.stopped_writes + snap.write_bound_drops >= 30,
        "every STOPped frame is a counted deliberate drop: stopped {}, bound {}",
        snap.stopped_writes,
        snap.write_bound_drops
    );
}

#[tokio::test]
async fn declined_refresh_retries_on_the_next_capture_and_counts_only_real_keys() {
    struct DeclineSecondKey(usize);
    impl Encoder for DeclineSecondKey {
        fn encode(
            &mut self,
            frame: CapturedFrame,
            force: bool,
        ) -> Result<EncodedBytes, PlatformError> {
            self.0 += usize::from(force);
            encoder().encode(frame, force && self.0 != 2)
        }
    }

    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote,
        capture,
        DeclineSecondKey(0),
        SenderConfig {
            keyframe_interval: 0,
            ..SenderConfig::default()
        },
    )
    .unwrap();
    let mut stats = sender.snapshot.clone();
    let mut frames = Vec::new();
    let mut marker = 0;
    push_read_one(&control, &session, &mut frames, &mut marker).await;
    session
        .send_control(ControlMessage::KeyframeRequest { after_seq: 0 })
        .await
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(2),
        stats.wait_for(|s| s.keyframe_requests == 1),
    )
    .await
    .unwrap()
    .unwrap();
    for _ in 0..3 {
        push_read_one(&control, &session, &mut frames, &mut marker).await;
    }
    sender.stop();
    sender.join().await.unwrap();
    let keys: Vec<_> = frames.iter().map(|(_, f)| f & FLAG_KEYFRAME != 0).collect();
    assert_eq!(keys, [true, false, true, false]);
    assert_eq!(stats.borrow().keyframes, 2);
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
    // stats 任务每 100ms 一拍：忙机器上第一拍会迟到，限时给拍点的数倍，
    // 消息驱动的循环原样不动
    let stats = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match rx.recv().await {
                Ok(ControlMessage::SenderStats(stats)) => break stats,
                Ok(_) => continue,
                Err(e) => panic!("control broadcast failed: {e}"),
            }
        }
    })
    .await
    .expect("no SenderStats within 5s");
    assert_eq!(stats.target_bitrate_kbps, 8000);
    sender.stop();
    sender.join().await.unwrap();
}

/// 读取 `window` 时间内到达的帧的 marker：deadline 到点或连接结束就收手，
/// 到点绝不 panic。假编码器把采集侧的 marker 写进负载，所以这里跟着的是
/// "采集到的帧"（上限扣帧、最新帧胜出都在 marker 序列里可见），而不是
/// 假设每一帧采集都会被编码一次。
async fn read_markers(
    session: &yq_core::transport::controller::ControllerSession,
    window: Duration,
) -> Vec<u64> {
    let deadline = tokio::time::Instant::now() + window;
    let mut markers = Vec::new();
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout_at(deadline, session.next_frame_stream()).await {
            Ok(Ok(Some(stream))) => {
                let (_header, data) = read_frame(stream).await;
                markers.push(marker_of(&data));
            }
            // 连接结束或 deadline 到点：读到多少算多少
            _ => break,
        }
    }
    markers
}

/// 上限 30 扣住约 120 fps 的源：2 秒里发出 55..=70 帧。带的宽裕量是实测
/// 出来的：tokio 的 sleep(8ms) 在本机实际 8-25ms 才返回（源节奏本身有
/// 抖动），FakeCapture 的 condvar 等待有约 1ms 的粒度，调试构建里管线的
/// 调度延迟（几十 ms）再把首尾的格子抹开一点。
#[tokio::test]
async fn a_cap_of_30_holds_back_a_120_fps_source_to_about_30() {
    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote,
        capture,
        encoder(),
        SenderConfig {
            max_fps: 30,
            ..SenderConfig::default()
        },
    )
    .unwrap();
    // 以 ~8ms 的节奏推 2 秒：窗口用 deadline 控制，不数帧数——tokio 的
    // 定时器有迟到，数固定帧数会把 2 秒拉长，上限的读数就跟着变。
    let start = tokio::time::Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(8)).await;
    }
    let markers = read_markers(&session, Duration::from_secs(1)).await;
    sender.stop();
    sender.join().await.unwrap();
    println!("2s at a 30 fps cap: {} frames sent", markers.len());
    assert!(
        (55..=70).contains(&markers.len()),
        "2s at a 30 fps cap sent {} frames: {markers:?}",
        markers.len()
    );
    for pair in markers.windows(2) {
        assert!(pair[1] > pair[0], "markers must increase: {markers:?}");
    }
}

/// 扣帧时交出去的是最新的那一帧（marker 序列严格递增、发出去的少于推的），
/// 而且源停下来之后，扣在手里的最后一帧也会交出去——绝不扣住不放。
#[tokio::test]
async fn the_newest_frame_is_the_one_delivered() {
    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote,
        capture,
        encoder(),
        SenderConfig {
            max_fps: 30,
            ..SenderConfig::default()
        },
    )
    .unwrap();
    let mut pushed = 0u64;
    // 一段上限之下的慢流（正常交帧），随后一小串不睡等的快帧把扣着的帧
    // 一路顶到最新
    let start = tokio::time::Instant::now();
    while start.elapsed() < Duration::from_millis(800) {
        control.push_frame();
        pushed += 1;
        tokio::time::sleep(Duration::from_millis(8)).await;
    }
    for _ in 0..5 {
        control.push_frame();
        pushed += 1;
    }
    // 源停了：扣着的帧到点（至多一个间隔 + POLL）后必须交出去
    let markers = read_markers(&session, Duration::from_secs(2)).await;
    sender.stop();
    sender.join().await.unwrap();
    assert!(
        markers.len() < pushed as usize,
        "a 30 fps cap must hold frames back: {} of {pushed} pushed arrived",
        markers.len()
    );
    println!(
        "newest-wins: {} of {pushed} pushed frames arrived",
        markers.len()
    );
    for pair in markers.windows(2) {
        assert!(
            pair[1] > pair[0],
            "markers must increase (newest wins): {markers:?}"
        );
    }
    assert_eq!(
        markers.last().copied(),
        Some(pushed),
        "the last captured frame must be the one delivered after the source stops"
    );
}

/// 跑动中改上限：60 → 30 之后，发出速率在一秒内减半。两段用 marker 的值
/// 分段（第一段推的 marker 都小于第二段的），避开 tokio 定时器的迟到给
/// "到达时刻"带来的模糊。
#[tokio::test]
async fn the_cap_can_change_while_running() {
    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote,
        capture,
        encoder(),
        SenderConfig {
            max_fps: 60,
            ..SenderConfig::default()
        },
    )
    .unwrap();
    let mut pushed = 0u64;
    let start = tokio::time::Instant::now();
    while start.elapsed() < Duration::from_secs(1) {
        control.push_frame();
        pushed += 1;
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let first_phase = pushed;
    sender.set_fps_cap(30);
    let start = tokio::time::Instant::now();
    while start.elapsed() < Duration::from_secs(1) {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    // 收割窗 1.5 秒：把两段各自欠着的交帧都收进来（段界按 marker 值切，
    // 迟到的交帧仍算回它被采集的那一段）
    let markers = read_markers(&session, Duration::from_millis(1500)).await;
    sender.stop();
    sender.join().await.unwrap();
    assert!(
        first_phase >= 55,
        "the source must roughly outrun the 60 fps cap: only {first_phase} frames pushed in 1s"
    );
    for pair in markers.windows(2) {
        assert!(pair[1] > pair[0], "markers must increase: {markers:?}");
    }
    let split = markers.partition_point(|m| *m <= first_phase);
    let first = split;
    let second = markers.len() - split;
    println!(
        "cap 60 then 30: first second {first} frames, second {second} frames (source pushed {first_phase} in the first second)"
    );
    assert!(
        (50..=70).contains(&first),
        "the first second at a 60 fps cap sent {first} frames: {markers:?}"
    );
    assert!(
        (22..=40).contains(&second),
        "the second after set_fps_cap(30) sent {second} frames: {markers:?}"
    );
    assert!(
        second < first,
        "halving the cap must halve the rate: first {first}, second {second}"
    );
}

#[tokio::test]
async fn adapt_v2_respects_max_fps_ceiling_after_receiver_reports() {
    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote,
        capture,
        encoder(),
        SenderConfig {
            bitrate_kbps: 8000,
            max_fps: 20,
            adapt: yq_core::media::send::AdaptMode::V2,
            ..SenderConfig::default()
        },
    )
    .unwrap();

    // Feed a clean ReceiverReport so adapt_task runs (V2 tier 0 requests 30 fps;
    // max_fps = 20 must remain the hard ceiling).
    session
        .send_control(yq_core::protocol::ControlMessage::ReceiverReport(
            yq_core::protocol::ReceiverReport {
                received: 60,
                decoded: 60,
                dropped_stale: 0,
                late: 0,
                last_decoded_seq: 59,
            },
        ))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;

    // Push frames at ~60+ Hz for 1 second; max_fps = 20 must cap delivered frames around 20.
    let start = tokio::time::Instant::now();
    while start.elapsed() < Duration::from_secs(1) {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let markers = read_markers(&session, Duration::from_millis(600)).await;
    sender.stop();
    sender.join().await.unwrap();
    assert!(
        (16..=24).contains(&markers.len()),
        "AdaptMode::V2 with max_fps=20 must cap source around 20 frames in 1s (below V2's 30 fps), got {}",
        markers.len()
    );
}
