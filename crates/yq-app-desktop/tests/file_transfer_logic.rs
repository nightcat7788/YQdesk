//! 文件传输的应用侧逻辑（无窗口）：接收目录与被控端装配。测试只碰自己的
//! 临时目录；纯函数的用例不碰环境变量（与 `paths.rs` 同一形状）。

#[test]
fn the_receive_dir_follows_the_override() {
    // 纯函数（不碰环境变量）：override 在 → 就是它；否则 home\Downloads\YQdesk；
    // 两个都没有 → None。与 paths::data_dir_from 的测试同一形状。
    use std::path::PathBuf;
    let home = PathBuf::from("C:/Users/someone");
    // 没设环境变量：home 下的 Downloads\YQdesk
    assert_eq!(
        yq_app_desktop::file_transfer::receive_dir_from(Some(home.clone()), None),
        Some(home.join("Downloads").join("YQdesk"))
    );
    // 设了 YQDESK_DOWNLOAD_DIR：就是它，不再套 Downloads\YQdesk，也不要求 home 存在
    let pointed = PathBuf::from("D:/scratch/yq-downloads");
    assert_eq!(
        yq_app_desktop::file_transfer::receive_dir_from(
            None,
            Some(pointed.clone().into_os_string())
        ),
        Some(pointed)
    );
    // 两者都没有：没有目录可用
    assert_eq!(
        yq_app_desktop::file_transfer::receive_dir_from(None, None),
        None
    );
}

// ===== Task 10：接线（拖放过滤、历史后退）=====

use yq_app_desktop::file_transfer::{PathHistory, droppable_files};

#[test]
fn drops_pick_only_real_files() {
    // 纯函数（不碰环境变量）：从一次拖放的路径里挑出可发送的普通文件——
    // 目录与不存在项剔除，去重，次序保持。
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("a.txt");
    std::fs::write(&f, b"x").unwrap();
    let d = dir.path().join("sub");
    std::fs::create_dir(&d).unwrap();
    assert_eq!(
        droppable_files(&[f.clone(), d, dir.path().join("missing")]),
        vec![f.clone()]
    );
    assert!(
        droppable_files(&[f.clone(), f]).len() == 1,
        "duplicates removed"
    );
}

/// 裁决 R-2B-13：「返回」是历史后退。历史攒的是每次进入前来路（栈）：
/// 返回弹出上一条来路；空历史不可后退（按钮灰），弹空后也不动。
#[test]
fn back_after_two_enters_returns_to_the_first_path() {
    let mut history = PathHistory::default();
    assert!(!history.can_back(), "空历史不可后退（按钮该是灰的）");
    assert_eq!(history.back(), None, "空历史的后退不动");
    // 用户在起点进入了第一个路径，又从那里进入第二个路径。
    history.push("C:\\a");
    history.push("C:\\a\\first");
    assert!(history.can_back());
    assert_eq!(
        history.back().as_deref(),
        Some("C:\\a\\first"),
        "两次进入后返回，应落在第一个进入的路径"
    );
    assert_eq!(history.back().as_deref(), Some("C:\\a"));
    assert!(!history.can_back(), "弹空后回到不可后退");
    assert_eq!(history.back(), None);
}

// ===== 修复波：裁决 R-2B-14 的行序（纯函数钉住）=====

use yq_app_desktop::file_transfer::ordered_transfer_rows;
// TransferState 已在下面的 Task 11 段落引入；这里只补行序测试要的两个名。
use yq_core::file::{Direction, TransferView};

