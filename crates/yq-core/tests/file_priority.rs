//! 限速链路上的流优先级（设计 7.3 的“流优先级”一条）：视频与一个文件挤
//! 同一条 4 Mbps 的进程内限速链路。传输走 pull 方向——被控端作发送端——
//! 使视频帧与文件块同属同一个发送端的调度器：`set_priority` 只仲裁本端
//! 发送队列，push 方向量到的是两端 CC 公平而不是优先级。文件流
//! `priority::LOW`（-1），视频帧默认档（0）：noq 的调度器按优先级组严格
//! 排序（高组先发、组内轮转），文件只该拿到视频剩下的带宽。
//!
//! 同一次测试跑两段：先 10 s 只开视频管线量基线 fps，再发起 2 MiB 的
//! pull 量传输中的 fps。门槛是比值，不写死绝对数：fps_with ≥ 0.9 ×
//! fps_without（release 档，`--release` 下判）；debug 构建的 CPU 慢，
//! 地板放宽到 0.5 ×（`cfg!(debug_assertions)` 选档）。另两个断言不分档：
//! 传输必须完成（120 s 上界）；传输期间相邻两次上屏的间隔没有超过 5 s
//! 的空洞（视频从未停摆）。整个测量由 150 s 的外层上界包住。
//!
//! 若 release 档过不了：停下报告数字——不自动加暂停（看门狗是 notes
//! 决定 11 的备用方案，等控制者立项），不放宽门槛。
//!
//! 量到的进程内数字（notes 引用）：CONTROL 授权的对上，release 档
//! fps_without 62.0、fps_with 59.4、比值 0.958，传输 9.6 s，传输期间最长
//! 上屏间隔 212 ms；debug 档 fps_without 61.9、fps_with 61.0、比值 0.986，
//! 传输 9.7 s，最长间隔 151 ms——视频的节拍与不传文件时几乎一样。
//! 主张的范围：不饿死。这个需求水平上（视频 ~2.08 Mbps、文件想要剩余的
//! ~1.9 Mbps）分不开严格优先级与 CC 公平——公平分也会给视频 ~2.0 Mbps
//! （比值 ~0.96，仍过 0.9 门槛）；数字里唯一的优先级信号（文件实际
//! ~1.75 Mbps < 公平份 ~2.0）没有被断言。notes 引用时按“不饿死”主张，
//! 不按带宽分配主张。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tempfile::tempdir;
use tokio::sync::mpsc;
use yq_core::clock::monotonic_ns;
use yq_core::file::{Direction, FileEngine, FileEngineConfig, FileEvent, TransferState};
use yq_core::media::recv::{FrameTrace, ReceiverConfig, run_receiver};
use yq_core::media::send::{SenderConfig, run_sender};
use yq_core::protocol::{ControlMessage, FEATURE_FILE_TRANSFER, permission};
use yq_core::testutil::{
    FakeCapture, FakeCaptureControl, FakeDecoder, FakeEncoder, FakePresenter,
    connected_pair_on_with_grant,
};
use yq_core::transport::CongestionControl;
use yq_core::transport::Incoming;
use yq_core::transport::controlled::ControlledSession;
use yq_core::transport::controller::ControllerSession;
use yq_core::transport::impair::{ImpairNetwork, Profile};

/// 一帧的假编码字节数：16 ms 槽位的 62.5 fps 节拍下视频需求约
/// 4167 × 62.5 × 8 ≈ 2.08 Mbps，占 4 Mbps 链路的一半。
const FRAME_BYTES: usize = 4167;

/// 传输的文件大小：链路剩下的 ~2 Mbps 上要爬 ~9 s，门槛窗口足够长。
const FILE_BYTES: usize = 2 * 1024 * 1024;

/// 第一段的长度：只开视频管线，量基线 fps。
const VIDEO_ONLY: Duration = Duration::from_secs(10);

/// 每段窗口掐头的预热：管线起步的第一秒（首帧同步、CC 慢启动）不计入
/// fps——两段同扣，门槛仍是同一条尺子量出来的比值。
const WARMUP_NS: u64 = 1_000_000_000;

/// 传输必须完成的上界（不分档的断言之一）。
const TRANSFER_BOUND: Duration = Duration::from_secs(120);

/// 传输期间相邻两次上屏的最大空洞（不分档的断言之二）。
const GAP_BOUND_NS: u64 = 5_000_000_000;

/// 包住全程的外层上界。
const OUTER_BOUND: Duration = Duration::from_secs(150);

/// 传输结束后让在途帧上屏的收尾窗口。
const SETTLE: Duration = Duration::from_millis(500);

