mod common;
use std::sync::Arc;
use std::time::Duration;

use yq_core::protocol::{
    ControlMessage, FLAG_KEYFRAME, FrameHeader, InputEvent, InputKind, MouseButton, StreamKind,
    decode_move_datagram, permission, read_input,
};
use yq_core::testutil::{
    connected_pair, connected_pair_with_permission, settle_clock, start_fake_input, wait_events,
};
use yq_core::transport::Incoming;
use yq_core::transport::controlled::SessionError;
use yq_core::transport::controller::{ControllerSession, InputOptions};

fn r#move(seq: u32, x: u16) -> InputEvent {
    InputEvent {
        seq,
        t_ns: u64::from(seq),
        kind: InputKind::MouseMove { x, y: 0 },
    }
}

fn click(seq: u32) -> InputEvent {
    InputEvent {
        seq,
        t_ns: u64::from(seq),
        kind: InputKind::MouseButton {
            button: MouseButton::Left,
            down: true,
            x: 1,
            y: 1,
        },
    }
}

/// 不走数据报的发送器：所有事件都按顺序进流，断言可以写成精确的序列。
async fn stream_only_input(
    session: &Arc<ControllerSession>,
) -> yq_core::transport::controller::InputSender {
    session
        .open_input_with(InputOptions {
            moves_on_datagrams: false,
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn moves_are_merged_and_a_click_flushes_the_latest() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let (injector, _task) = start_fake_input(&controlled);
    let input = stream_only_input(&controller).await;
    for event in [r#move(1, 10), r#move(2, 20), r#move(3, 30), click(4)] {
        input.send(event).unwrap();
    }
    wait_events(&injector, 3).await;
    assert_eq!(
        injector.events(),
        [
            InputKind::MouseMove { x: 10, y: 0 },
            InputKind::MouseMove { x: 30, y: 0 }, // 第二、三个位移只发最新的那个
            InputKind::MouseButton {
                button: MouseButton::Left,
                down: true,
                x: 1,
                y: 1
            },
        ]
    );
}

#[tokio::test]
async fn release_all_drops_pending_moves_and_goes_at_once() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let (injector, _task) = start_fake_input(&controlled);
    let input = stream_only_input(&controller).await;
    for event in [
        r#move(1, 10),
        r#move(2, 20),
        InputEvent {
            seq: 3,
            t_ns: 3,
            kind: InputKind::ReleaseAll,
        },
    ] {
        input.send(event).unwrap();
    }
    wait_events(&injector, 2).await;
    assert_eq!(
        injector.events(),
        [InputKind::MouseMove { x: 10, y: 0 }, InputKind::ReleaseAll,]
    );
}

#[tokio::test]
async fn moves_travel_as_datagrams_when_the_peer_supports_them() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    // 先开输入流再取流：产品的真实顺序（控制器先 open_input，被控端才取
    // 得到流），反过来等待会永远等不到（分派裁决，见任务报告）。
    let input = controller.open_input().await.unwrap();
    let Some(Incoming::Input(mut stream)) = controlled.next_incoming().await.unwrap() else {
        panic!("expected the input stream")
    };
    input.send(r#move(7, 1234)).unwrap();
    let datagram = tokio::time::timeout(Duration::from_secs(2), controlled.read_raw_datagram())
        .await
        .expect("no datagram within 2 s")
        .expect("the connection ended");
    assert_eq!(
        decode_move_datagram(&datagram).map(|m| (m.seq, m.x, m.y)),
        Some((7, 1234, 0))
    );
    // 流上没有位移帧。
    assert!(
        tokio::time::timeout(Duration::from_millis(100), read_input(&mut stream))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn video_and_clipboard_streams_reach_their_callers() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    controlled
        .send_clipboard(&yq_core::protocol::ClipboardMessage::Text("hi".into()))
        .await
        .unwrap();
    let mut video = controlled
        .open_video(&FrameHeader {
            seq: 7,
            capture_ns: 7,
            codec: 0,
            flags: FLAG_KEYFRAME,
            display_id: 0,
            width: 1920,
            height: 1080,
            payload_len: 1,
        })
        .await
        .unwrap();
    video.write_payload(&[7]).await.unwrap();
    video.finish().unwrap();
    assert_eq!(
        controller.next_clipboard().await,
        Some(yq_core::protocol::ClipboardMessage::Text("hi".into()))
    );
    let frame = controller
        .next_frame_stream()
        .await
        .unwrap()
        .expect("video stream");
    assert_eq!(frame.header.seq, 7);
}

#[tokio::test]
async fn a_broken_clipboard_stream_does_not_stall_video() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    // 声称 2 MiB 的剪贴板帧：超过了上限，分派任务必须停掉这条流并继续。
    let mut bad = controlled
        .open_raw_uni(StreamKind::Clipboard as u8)
        .await
        .unwrap();
    bad.write_all(&(2 * 1024 * 1024u32).to_le_bytes())
        .await
        .unwrap();
    let mut video = controlled
        .open_video(&FrameHeader {
            seq: 8,
            capture_ns: 8,
            codec: 0,
            flags: FLAG_KEYFRAME,
            display_id: 0,
            width: 1920,
            height: 1080,
            payload_len: 1,
        })
        .await
        .unwrap();
    video.write_payload(&[8]).await.unwrap();
    video.finish().unwrap();
    let frame = tokio::time::timeout(Duration::from_secs(2), controller.next_frame_stream())
        .await
        .expect("video stalled behind a broken clipboard stream")
        .unwrap()
        .expect("video stream");
    assert_eq!(frame.header.seq, 8);
    assert!(
        tokio::time::timeout(Duration::from_millis(200), controller.next_clipboard())
            .await
            .is_err()
    );
}

/// 剪贴板流只发了 kind 字节就停住：分派任务不能被它卡住，视频要照常到位。
#[tokio::test]
async fn a_stalled_clipboard_stream_does_not_stall_video() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let stalled = controlled
        .open_raw_uni(StreamKind::Clipboard as u8)
        .await
        .unwrap();
    let mut video = controlled
        .open_video(&FrameHeader {
            seq: 9,
            capture_ns: 9,
            codec: 0,
            flags: FLAG_KEYFRAME,
            display_id: 0,
            width: 1920,
            height: 1080,
            payload_len: 1,
        })
        .await
        .unwrap();
    video.write_payload(&[9]).await.unwrap();
    video.finish().unwrap();
    let frame = tokio::time::timeout(Duration::from_secs(2), controller.next_frame_stream())
        .await
        .expect("video stalled behind a clipboard stream that only sent its kind byte")
        .unwrap()
        .expect("video stream");
    assert_eq!(frame.header.seq, 9);
    let _ = stalled; // 停住的流随会话收尾一起消失
}

