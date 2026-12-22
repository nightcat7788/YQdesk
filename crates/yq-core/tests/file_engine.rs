//! 文件传输的会话钩子（Task 4）：`StreamKind::File` 的流在两个会话里的路由。
//! 特性位宣告了 `FEATURE_FILE_TRANSFER` 才交钩子（主控端 `next_file_stream`、
//! 被控端 `Incoming::File`），没宣告的一律当未知 kind 停掉。引擎本身是
//! Task 5，本文件的后续用例往里追加。

use std::path::PathBuf;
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
use yq_core::testutil::{connected_pair, connected_pair_with_permission};
use yq_core::transport::Incoming;
use yq_core::transport::controlled::ControlledSession;
use yq_core::transport::controller::ControllerSession;

/// 两个手工宣告特性位的回环会话：`ControlMessage::Features { flags:
/// FEATURE_FILE_TRANSFER }` 在会话建立之后由双方各发一条（与地基任务的
/// 约定一致——`our_features()` 仍是 0，Task 8 才打开）。用
/// `connected_pair_with_permission(permission::CONTROL)`：被控端侧的
/// `Incoming::File` 有 granted == CONTROL 的闸（与输入/剪贴板同一道），
/// VIEW 对交不出文件流。
async fn feature_pair() -> (Arc<ControlledSession>, Arc<ControllerSession>) {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    controlled
        .send_control(ControlMessage::Features {
            flags: FEATURE_FILE_TRANSFER,
        })
        .await
        .unwrap();
    controller
        .send_control(ControlMessage::Features {
            flags: FEATURE_FILE_TRANSFER,
        })
        .await
        .unwrap();
    // Features 由会话的读取任务记账、不进订阅广播：轮询两端的
    // peer_features 直到都看到对端的宣告（2 s 上限，超时即失败）。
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

/// 没宣告特性位的对端（普通 `connected_pair()`）开的 File 流两头都得停：
/// 主控端的 `next_file_stream()` 1 s 内没有任何结果，被控端的
/// `next_incoming()` 交不出 `Incoming::File`、refused 计数前进。
#[tokio::test]
async fn a_file_stream_from_a_silent_peer_is_stopped() {
    let (controlled, controller) = connected_pair().await;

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

/// 主控端一侧的引擎装配：控制订阅泵 → `on_control`（途经消息记入 seen）、
/// `next_file_stream` 泵 → `on_stream`。返回引擎、消息记录与事件流。
fn attach_controller(
    session: &Arc<ControllerSession>,
    receive_dir: PathBuf,
) -> (
    Arc<FileEngine>,
    Arc<Mutex<Vec<ControlMessage>>>,
    mpsc::Receiver<FileEvent>,
) {
    let peer = session.peer_features();
    let (events_tx, events_rx) = mpsc::channel(64);
    let cfg = FileEngineConfig {
        receive_dir: receive_dir.clone(),
        browse_root: receive_dir,
    };
    let engine = FileEngine::new(Arc::new(Arc::clone(session)), peer, cfg, events_tx);
    let seen = Arc::new(Mutex::new(Vec::new()));
    // 控制泵：订阅到的每条消息先记账再喂引擎。
    let mut sub = session.subscribe_control();
    let pump_engine = Arc::clone(&engine);
    let pump_seen = Arc::clone(&seen);
    tokio::spawn(async move {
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
    });
    // 流泵：钩子交来的每条 File 流喂引擎。
    let stream_session = Arc::clone(session);
    let stream_engine = Arc::clone(&engine);
    tokio::spawn(async move {
        while let Ok(Some(recv)) =
            tokio::time::timeout(Duration::from_secs(30), stream_session.next_file_stream()).await
        {
            stream_engine.on_stream(recv);
        }
    });
    (engine, seen, events_rx)
}

/// 被控端一侧的引擎装配：控制订阅泵 → `on_control`、
/// `next_incoming` 的 `Incoming::File` 臂 → `on_stream`。
fn attach_controlled(
    session: &Arc<ControlledSession>,
    receive_dir: PathBuf,
) -> (
    Arc<FileEngine>,
    Arc<Mutex<Vec<ControlMessage>>>,
    mpsc::Receiver<FileEvent>,
) {
    let peer = session.peer_features();
    let (events_tx, events_rx) = mpsc::channel(64);
    let cfg = FileEngineConfig {
        receive_dir: receive_dir.clone(),
        browse_root: receive_dir,
    };
    let engine = FileEngine::new(Arc::new(Arc::clone(session)), peer, cfg, events_tx);
    let seen = Arc::new(Mutex::new(Vec::new()));
    // 控制泵：订阅到的每条消息先记账再喂引擎。
    let mut sub = session.subscribe_control();
    let pump_engine = Arc::clone(&engine);
    let pump_seen = Arc::clone(&seen);
    tokio::spawn(async move {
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
    });
    // 流泵：被控端按 `next_incoming` 分派，File 流喂引擎。
    let stream_session = Arc::clone(session);
    let stream_engine = Arc::clone(&engine);
    tokio::spawn(async move {
        loop {
            match tokio::time::timeout(Duration::from_secs(30), stream_session.next_incoming())
                .await
            {
                Ok(Ok(Some(Incoming::File(recv)))) => stream_engine.on_stream(recv),
                Ok(Ok(Some(_))) => continue,
                Ok(Ok(None)) | Ok(Err(_)) | Err(_) => break,
            }
        }
    });
    (engine, seen, events_rx)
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
    let path = src_dir.path().join("travel.bin");
    let src = synthetic_bytes(3 * 1024 * 1024 + 137);
    std::fs::write(&path, &src).unwrap();

    let (c_engine, c_seen, mut c_events) =
        attach_controller(&controller, scratch.path().to_path_buf());
    let (r_engine, r_seen, _r_events) =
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
    let got = std::fs::read(recv_dir.path().join("travel.bin")).unwrap();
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
        |m| matches!(m, ControlMessage::FileOffer { name, .. } if name.as_str() == "travel.bin"),
    )
    .await;
    wait_seen(&c_seen, 2, |m| {
        matches!(m, ControlMessage::FileAnswer { accepted: true, .. })
    })
    .await;
    wait_seen(&c_seen, 2, |m| matches!(m, ControlMessage::FileDone { .. })).await;
}

/// 没宣告特性位的对端：`offer` 本地就回 `FeatureOff`，
/// 网络上订阅不到任何文件消息。
#[tokio::test]
async fn an_offer_without_the_feature_is_refused_locally() {
    let (controlled, controller) = connected_pair().await;
    let src_dir = tempdir().unwrap();
    let scratch = tempdir().unwrap();
    let path = src_dir.path().join("tiny.bin");
    std::fs::write(&path, b"x").unwrap();

    let (events_tx, _events) = mpsc::channel(64);
    let engine = FileEngine::new(
        Arc::new(Arc::clone(&controller)),
        controller.peer_features(), // 空：对端什么都没宣告
        FileEngineConfig {
            receive_dir: scratch.path().to_path_buf(),
            browse_root: scratch.path().to_path_buf(),
        },
        events_tx,
    );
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
    let (r_engine, _r_seen, _r_events) =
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

/// 第一条传输稳定在途时再 offer 第二条：收端回 FileAnswer 否 + Busy，
/// 第一条照常完成，第二条在发送端 Failed(Busy)。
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

    let (c_engine, c_seen, mut c_events) =
        attach_controller(&controller, scratch.path().to_path_buf());
    let (r_engine, _r_seen, _r_events) =
        attach_controlled(&controlled, recv_dir.path().to_path_buf());

    let id1 = tokio::time::timeout(Duration::from_secs(2), c_engine.offer(f1.clone()))
        .await
        .expect("offer 超时")
        .unwrap();
    // 暂停武装在 FileAnswer 到达之前：发送任务一起步就停住，
    // 第一条稳定在途，第二条撞上 Busy 而不是赛跑。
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
    // 收端回 Busy。
    wait_seen(&c_seen, 2, |m| {
        matches!(
            m,
            ControlMessage::FileAnswer {
                transfer_id,
                accepted: false,
                reason: Some(FileReject::Busy),
                ..
            } if *transfer_id == id2
        )
    })
    .await;
    // 第二条在发送端 Failed(Busy)。
    let failed = wait_update(&mut c_events, id2, TransferState::Failed, 2).await;
    assert_eq!(failed.error.as_deref(), Some("Busy"));

    // 放行第一条，照常完成。
    c_engine.set_paused(Some(id1), false);
    wait_update(&mut c_events, id1, TransferState::Done, 5).await;
    assert_eq!(
        std::fs::read(recv_dir.path().join("first.bin")).unwrap(),
        bytes1
    );
    assert!(
        !recv_dir.path().join("second.bin").exists(),
        "第二条不应落地"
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
            .any(|v| v.id == id2 && v.state == TransferState::Failed)
    );
    let r_snap = r_engine.snapshot();
    assert_eq!(r_snap.len(), 1);
    assert_eq!(r_snap[0].id, id1);
    assert_eq!(r_snap[0].state, TransferState::Done);
}

/// browse("") → 对端（browse_root = tempdir）回 FileListing，按 Task 3 的
/// 排序（同为文件按名字升序）；不存在的路径 → error 非空、条目为空。
#[tokio::test]
async fn browse_answers_with_a_listing() {
    let (controlled, controller) = feature_pair().await;
    let root = tempdir().unwrap();
    std::fs::write(root.path().join("b.txt"), b"2").unwrap();
    std::fs::write(root.path().join("a.txt"), b"1").unwrap();
    let (_r_engine, _r_seen, _r_events) = attach_controlled(&controlled, root.path().to_path_buf());
    let scratch = tempdir().unwrap();
    let (c_engine, _c_seen, mut c_events) =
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

    let (sender, _s_seen, mut s_events) =
        attach_controlled(&controlled, scratch.path().to_path_buf());
    let (receiver, _r_seen, mut r_events) =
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
    let (_s_engine, _s_seen, _s_events) =
        attach_controlled(&controlled, scratch.path().to_path_buf());
    // 发起侧：主控端（收目录 = tempdir，收下的文件逐字节校验）。
    let (p_engine, p_seen, _p_events) =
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
            if p_engine
                .snapshot()
                .iter()
                .any(|v| v.id == id && v.state == TransferState::Done)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("pull 出的传输没有走完");
    assert_eq!(
        std::fs::read(recv_dir.path().join("pulled.bin")).unwrap(),
        src
    );
}