/// 随机的传输 id 不再决定先后：行序函数按引擎的入队序号 `queue_seq` 稳
/// 定排——等待行在列表里的先后就是用户排队的先后。喂进去的次序故意打
/// 乱，id 也恰好与入队次序相反：按 id 排会得出正好相反的列表。
#[test]
fn the_row_order_function_sorts_by_the_queue_seq_not_the_random_ids() {
    let view = |name: &str, id: u8, seq: u64| TransferView {
        id: [id; 16],
        name: name.into(),
        dir: Direction::Send,
        size: 3,
        done: 0,
        state: TransferState::Waiting,
        error: None,
        local_path: None,
        queue_seq: seq,
        is_folder: false,
    };
    // 先入队的 queue_seq 更小，而它的随机 id 恰好最大（次序与 id 相反）：
    // 按 id 排会得出正好倒过来的列表。
    let scrambled = vec![
        view("third", 1, 9),
        view("first", 3, 7),
        view("second", 2, 8),
    ];
    let ordered = ordered_transfer_rows(scrambled);
    let names: Vec<&str> = ordered.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(
        names,
        ["first", "second", "third"],
        "行序按 queue_seq 排，不是按 id：{ordered:?}"
    );
    let ids: Vec<u8> = ordered.iter().map(|v| v.id[0]).collect();
    assert_eq!(ids, [3, 2, 1], "行序与 id 的次序相反：排序没看 id");
}

// ===== Task 11：被控端装配（attach_controlled_files）=====

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tempfile::tempdir;
use tokio::sync::mpsc;
use yq_app_desktop::controlled::attach_controlled_files;
use yq_core::file::{FileEngine, FileEngineConfig, FileEvent, TransferState};
use yq_core::protocol::{ControlMessage, FEATURE_FILE_TRANSFER, permission};
use yq_core::testutil::{connected_pair_announcing, connected_pair_with_permission};
use yq_core::transport::Incoming;
use yq_core::transport::controlled::ControlledSession;
use yq_core::transport::controller::ControllerSession;

/// 被控端装配测试里引擎的配置：接收目录与浏览根都落在调用方给的目录
/// （临时目录）里，绝不碰真实的 Downloads 与用户主目录；授予位由装配函数
/// 按传入的授予填写。
fn test_cfg(dir: &std::path::Path) -> FileEngineConfig {
    FileEngineConfig {
        receive_dir: dir.to_path_buf(),
        browse_root: dir.to_path_buf(),
        granted_control: false,
    }
}

