use std::sync::Arc;
use std::time::Duration;

use yq_core::protocol::{
    ControlMessage, DisplayEntry, DisplayInfo, FLAG_KEYFRAME, FrameHeader, InputEvent, InputKind,
    MouseButton, QualityTier, ReceiverReport, StreamKind, StreamReport, decode_move_datagram,
    permission, read_input,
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
    let Some(Incoming::Input(mut stream)) =
        tokio::time::timeout(Duration::from_secs(10), controlled.next_incoming())
            .await
            .expect("the input stream did not arrive within 10s")
            .unwrap()
    else {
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
        tokio::time::timeout(Duration::from_secs(10), controller.next_clipboard())
            .await
            .expect("the clipboard message did not arrive within 10s"),
        Some(yq_core::protocol::ClipboardMessage::Text("hi".into()))
    );
    let frame = tokio::time::timeout(Duration::from_secs(10), controller.next_frame_stream())
        .await
        .expect("the video stream did not arrive within 10s")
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

/// 一条恰好在 2 ms 合并窗口边界上到达的位移：它立刻发出时，更早的那个
/// 挂起位移必须被丢掉（新的取代旧的），不能再排到它后面发出去。
/// 修复前的失败形态：新位移先上线路，旧位移随后跟着出去，被控端的过期
/// 规则把它数进 skipped_stale。多轮重复，把抛硬币式的唤醒次序摊平。
#[tokio::test]
async fn a_boundary_move_is_not_followed_by_an_older_one() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let (injector, task) = start_fake_input(&controlled);
    let input = stream_only_input(&controller).await;
    for r in 0..40u32 {
        let base = r * 10;
        let m = |k: u16| InputEvent {
            seq: base + u32::from(k),
            t_ns: u64::from(base + u32::from(k)),
            kind: InputKind::MouseMove {
                x: (base + u32::from(k)) as u16,
                y: 0,
            },
        };
        input.send(m(1)).unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await; // A 写出，合并窗口挂起
        input.send(m(2)).unwrap();
        tokio::time::sleep(Duration::from_millis(1)).await; // B 落进窗口，被扣下
        // 阻住运行时线程：B 的发稿时限到点，写任务却醒不了。
        std::thread::sleep(Duration::from_millis(3));
        // C 在时限已熟、队列已就绪的同一时刻排进队列，写任务醒来二选一。
        input.send(m(3)).unwrap();
        tokio::time::sleep(Duration::from_millis(7)).await; // 窗口收尾
    }
    tokio::time::sleep(Duration::from_millis(100)).await; // 最后一轮的挂起（若有）也要走到线上
    drop(input);
    let stats = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("the input run did not end within 10s")
        .unwrap()
        .unwrap();
    assert_eq!(
        stats.skipped_stale, 0,
        "an older coalesced move followed a newer one on the wire: {stats:?}"
    );
    let xs: Vec<u16> = injector
        .events()
        .iter()
        .filter_map(|kind| match kind {
            InputKind::MouseMove { x, .. } => Some(*x),
            _ => None,
        })
        .collect();
    assert!(
        xs.windows(2).all(|pair| pair[1] > pair[0]),
        "the injector saw a mouse move go backwards: {xs:?}"
    );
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
    tokio::time::timeout(Duration::from_secs(10), controller.wait_closed())
        .await
        .expect("the session did not close within 10s");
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
    tokio::time::timeout(Duration::from_secs(10), controller.wait_closed())
        .await
        .expect("the session did not close within 10s");
    let first = controller.open_input().await.unwrap_err();
    let second = controller.open_input().await.unwrap_err();
    assert!(matches!(&first, SessionError::Open(reason) if !reason.contains("already open")));
    assert!(matches!(&second, SessionError::Open(reason) if !reason.contains("already open")));
}

/// 只读会话里，裸的 `SetSpeakerMute` 与 `SetClipboardSync` 同一条核心规则：
/// 不广播、按拒收计数。应用的接线拦不住所有未来订阅者，权威拦口在核心的
/// 读任务里（Task 8 的评审 SF-C，本 wave 落地）。
#[tokio::test]
async fn a_view_only_sessions_raw_set_speaker_mute_is_not_broadcast() {
    let (controlled, controller) = connected_pair().await;
    let mut rx = controlled.subscribe_control();
    controller
        .send_control(ControlMessage::SetSpeakerMute {
            muted: true,
            restore_on_end: true,
        })
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(800), async {
            loop {
                match rx.recv().await {
                    Ok(ControlMessage::SetSpeakerMute { .. }) => {
                        panic!("SetSpeakerMute reached a view-only session's subscriber")
                    }
                    Ok(_) => continue, // 别的控制消息（时钟、报告）
                    Err(e) => panic!("the control broadcast ended: {e}"),
                }
            }
        })
        .await
        .is_err(),
        "a view-only session broadcast SetSpeakerMute"
    );
    // 被拒的静音计入拒收流。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while controlled.refused_streams() < 1 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        controlled.refused_streams(),
        1,
        "the refused mute was not counted"
    );
}

