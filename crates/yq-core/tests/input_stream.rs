mod common;
use common::*;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;

use yq_core::input::InputStats;
use yq_core::protocol::{
    ALPN, CLIPBOARD_MAX_LEN, ClipboardMessage, ControlMessage, InputEvent, InputKind, MouseButton,
    StreamKind, encode_move_datagram, permission, read_clipboard, write_clipboard, write_input,
};
use yq_core::testutil::{
    connected_pair, connected_pair_with_permission, start_fake_input, wait_events,
};
use yq_core::transport::Incoming;

const TOKEN: [u8; 32] = [42; 32];

fn offer() -> yq_core::transport::controlled::VideoOffer {
    yq_core::transport::controlled::VideoOffer {
        display: yq_core::protocol::DisplayInfo {
            display_id: 0,
            width: 1920,
            height: 1080,
        },
        codec: yq_core::protocol::Codec::H264,
        width: 1920,
        height: 1080,
    }
}

fn key(seq: u32, down: bool) -> InputEvent {
    InputEvent {
        seq,
        t_ns: u64::from(seq),
        kind: if down {
            InputKind::KeyDown {
                scan: 0x1E,
                extended: false,
            }
        } else {
            InputKind::KeyUp {
                scan: 0x1E,
                extended: false,
            }
        },
    }
}

fn click(seq: u32, down: bool) -> InputEvent {
    InputEvent {
        seq,
        t_ns: u64::from(seq),
        kind: InputKind::MouseButton {
            button: MouseButton::Left,
            down,
            x: 32768,
            y: 32768,
        },
    }
}

#[tokio::test]
async fn receipt_requires_opt_in_and_successful_input_and_is_sent_only_once() {
    use yq_core::protocol::FEATURE_INPUT_RECEIPT;
    for (flags, fail, expected) in [
        (0, false, false),
        (FEATURE_INPUT_RECEIPT, true, false),
        (yq_core::protocol::FEATURE_INPUT_ECHO, true, false),
        (FEATURE_INPUT_RECEIPT, false, true),
    ] {
        let (host, client) =
            yq_core::testutil::connected_pair_announcing(permission::CONTROL, flags, 0).await;
        let mut rx = client.subscribe_control();
        let (injector, task) = start_fake_input(&host);
        if fail {
            injector.fail_everything();
        }
        let mut stream = client.open_raw_uni(StreamKind::Input as u8).await.unwrap();
        let release = InputEvent {
            seq: 1,
            t_ns: 1,
            kind: InputKind::ReleaseAll,
        };
        write_input(&mut stream, &release).await.unwrap();
        if !fail {
            wait_events(&injector, 1).await;
            assert!(
                tokio::time::timeout(Duration::from_millis(100), rx.recv())
                    .await
                    .is_err()
            );
        }
        for event in [key(2, true), key(3, false)] {
            write_input(&mut stream, &event).await.unwrap();
        }
        stream.finish().unwrap();
        let stats = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(stats.injected, if fail { 0 } else { 3 });
        if expected {
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(2), rx.recv())
                    .await
                    .unwrap()
                    .unwrap(),
                ControlMessage::FirstInputApplied
            );
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(150), rx.recv())
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn events_reach_the_injector_in_order_and_release_on_end() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let (injector, task) = start_fake_input(&controlled);
    let mut stream = controller
        .open_raw_uni(StreamKind::Input as u8)
        .await
        .unwrap();
    for event in [key(1, true), click(2, true), click(3, false), key(4, false)] {
        write_input(&mut stream, &event).await.unwrap();
    }
    wait_events(&injector, 4).await;
    assert_eq!(
        injector.events(),
        [
            InputKind::KeyDown {
                scan: 0x1E,
                extended: false
            },
            InputKind::MouseButton {
                button: MouseButton::Left,
                down: true,
                x: 32768,
                y: 32768
            },
            InputKind::MouseButton {
                button: MouseButton::Left,
                down: false,
                x: 32768,
                y: 32768
            },
            InputKind::KeyUp {
                scan: 0x1E,
                extended: false
            },
        ]
    );
    // 流一结束，注入器就释放全部按键，然后任务才返回。
    stream.finish().unwrap();
    let stats = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("the input run did not end within 10s")
        .unwrap()
        .unwrap();
    assert_eq!(
        stats,
        InputStats {
            injected: 4,
            skipped_stale: 0,
            failed: 0
        }
    );
    assert_eq!(injector.events().last(), Some(&InputKind::ReleaseAll));
}