/// 视频流只发了 kind 字节、帧头永远不来：这条流要被跳过，后面的视频照常路由。
#[tokio::test]
async fn a_video_stream_whose_header_stalls_is_skipped() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let stalled = controlled
        .open_raw_uni(StreamKind::Video as u8)
        .await
        .unwrap();
    let mut video = controlled
        .open_video(&FrameHeader {
            seq: 10,
            capture_ns: 10,
            codec: 0,
            flags: FLAG_KEYFRAME,
            display_id: 0,
            width: 1920,
            height: 1080,
            payload_len: 1,
        })
        .await
        .unwrap();
    video.write_payload(&[10]).await.unwrap();
    video.finish().unwrap();
    // 产品里帧头的上限是几秒（HEADER_READ_TIMEOUT）：停住的流在那之前占着
    // 分派任务，到点被停掉、跳过，之后的视频照常到位。
    let frame = tokio::time::timeout(Duration::from_secs(8), controller.next_frame_stream())
        .await
        .expect("a video stream whose frame header stalls parked the dispatcher past its bound")
        .unwrap()
        .expect("video stream");
    assert_eq!(frame.header.seq, 10);
    let _ = stalled; // 停住的流随会话收尾一起消失
}

/// 只读会话里，裸的 `SetClipboardSync` 不能穿过通用控制路径到达订阅者：
/// 被控端不广播它，按拒收计数并告警——保证留在核心里。
#[tokio::test]
async fn a_view_only_sessions_raw_set_clipboard_sync_is_not_broadcast() {
    let (controlled, controller) = connected_pair().await;
    let mut rx = controlled.subscribe_control();
    controller
        .send_control(ControlMessage::SetClipboardSync { enabled: true })
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(800), async {
            loop {
                match rx.recv().await {
                    Ok(ControlMessage::SetClipboardSync { .. }) => {
                        panic!("SetClipboardSync reached a view-only session's subscriber")
                    }
                    Ok(_) => continue, // 别的控制消息（时钟、报告）
                    Err(e) => panic!("the control broadcast ended: {e}"),
                }
            }
        })
        .await
        .is_err(),
        "a view-only session broadcast SetClipboardSync"
    );
    // 被拒的开关计入拒收流。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while controlled.refused_streams() < 1 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        controlled.refused_streams(),
        1,
        "the refused switch was not counted"
    );
}

