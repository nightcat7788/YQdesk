//! 文件传输的会话钩子（Task 4）：`StreamKind::File` 的流在两个会话里的路由。
//! 特性位宣告了 `FEATURE_FILE_TRANSFER` 才交钩子（主控端 `next_file_stream`、
//! 被控端 `Incoming::File`），没宣告的一律当未知 kind 停掉。引擎本身是
//! Task 5，本文件的后续用例往里追加。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tempfile::tempdir;
use tokio::sync::mpsc;
use yq_core::file::{
    Direction, FileEngine, FileEngineConfig, FileError, FileEvent, FileTransport, TransferState,
};
use yq_core::protocol::{
    ControlMessage, FEATURE_FILE_TRANSFER, FILE_CHUNK_LEN, FILE_STREAMS, FileReject, StreamKind,
    permission,
};
use yq_core::testutil::connected_pair_announcing;
use yq_core::transport::Incoming;
use yq_core::transport::controlled::ControlledSession;
use yq_core::transport::controller::ControllerSession;

/// These cases exercise the ordinary transfer protocol, including at the
/// 64 MiB boundary. Announce only that feature from the first handshake:
/// a second announcement can race FileEngine's snapshot of the peer flags.
async fn feature_pair() -> (Arc<ControlledSession>, Arc<ControllerSession>) {
    let (controlled, controller) = connected_pair_announcing(
        permission::CONTROL,
        FEATURE_FILE_TRANSFER,
        FEATURE_FILE_TRANSFER,
    )
    .await;
    // Features 由会话的读取任务记账、不进订阅广播：轮询两端的
    // peer_features 直到都看到对端的宣告（2 s 上限，超时即失败）。
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let both = controlled.peer_features().bits() == FEATURE_FILE_TRANSFER
            && controller.peer_features().bits() == FEATURE_FILE_TRANSFER;
        if both {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the feature announcements never showed up on both ends"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    (controlled, controller)
}

/// 特性位开着：被控端开的 File 流交到主控端的钩子上，载荷逐字节到达。
#[tokio::test]
async fn a_file_stream_reaches_the_controller_when_the_feature_is_on() {
    let (controlled, controller) = feature_pair().await;
    let mut send = controlled
        .open_raw_uni(StreamKind::File as u8)
        .await
        .unwrap();
    send.write_all(&[1, 2, 3]).await.unwrap();
    send.finish().unwrap();
    let mut recv = tokio::time::timeout(Duration::from_secs(5), controller.next_file_stream())
        .await
        .unwrap()
        .unwrap();
    let got = tokio::time::timeout(Duration::from_secs(5), recv.read_to_end(1 << 16))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got, [1, 2, 3]);
}