#[tokio::test]
async fn a_view_only_session_refuses_input_and_clipboard_streams_both_ways() {
    let (controlled, controller) = connected_pair().await; // 只读会话
    assert_eq!(controlled.granted(), permission::VIEW);
    // 被控端这边有人在收流（产品里就是输入通道的取流循环）。
    let watcher = tokio::spawn({
        let controlled = Arc::clone(&controlled);
        async move {
            let mut handed_out = 0;
            while let Ok(Some(_)) =
                tokio::time::timeout(Duration::from_secs(10), controlled.next_incoming())
                    .await
                    .expect("next_incoming did not return within 10s")
            {
                handed_out += 1;
            }
            handed_out
        }
    });
    // 一个不守规矩的只读主控端：照样发输入流和剪贴板流。
    let mut input = controller
        .open_raw_uni(StreamKind::Input as u8)
        .await
        .unwrap();
    write_input(&mut input, &key(1, true)).await.unwrap();
    let mut clip = controller
        .open_raw_uni(StreamKind::Clipboard as u8)
        .await
        .unwrap();
    write_clipboard(&mut clip, &ClipboardMessage::Text("hi".into()))
        .await
        .unwrap();
    // 两条都被停掉、各记了一笔。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while controlled.refused_streams() < 2 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        controlled.refused_streams(),
        2,
        "the streams were not refused"
    );
    watcher.abort();
    for stream in [&mut input, &mut clip] {
        let stopped = tokio::time::timeout(Duration::from_secs(2), stream.stopped()).await;
        assert!(
            matches!(stopped, Ok(Ok(Some(_)))),
            "a stream was not stopped: {stopped:?}"
        );
    }
    // 只读会话自己也不往外发剪贴板。
    let refused = controlled
        .send_clipboard(&ClipboardMessage::Text("no".into()))
        .await;
    assert!(
        refused.is_err(),
        "a view-only session opened a clipboard stream"
    );
}

#[tokio::test]
async fn the_controlled_side_stops_a_video_shard_stream_as_an_old_peer_would() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    // 被控端这边有人在收流。
    let watcher = tokio::spawn({
        let controlled = Arc::clone(&controlled);
        async move {
            while let Ok(Some(_)) =
                tokio::time::timeout(Duration::from_secs(10), controlled.next_incoming())
                    .await
                    .expect("next_incoming did not return within 10s")
            {}
        }
    });
    // 分片流只从被控端发往主控端。主控端开出来的一条，被控端当成不认识的种类
    // 停掉并记一笔——旧构建就是这样，新构建对这条方向的流必须一样。
    let mut shards = controller
        .open_raw_uni(StreamKind::VideoShard as u8)
        .await
        .unwrap();
    shards.write_all(b"junk").await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while controlled.refused_streams() < 1 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        controlled.refused_streams(),
        1,
        "the shard stream was not refused"
    );
    let stopped = tokio::time::timeout(Duration::from_secs(2), shards.stopped()).await;
    assert!(
        matches!(stopped, Ok(Ok(Some(_)))),
        "the shard stream was not stopped: {stopped:?}"
    );
    // 停掉它不碍事：后面一条正常的输入流照常到达。收流的人先退干净，免得
    // 抢走输入流。
    watcher.abort();
    let _ = watcher.await;
    let (injector, _task) = start_fake_input(&controlled);
    let mut input = controller
        .open_raw_uni(StreamKind::Input as u8)
        .await
        .unwrap();
    write_input(&mut input, &key(1, true)).await.unwrap();
    wait_events(&injector, 1).await;
    assert_eq!(
        injector.events(),
        [InputKind::KeyDown {
            scan: 0x1E,
            extended: false
        }]
    );
    assert_eq!(controlled.refused_streams(), 1);
}