/// 可控会话里，`SetClipboardSync` 照常广播（T3 只拦只读会话的）。
#[tokio::test]
async fn a_controllable_sessions_set_clipboard_sync_is_broadcast() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let mut rx = controlled.subscribe_control();
    controller
        .send_control(ControlMessage::SetClipboardSync { enabled: true })
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Ok(ControlMessage::SetClipboardSync { enabled })) => {
                assert!(enabled);
                break;
            }
            Ok(Ok(_)) => continue, // 别的控制消息（时钟、报告）
            Ok(Err(e)) => panic!("the control broadcast ended: {e}"),
            Err(_) => panic!("SetClipboardSync did not arrive within 2 s"),
        }
    }
    assert_eq!(controlled.refused_streams(), 0);
}

#[tokio::test]
async fn the_clipboard_switch_reaches_the_controlled_side() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    settle_clock(&controller).await;
    let mut control = controlled.subscribe_control();
    controller.set_clipboard_sync(false).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(left, control.recv()).await {
            Ok(Ok(ControlMessage::SetClipboardSync { enabled })) => {
                assert!(!enabled);
                break;
            }
            Ok(_) => continue, // 别的控制消息（时钟、报告）
            Err(_) => panic!("SetClipboardSync did not arrive within 2 s"),
        }
    }
}

#[tokio::test]
async fn the_input_stream_can_be_opened_once() {
    let (_controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    controller.open_input().await.unwrap();
    let err = controller.open_input().await.unwrap_err();
    assert!(matches!(err, SessionError::Open(reason) if reason.contains("already open")));
}

#[tokio::test]
async fn sending_after_the_session_ended_is_an_error() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let input = controller.open_input().await.unwrap();
    controlled.close().await;
    controller.wait_closed().await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        match input.send(click(1)) {
            Err(SessionError::Closed) => break,
            Err(e) => panic!("unexpected error: {e}"),
            Ok(()) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok(()) => panic!("send still succeeded 2 s after the session ended"),
        }
    }
}

/// 只读到 VIEW 的会话：三条发送路径（输入流、剪贴板流、剪贴板开关）都在
/// 主控端核心里被拒绝，不靠被控端停流兜底，也没有任何流发出去。
#[tokio::test]
async fn a_view_only_controller_sends_no_input_and_no_clipboard() {
    let (controlled, controller) = connected_pair().await;
    let err = controller.open_input().await.unwrap_err();
    assert!(matches!(err, SessionError::Open(reason) if reason.contains("view-only session")));
    let err = controller
        .send_clipboard(&yq_core::protocol::ClipboardMessage::Text("hi".into()))
        .await
        .unwrap_err();
    assert!(matches!(err, SessionError::Open(reason) if reason.contains("view-only session")));
    let err = controller.set_clipboard_sync(true).await.unwrap_err();
    assert!(matches!(err, SessionError::Open(reason) if reason.contains("view-only session")));
    // 被控端既没有收到要停掉的流（refused 仍是 0），也等不到任何新流。
    assert_eq!(controlled.refused_streams(), 0);
    assert!(
        tokio::time::timeout(Duration::from_millis(300), controlled.next_incoming())
            .await
            .is_err()
    );
}

/// 连接断开后 open_uni 必然失败：失败的打开不算"已经打开"，一次性标志被
/// 放开，重试报的仍是同样的打开失败。
#[tokio::test]
async fn a_failed_open_can_be_retried_without_already_open() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    controlled.close().await;
    controller.wait_closed().await;
    let first = controller.open_input().await.unwrap_err();
    let second = controller.open_input().await.unwrap_err();
    assert!(matches!(&first, SessionError::Open(reason) if !reason.contains("already open")));
    assert!(matches!(&second, SessionError::Open(reason) if !reason.contains("already open")));
}