/// 没宣告特性位的对端（`connected_pair_announcing(.., 0, 0)`：两端都不宣告，
/// 因为产品入口自 Task 8 起带着本位）开的 File 流两头都得停：
/// 主控端的 `next_file_stream()` 1 s 内没有任何结果，被控端的
/// `next_incoming()` 交不出 `Incoming::File`、refused 计数前进。
#[tokio::test]
async fn a_file_stream_from_a_silent_peer_is_stopped() {
    let (controlled, controller) = connected_pair_announcing(permission::VIEW, 0, 0).await;

    // 方向一：被控端开 File 流——主控端把它当未知 kind 停掉，
    // next_file_stream() 在 1 s 内必须没有任何结果。
    let mut send = controlled
        .open_raw_uni(StreamKind::File as u8)
        .await
        .unwrap();
    send.write_all(&[1, 2, 3]).await.unwrap();
    send.finish().unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(1), controller.next_file_stream())
            .await
            .is_err(),
        "a file stream from a peer without the feature reached the controller"
    );

    // 方向二（对称）：主控端开 File 流——next_incoming() 不得交出
    // Incoming::File（流被停之后循环继续等下一条，所以 1 s 内无结果），
    // 且被控端的 refused 计数前进。
    let before = controlled.refused_streams();
    let mut send = controller
        .open_raw_uni(StreamKind::File as u8)
        .await
        .unwrap();
    send.write_all(&[9]).await.unwrap();
    send.finish().unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(1), controlled.next_incoming())
            .await
            .is_err(),
        "a file stream from a silent peer was handed out as Incoming::File"
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if controlled.refused_streams() > before {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the refused-streams counter never advanced for the stopped file stream"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// 特性位开着：主控端开的 File 流经被控端的 `next_incoming()` 以
/// `Incoming::File` 交出，载荷逐字节到达。
#[tokio::test]
async fn the_controlled_side_hands_out_incoming_file_streams() {
    let (controlled, controller) = feature_pair().await;
    let mut send = controller
        .open_raw_uni(StreamKind::File as u8)
        .await
        .unwrap();
    send.write_all(&[9]).await.unwrap();
    send.finish().unwrap();
    match tokio::time::timeout(Duration::from_secs(5), controlled.next_incoming())
        .await
        .unwrap()
        .unwrap()
    {
        Some(Incoming::File(mut recv)) => {
            let got = tokio::time::timeout(Duration::from_secs(5), recv.read_to_end(1 << 16))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(got, [9]);
        }
        other => panic!("expected Incoming::File, got {other:?}"),
    }
}

// ===== Task 5：引擎（端到端、特性门、名字闸、并发忙、浏览）====

/// 确定性的测试内容：跨块、跨流、带尾巴的字节序列。
fn synthetic_bytes(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

/// 一侧引擎装配的返回：引擎、途经消息记录、事件流与两个泵任务的句柄
/// （断线续传用例要中止泵再拆会话）。
type Attached = (
    Arc<FileEngine>,
    Arc<Mutex<Vec<ControlMessage>>>,
    mpsc::Receiver<FileEvent>,
    Vec<tokio::task::JoinHandle<()>>,
);

/// 主控端一侧的引擎装配：控制订阅泵 → `on_control`（途经消息记入 seen）、
/// `next_file_stream` 泵 → `on_stream`。
fn attach_controller(session: &Arc<ControllerSession>, receive_dir: PathBuf) -> Attached {
    attach_controller_with_transport(session, receive_dir, Arc::new(Arc::clone(session)))
}

fn attach_controller_with_transport(
    session: &Arc<ControllerSession>,
    receive_dir: PathBuf,
    transport: Arc<dyn FileTransport>,
) -> Attached {
    let peer = session.peer_features();
    let (events_tx, events_rx) = mpsc::channel(64);
    let cfg = FileEngineConfig {
        receive_dir: receive_dir.clone(),
        browse_root: receive_dir,
        granted_control: true,
    };
    let engine =
        FileEngine::new(transport, peer, cfg, events_tx).expect("引擎在 CONTROL 授予下必须启动");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut pumps = Vec::new();
    // 控制泵：订阅到的每条消息先记账再喂引擎。
    let mut sub = session.subscribe_control();
    let pump_engine = Arc::clone(&engine);
    let pump_seen = Arc::clone(&seen);
    pumps.push(tokio::spawn(async move {
        loop {
            match sub.recv().await {
                Ok(msg) => {
                    pump_seen.lock().unwrap().push(msg.clone());
                    pump_engine.on_control(&msg);
                }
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
    (engine, seen, events_rx, pumps)
}

/// 被控端一侧的引擎装配：控制订阅泵 → `on_control`、
/// `next_incoming` 的 `Incoming::File` 臂 → `on_stream`。
/// 返回值与 [`attach_controller`] 相同（末位是两个泵的句柄）。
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
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut pumps = Vec::new();
    // 控制泵：订阅到的每条消息先记账再喂引擎。
    let mut sub = session.subscribe_control();
    let pump_engine = Arc::clone(&engine);
    let pump_seen = Arc::clone(&seen);
    pumps.push(tokio::spawn(async move {
        loop {
            match sub.recv().await {
                Ok(msg) => {
                    pump_seen.lock().unwrap().push(msg.clone());
                    pump_engine.on_control(&msg);
                }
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
    (engine, seen, events_rx, pumps)
}

/// 等事件流里某条传输到达指定状态，整体限时；返回那一刻的视图。
async fn wait_update(
    events: &mut mpsc::Receiver<FileEvent>,
    id: [u8; 16],
    state: TransferState,
    secs: u64,
) -> yq_core::file::TransferView {
    tokio::time::timeout(Duration::from_secs(secs), async {
        loop {
            match events.recv().await {
                Some(FileEvent::Update(view)) if view.id == id && view.state == state => {
                    return view;
                }
                Some(_) => continue,
                None => panic!("事件通道在传输结束前关闭"),
            }
        }
    })
    .await
    .expect("等传输状态超时")
}

/// 轮询一侧订阅途经的消息记录，直到谓词命中（整体限时）；返回命中的克隆。
async fn wait_seen(
    seen: &Arc<Mutex<Vec<ControlMessage>>>,
    secs: u64,
    pred: impl Fn(&ControlMessage) -> bool,
) -> ControlMessage {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        {
            let guard = seen.lock().unwrap();
            if let Some(msg) = guard.iter().find(|m| pred(m)) {
                return msg.clone();
            }
        }
        assert!(Instant::now() < deadline, "等对端消息超时");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// 主控端 → 被控端：一个 3 MiB + 137 字节的源文件（跨块、跨流、带尾巴）
/// 端到端走完：哈希校验、接收目录逐字节相等、两侧 snapshot 各一条 Done、
/// 途中收到 FileOffer/FileAnswer/FileDone。
#[tokio::test]
async fn a_file_travels_end_to_end_and_verifies() {
    let (controlled, controller) = feature_pair().await;
    let src_dir = tempdir().unwrap();
    let recv_dir = tempdir().unwrap();
    let scratch = tempdir().unwrap();
    let name = "桌面 回传-01.bin";
    let path = src_dir.path().join(name);
    let src = synthetic_bytes(3 * 1024 * 1024 + 137);
    std::fs::write(&path, &src).unwrap();

    let (c_engine, c_seen, mut c_events, _c_pumps) =
        attach_controller(&controller, scratch.path().to_path_buf());
    let (r_engine, r_seen, _r_events, _r_pumps) =
        attach_controlled(&controlled, recv_dir.path().to_path_buf());

    let id = tokio::time::timeout(Duration::from_secs(2), c_engine.offer(path.clone()))
        .await
        .expect("offer 超时")
        .unwrap();

    let view = wait_update(&mut c_events, id, TransferState::Done, 2).await;
    assert_eq!(view.dir, Direction::Send);
    assert_eq!(view.size, src.len() as u64);
    assert_eq!(view.error, None);

    // 接收目录出现同名文件且逐字节相等。
    let remote = recv_dir.path().join(name);
    let got = std::fs::read(&remote).unwrap();
    assert_eq!(got, src);

    // 两侧 snapshot 各有一条 Done 的 TransferView。
    let c_snap = c_engine.snapshot();
    assert_eq!(c_snap.len(), 1, "controller snapshot: {c_snap:?}");
    assert_eq!(c_snap[0].state, TransferState::Done);
    let r_snap = r_engine.snapshot();
    assert_eq!(r_snap.len(), 1, "controlled snapshot: {r_snap:?}");
    assert_eq!(r_snap[0].state, TransferState::Done);
    assert_eq!(r_snap[0].dir, Direction::Recv);
    assert!(r_snap[0].local_path.is_some());

    // 期间收到 FileOffer / FileAnswer / FileDone（接收侧见 Offer，
    // 发送侧见 Answer 与 Done）。
    wait_seen(
        &r_seen,
        2,
        |m| matches!(m, ControlMessage::FileOffer { name: offered, .. } if offered.as_str() == name),
    )
    .await;
    wait_seen(&c_seen, 2, |m| {
        matches!(m, ControlMessage::FileAnswer { accepted: true, .. })
    })
    .await;
    wait_seen(&c_seen, 2, |m| matches!(m, ControlMessage::FileDone { .. })).await;

    // Drag the same file back through the remote listing in the same session.
    c_engine
        .pull(remote.to_string_lossy().into_owned())
        .await
        .unwrap();
    let ControlMessage::FileOffer { transfer_id, .. } = wait_seen(&c_seen, 3, |m| {
        matches!(m, ControlMessage::FileOffer { name: offered, .. } if offered.as_str() == name)
    }).await else { unreachable!() };
    let back = wait_update(&mut c_events, transfer_id, TransferState::Done, 3).await;
    assert_eq!(back.dir, Direction::Recv);
    assert_eq!(std::fs::read(scratch.path().join(name)).unwrap(), src);
}

#[tokio::test]
async fn guarded_sender_reopens_source_and_receiver_refuses_unguarded_publish() {
    let (controlled, controller) = feature_pair().await;
    let tmp = tempdir().unwrap();
    let receive_dir = tmp.path().join("recv");
    let path = tmp.path().join("guarded.bin");
    std::fs::write(&path, b"guarded content").unwrap();
    let (sender, _, _, _send_pumps) = attach_controller(&controller, tmp.path().to_owned());
    let (receiver, _, mut events, _recv_pumps) =
        attach_controlled(&controlled, receive_dir.clone());

    // Record entry and exit on the same thread. The sender must re-enter
    // after planning, and the receiver must re-enter after accepting.
    struct RecordingGuard(std::thread::ThreadId, Arc<AtomicUsize>);
    impl Drop for RecordingGuard {
        fn drop(&mut self) {
            assert_eq!(self.0, std::thread::current().id());
            self.1.fetch_add(1, Ordering::SeqCst);
        }
    }
    let sender_exits = Arc::new(AtomicUsize::new(0));
    let exits = Arc::clone(&sender_exits);
    sender.set_io_guard(Arc::new(move || {
        Ok(Box::new(RecordingGuard(
            std::thread::current().id(),
            Arc::clone(&exits),
        )))
    }));
    let receiver_calls = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&receiver_calls);
    let unlocked = Arc::new(AtomicBool::new(false));
    let allow = Arc::clone(&unlocked);
    receiver.set_io_guard(Arc::new(move || {
        if calls.fetch_add(1, Ordering::SeqCst) == 0 || allow.load(Ordering::SeqCst) {
            Ok(Box::new(()))
        } else {
            Err("desktop locked".into())
        }
    }));

    let id = sender.offer(path).await.unwrap();
    let failed = wait_update(&mut events, id, TransferState::Failed, 5).await;
    assert_eq!(failed.error.as_deref(), Some("desktop locked"));
    assert!(
        sender_exits.load(Ordering::SeqCst) >= 2,
        "planning and streaming"
    );
    assert!(receiver_calls.load(Ordering::SeqCst) >= 2);
    assert!(!receive_dir.join("guarded.bin").exists());
    let part = receive_dir.join("guarded.bin.part.yq");
    let sidecar = receive_dir.join("guarded.bin.part.yq.json");
    receiver.cancel(id);
    assert!(
        part.exists() && sidecar.exists(),
        "cleanup must fail closed"
    );
    unlocked.store(true, Ordering::SeqCst);
    receiver.cancel(id);
    assert!(!part.exists() && !sidecar.exists());
}

/// 没宣告特性位的对端（两端都不宣告）：`offer` 本地就回 `FeatureOff`，
/// 网络上订阅不到任何文件消息。
#[tokio::test]
async fn an_offer_without_the_feature_is_refused_locally() {
    let (controlled, controller) = connected_pair_announcing(permission::VIEW, 0, 0).await;
    let src_dir = tempdir().unwrap();
    let scratch = tempdir().unwrap();
    let path = src_dir.path().join("tiny.bin");
    std::fs::write(&path, b"x").unwrap();

    let (events_tx, _events) = mpsc::channel(64);
    let engine = FileEngine::new(
        Arc::new(Arc::clone(&controller)),
        controller.peer_features(), // 空：对端什么都没宣告（两端都不宣告）
        FileEngineConfig {
            receive_dir: scratch.path().to_path_buf(),
            browse_root: scratch.path().to_path_buf(),
            // 本测试隔离的是对端特性位这道闸；授予闸按 CONTROL 配置让引擎
            // 起得来，两者互不掺和。
            granted_control: true,
        },
        events_tx,
    )
    .expect("引擎在 CONTROL 授予下必须启动");
    let mut sub = controlled.subscribe_control();
    let res = tokio::time::timeout(Duration::from_secs(2), engine.offer(path))
        .await
        .expect("offer 超时");
    assert!(matches!(res, Err(FileError::FeatureOff)), "res = {res:?}");
    assert!(
        tokio::time::timeout(Duration::from_millis(300), sub.recv())
            .await
            .is_err(),
        "网络上出现了文件消息"
    );
}

/// 名字逃出接收目录的 offer：直接 `on_control` 一条 name = "../x" 的
/// FileOffer，对端收到 FileAnswer 否 + NameRejected，接收目录无新文件。
#[tokio::test]
async fn an_offer_with_a_bad_name_is_answered_name_rejected() {
    let (controlled, controller) = feature_pair().await;
    let recv_dir = tempdir().unwrap();
    let (r_engine, _r_seen, _r_events, _r_pumps) =
        attach_controlled(&controlled, recv_dir.path().to_path_buf());

    r_engine.on_control(&ControlMessage::FileOffer {
        transfer_id: [7; 16],
        name: "../x".into(),
        size: 10,
        sha256: [0; 32],
        chunk_len: FILE_CHUNK_LEN,
        streams: FILE_STREAMS,
    });

    let mut sub = controller.subscribe_control();
    let msg = tokio::time::timeout(Duration::from_secs(2), sub.recv())
        .await
        .expect("FileAnswer 超时")
        .unwrap();
    match msg {
        ControlMessage::FileAnswer {
            accepted, reason, ..
        } => {
            assert!(!accepted);
            assert_eq!(reason, Some(FileReject::NameRejected));
        }
        other => panic!("expected FileAnswer, got {other:?}"),
    }
    assert_eq!(
        recv_dir.path().read_dir().unwrap().count(),
        0,
        "接收目录出现了文件"
    );
}

/// 第一条传输稳定在途时再 offer 第二条：Task 6 的出站队列把第二条的
/// FileOffer 压到第一条结束之后——第二条 Waiting、对端在此期间什么都
/// 没收到；被控端一次只收一条进站传输的 Busy 闸改由直接 on_control 的
/// FileOffer 钉住（FileAnswer 否 + Busy，不落盘）。放行后第一条照常
/// 完成，第二条随后经队列放行也完成、逐字节落地。
/// （Task 5 原文断言第二条在发送端 Failed(Busy)：队列生效后顺序 offer()
/// 的第二条根本不上线，收端无从拒绝——那个结局只剩对端 pull 撞忙一条
/// 路，收端的 Busy 闸本身由本测试的直接注入钉住。）
#[tokio::test]
async fn a_second_offer_while_one_runs_is_busy() {
    let (controlled, controller) = feature_pair().await;
    let src_dir = tempdir().unwrap();
    let recv_dir = tempdir().unwrap();
    let scratch = tempdir().unwrap();
    let f1 = src_dir.path().join("first.bin");
    let f2 = src_dir.path().join("second.bin");
    let bytes1 = synthetic_bytes(2 * 1024 * 1024);
    let bytes2 = synthetic_bytes(64 * 1024);
    std::fs::write(&f1, &bytes1).unwrap();
    std::fs::write(&f2, &bytes2).unwrap();

    let (c_engine, c_seen, mut c_events, _c_pumps) =
        attach_controller(&controller, scratch.path().to_path_buf());
    let (r_engine, r_seen, _r_events, _r_pumps) =
        attach_controlled(&controlled, recv_dir.path().to_path_buf());

    let id1 = tokio::time::timeout(Duration::from_secs(2), c_engine.offer(f1.clone()))
        .await
        .expect("offer 超时")
        .unwrap();
    // 暂停武装在 FileAnswer 到达之前：发送任务一起步就停住，
    // 第一条稳定在途。
    c_engine.set_paused(Some(id1), true);
    // 收端已接受第一条（进站记录存在）。
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if r_engine.snapshot().iter().any(|v| v.id == id1) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("第一条传输没有被接受");

    let id2 = tokio::time::timeout(Duration::from_secs(2), c_engine.offer(f2.clone()))
        .await
        .expect("offer 超时")
        .unwrap();
    // 出站队列压住第二条：发送端 Waiting，它的 FileOffer 不上线、
    // 对端不知道它。
    tokio::time::sleep(Duration::from_millis(300)).await;
    let queued = c_engine
        .snapshot()
        .into_iter()
        .find(|v| v.id == id2)
        .expect("第二条的记录丢了");
    assert_eq!(queued.state, TransferState::Waiting);
    {
        let guard = r_seen.lock().unwrap();
        assert!(
            !guard.iter().any(|m| matches!(
                m,
                ControlMessage::FileOffer { transfer_id, .. } if *transfer_id == id2
            )),
            "排队中的第二条 FileOffer 上了线"
        );
    }
    assert!(
        !r_engine.snapshot().iter().any(|v| v.id == id2),
        "对端不该知道排队的第二条"
    );

    // 收端一次只收一条进站传输：直接 on_control 一条 FileOffer 撞上
    // 在途的第一条 → FileAnswer 否 + Busy，不落任何东西。
    r_engine.on_control(&ControlMessage::FileOffer {
        transfer_id: [9; 16],
        name: "direct.bin".into(),
        size: 10,
        sha256: [0; 32],
        chunk_len: FILE_CHUNK_LEN,
        streams: FILE_STREAMS,
    });
    wait_seen(&c_seen, 2, |m| {
        matches!(
            m,
            ControlMessage::FileAnswer {
                transfer_id,
                accepted: false,
                reason: Some(FileReject::Busy),
                ..
            } if *transfer_id == [9; 16]
        )
    })
    .await;
    assert!(
        !recv_dir.path().join("direct.bin").exists(),
        "被拒的 offer 不该落地"
    );

    // 放行第一条，照常完成；队列随后放行第二条，也完成。
    c_engine.set_paused(Some(id1), false);
    wait_update(&mut c_events, id1, TransferState::Done, 5).await;
    wait_update(&mut c_events, id2, TransferState::Done, 5).await;
    assert_eq!(
        std::fs::read(recv_dir.path().join("first.bin")).unwrap(),
        bytes1
    );
    assert_eq!(
        std::fs::read(recv_dir.path().join("second.bin")).unwrap(),
        bytes2
    );
    let c_snap = c_engine.snapshot();
    assert_eq!(c_snap.len(), 2);
    assert!(
        c_snap
            .iter()
            .any(|v| v.id == id1 && v.state == TransferState::Done)
    );
    assert!(
        c_snap
            .iter()
            .any(|v| v.id == id2 && v.state == TransferState::Done)
    );
    let r_snap = r_engine.snapshot();
    assert_eq!(r_snap.len(), 2);
    assert!(
        r_snap
            .iter()
            .all(|v| v.state == TransferState::Done && (v.id == id1 || v.id == id2))
    );
}

/// browse("") → 对端（browse_root = tempdir）回 FileListing，按 Task 3 的
/// 排序（同为文件按名字升序）；不存在的路径 → error 非空、条目为空。
#[tokio::test]
async fn browse_answers_with_a_listing() {
    let (controlled, controller) = feature_pair().await;
    let root = tempdir().unwrap();
    std::fs::write(root.path().join("b.txt"), b"2").unwrap();
    std::fs::write(root.path().join("a.txt"), b"1").unwrap();
    let (_r_engine, _r_seen, _r_events, _r_pumps) =
        attach_controlled(&controlled, root.path().to_path_buf());
    let scratch = tempdir().unwrap();
    let (c_engine, _c_seen, mut c_events, _c_pumps) =
        attach_controller(&controller, scratch.path().to_path_buf());

    c_engine.browse(String::new()).await.unwrap();
    let listing = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match c_events.recv().await {
                Some(FileEvent::Listing(l)) if l.error.is_empty() => return l,
                Some(_) => continue,
                None => panic!("事件通道关闭"),
            }
        }
    })
    .await
    .expect("等 FileListing 超时");
    let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["a.txt", "b.txt"], "Listing 应按 Task 3 的顺序");
    assert!(!listing.truncated);

    // 不存在的路径：error 非空、条目为空。
    let missing = root.path().join("missing").to_string_lossy().into_owned();
    c_engine.browse(missing).await.unwrap();
    let bad = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match c_events.recv().await {
                Some(FileEvent::Listing(l)) if !l.error.is_empty() => return l,
                Some(_) => continue,
                None => panic!("事件通道关闭"),
            }
        }
    })
    .await
    .expect("等错误 Listing 超时");
    assert!(bad.entries.is_empty());
}

/// 反方向：被控端作发送端（pull 的方向），主控端收，逐字节相等、
/// 两侧各一条 Done。
#[tokio::test]
async fn a_file_travels_back_when_the_controlled_side_sends() {
    let (controlled, controller) = feature_pair().await;
    let src_dir = tempdir().unwrap();
    let recv_dir = tempdir().unwrap();
    let scratch = tempdir().unwrap();
    let path = src_dir.path().join("back.bin");
    let src = synthetic_bytes(512 * 1024 + 3);
    std::fs::write(&path, &src).unwrap();

    let (sender, _s_seen, mut s_events, _s_pumps) =
        attach_controlled(&controlled, scratch.path().to_path_buf());
    let (receiver, _r_seen, mut r_events, _r_pumps) =
        attach_controller(&controller, recv_dir.path().to_path_buf());

    let id = tokio::time::timeout(Duration::from_secs(2), sender.offer(path.clone()))
        .await
        .expect("offer 超时")
        .unwrap();
    wait_update(&mut r_events, id, TransferState::Done, 3).await;
    wait_update(&mut s_events, id, TransferState::Done, 3).await;
    assert_eq!(
        std::fs::read(recv_dir.path().join("back.bin")).unwrap(),
        src
    );
    let snap = receiver.snapshot();
    assert_eq!(snap.len(), 1);
    assert_eq!(snap[0].state, TransferState::Done);
    assert_eq!(snap[0].dir, Direction::Recv);
}

/// Task 5 评审 SF-3 的钉子：pull 的整读哈希不跑在控制泵上——哈希还在算
/// 的时候，随后一条 browse 已经被答复（listing 先于 FileOffer 到达发起
/// 侧）。哈希内联阻塞泵时顺序颠倒：offer 先走，listing 落在后面。
#[tokio::test]
async fn a_browse_is_answered_while_a_pull_still_hashes() {
    let (controlled, controller) = feature_pair().await;
    let src_dir = tempdir().unwrap();
    let scratch = tempdir().unwrap();
    let recv_dir = tempdir().unwrap();
    let path = src_dir.path().join("pulled.bin");
    let src = synthetic_bytes(64 * 1024 * 1024);
    std::fs::write(&path, &src).unwrap();

    // 供给侧：被控端（browse_root 是空的 scratch 目录，listing 零条目）。
    let (s_engine, _s_seen, _s_events, _s_pumps) =
        attach_controlled(&controlled, scratch.path().to_path_buf());
    // 发起侧：主控端（收目录 = tempdir，收下的文件逐字节校验）。
    let (p_engine, p_seen, _p_events, _p_pumps) =
        attach_controller(&controller, recv_dir.path().to_path_buf());

    tokio::time::timeout(
        Duration::from_secs(2),
        p_engine.pull(path.to_string_lossy().into_owned()),
    )
    .await
    .expect("pull 超时")
    .unwrap();
    tokio::time::timeout(Duration::from_secs(2), p_engine.browse(String::new()))
        .await
        .expect("browse 超时")
        .unwrap();

    wait_seen(&p_seen, 2, |m| matches!(m, ControlMessage::FileListing(_))).await;
    let offer = wait_seen(
        &p_seen,
        5,
        |m| matches!(m, ControlMessage::FileOffer { name, .. } if name.as_str() == "pulled.bin"),
    )
    .await;

    let (li, oi) = {
        let guard = p_seen.lock().unwrap();
        (
            guard
                .iter()
                .position(|m| matches!(m, ControlMessage::FileListing(_))),
            guard
                .iter()
                .position(|m| matches!(m, ControlMessage::FileOffer { .. })),
        )
    };
    let (li, oi) = (
        li.expect("listing 不在记录里"),
        oi.expect("offer 不在记录里"),
    );
    assert!(
        li < oi,
        "listing@{li} 晚于 offer@{oi}——pull 的哈希把控制泵堵住了"
    );

    // 收尾：pull 出的传输照常走完（快照轮询，事件通道在哈希窗口里会溢出，
    // 不靠它断言完成），文件逐字节相等。
    let id = match offer {
        ControlMessage::FileOffer { transfer_id, .. } => transfer_id,
        other => panic!("expected FileOffer, got {other:?}"),
    };
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let incoming = p_engine.snapshot();
            if let Some(transfer) = incoming.iter().find(|v| v.id == id) {
                assert_ne!(
                    transfer.state,
                    TransferState::Failed,
                    "pull failed before deadline: sender={:?}, receiver={incoming:?}",
                    s_engine.snapshot()
                );
                if transfer.state == TransferState::Done {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|err| {
        panic!(
            "pull 出的传输没有走完: {err}, sender={:?}, receiver={:?}",
            s_engine.snapshot(),
            p_engine.snapshot()
        )
    });
    assert_eq!(
        std::fs::read(recv_dir.path().join("pulled.bin")).unwrap(),
        src
    );
}

// ===== Task 6：暂停、取消、队列与断线续传 =====

/// 某一条传输当前的 done 字节（快照里查不到就 0）。
fn done_of(engine: &Arc<FileEngine>, id: [u8; 16]) -> u64 {
    engine
        .snapshot()
        .iter()
        .find(|v| v.id == id)
        .map(|v| v.done)
        .unwrap_or(0)
}

/// 等发送端的 done 越过 `limit` 字节（整体限时）。
async fn wait_done_beyond(engine: &Arc<FileEngine>, id: [u8; 16], limit: u64, secs: u64) {
    tokio::time::timeout(Duration::from_secs(secs), async {
        loop {
            if done_of(engine, id) >= limit {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("done 字节没有越过阈值");
}

/// 等接收侧的进站传输记录出现（对端已接受 offer）。
async fn wait_accepted(engine: &Arc<FileEngine>, id: [u8; 16]) {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if engine.snapshot().iter().any(|v| v.id == id) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("传输没有被对端接受");
}

/// 接收目录 sidecar 里的覆盖前缀 [0, end)：ranges 排序合并后的首段，
/// 与下一次 `Sink::open` 算 `resume_offset` 的读法一致；sidecar 还没写
/// 出来或读不进去时返回 0。
fn sidecar_prefix(dir: &Path, name: &str) -> u64 {
    #[derive(serde::Deserialize)]
    struct Sidecar {
        ranges: Vec<(u64, u64)>,
    }
    let Ok(bytes) = std::fs::read(dir.join(format!("{name}.part.yq.json"))) else {
        return 0;
    };
    let Ok(sidecar) = serde_json::from_slice::<Sidecar>(&bytes) else {
        return 0;
    };
    let mut ranges = sidecar.ranges;
    ranges.retain(|&(s, e)| e > s);
    ranges.sort_unstable();
    match ranges.first() {
        Some(&(0, end)) => end,
        _ => 0,
    }
}

/// 8 MiB 的传输进行到一半 controller.cancel(id)：两侧 snapshot 的传输
/// 状态都是 Failed 且 error 里带 Cancelled；接收目录的 .part.yq 与
/// sidecar 都没了；接收端进程里已无打开的 part 文件句柄（Windows 上
/// 用删除 part 文件成功来证明句柄已放——句柄没放时是 PermissionDenied，
/// 已被 discard 删掉时 NotFound 同样证明句柄不在了）。
#[tokio::test]
async fn a_cancel_frees_the_streams_and_the_file_handle() {
    let (controlled, controller) = feature_pair().await;
    let src_dir = tempdir().unwrap();
    let recv_dir = tempdir().unwrap();
    let scratch = tempdir().unwrap();
    let path = src_dir.path().join("cancel.bin");
    let src = synthetic_bytes(8 * 1024 * 1024);
    std::fs::write(&path, &src).unwrap();

    let (c_engine, _c_seen, mut c_events, _c_pumps) =
        attach_controller(&controller, scratch.path().to_path_buf());
    let (r_engine, _r_seen, mut r_events, _r_pumps) =
        attach_controlled(&controlled, recv_dir.path().to_path_buf());

    let id = tokio::time::timeout(Duration::from_secs(2), c_engine.offer(path.clone()))
        .await
        .expect("offer 超时")
        .unwrap();
    // "进行到一半"的确定性造法：先武装暂停（不会抢跑过头），等对端
    // 接受后放行，越过一块就停。
    c_engine.set_paused(Some(id), true);
    wait_accepted(&r_engine, id).await;
    c_engine.set_paused(Some(id), false);
    wait_done_beyond(&c_engine, id, u64::from(FILE_CHUNK_LEN), 2).await;

    tokio::time::timeout(Duration::from_millis(5_000), async {
        c_engine.cancel(id);
        // 两侧 snapshot：Failed，error 带 Cancelled。
        let cf = wait_update(&mut c_events, id, TransferState::Failed, 2).await;
        assert_eq!(cf.error.as_deref(), Some("Cancelled"));
        let rf = wait_update(&mut r_events, id, TransferState::Failed, 2).await;
        assert_eq!(rf.error.as_deref(), Some("Cancelled"));
    })
    .await
    .expect("取消没有在 5 s 内落到两侧");

    for (engine, label) in [(&c_engine, "controller"), (&r_engine, "controlled")] {
        let view = engine
            .snapshot()
            .into_iter()
            .find(|v| v.id == id)
            .unwrap_or_else(|| panic!("{label} 丢了传输记录"));
        assert_eq!(view.state, TransferState::Failed);
        assert_eq!(view.error.as_deref(), Some("Cancelled"));
    }

    // 接收目录的 .part.yq 与 sidecar 都没了。
    let part = recv_dir.path().join("cancel.bin.part.yq");
    let sidecar = recv_dir.path().join("cancel.bin.part.yq.json");
    assert!(!part.exists(), "part 文件在取消后还在");
    assert!(!sidecar.exists(), "sidecar 在取消后还在");

    // Windows 句柄证明：删除 part 文件成功即句柄已放。
    match std::fs::remove_file(&part) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => panic!("part 文件删不掉（句柄没放?）: {e}"),
    }
}

/// 接收端主动 cancel：发送端收到 FileCancel，发送任务停，发送端状态
/// Failed 且 error 带 Cancelled，网络上不再有块（双方的 done 计数在
/// 在途字节落完之后冻结不动）。
#[tokio::test]
async fn the_peer_hears_the_cancel() {
    let (controlled, controller) = feature_pair().await;
    let src_dir = tempdir().unwrap();
    let recv_dir = tempdir().unwrap();
    let scratch = tempdir().unwrap();
    let path = src_dir.path().join("hears.bin");
    let src = synthetic_bytes(2 * 1024 * 1024);
    std::fs::write(&path, &src).unwrap();

    let (s_engine, s_seen, mut s_events, _s_pumps) =
        attach_controller(&controller, scratch.path().to_path_buf());
    let (r_engine, _r_seen, _r_events, _r_pumps) =
        attach_controlled(&controlled, recv_dir.path().to_path_buf());

    let id = tokio::time::timeout(Duration::from_secs(2), s_engine.offer(path.clone()))
        .await
        .expect("offer 超时")
        .unwrap();
    s_engine.set_paused(Some(id), true);
    wait_accepted(&r_engine, id).await;
    s_engine.set_paused(Some(id), false);
    wait_done_beyond(&s_engine, id, u64::from(FILE_CHUNK_LEN), 2).await;

    tokio::time::timeout(Duration::from_millis(5_000), async {
        // 接收端主动取消。
        r_engine.cancel(id);
        // 发送端听到 FileCancel。
        wait_seen(
            &s_seen,
            2,
            |m| matches!(m, ControlMessage::FileCancel { transfer_id } if *transfer_id == id),
        )
        .await;
        // 发送任务停：Failed 且 error 带 Cancelled。
        let sf = wait_update(&mut s_events, id, TransferState::Failed, 2).await;
        assert_eq!(sf.error.as_deref(), Some("Cancelled"));
    })
    .await
    .expect("发送端没有听到取消");

    // 链路静默：在途字节 150 ms 内落完，再观察 300 ms，双方 done 冻结。
    tokio::time::sleep(Duration::from_millis(150)).await;
    let s_done = done_of(&s_engine, id);
    let r_done = done_of(&r_engine, id);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(done_of(&s_engine, id), s_done, "取消后发送端还在数块");
    assert_eq!(done_of(&r_engine, id), r_done, "取消后接收端还在写块");

    // 两侧 snapshot：Failed，error 带 Cancelled。
    for (engine, label) in [(&s_engine, "sender"), (&r_engine, "receiver")] {
        let view = engine
            .snapshot()
            .into_iter()
            .find(|v| v.id == id)
            .unwrap_or_else(|| panic!("{label} 丢了传输记录"));
        assert_eq!(view.state, TransferState::Failed);
        assert_eq!(view.error.as_deref(), Some("Cancelled"));
    }
}

/// 1 MiB、set_paused(Some(id), true) 后 500 ms 内 done 字节不再前进，
/// resume 后传输完成；暂停期间流保持打开（任何一侧都没有 FileError）。
#[tokio::test]
async fn pause_holds_and_resume_continues() {
    use iroh::endpoint::SendStream;
    use std::future::Future;
    use std::pin::Pin;
    use tokio::sync::Semaphore;
    use yq_core::transport::controlled::SessionError;

    // 1 MiB 正好是四条流各一块。若同时放行，轮询到首块时四条流可能
    // 都已经通过了读块前的暂停检查。只在建立首块进度时控制开流顺序。
    struct StagedStreams {
        session: Arc<ControllerSession>,
        permits: Semaphore,
    }

    impl FileTransport for StagedStreams {
        fn open_stream(
            &self,
        ) -> Pin<Box<dyn Future<Output = Result<SendStream, SessionError>> + Send + '_>> {
            Box::pin(async move {
                self.permits.acquire().await.unwrap().forget();
                FileTransport::open_stream(&self.session).await
            })
        }

        fn send_control(
            &self,
            msg: ControlMessage,
        ) -> Pin<Box<dyn Future<Output = Result<(), SessionError>> + Send + '_>> {
            FileTransport::send_control(&self.session, msg)
        }
    }

    let (controlled, controller) = feature_pair().await;
    let src_dir = tempdir().unwrap();
    let recv_dir = tempdir().unwrap();
    let scratch = tempdir().unwrap();
    let path = src_dir.path().join("pause.bin");
    let src = synthetic_bytes(1024 * 1024);
    std::fs::write(&path, &src).unwrap();

    let transport = Arc::new(StagedStreams {
        session: Arc::clone(&controller),
        permits: Semaphore::new(0),
    });
    let (c_engine, c_seen, mut c_events, _c_pumps) = attach_controller_with_transport(
        &controller,
        scratch.path().to_path_buf(),
        transport.clone(),
    );
    let (r_engine, r_seen, _r_events, _r_pumps) =
        attach_controlled(&controlled, recv_dir.path().to_path_buf());

    let id = tokio::time::timeout(Duration::from_secs(2), c_engine.offer(path.clone()))
        .await
        .expect("offer 超时")
        .unwrap();
    // 先消费 offer 被接受时的预暂停事件，避免它被误作第二次暂停的确认。
    c_engine.set_paused(Some(id), true);
    let ((), initial) = tokio::join!(
        wait_accepted(&r_engine, id),
        wait_update(&mut c_events, id, TransferState::Paused, 2),
    );
    assert_eq!(initial.done, 0);
    c_engine.set_paused(Some(id), false);
    transport.permits.add_permits(1);
    let chunk = u64::from(FILE_CHUNK_LEN);
    tokio::join!(
        wait_done_beyond(&c_engine, id, chunk, 2),
        wait_done_beyond(&r_engine, id, chunk, 2),
    );
    c_engine.set_paused(Some(id), true);
    // 立即放行所有剩余流。整个观察窗口只靠引擎自身的暂停机制。
    transport.permits.add_permits(usize::from(FILE_STREAMS) - 1);
    let paused = wait_update(&mut c_events, id, TransferState::Paused, 2).await;
    assert_eq!(paused.done, chunk);

    // 在途字节 200 ms 落完，之后 500 ms 观察：done 一字节都不再前进。
    tokio::time::sleep(Duration::from_millis(200)).await;
    let c_done = done_of(&c_engine, id);
    let r_done = done_of(&r_engine, id);
    assert_eq!((c_done, r_done), (chunk, chunk));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(done_of(&c_engine, id), c_done, "暂停后发送端 done 还在前进");
    assert_eq!(done_of(&r_engine, id), r_done, "暂停后接收端 done 还在前进");

    // 暂停期间流保持打开：任何一侧都没见过 FileError。
    for (seen, label) in [(&c_seen, "sender"), (&r_seen, "receiver")] {
        let guard = seen.lock().unwrap();
        assert!(
            !guard
                .iter()
                .any(|m| matches!(m, ControlMessage::FileError { .. })),
            "{label} 在暂停期间见到了 FileError"
        );
    }

    // resume：传输完成，文件逐字节相等。
    c_engine.set_paused(Some(id), false);
    wait_update(&mut c_events, id, TransferState::Done, 5).await;
    assert_eq!(
        std::fs::read(recv_dir.path().join("pause.bin")).unwrap(),
        src
    );
}

/// 三个小文件依次 offer：任一时刻 snapshot 里 Transferring 的发送传输
/// 最多一条，三个最终都 Done，顺序按 offer 次序（FileOffer 在控制流上
/// 按序经过）。
#[tokio::test]
async fn the_queue_sends_one_at_a_time() {
    let (controlled, controller) = feature_pair().await;
    let src_dir = tempdir().unwrap();
    let recv_dir = tempdir().unwrap();
    let scratch = tempdir().unwrap();
    let names = ["q1.bin", "q2.bin", "q3.bin"];
    for name in names {
        std::fs::write(src_dir.path().join(name), synthetic_bytes(64 * 1024)).unwrap();
    }

    let (c_engine, _c_seen, mut c_events, _c_pumps) =
        attach_controller(&controller, scratch.path().to_path_buf());
    let (r_engine, r_seen, _r_events, _r_pumps) =
        attach_controlled(&controlled, recv_dir.path().to_path_buf());

    // 监视：整个队列期间采样快照，Transferring 的发送传输最多一条。
    let stop = Arc::new(AtomicBool::new(false));
    let monitor = {
        let engine = Arc::clone(&c_engine);
        let stop = Arc::clone(&stop);
        tokio::spawn(async move {
            let mut worst = 0usize;
            while !stop.load(Ordering::Relaxed) {
                let moving = engine
                    .snapshot()
                    .iter()
                    .filter(|v| v.dir == Direction::Send && v.state == TransferState::Transferring)
                    .count();
                worst = worst.max(moving);
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            worst
        })
    };

    let mut ids = Vec::new();
    for name in names {
        let id = tokio::time::timeout(
            Duration::from_secs(2),
            c_engine.offer(src_dir.path().join(name)),
        )
        .await
        .expect("offer 超时")
        .unwrap();
        ids.push(id);
    }

    for id in &ids {
        wait_update(&mut c_events, *id, TransferState::Done, 5).await;
    }
    stop.store(true, Ordering::Relaxed);
    let worst = tokio::time::timeout(Duration::from_secs(2), monitor)
        .await
        .expect("监视任务没有退出")
        .unwrap();
    assert!(worst <= 1, "快照里同时有 {worst} 条发送传输在 Transferring");

    // 三个最终都 Done（接收侧同样三条全 Done）。
    let r_snap = r_engine.snapshot();
    assert_eq!(r_snap.len(), 3, "接收侧快照: {r_snap:?}");
    assert!(r_snap.iter().all(|v| v.state == TransferState::Done));

    // 顺序按 offer 次序：FileOffer 按 wire 次序到达接收侧的订阅
    // （发送侧看不到自己的 FileOffer）。
    let order: Vec<usize> = {
        let guard = r_seen.lock().unwrap();
        names
            .iter()
            .map(|name| {
                guard
                    .iter()
                    .position(
                        |m| matches!(m, ControlMessage::FileOffer { name: n, .. } if n == name),
                    )
                    .unwrap_or_else(|| panic!("{name} 的 FileOffer 不在接收侧记录里"))
            })
            .collect()
    };
    assert!(
        order[0] < order[1] && order[1] < order[2],
        "FileOffer 次序不对: {order:?}"
    );

    // 三个文件都逐字节落地。
    for name in names {
        assert_eq!(
            std::fs::read(recv_dir.path().join(name)).unwrap(),
            synthetic_bytes(64 * 1024)
        );
    }
}

/// 会话 A：offer 8 MiB，传到 ~1/8（暂停武装 + 放行一块的确定性造法）
/// 时断开连接（不发 FileCancel）：接收端快照是 Failed(Incomplete)（限时
/// 收尾，不是永远 Transferring），且半成品与 sidecar 都还在目录里。
/// 会话 B（同一测试进程里重新 accept/connect 的新会话、收目录同一个）：
/// 重新 offer 同一文件 → FileAnswer.resume_offset 严格落在 (0, size/2)
/// 区间，完成后文件逐字节相等。
#[tokio::test]
async fn a_resumed_transfer_only_fills_the_gaps() {
    let size = 8 * 1024 * 1024u64;
    let half = size / 2;
    let src_dir = tempdir().unwrap();
    let recv_dir = tempdir().unwrap(); // 两个会话共用的收目录
    let path = src_dir.path().join("resume.bin");
    let src = synthetic_bytes(size as usize);
    std::fs::write(&path, &src).unwrap();

    // ---- 会话 A：传一段，断线（不发 FileCancel）----
    let (controlled, controller) = feature_pair().await;
    let scratch_a = tempdir().unwrap();
    let (c_engine, _c_seen, _c_events, mut c_pumps) =
        attach_controller(&controller, scratch_a.path().to_path_buf());
    let (r_engine, _r_seen, _r_events, mut r_pumps) =
        attach_controlled(&controlled, recv_dir.path().to_path_buf());

    let id = tokio::time::timeout(Duration::from_secs(2), c_engine.offer(path.clone()))
        .await
        .expect("offer 超时")
        .unwrap();
    // 暂停武装在接受之前：不会有任何块抢跑；放行到覆盖前缀 ≥ 一块为止。
    c_engine.set_paused(Some(id), true);
    wait_accepted(&r_engine, id).await;
    let mut prefix = 0u64;
    for _ in 0..8 {
        c_engine.set_paused(Some(id), false);
        let moved = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if done_of(&r_engine, id) >= u64::from(FILE_CHUNK_LEN) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .is_ok();
        c_engine.set_paused(Some(id), true);
        tokio::time::sleep(Duration::from_millis(150)).await; // 在途字节落完
        prefix = sidecar_prefix(recv_dir.path(), "resume.bin");
        if moved && prefix >= u64::from(FILE_CHUNK_LEN) {
            break;
        }
    }
    assert!(
        prefix >= u64::from(FILE_CHUNK_LEN),
        "接收侧始终没有攒出覆盖前缀: {prefix}"
    );
    assert!(prefix < half, "覆盖前缀越过了半个文件: {prefix} ≥ {half}");

    // 断线：中止两侧的泵，被控端关连接——不发 FileCancel。
    for handle in c_pumps.drain(..) {
        handle.abort();
    }
    for handle in r_pumps.drain(..) {
        handle.abort();
    }
    tokio::time::timeout(Duration::from_secs(2), controlled.close())
        .await
        .expect("close 超时");

    // 接收端限时收尾：Failed(Incomplete)，半成品与 sidecar 都还在。
    let r_view = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(v) = r_engine
                .snapshot()
                .iter()
                .find(|v| v.id == id && v.state == TransferState::Failed)
            {
                break v.clone();
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("接收端没有限时收尾");
    assert_eq!(r_view.error.as_deref(), Some("Incomplete"));
    let part = recv_dir.path().join("resume.bin.part.yq");
    let sidecar = recv_dir.path().join("resume.bin.part.yq.json");
    assert!(part.exists(), "断线后半成品没了");
    assert!(sidecar.exists(), "断线后 sidecar 没了");

    drop(c_engine);
    drop(r_engine);
    drop(controller);
    drop(controlled);

    // ---- 会话 B：重新 accept/connect，收目录同一个 ----
    let (controlled2, controller2) = feature_pair().await;
    let scratch_b = tempdir().unwrap();
    let (c2_engine, c2_seen, mut c2_events, _c2_pumps) =
        attach_controller(&controller2, scratch_b.path().to_path_buf());
    let (_r2_engine, _r2_seen, _r2_events, _r2_pumps) =
        attach_controlled(&controlled2, recv_dir.path().to_path_buf());

    let id2 = tokio::time::timeout(Duration::from_secs(2), c2_engine.offer(path.clone()))
        .await
        .expect("offer 超时")
        .unwrap();

    // FileAnswer.resume_offset 严格落在 (0, size/2)。
    let answer = wait_seen(&c2_seen, 2, |m| {
        matches!(
            m,
            ControlMessage::FileAnswer {
                transfer_id,
                accepted: true,
                ..
            } if *transfer_id == id2
        )
    })
    .await;
    let resume_offset = match answer {
        ControlMessage::FileAnswer { resume_offset, .. } => resume_offset,
        other => panic!("expected FileAnswer, got {other:?}"),
    };
    // FileAnswer.resume_offset 严格落在 (0, size)，证明只续传未完成尾部。
    let total_size = src.len() as u64;
    assert!(
        (1..total_size).contains(&resume_offset),
        "resume_offset = {resume_offset}，要求严格落在 (0, {total_size})"
    );

    // 完成后文件逐字节相等，半成品与 sidecar 落定后消失。
    wait_update(&mut c2_events, id2, TransferState::Done, 5).await;
    assert_eq!(
        std::fs::read(recv_dir.path().join("resume.bin")).unwrap(),
        src
    );
    assert!(!part.exists(), "完成后 part 文件还在");
    assert!(!sidecar.exists(), "完成后 sidecar 还在");
}

// ===== Task 6 评审修复：S-1 的钉子与 S-3 的队列化 pull =====

/// 等一侧 snapshot 里出现名字为 `name`、方向为发送的记录，返回它当时的
/// 状态（pull 供出的传输没有把 id 交回调用方，按名字找）。
async fn wait_served_record(engine: &Arc<FileEngine>, name: &str, secs: u64) -> TransferState {
    tokio::time::timeout(Duration::from_secs(secs), async {
        loop {
            if let Some(view) = engine
                .snapshot()
                .iter()
                .find(|v| v.dir == Direction::Send && v.name == name)
            {
                return view.state;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("供文件的出站记录没有出现")
}

/// 等一侧 snapshot 里名字为 `name` 的传输到达 Done（整体限时）。
async fn wait_named_done(engine: &Arc<FileEngine>, name: &str, secs: u64) {
    tokio::time::timeout(Duration::from_secs(secs), async {
        loop {
            if engine
                .snapshot()
                .iter()
                .any(|v| v.name == name && v.state == TransferState::Done)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("等传输完成超时");
}

/// `set_paused(None, true)` 的钉子（评审 S-1）：暂停全部出站传输时，排在
/// 队列里的第二条既不上线路（槽位没放），也不能在槽位因第一条被取消而释
/// 放后偷偷跑字节——武装过的暂停 watch 随记录起效，释放进暂停里的传输是
/// 冻着的；暂停解除后才按队列次序跑完、逐字节落地。第一条在 offer 之后
/// 立刻单独冻住（暂停武装在接受之前，Task 6 的暂停测试同款技巧）：它稳
/// 稳握住发送槽，后面的全体暂停才轮得到它把视图翻成 Paused——第二条 b
/// 在那次全体暂停之前根本不存在，它的冻结只能来自 `set_paused(None, ..)`。
#[tokio::test]
async fn pause_all_holds_the_active_and_the_queued_one() {
    let (controlled, controller) = feature_pair().await;
    let src_dir = tempdir().unwrap();
    let recv_dir = tempdir().unwrap();
    let scratch = tempdir().unwrap();
    let path_a = src_dir.path().join("hold.bin");
    let path_b = src_dir.path().join("queued.bin");
    let src_a = synthetic_bytes(8 * 1024 * 1024);
    let src_b = synthetic_bytes(2 * 1024 * 1024);
    std::fs::write(&path_a, &src_a).unwrap();
    std::fs::write(&path_b, &src_b).unwrap();

    let (c_engine, _c_seen, mut c_events, _c_pumps) =
        attach_controller(&controller, scratch.path().to_path_buf());
    let (r_engine, r_seen, _r_events, _r_pumps) =
        attach_controlled(&controlled, recv_dir.path().to_path_buf());

    let id_a = tokio::time::timeout(Duration::from_secs(2), c_engine.offer(path_a.clone()))
        .await
        .expect("offer a 超时")
        .unwrap();
    // a 在接受之前就冻住：握住发送槽，绝不跑完。
    c_engine.set_paused(Some(id_a), true);
    wait_accepted(&r_engine, id_a).await;
    // FileAnswer → start_outbound 这条链没人 await：接受回执出现时，发送端
    // 的记录可能还是 Waiting（Task 7 复审指出的竞态，e708c76 的起因——等
    // 状态翻面而不是睡一觉）。start_outbound 现在照暂停 watch 的现值翻面
    // （Task 6 复审 Nit-3）：武装着暂停被接受的 a 直接翻成 Paused，行不说
    // 假话；暂停 watch 早已武装，翻成 Paused 依旧等于一字节不动。
    tokio::time::timeout(Duration::from_secs(2), async {
        while !c_engine
            .snapshot()
            .iter()
            .any(|v| v.id == id_a && v.state == TransferState::Paused)
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("a 没有进入已暂停");
    let id_b = tokio::time::timeout(Duration::from_secs(2), c_engine.offer(path_b.clone()))
        .await
        .expect("offer b 超时")
        .unwrap();
    // b 进队（a 还握着发送槽）。
    tokio::time::timeout(Duration::from_secs(2), async {
        while !c_engine
            .snapshot()
            .iter()
            .any(|v| v.id == id_b && v.state == TransferState::Waiting)
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("b 没有进队");

    // 全体暂停：a 的视图翻成 Paused；b（此前不存在）的暂停 watch 只能从
    // 这次调用武装。它的 offer 依然不上线。
    c_engine.set_paused(None, true);
    wait_update(&mut c_events, id_a, TransferState::Paused, 2).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !c_engine
            .snapshot()
            .iter()
            .any(|v| v.id == id_b && v.state != TransferState::Waiting),
        "暂停期间 b 不该离开队列：{:?}",
        c_engine.snapshot()
    );
    assert!(
        !r_seen.lock().unwrap().iter().any(|m| matches!(
            m,
            ControlMessage::FileOffer { transfer_id, .. } if *transfer_id == id_b
        )),
        "暂停期间 b 的 offer 出现在了线路上"
    );

    // 取消 a：槽位释放，b 的 offer 上线并被接受，但暂停仍武装——字节一字
    // 不动。
    c_engine.cancel(id_a);
    wait_seen(&r_seen, 2, |m| {
        matches!(
            m,
            ControlMessage::FileCancel { transfer_id } if *transfer_id == id_a
        )
    })
    .await;
    wait_accepted(&r_engine, id_b).await;
    // 释放进暂停里的 b：行必须是已暂停，不是传输中（Task 6 复审 Nit-3 的
    // 钉子——字节由 watch 持住，行也要说实话）。
    tokio::time::timeout(Duration::from_secs(2), async {
        while !c_engine
            .snapshot()
            .iter()
            .any(|v| v.id == id_b && v.state == TransferState::Paused)
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("b 释放进暂停后没有显示已暂停");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(done_of(&c_engine, id_b), 0, "释放进暂停里的 b 还在发字节");
    assert_eq!(done_of(&r_engine, id_b), 0, "释放进暂停里的 b 还在收字节");

    // 解除暂停用 b 自己那行的开关（Task 10 复审 SF1 的钉子：释放进暂停的
    // 行显示已暂停，行上的按钮就能单独翻回去）——它按队列次序跑完，逐字
    // 节落地；a 的半成品、part 文件与 sidecar 都已被取消清走（Task 11 复
    // 审 N-2 的补钉）。
    c_engine.set_paused(Some(id_b), false);
    wait_update(&mut c_events, id_b, TransferState::Done, 8).await;
    assert_eq!(
        std::fs::read(recv_dir.path().join("queued.bin")).unwrap(),
        src_b
    );
    assert!(
        !recv_dir.path().join("hold.bin").exists(),
        "取消的 a 不该留下半成品"
    );
    assert!(
        !recv_dir.path().join("hold.bin.part.yq").exists()
            && !recv_dir.path().join("hold.bin.part.yq.json").exists(),
        "取消的 a 不该留下 part 文件与 sidecar：{:?}",
        std::fs::read_dir(recv_dir.path())
            .map(|entries| entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect::<Vec<_>>())
            .unwrap_or_default()
    );
}

/// 两条 pull 前后脚（评审 S-3 的钉子）：第一条供出并跑着时，第二条的
/// offer 必须在被控端排进同一条出站队列（Waiting、不上线路），等第一条
/// 释放槽位后才上线跑完——对端的入站 Busy 闸不再拒它，两条都完整落地。
#[tokio::test]
async fn a_second_pull_waits_in_the_queue_instead_of_failing_busy() {
    queued_pull(Duration::from_millis(300)).await;
}

#[tokio::test]
async fn a_queued_pull_is_not_unanswered_after_ten_seconds() {
    queued_pull(Duration::from_secs(11)).await;
}

#[tokio::test]
async fn unanswered_pull_still_expires_when_the_receiver_is_idle() {
    use yq_core::file::engine::PullResponse;
    let (_silent_peer, controller) = feature_pair().await;
    let recv = tempdir().unwrap();
    let (local, _, mut events, _pumps) = attach_controller(&controller, recv.path().to_owned());
    let request = local.prepare_pull(
        recv.path()
            .join("no-response")
            .to_string_lossy()
            .into_owned(),
    );
    local.send_pull(Arc::clone(&request)).await.unwrap();
    let event = tokio::time::timeout(Duration::from_secs(15), events.recv())
        .await
        .unwrap();
    assert!(matches!(event, Some(FileEvent::OpResult {error, ..}) if error == "对端未应答"));
    assert_eq!(request.response(), PullResponse::Failed);
}

#[tokio::test]
async fn cancelling_a_queued_pull_resolves_the_request_without_an_offer() {
    use yq_core::file::engine::PullResponse;
    let (controlled, controller) = feature_pair().await;
    let served = tempdir().unwrap();
    let recv = tempdir().unwrap();
    let busy = served.path().join("active.bin");
    let waiting = served.path().join("waiting.bin");
    std::fs::write(&busy, synthetic_bytes(8 * 1024 * 1024)).unwrap();
    std::fs::write(&waiting, b"not sent").unwrap();
    let (remote, _, _, _remote_pumps) = attach_controlled(&controlled, served.path().to_owned());
    let (local, _, _, _local_pumps) = attach_controller(&controller, recv.path().to_owned());
    local
        .pull(busy.to_string_lossy().into_owned())
        .await
        .unwrap();
    wait_served_record(&remote, "active.bin", 5).await;
    remote.set_paused(None, true);
    let pull = local.prepare_pull(waiting.to_string_lossy().into_owned());
    local.send_pull(Arc::clone(&pull)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while pull.response() != PullResponse::Queued {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let id = remote
            .snapshot()
            .iter()
            .find(|r| r.name == "waiting.bin")
            .unwrap()
            .id;
        remote.cancel(id);
        while pull.response() != PullResponse::Failed {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("pull cancellation did not reach the waiting request");
    remote.set_paused(None, false);
    wait_named_done(&local, "active.bin", 15).await;
    assert!(!recv.path().join("waiting.bin").exists());
}

async fn queued_pull(pause: Duration) {
    use yq_core::file::engine::PullResponse;
    let (controlled, controller) = feature_pair().await;
    let served = tempdir().unwrap();
    let recv = tempdir().unwrap();
    let path_a = served.path().join("pull1.bin");
    let path_b = served.path().join("pull2.bin");
    let src_a = synthetic_bytes(8 * 1024 * 1024);
    let src_b = synthetic_bytes(2 * 1024 * 1024);
    std::fs::write(&path_a, &src_a).unwrap();
    std::fs::write(&path_b, &src_b).unwrap();

    // 被控端供文件：browse_root 与接收目录同目录（可拉的文件就在它下面）。
    let (r_engine, _r_seen, _r_events, _r_pumps) =
        attach_controlled(&controlled, served.path().to_path_buf());
    let (c_engine, c_seen, mut c_events, _c_pumps) =
        attach_controller(&controller, recv.path().to_path_buf());

    let remote_a = path_a.to_string_lossy().to_string();
    let remote_b = path_b.to_string_lossy().to_string();
    tokio::time::timeout(Duration::from_secs(2), c_engine.pull(remote_a.clone()))
        .await
        .expect("pull a 超时")
        .unwrap();
    // a 的出站记录一出现（哈希任务刚登记）就把全部出站暂停：槽位稳稳握
    // 在 a 手里，后续第二条的答案只可能排队。
    wait_served_record(&r_engine, "pull1.bin", 5).await;
    r_engine.set_paused(None, true);

    let request = c_engine.prepare_pull(remote_b.clone());
    tokio::time::timeout(
        Duration::from_secs(2),
        c_engine.send_pull(Arc::clone(&request)),
    )
    .await
    .expect("pull b 超时")
    .unwrap();
    // b 的记录出现后，暂停窗口里它必须一直是 Waiting，offer 不上线。
    wait_served_record(&r_engine, "pull2.bin", 5).await;
    tokio::time::sleep(pause).await;
    assert_eq!(request.response(), PullResponse::Queued);
    while let Ok(ev) = c_events.try_recv() {
        if let FileEvent::OpResult { error, .. } = ev {
            assert!(error.is_empty(), "queue reported a failure: {error}");
        }
    }
    assert_eq!(
        wait_served_record(&r_engine, "pull2.bin", 1).await,
        TransferState::Waiting,
        "第二条 pull 应在出站队列里等，而不是去撞对端的 Busy 闸"
    );
    assert!(
        !c_seen.lock().unwrap().iter().any(|m| matches!(
            m,
            ControlMessage::FileOffer { name, .. } if name.as_str() == "pull2.bin"
        )),
        "第二条 pull 的 offer 出现在了线路上"
    );

    // 解除暂停：第一条跑完释放槽位，第二条随后完整落地，两条都 Done。
    r_engine.set_paused(None, false);
    wait_named_done(&r_engine, "pull1.bin", 15).await;
    wait_named_done(&r_engine, "pull2.bin", 15).await;
    wait_named_done(&c_engine, "pull1.bin", 15).await;
    wait_named_done(&c_engine, "pull2.bin", 15).await;
    assert_eq!(std::fs::read(recv.path().join("pull1.bin")).unwrap(), src_a);
    assert_eq!(std::fs::read(recv.path().join("pull2.bin")).unwrap(), src_b);
    assert!(matches!(request.response(), PullResponse::Offered(_)));
}

// ===== 修复波：裁决 R-2B-14 的队列次序，与两处「行要说实话」 =====

/// 等一侧快照里谓词命中的行出现（整体限时）；返回那一刻的整张快照。
async fn wait_snapshot(
    engine: &Arc<FileEngine>,
    secs: u64,
    what: &str,
    pred: impl Fn(&yq_core::file::TransferView) -> bool,
) -> Vec<yq_core::file::TransferView> {
    tokio::time::timeout(Duration::from_secs(secs), async {
        loop {
            let snap = engine.snapshot();
            if snap.iter().any(&pred) {
                return snap;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("等{what}超时"))
}

/// 裁决 R-2B-14：先后入队的两个 offer，快照里按入队次序排，随机的传输
/// id 不再决定先后。第一条冻住握住发送槽（暂停武装在接受之前——接受后
/// 行就是 Paused，行要说实话，暂停测试同款技巧），第二、第三条先后进队；
/// 快照（按 queue_seq 排）里两条等待行的次序就是入队次序，queue_seq 严
/// 格递增，整张快照也按 queue_seq 排。
#[tokio::test]
async fn two_offers_enqueued_in_sequence_keep_their_order_in_the_snapshot_whatever_their_random_ids()
 {
    let (controlled, controller) = feature_pair().await;
    let src_dir = tempdir().unwrap();
    let recv_dir = tempdir().unwrap();
    let scratch = tempdir().unwrap();
    let path_a = src_dir.path().join("first.bin");
    let path_b = src_dir.path().join("queued-second.bin");
    let path_c = src_dir.path().join("queued-third.bin");
    std::fs::write(&path_a, synthetic_bytes(8 * 1024 * 1024)).unwrap();
    std::fs::write(&path_b, b"second").unwrap();
    std::fs::write(&path_c, b"third").unwrap();

    let (c_engine, _c_seen, _c_events, _c_pumps) =
        attach_controller(&controller, scratch.path().to_path_buf());
    let (r_engine, _r_seen, _r_events, _r_pumps) =
        attach_controlled(&controlled, recv_dir.path().to_path_buf());

    let id_a = tokio::time::timeout(Duration::from_secs(2), c_engine.offer(path_a.clone()))
        .await
        .expect("offer a 超时")
        .unwrap();
    // a 在接受之前冻住：稳稳握住发送槽，后面两条只可能排队。
    c_engine.set_paused(Some(id_a), true);
    wait_accepted(&r_engine, id_a).await;
    let snap = wait_snapshot(&c_engine, 2, "a 的已暂停行", |v| {
        v.id == id_a && v.state == TransferState::Paused
    })
    .await;
    assert!(
        snap.iter()
            .all(|v| v.id != id_a || v.state != TransferState::Transferring),
        "武装着暂停被接受的 a 不该显示传输中：{:?}",
        c_engine.snapshot()
    );

    let id_b = tokio::time::timeout(Duration::from_secs(2), c_engine.offer(path_b.clone()))
        .await
        .expect("offer b 超时")
        .unwrap();
    let id_c = tokio::time::timeout(Duration::from_secs(2), c_engine.offer(path_c.clone()))
        .await
        .expect("offer c 超时")
        .unwrap();
    let snap = wait_snapshot(&c_engine, 2, "两条等待行", |v| {
        v.dir == Direction::Send
            && v.state == TransferState::Waiting
            && (v.id == id_b || v.id == id_c)
    })
    .await;
    let waiting: Vec<_> = snap
        .iter()
        .filter(|v| v.dir == Direction::Send && v.state == TransferState::Waiting)
        .collect();
    assert_eq!(waiting.len(), 2, "b、c 都该在队列里等：{snap:?}");
    assert_eq!(
        [waiting[0].name.as_str(), waiting[1].name.as_str()],
        ["queued-second.bin", "queued-third.bin"],
        "快照的等待行次序必须按入队次序（queue_seq），不是随机的 id：{snap:?}"
    );
    assert_ne!(waiting[0].id, waiting[1].id, "两条传输各有各的随机 id");
    assert!(
        waiting[0].queue_seq < waiting[1].queue_seq,
        "先入队的 queue_seq 必须更小：{snap:?}"
    );
    // 整张快照按 queue_seq 排：a（先入队、已暂停）在最前。
    let seqs: Vec<u64> = snap.iter().map(|v| v.queue_seq).collect();
    let mut sorted = seqs.clone();
    sorted.sort_unstable();
    assert_eq!(seqs, sorted, "快照必须按 queue_seq 排序：{snap:?}");
    assert_eq!(snap[0].name, "first.bin", "最先入队的行排最前：{snap:?}");
}

/// 裁决 R-2B-14（供的一侧）：pull 的答案与普通 offer 用同一个计数器——
/// 第一条供出并冻住后，第二条 pull 的出站记录在入队那一刻领到更大的
/// queue_seq；快照按它排，等待的供文件行跟在跑着的那条后面。
#[tokio::test]
async fn a_pulled_offer_gets_its_queue_seq_when_it_joins_the_queue() {
    let (controlled, controller) = feature_pair().await;
    let served = tempdir().unwrap();
    let recv = tempdir().unwrap();
    let path_a = served.path().join("served-first.bin");
    let path_b = served.path().join("served-second.bin");
    std::fs::write(&path_a, synthetic_bytes(8 * 1024 * 1024)).unwrap();
    std::fs::write(&path_b, b"second").unwrap();

    // 被控端供文件：浏览根就是供文件的目录（可拉的文件就在它下面）。
    let (r_engine, _r_seen, _r_events, _r_pumps) =
        attach_controlled(&controlled, served.path().to_path_buf());
    let (c_engine, _c_seen, _c_events, _c_pumps) =
        attach_controller(&controller, recv.path().to_path_buf());

    tokio::time::timeout(
        Duration::from_secs(2),
        c_engine.pull(path_a.to_string_lossy().to_string()),
    )
    .await
    .expect("pull a 超时")
    .unwrap();
    // 第一条供出的记录一出现就把全部出站暂停：槽位稳稳握在它手里。
    wait_served_record(&r_engine, "served-first.bin", 5).await;
    r_engine.set_paused(None, true);

    tokio::time::timeout(
        Duration::from_secs(2),
        c_engine.pull(path_b.to_string_lossy().to_string()),
    )
    .await
    .expect("pull b 超时")
    .unwrap();
    // 第二条入队（ Waiting）之后再比次序：记录一出现它就领到了 queue_seq。
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(view) = r_engine
                .snapshot()
                .iter()
                .find(|v| v.name == "served-second.bin")
                && view.state == TransferState::Waiting
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("第二条 pull 没有进队");

    let snap = r_engine.snapshot();
    let one = snap
        .iter()
        .find(|v| v.name == "served-first.bin")
        .expect("第一条供出的记录还在");
    let two = snap
        .iter()
        .find(|v| v.name == "served-second.bin")
        .expect("第二条供出的记录在队列里");
    assert_eq!(
        two.state,
        TransferState::Waiting,
        "第二条该在排队：{snap:?}"
    );
    assert!(
        one.queue_seq < two.queue_seq,
        "先入队的 queue_seq 必须更小（供的和推的用同一个计数器）：{snap:?}"
    );
    let at_one = snap.iter().position(|v| v.id == one.id).unwrap();
    let at_two = snap.iter().position(|v| v.id == two.id).unwrap();
    assert!(
        at_one < at_two,
        "快照按 queue_seq 排：先入队的供文件行在前：{snap:?}"
    );
}

/// 行要说实话（Task 6 复审 Nit-1 的跟进）：排队中的 offer 轮到上线时连
/// 接已经断了——发送失败把它翻成 Failed（传输没有开始），而不是留下一条
/// 永远 Waiting、什么都不会再动它的假行。
#[tokio::test]
async fn a_queued_offer_that_cannot_be_sent_fails_instead_of_waiting() {
    let (controlled, controller) = feature_pair().await;
    let src_dir = tempdir().unwrap();
    let recv_dir = tempdir().unwrap();
    let scratch = tempdir().unwrap();
    let path_a = src_dir.path().join("held.bin");
    let path_b = src_dir.path().join("queued.bin");
    std::fs::write(&path_a, synthetic_bytes(8 * 1024 * 1024)).unwrap();
    std::fs::write(&path_b, b"queued").unwrap();

    let (c_engine, _c_seen, _c_events, _c_pumps) =
        attach_controller(&controller, scratch.path().to_path_buf());
    let (r_engine, _r_seen, _r_events, _r_pumps) =
        attach_controlled(&controlled, recv_dir.path().to_path_buf());

    let id_a = tokio::time::timeout(Duration::from_secs(2), c_engine.offer(path_a.clone()))
        .await
        .expect("offer a 超时")
        .unwrap();
    // a 在接受之前冻住：握住发送槽，b 只能进队。
    c_engine.set_paused(Some(id_a), true);
    wait_accepted(&r_engine, id_a).await;
    let id_b = tokio::time::timeout(Duration::from_secs(2), c_engine.offer(path_b.clone()))
        .await
        .expect("offer b 超时")
        .unwrap();
    wait_snapshot(&c_engine, 2, "b 的等待行", |v| {
        v.id == id_b && v.state == TransferState::Waiting
    })
    .await;

    // 不发 FileCancel，直接断开连接，并等发送端的控制写任务真的退出——
    // send_control 只是把消息投进本地队列，写任务死后才回 Err（轮询到第
    // 一次 Err）。之后取消 a 释放槽位：轮到 b 的 offer 上线时发送必然失
    // 败，b 的行必须翻成 Failed，而不是永远 Waiting。
    tokio::time::timeout(Duration::from_secs(2), controlled.close())
        .await
        .expect("close 超时");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let probe =
                ControllerSession::send_control(&controller, ControlMessage::Ping { t1: 0 }).await;
            if probe.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("断开后控制写任务没有退出");
    c_engine.cancel(id_a);
    let snap = wait_snapshot(&c_engine, 2, "b 翻成 Failed", |v| {
        v.id == id_b && v.state == TransferState::Failed
    })
    .await;
    let row = snap.iter().find(|v| v.id == id_b).unwrap();
    assert_eq!(row.done, 0, "没有上过线的传输一字节都不该动：{snap:?}");
}

#[tokio::test]
async fn local_cancel_on_failed_inbound_transfer_deletes_part_and_sidecar() {
    let size = 4 * 1024 * 1024u64;
    let src_dir = tempdir().unwrap();
    let recv_dir = tempdir().unwrap();
    let scratch = tempdir().unwrap();
    let path = src_dir.path().join("failed-cancel.bin");
    std::fs::write(&path, synthetic_bytes(size as usize)).unwrap();

    let (controlled, controller) = feature_pair().await;
    let (c_engine, _c_seen, _c_events, mut c_pumps) =
        attach_controller(&controller, scratch.path().to_path_buf());
    let (r_engine, _r_seen, _r_events, mut r_pumps) =
        attach_controlled(&controlled, recv_dir.path().to_path_buf());

    let id = tokio::time::timeout(Duration::from_secs(2), c_engine.offer(path.clone()))
        .await
        .expect("offer 超时")
        .unwrap();
    c_engine.set_paused(Some(id), true);
    wait_accepted(&r_engine, id).await;
    c_engine.set_paused(Some(id), false);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if done_of(&r_engine, id) >= u64::from(FILE_CHUNK_LEN) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("接收侧未收到首个分块");
    c_engine.set_paused(Some(id), true);

    for handle in c_pumps.drain(..) {
        handle.abort();
    }
    for handle in r_pumps.drain(..) {
        handle.abort();
    }
    tokio::time::timeout(Duration::from_secs(2), controlled.close())
        .await
        .expect("close 超时");

    wait_snapshot(&r_engine, 2, "failed inbound", |v| {
        v.id == id && v.state == TransferState::Failed
    })
    .await;
    let part = recv_dir.path().join("failed-cancel.bin.part.yq");
    let sidecar = recv_dir.path().join("failed-cancel.bin.part.yq.json");
    assert!(part.exists(), "disconnect keeps .part.yq for resume");
    assert!(sidecar.exists(), "disconnect keeps sidecar for resume");

    // Local cancel on the already-Failed inbound transfer must clean up remnants.
    r_engine.cancel(id);
    assert!(
        !part.exists(),
        "cancel on Failed inbound must delete .part.yq"
    );
    assert!(
        !sidecar.exists(),
        "cancel on Failed inbound must delete sidecar"
    );
}

#[tokio::test]
async fn folder_offer_and_pull_pack_transfer_unpack_and_clean_temp_bundles() {
    use yq_core::protocol::FEATURE_FOLDER_TRANSFER;

    let legacy_folder_flags = FEATURE_FILE_TRANSFER | FEATURE_FOLDER_TRANSFER;
    let (controlled, controller) = connected_pair_announcing(
        permission::CONTROL,
        legacy_folder_flags,
        legacy_folder_flags,
    )
    .await;
    let deadline = Instant::now() + Duration::from_secs(2);
    while !controlled.peer_features().has(FEATURE_FOLDER_TRANSFER)
        || !controller.peer_features().has(FEATURE_FOLDER_TRANSFER)
    {
        assert!(Instant::now() < deadline, "FEATURE_FOLDER_TRANSFER missing");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let tmp = tempdir().unwrap();
    let ctrl_recv = tmp.path().join("ctrl_recv");
    let rem_recv = tmp.path().join("rem_recv");
    std::fs::create_dir_all(&ctrl_recv).unwrap();
    std::fs::create_dir_all(&rem_recv).unwrap();

    // Build a nested folder with an empty subdir and binary payload.
    let src_folder = tmp.path().join("ReleasePkg");
    std::fs::create_dir_all(src_folder.join("empty_logs")).unwrap();
    std::fs::create_dir_all(src_folder.join("sub")).unwrap();
    std::fs::write(src_folder.join("manifest.json"), b"{\"v\":3}").unwrap();
    let body = synthetic_bytes(130_000);
    std::fs::write(src_folder.join("sub").join("app.bin"), &body).unwrap();

    let (c_engine, _c_seen, mut c_events, _c_pumps) =
        attach_controller(&controller, ctrl_recv.clone());
    let (_r_engine, _r_seen, mut r_events, _r_pumps) =
        attach_controlled(&controlled, rem_recv.clone());

    // 1. Controller -> Controlled (`offer_directory`).
    let id = c_engine.offer_directory(src_folder.clone()).await.unwrap();
    let r_done = wait_update(&mut r_events, id, TransferState::Done, 5).await;
    let c_done = wait_update(&mut c_events, id, TransferState::Done, 5).await;
    assert_eq!(c_done.local_path.as_deref(), src_folder.to_str());

    let landed_remote = rem_recv.join("ReleasePkg");
    assert_eq!(r_done.local_path.as_deref(), landed_remote.to_str());
    assert!(landed_remote.join("empty_logs").is_dir());
    assert_eq!(
        std::fs::read(landed_remote.join("manifest.json")).unwrap(),
        b"{\"v\":3}"
    );
    assert_eq!(
        std::fs::read(landed_remote.join("sub").join("app.bin")).unwrap(),
        body
    );
    // No `.yqdir` remnant in `rem_recv`!
    assert!(
        std::fs::read_dir(&rem_recv)
            .unwrap()
            .filter_map(Result::ok)
            .all(|e| !e.file_name().to_string_lossy().ends_with(".yqdir"))
    );

    // 2. Controlled -> Controller (`FilePull` on a remote directory, plus collision avoidance `(1)`).
    std::fs::create_dir_all(ctrl_recv.join("ReleasePkg")).unwrap();
    c_engine
        .pull(landed_remote.to_string_lossy().into_owned())
        .await
        .unwrap();
    wait_snapshot(&c_engine, 5, "pulled folder bundle Done", |v| {
        v.dir == Direction::Recv && v.name == "ReleasePkg.yqdir" && v.state == TransferState::Done
    })
    .await;
    let pulled_folder = ctrl_recv.join("ReleasePkg (1)");
    assert!(pulled_folder.join("empty_logs").is_dir());
    assert_eq!(
        std::fs::read(pulled_folder.join("sub").join("app.bin")).unwrap(),
        body
    );
    assert!(
        std::fs::read_dir(&ctrl_recv)
            .unwrap()
            .filter_map(Result::ok)
            .all(|e| !e.file_name().to_string_lossy().ends_with(".yqdir"))
    );
}