#[tokio::test]
async fn oversized_clipboard_frame_is_refused_without_allocating() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let mut bad = controller
        .open_raw_uni(StreamKind::Clipboard as u8)
        .await
        .unwrap();
    bad.write_all(&(CLIPBOARD_MAX_LEN as u32 + 1).to_le_bytes())
        .await
        .unwrap();
    // 第二条流是好的，会话没有因为第一条坏流而断。
    let mut good = controller
        .open_raw_uni(StreamKind::Clipboard as u8)
        .await
        .unwrap();
    write_clipboard(&mut good, &ClipboardMessage::Text("fine".into()))
        .await
        .unwrap();
    let Some(Incoming::Clipboard(mut first)) =
        tokio::time::timeout(Duration::from_secs(10), controlled.next_incoming())
            .await
            .expect("the first incoming stream did not arrive within 10s")
            .unwrap()
    else {
        panic!("expected a clipboard stream")
    };
    assert!(matches!(
        read_clipboard(&mut first).await,
        Err(yq_core::protocol::FrameError::TooLarge)
    ));
    let _ = first.stop(0u32.into());
    let Some(Incoming::Clipboard(mut second)) =
        tokio::time::timeout(Duration::from_secs(10), controlled.next_incoming())
            .await
            .expect("the second incoming stream did not arrive within 10s")
            .unwrap()
    else {
        panic!("expected a clipboard stream")
    };
    assert_eq!(
        read_clipboard(&mut second).await.unwrap(),
        ClipboardMessage::Text("fine".into())
    );
}

#[tokio::test]
async fn stale_moves_are_dropped_newer_clicks_still_apply() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let mut stream = controller
        .open_raw_uni(StreamKind::Input as u8)
        .await
        .unwrap();
    let (injector, _task) = start_fake_input(&controlled);
    let move_to = |seq: u32, x: u16| {
        controller
            .send_raw_datagram(Bytes::copy_from_slice(&encode_move_datagram(
                seq,
                u64::from(seq),
                x,
                0,
            )))
            .unwrap();
    };
    move_to(1, 100);
    wait_events(&injector, 1).await;
    // 点击（序号 3）先到，随后才到的是一个迟到的位移（序号 2）。
    write_input(&mut stream, &click(3, true)).await.unwrap();
    wait_events(&injector, 2).await;
    move_to(2, 200);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        injector.events(),
        [
            InputKind::MouseMove { x: 100, y: 0 },
            InputKind::MouseButton {
                button: MouseButton::Left,
                down: true,
                x: 32768,
                y: 32768
            },
        ]
    );
}

/// 输入任务被中止（future 在 await 上被丢弃）也要把按住的键放开：
/// 释放挂在注入器的 Drop 守卫上，取消落在哪个 await 上都绕不过它。
#[tokio::test]
async fn an_aborted_run_input_still_releases() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let (injector, task) = start_fake_input(&controlled);
    let mut stream = controller
        .open_raw_uni(StreamKind::Input as u8)
        .await
        .unwrap();
    write_input(&mut stream, &key(1, true)).await.unwrap();
    wait_events(&injector, 1).await; // 键已按住
    task.abort();
    // 被丢弃的 future 的守卫必须补上 ReleaseAll。
    wait_events(&injector, 2).await;
    assert_eq!(
        injector.events(),
        [
            InputKind::KeyDown {
                scan: 0x1E,
                extended: false
            },
            InputKind::ReleaseAll,
        ]
    );
}