/// 一条跑在损伤链路上的特性对，授权 CONTROL：`connected_pair_on_with_grant`
/// 连一对会话，主控端以 CONTROL 请求、被控端照单全收（granted == 请求值）。
/// 两个引擎配置里的 `granted_control: true` 因此是会话真实授予的镜像
/// （产品从 `granted == permission::CONTROL` 推导同一个值），而不是给
/// VIEW 会话强行开门。生效的闸有两道：引擎构造的结构性授予闸（R-2B-4）
/// 与对端宣告的特性位（pull 的 `answer_pull` 与主控端收流的
/// `next_file_stream` 都查对端宣告）。双方手工宣告
/// `FEATURE_FILE_TRANSFER`（模式同 Task 4 的 `feature_pair`），轮询到两端
/// `peer_features` 都记账为止——Features 由会话的读取任务记账、不进广播。
async fn feature_pair_on(
    profile: Profile,
) -> (
    Arc<ControlledSession>,
    Arc<ControllerSession>,
    Arc<ImpairNetwork>,
) {
    let (controlled, controller, network) =
        connected_pair_on_with_grant(profile, CongestionControl::default(), permission::CONTROL)
            .await;
    ControlledSession::send_control(
        &controlled,
        ControlMessage::Features {
            flags: FEATURE_FILE_TRANSFER,
        },
    )
    .await
    .unwrap();
    ControllerSession::send_control(
        &controller,
        ControlMessage::Features {
            flags: FEATURE_FILE_TRANSFER,
        },
    )
    .await
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let both = controlled.peer_features().has(FEATURE_FILE_TRANSFER)
            && controller.peer_features().has(FEATURE_FILE_TRANSFER);
        if both {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the feature announcements never showed up on both ends"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    (controlled, controller, network)
}

/// 一侧引擎装配的返回：引擎、事件流与两个泵任务的句柄。
type Attached = (
    Arc<FileEngine>,
    mpsc::Receiver<FileEvent>,
    Vec<tokio::task::JoinHandle<()>>,
);

/// 主控端一侧的引擎装配（模式同 `tests/file_engine.rs`，不记途经消息）：
/// 控制订阅泵 → `on_control`，`next_file_stream` 泵 → `on_stream`。
fn attach_controller(session: &Arc<ControllerSession>, receive_dir: PathBuf) -> Attached {
    let peer = session.peer_features();
    let (events_tx, events_rx) = mpsc::channel(64);
    let cfg = FileEngineConfig {
        receive_dir: receive_dir.clone(),
        browse_root: receive_dir,
        granted_control: true,
    };
    let engine = FileEngine::new(Arc::new(Arc::clone(session)), peer, cfg, events_tx)
        .expect("引擎在 CONTROL 授予下必须启动");
    let mut pumps = Vec::new();
    // 控制泵：订阅到的每条消息喂引擎。
    let mut sub = session.subscribe_control();
    let pump_engine = Arc::clone(&engine);
    pumps.push(tokio::spawn(async move {
        loop {
            match sub.recv().await {
                Ok(msg) => pump_engine.on_control(&msg),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    }));
    // 流泵：钩子交来的每条 File 流喂引擎。
    let stream_session = Arc::clone(session);
    let stream_engine = Arc::clone(&engine);
    pumps.push(tokio::spawn(async move {
        while let Ok(Some(recv)) =
            tokio::time::timeout(Duration::from_secs(30), stream_session.next_file_stream()).await
        {
            stream_engine.on_stream(recv);
        }
    }));
    (engine, events_rx, pumps)
}

/// 被控端一侧的引擎装配：控制订阅泵 → `on_control`，`next_incoming` 的
/// `Incoming::File` 臂 → `on_stream`。pull 方向里它不发流入站，泵照挂
/// （形状与产品接线一致，代价是一个轮询任务）。
fn attach_controlled(session: &Arc<ControlledSession>, receive_dir: PathBuf) -> Attached {
    let peer = session.peer_features();
    let (events_tx, events_rx) = mpsc::channel(64);
    let cfg = FileEngineConfig {
        receive_dir: receive_dir.clone(),
        browse_root: receive_dir,
        granted_control: true,
    };
    let engine = FileEngine::new(Arc::new(Arc::clone(session)), peer, cfg, events_tx)
        .expect("引擎在 CONTROL 授予下必须启动");
    let mut pumps = Vec::new();
    // 控制泵：订阅到的每条消息喂引擎。
    let mut sub = session.subscribe_control();
    let pump_engine = Arc::clone(&engine);
    pumps.push(tokio::spawn(async move {
        loop {
            match sub.recv().await {
                Ok(msg) => pump_engine.on_control(&msg),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    }));
    // 流泵：被控端按 `next_incoming` 分派，File 流喂引擎。
    let stream_session = Arc::clone(session);
    let stream_engine = Arc::clone(&engine);
    pumps.push(tokio::spawn(async move {
        loop {
            match tokio::time::timeout(Duration::from_secs(30), stream_session.next_incoming())
                .await
            {
                Ok(Ok(Some(Incoming::File(recv)))) => stream_engine.on_stream(recv),
                Ok(Ok(Some(_))) => continue,
                Ok(Ok(None)) | Ok(Err(_)) | Err(_) => break,
            }
        }
    }));
    (engine, events_rx, pumps)
}

/// 以绝对 16 ms 槽位连发帧（`impaired_stream` 的同款节拍：普通 sleep 每帧
/// 晚一个系统滴答，对齐绝对槽位后平均 62.5 fps），推到任务被中止为止。
async fn push_frames_on_absolute_slots(control: FakeCaptureControl, start: tokio::time::Instant) {
    let mut i: u32 = 0;
    loop {
        control.push_frame();
        i += 1;
        tokio::time::sleep_until(start + Duration::from_millis(16) * i).await;
    }
}

/// 一段窗口里的每秒上屏数：窗口内 traces 的条数 ÷ 窗口秒数。
fn fps_in_window(traces: &[FrameTrace], from_ns: u64, to_ns: u64) -> f64 {
    if to_ns <= from_ns {
        return 0.0;
    }
    let count = traces
        .iter()
        .filter(|t| t.submitted_ns >= from_ns && t.submitted_ns < to_ns)
        .count();
    count as f64 / ((to_ns - from_ns) as f64 / 1e9)
}

/// 一段窗口里相邻两次上屏的最长间隔（ns）；窗口里不足两次上屏时回 `None`。
fn longest_gap_in_window(traces: &[FrameTrace], from_ns: u64, to_ns: u64) -> Option<u64> {
    let mut times: Vec<u64> = traces
        .iter()
        .map(|t| t.submitted_ns)
        .filter(|ns| *ns >= from_ns && *ns < to_ns)
        .collect();
    times.sort_unstable();
    times.windows(2).map(|pair| pair[1] - pair[0]).max()
}

/// 主断言：视频 + 文件挤同一条 4 Mbps 限速链路。第一段 10 s 只开视频管线
/// 量基线 fps；第二段发起 2 MiB 的 pull（被控端发），视频照常推帧，量
/// 传输中的 fps 与最长上屏空洞。门槛是比值（release 0.9×，debug 0.5×）；
/// 传输完成（120 s 上界）与“空洞不过 5 s”不分档。数字打印进输出，作为
/// notes 引用的进程内数字。
#[tokio::test]
async fn video_keeps_its_cadence_while_a_file_crawls() {
    let whole = tokio::time::timeout(OUTER_BOUND, async {
        // 特性对与两侧引擎：主控端收文件（pull 的接收端），被控端供文件。
        let (controlled, controller, _network) = feature_pair_on(Profile::capped(4, 9)).await;
        let src_dir = tempdir().unwrap();
        let recv_dir = tempdir().unwrap();
        let scratch = tempdir().unwrap();
        let src_path = src_dir.path().join("crawl.bin");
        let src: Vec<u8> = (0..FILE_BYTES).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src_path, &src).unwrap();

        let (c_engine, _c_events, _c_pumps) =
            attach_controller(&controller, recv_dir.path().to_path_buf());
        let (_r_engine, _r_events, _r_pumps) =
            attach_controlled(&controlled, scratch.path().to_path_buf());

        // 视频管线：发送端在被控端（pull 的文件也由被控端发——同一个
        // 调度器），接收端在主控端。
        let mut presenter = FakePresenter::default();
        presenter.render_delay = Duration::ZERO;
        let receiver = run_receiver(
            Arc::clone(&controller),
            FakeDecoder {
                delay: Duration::ZERO,
            },
            presenter,
            ReceiverConfig::default(),
        )
        .unwrap();
        let (capture, control) = FakeCapture::new(1920, 1080);
        let sender = run_sender(
            Arc::clone(&controlled),
            capture,
            FakeEncoder {
                delay: Duration::ZERO,
                frame_bytes: FRAME_BYTES,
            },
            SenderConfig::default(),
        )
        .unwrap();

        // 推帧任务：从管线起步一直推到测量收尾。
        let push_start = tokio::time::Instant::now();
        let pusher = tokio::spawn(push_frames_on_absolute_slots(control, push_start));
        let t0_ns = monotonic_ns();

        // 第一段：只开视频管线。
        tokio::time::sleep(VIDEO_ONLY).await;
        let t_pull_ns = monotonic_ns();

        // 第二段：pull 方向的传输。被控端 answer_pull 哈希后发 offer，主控
        // 端的引擎接下（本次唯一的传输），四条 LOW 流开始爬。发起与完成
        // 共用同一个上界：从发起那一刻（t_pull_ns）起算的 120 s，不让
        // “发起之后才算”把完成时钟偷偷后移。
        let done = tokio::time::timeout(
            TRANSFER_BOUND.saturating_sub(Duration::from_nanos(
                monotonic_ns().saturating_sub(t_pull_ns),
            )),
            async {
                c_engine
                    .pull(src_path.to_string_lossy().into_owned())
                    .await
                    .expect("pull 发起被拒");
                loop {
                    if let Some(view) = c_engine
                        .snapshot()
                        .into_iter()
                        .find(|v| v.state == TransferState::Done)
                    {
                        break view;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            },
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "传输没有在自发起起算的 {TRANSFER_BOUND:?} 内完成：{:?}",
                c_engine.snapshot()
            )
        });
        let t_done_ns = monotonic_ns();

        // 收尾：让在途帧上屏，停推帧，取 traces。
        tokio::time::sleep(SETTLE).await;
        pusher.abort();
        let t_end_ns = monotonic_ns();
        let traces = receiver.drain_traces();

        // “传输完成”的实体证据：完成记录方向、大小都对，接收目录里的
        // 文件逐字节等于源文件。
        assert_eq!(done.dir, Direction::Recv, "完成记录的方向: {done:?}");
        assert_eq!(done.size, FILE_BYTES as u64, "完成记录的大小: {done:?}");
        assert_eq!(done.error, None, "完成记录带错误: {done:?}");
        let got =
            std::fs::read(recv_dir.path().join("crawl.bin")).expect("完成后的文件应在接收目录里");
        assert_eq!(got, src, "落盘文件与源文件不一致");

        // 数字：两段的 fps（掐头 1 s 预热）、比值、传输期间的最长上屏空洞。
        // fps_with 量到传输结束（t_done_ns）为止——0.5 s 的收尾冲刷是
        // 传输之后的时间，不进“传输中”的窗口；空洞窗口含收尾（多看的
        // 帧只会更保守）。
        let fps_without = fps_in_window(&traces, t0_ns + WARMUP_NS, t_pull_ns);
        let fps_with = fps_in_window(&traces, t_pull_ns + WARMUP_NS, t_done_ns);
        let longest = longest_gap_in_window(&traces, t_pull_ns + WARMUP_NS, t_end_ns);
        let transfer_secs = t_done_ns.saturating_sub(t_pull_ns) as f64 / 1e9;
        let floor = if cfg!(debug_assertions) { 0.5 } else { 0.9 };
        let ratio = if fps_without > 0.0 {
            fps_with / fps_without
        } else {
            0.0
        };
        println!(
            "file_priority: fps_without {fps_without:.1}, fps_with {fps_with:.1}, \
             ratio {ratio:.3} (floor {floor}), transfer {transfer_secs:.1} s, \
             longest gap {} ms, presented in window B {}",
            longest.map(|g| g / 1_000_000).unwrap_or(0),
            traces
                .iter()
                .filter(|t| t.submitted_ns >= t_pull_ns + WARMUP_NS && t.submitted_ns < t_done_ns)
                .count(),
        );

        // 不分档：基线必须活着。窗口 A 受推帧节拍约束，30 fps 的地板在
        // 满载机器上也安全；没有它，fps_without = 0 会让比值门槛空过
        // （fps_with >= 0.9 × 0 恒真），死掉的管线也能印着 "ratio 0.000"
        // 变绿。
        assert!(
            fps_without >= 30.0,
            "基线只有 {fps_without:.1} fps：视频管线没有活起来，比值门槛将空过"
        );

        // 不分档：传输窗口里必须有相邻的上屏可量，5 s 空洞断言不得静默跳过。
        let longest = longest.expect("传输窗口里不足两次上屏：视频管线在传输期间死了");
        assert!(
            longest < GAP_BOUND_NS,
            "传输期间出现 {} ms 的上屏空洞（上界 {} ms）",
            longest / 1_000_000,
            GAP_BOUND_NS / 1_000_000,
        );

        // 门槛（比值，不写死绝对数）：release 0.9×，debug 0.5×。
        assert!(
            fps_with >= floor * fps_without,
            "传输中的 fps 只有基线的 {ratio:.3}（门槛 {floor}）：\
             fps_without {fps_without:.1}, fps_with {fps_with:.1}",
        );

        // 停管线（有界等待）。
        sender.stop();
        receiver.stop();
        let stopped = tokio::time::timeout(Duration::from_secs(10), async {
            sender.join().await.unwrap();
            receiver.join().await.unwrap();
        })
        .await;
        assert!(stopped.is_ok(), "两条管线没有在 10 s 内停下");
    })
    .await;
    assert!(whole.is_ok(), "整个测量超过 {OUTER_BOUND:?} 上界");
}
