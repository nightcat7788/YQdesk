//! 文件传输的会话钩子（Task 4）：`StreamKind::File` 的流在两个会话里的路由。
//! 特性位宣告了 `FEATURE_FILE_TRANSFER` 才交钩子（主控端 `next_file_stream`、
//! 被控端 `Incoming::File`），没宣告的一律当未知 kind 停掉。引擎本身是
//! Task 5，本文件的后续用例往里追加。

use std::sync::Arc;
use std::time::{Duration, Instant};

use yq_core::protocol::{ControlMessage, FEATURE_FILE_TRANSFER, StreamKind, permission};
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