#[tokio::test]
async fn injection_failures_are_counted_not_fatal() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let (injector, task) = start_fake_input(&controlled);
    injector.fail_everything();
    let mut stream = controller
        .open_raw_uni(StreamKind::Input as u8)
        .await
        .unwrap();
    for event in [key(1, true), key(2, false)] {
        write_input(&mut stream, &event).await.unwrap();
    }
    stream.finish().unwrap();
    let stats = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("the input run did not end within 10s")
        .unwrap()
        .unwrap();
    assert_eq!(
        stats,
        InputStats {
            injected: 0,
            skipped_stale: 0,
            failed: 2
        }
    );
    assert_eq!(injector.events(), [InputKind::ReleaseAll]);
}

#[tokio::test]
async fn a_control_session_sends_one_clipboard_stream_per_message() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        yq_core::transport::controlled::accept_controller(&controlled, TOKEN, offer(), false)
            .await
            .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    // 握手之后是两条回复：先 Authorizing，再 Welcome（Task 2）。
    let (_send, _recv, first, reply) =
        hello_and_two_replies(&conn, TOKEN, permission::CONTROL).await;
    assert!(matches!(first, ControlMessage::Authorizing));
    assert!(matches!(
        reply,
        ControlMessage::Welcome {
            granted: permission::CONTROL,
            ..
        }
    ));
    let yq_core::transport::controlled::AcceptOutcome::Session(remote) =
        tokio::time::timeout(Duration::from_secs(10), session)
            .await
            .expect("the accept task did not finish within 10s")
            .unwrap()
    else {
        panic!("expected a session")
    };
    remote
        .send_clipboard(&ClipboardMessage::Text("one".into()))
        .await
        .unwrap();
    remote
        .send_clipboard(&ClipboardMessage::Text("two".into()))
        .await
        .unwrap();
    for expected in ["one", "two"] {
        let mut recv = tokio::time::timeout(Duration::from_secs(10), conn.accept_uni())
            .await
            .expect("the clipboard stream did not arrive within 10s")
            .unwrap();
        let mut kind = [0u8; 1];
        recv.read_exact(&mut kind).await.unwrap();
        assert_eq!(kind[0], StreamKind::Clipboard as u8);
        assert_eq!(
            read_clipboard(&mut recv).await.unwrap(),
            ClipboardMessage::Text(expected.into())
        );
    }
}

/// 计划 3A Task 8：起了头却到不了底的输入帧必须在 `INPUT_BODY_READ_BOUND`
/// 内收场，不能让输入循环永远停在 `read_exact` 里。
#[tokio::test]
async fn a_frame_that_starts_but_never_finishes_ends_the_run_within_the_bound() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let (injector, task) = start_fake_input(&controlled);
    let mut stream = controller
        .open_raw_uni(StreamKind::Input as u8)
        .await
        .unwrap();
    write_input(&mut stream, &key(1, true)).await.unwrap();
    wait_events(&injector, 1).await;
    // 声明 100 字节却不发帧体，保持流打开。
    stream.write_all(&100u32.to_le_bytes()).await.unwrap();
    let stats = tokio::time::timeout(
        yq_core::protocol::INPUT_BODY_READ_BOUND + Duration::from_secs(2),
        task,
    )
    .await
    .expect("run_input stalled on a truncated input frame")
    .unwrap()
    .unwrap();
    assert_eq!(stats.injected, 1);
    assert!(injector.events().contains(&InputKind::ReleaseAll));
}

/// 计划 3A Task 8：流结束后即使连接保持打开、没有任何数据报，
/// `run_input` 也必须在有界时间内收尾退出。
#[tokio::test]
async fn the_input_run_ends_promptly_even_while_datagrams_park() {
    let (controlled, controller) = connected_pair_with_permission(permission::CONTROL).await;
    let (_injector, task) = start_fake_input(&controlled);
    let mut stream = controller
        .open_raw_uni(StreamKind::Input as u8)
        .await
        .unwrap();
    stream.finish().unwrap();
    let _stats = tokio::time::timeout(
        yq_core::input::DATAGRAM_POLL * 2 + Duration::from_secs(2),
        task,
    )
    .await
    .expect("run_input did not exit promptly after the input stream closed")
    .unwrap()
    .unwrap();
}