/// 双方手工宣告特性位并轮询等两端都记到账：`Features` 由会话的读任务记账、
/// 不进订阅广播（yq-core 引擎测试的 feature_pair 同款做法）。
async fn announce_file_feature(
    controlled: &Arc<ControlledSession>,
    controller: &Arc<ControllerSession>,
) {
    ControllerSession::send_control(
        controller,
        ControlMessage::Features {
            flags: FEATURE_FILE_TRANSFER,
        },
    )
    .await
    .unwrap();
    ControlledSession::send_control(
        controlled,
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
        assert!(Instant::now() < deadline, "特性宣告没有在两端记到账");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// 主控端一侧装配的返回：引擎、途经消息记录、事件流与两个泵任务的句柄。
type ControllerAttached = (
    Arc<FileEngine>,
    Arc<Mutex<Vec<ControlMessage>>>,
    mpsc::Receiver<FileEvent>,
    Vec<tokio::task::JoinHandle<()>>,
);

/// 主控端一侧的引擎装配（与 yq-core 引擎测试的 attach_controller 同形）：
/// 控制订阅泵 → `on_control`（途经消息记入 seen）、`next_file_stream` →
/// `on_stream`。返回引擎、途经消息记录、事件流与泵句柄。
fn attach_controller_files(
    session: &Arc<ControllerSession>,
    receive_dir: &std::path::Path,
) -> ControllerAttached {
    let (events_tx, events_rx) = mpsc::channel(64);
    let cfg = FileEngineConfig {
        receive_dir: receive_dir.to_path_buf(),
        browse_root: receive_dir.to_path_buf(),
        granted_control: true,
    };
    let engine = FileEngine::new(
        Arc::new(Arc::clone(session)),
        session.peer_features(),
        cfg,
        events_tx,
    )
    .expect("主控端引擎在 CONTROL 授予下必须启动");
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

/// 被控端的两条接线泵（与 controlled.rs 的接线臂同形）：控制订阅 →
/// `on_control`、`next_incoming` 的 `Incoming::File` 臂 → `on_stream`。
/// 返回泵句柄（测试收尾时中止——它们握着会话的 Arc）。
fn spawn_controlled_pumps(
    session: &Arc<ControlledSession>,
    engine: &Arc<FileEngine>,
) -> Vec<tokio::task::JoinHandle<()>> {
    let mut pumps = Vec::new();
    let mut sub = session.subscribe_control();
    let pump_engine = Arc::clone(engine);
    pumps.push(tokio::spawn(async move {
        loop {
            match sub.recv().await {
                Ok(msg) => pump_engine.on_control(&msg),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    }));
    let stream_session = Arc::clone(session);
    let stream_engine = Arc::clone(engine);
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
    pumps
}

/// 等事件流里谓词命中的事件（整体限时）。
async fn wait_event(
    events: &mut mpsc::Receiver<FileEvent>,
    secs: u64,
    what: &str,
    pred: impl Fn(&FileEvent) -> bool,
) -> FileEvent {
    tokio::time::timeout(Duration::from_secs(secs), async {
        loop {
            let event = events.recv().await.expect("事件通道在等待中关闭");
            if pred(&event) {
                return event;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("等{what}超时"))
}

/// 轮询途经消息记录，直到谓词命中（整体限时）；返回命中的克隆。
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

/// 轮询一侧 snapshot，直到名字为 `name` 的传输到达 `state`（整体限时）。
async fn wait_named_state(engine: &Arc<FileEngine>, name: &str, state: TransferState, secs: u64) {
    tokio::time::timeout(Duration::from_secs(secs), async {
        loop {
            let hit = engine
                .snapshot()
                .iter()
                .any(|v| v.name == name && v.state == state);
            if hit {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("等{name}到 {state:?} 超时"));
}

/// 限时订阅：`secs` 内一条消息都不该来（来了就把它的原文摆进失败信息）。
async fn assert_quiet(
    sub: &mut tokio::sync::broadcast::Receiver<ControlMessage>,
    secs: u64,
    what: &str,
) {
    if let Ok(msg) = tokio::time::timeout(Duration::from_secs(secs), sub.recv()).await {
        panic!("{what}: 收到了 {msg:?}");
    }
}

/// granted == CONTROL、双方宣告特性位：controller 引擎 browse(tempdir 里的
/// 路径) → 收到 FileListing；pull(该文件) → 收到 FileOffer → 传输完成，文
/// 件落地。
#[tokio::test]
async fn a_controlled_session_answers_browse_and_pull() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    announce_file_feature(&controlled, &controller).await;

    // 被控端供文件与浏览的根（临时目录）；主控端的接收目录另用一间。
    let served = tempdir().unwrap();
    let recv = tempdir().unwrap();
    let docs = served.path().join("docs");
    std::fs::create_dir(&docs).unwrap();
    let src = b"hello from the controlled side";
    std::fs::write(docs.join("hello.txt"), src).unwrap();

    // 装配（纯函数，真会话）：CONTROL + 特性位 → 引擎在。
    let engine = attach_controlled_files(&controlled, permission::CONTROL, test_cfg(served.path()))
        .expect("granted CONTROL 且对端宣告了特性位，必须起引擎");
    let pumps = spawn_controlled_pumps(&controlled, &engine);
    let (c_engine, c_seen, mut c_events, c_pumps) =
        attach_controller_files(&controller, recv.path());

    // browse：临时目录里的路径 → FileListing，条目里有 hello.txt。
    tokio::time::timeout(
        Duration::from_secs(5),
        c_engine.browse(docs.to_string_lossy().to_string()),
    )
    .await
    .expect("browse 超时")
    .unwrap();
    let listing = wait_event(&mut c_events, 5, "FileListing", |event| {
        matches!(event, FileEvent::Listing(_))
    })
    .await;
    let FileEvent::Listing(listing) = listing else {
        panic!("等来的是别的");
    };
    assert!(
        listing
            .entries
            .iter()
            .any(|entry| entry.name == "hello.txt"),
        "目录列表里没有 hello.txt：{:?}",
        listing.entries
    );

    // pull：收到 FileOffer，传输完成，文件落地且逐字节相等。
    tokio::time::timeout(
        Duration::from_secs(5),
        c_engine.pull(docs.join("hello.txt").to_string_lossy().to_string()),
    )
    .await
    .expect("pull 超时")
    .unwrap();
    wait_seen(
        &c_seen,
        5,
        |m| matches!(m, ControlMessage::FileOffer { name, .. } if name.as_str() == "hello.txt"),
    )
    .await;
    wait_named_state(&c_engine, "hello.txt", TransferState::Done, 15).await;
    wait_named_state(&engine, "hello.txt", TransferState::Done, 15).await;
    assert_eq!(std::fs::read(recv.path().join("hello.txt")).unwrap(), src);

    for pump in pumps.iter().chain(c_pumps.iter()) {
        pump.abort();
    }
}

/// granted == VIEW 的对：同样的 pull 请求没有任何答复（1 s 内订阅不到
/// FileOffer/FileOpResult），接收目录无新文件。
#[tokio::test]
async fn a_view_only_session_starts_no_engine() {
    let (controlled, controller) = connected_pair_with_permission(permission::VIEW).await;
    announce_file_feature(&controlled, &controller).await;

    let served = tempdir().unwrap();
    let recv = tempdir().unwrap();
    std::fs::write(served.path().join("hello.txt"), b"hello").unwrap();

    // 只读会话：装配返回 None——引擎不存在，自然没有任何答复。
    assert!(
        attach_controlled_files(&controlled, permission::VIEW, test_cfg(served.path())).is_none(),
        "只读会话不能起文件引擎"
    );

    // 主控端发同样的 pull 请求；被控端静默。
    let (c_engine, _c_seen, _c_events, c_pumps) = attach_controller_files(&controller, recv.path());
    tokio::time::timeout(
        Duration::from_secs(5),
        c_engine.pull(
            served
                .path()
                .join("hello.txt")
                .to_string_lossy()
                .to_string(),
        ),
    )
    .await
    .expect("pull 超时")
    .unwrap();
    let mut sub = controller.subscribe_control();
    assert_quiet(&mut sub, 1, "只读会话答了文件请求").await;
    // 接收目录无新文件。
    assert_eq!(
        recv.path().read_dir().unwrap().count(),
        0,
        "只读会话的 pull 让接收目录多了文件"
    );

    for pump in c_pumps.iter() {
        pump.abort();
    }
}

/// 不宣告特性位的 CONTROL 对：FileBrowse 无答复。两端都不宣告（产品入口
/// 自 Task 8 起带着本位，所以不能用它组"静默对端"）。
#[tokio::test]
async fn a_session_without_the_feature_starts_no_engine() {
    let (controlled, controller) = connected_pair_announcing(permission::CONTROL, 0, 0).await;
    // 不发 Features。

    let served = tempdir().unwrap();
    assert!(
        attach_controlled_files(&controlled, permission::CONTROL, test_cfg(served.path()))
            .is_none(),
        "对端没宣告特性位也不能起文件引擎"
    );

    // 主控端直接发一条 FileBrowse（引擎自己的特性闸会就地拒发，所以要绕过
    // 引擎、走会话的显式固有路径）。
    ControllerSession::send_control(
        &controller,
        ControlMessage::FileBrowse {
            request_id: 7,
            path: String::new(),
        },
    )
    .await
    .unwrap();
    let mut sub = controller.subscribe_control();
    assert_quiet(&mut sub, 1, "没宣告特性位的被控端答了浏览").await;
}