/// 可控会话里，`SetSpeakerMute` 照常广播（只读拦口只拦只读会话的）。
#[tokio::test]
async fn a_controllable_sessions_set_speaker_mute_is_broadcast() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let mut rx = controlled.subscribe_control();
    controller
        .send_control(ControlMessage::SetSpeakerMute {
            muted: true,
            restore_on_end: false,
        })
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Ok(ControlMessage::SetSpeakerMute { muted, .. })) => {
                assert!(muted);
                break;
            }
            Ok(Ok(_)) => continue, // 别的控制消息（时钟、报告）
            Ok(Err(e)) => panic!("the control broadcast ended: {e}"),
            Err(_) => panic!("SetSpeakerMute did not arrive within 2 s"),
        }
    }
    assert_eq!(controlled.refused_streams(), 0);
}

/// 被控端发的 `DisplayList` 由核心记存，晚来的消费者读
/// [`ControllerSession::last_display_list`]，不依赖广播有没有赶上订阅
/// （Task 9 的评审；广播本身照旧投递给已有的订阅者）。
#[tokio::test]
async fn the_last_display_list_is_stored_for_late_consumers() {
    let (controlled, controller) = connected_pair().await;
    let mut rx = controller.subscribe_control();
    let entry = DisplayEntry::new(
        DisplayInfo {
            display_id: 0,
            width: 1920,
            height: 1080,
        },
        "YQ test display".to_string(),
        -1920,
        0,
        60_000,
        1500,
    );
    let displays = vec![entry.clone()];
    controlled
        .send_control(ControlMessage::DisplayList {
            displays: displays.clone(),
        })
        .await
        .unwrap();
    // 已有订阅者照常从广播收到它。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Ok(ControlMessage::DisplayList { displays: got })) => {
                assert_eq!(got, displays);
                break;
            }
            Ok(Ok(_)) => continue, // 别的控制消息（时钟、报告）
            Ok(Err(e)) => panic!("the control broadcast ended: {e}"),
            Err(_) => panic!("DisplayList did not arrive within 2 s"),
        }
    }
    // 订阅之后才来的消费者读核心记存的最后一份清单。
    let _ = controller.subscribe_control();
    assert_eq!(
        controller.last_display_list(),
        Some(displays),
        "the stored list reads the same after the broadcast was consumed"
    );
}

/// View-only sessions enforce an explicit control-message allowlist in
/// `ControlledSession::read_task`: `SetVideoPaused`, `SelectDisplay`, and
/// `SetQualityTier` are all refused and counted, while `KeyframeRequest`,
/// `ReceiverReport`, and `StreamReport` still flow through.
#[tokio::test]
async fn view_only_read_task_allowlist_blocks_video_display_quality_and_allows_reports() {
    let (controlled, controller) = connected_pair().await;
    let mut rx = controlled.subscribe_control();

    controller
        .send_control(ControlMessage::SetVideoPaused { paused: true })
        .await
        .unwrap();
    controller
        .send_control(ControlMessage::SelectDisplay { display_id: 1 })
        .await
        .unwrap();
    controller
        .send_control(ControlMessage::SetQualityTier {
            tier: QualityTier::Original,
        })
        .await
        .unwrap();
    // Allowlisted read-only control messages sent right after act as a fence.
    controller
        .send_control(ControlMessage::KeyframeRequest { after_seq: 42 })
        .await
        .unwrap();
    controller
        .send_control(ControlMessage::ReceiverReport(ReceiverReport {
            received: 10,
            decoded: 10,
            dropped_stale: 0,
            late: 0,
            last_decoded_seq: 10,
        }))
        .await
        .unwrap();
    controller
        .send_control(ControlMessage::StreamReport(StreamReport {
            completed_bytes: 4096,
            late_holed: 0,
            late_starved: 0,
            last_keyframe_seq: 1,
            fec_recovered: 0,
            parity_bytes: 0,
        }))
        .await
        .unwrap();

    let mut saw_kf = false;
    let mut saw_rr = false;
    let mut saw_sr = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !(saw_kf && saw_rr && saw_sr) {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Ok(ControlMessage::KeyframeRequest { after_seq: 42 })) => saw_kf = true,
            Ok(Ok(ControlMessage::ReceiverReport(r))) if r.received == 10 => saw_rr = true,
            Ok(Ok(ControlMessage::StreamReport(s))) if s.completed_bytes == 4096 => saw_sr = true,
            Ok(Ok(
                ControlMessage::SetVideoPaused { .. }
                | ControlMessage::SelectDisplay { .. }
                | ControlMessage::SetQualityTier { .. },
            )) => panic!("non-allowlisted control message leaked through permission::VIEW"),
            Ok(Ok(_)) => continue,
            Ok(Err(e)) => panic!("control broadcast ended: {e}"),
            Err(_) => panic!("allowlisted control messages did not arrive in time"),
        }
    }

    assert_eq!(
        controlled.refused_streams(),
        3,
        "SetVideoPaused, SelectDisplay, and SetQualityTier must each increment refused_streams"
    );
}
