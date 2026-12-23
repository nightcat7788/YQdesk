mod common;
use common::*;
use iroh::SecretKey;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use yq_core::clock::monotonic_ns;
use yq_core::pin::*;
use yq_core::protocol::*;
use yq_core::ticket::*;
use yq_core::transport::NodeEndpoint;
use yq_core::transport::controlled::*;
use yq_core::transport::controller::*;

const TOKEN: [u8; 32] = [42; 32];

fn offer() -> VideoOffer {
    VideoOffer {
        display: DisplayInfo {
            display_id: 0,
            width: 1920,
            height: 1080,
        },
        codec: Codec::H264,
        width: 1920,
        height: 1080,
    }
}

async fn accept_and_ticket(
    controlled: &NodeEndpoint,
) -> (tokio::task::JoinHandle<AcceptOutcome>, String) {
    let ticket = new_ticket(controlled.addr.clone(), TOKEN, TICKET_TTL).unwrap();
    let text = ticket.encode_to_string();
    let t = tokio::spawn({
        let controlled = controlled.clone();
        async move {
            accept_controller(&controlled, TOKEN, offer(), false)
                .await
                .unwrap()
        }
    });
    (t, text)
}

/// Opens a video stream on the controlled side and writes one payload byte.
async fn push_frame(remote: &ControlledSession, seq: u64, flags: u8, payload: u8) {
    let header = FrameHeader {
        seq,
        capture_ns: seq,
        codec: 0,
        flags,
        display_id: 0,
        width: 1920,
        height: 1080,
        payload_len: 1,
    };
    let mut w = remote.open_video(&header).await.unwrap();
    w.write_payload(&[payload]).await.unwrap();
    w.finish().unwrap();
}

#[tokio::test]
async fn connect_via_ticket_gets_welcome_and_streams_video() {
    let (controlled, controller) = build_pair().await;
    let (accepted, text) = accept_and_ticket(&controlled).await;
    let ticket = Ticket::decode_from_string(&text).unwrap();
    let session = connect_controller(&controller, &ticket, test_caps(), permission::VIEW, None)
        .await
        .unwrap();
    let AcceptOutcome::Session(remote) = accepted.await.unwrap() else {
        panic!("expected a session")
    };
    assert_eq!(session.remote_id(), ticket.addr.id);
    assert_eq!(
        session.welcome(),
        Welcome {
            version: PROTOCOL_VERSION,
            display: offer().display,
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            granted: permission::VIEW,
        }
    );
    for seq in 0..3u64 {
        push_frame(
            &remote,
            seq,
            if seq == 0 { FLAG_KEYFRAME } else { 0 },
            seq as u8,
        )
        .await;
    }
    for seq in 0..3u64 {
        let frame = session
            .next_frame_stream()
            .await
            .unwrap()
            .expect("frame stream");
        assert_eq!(frame.header.seq, seq);
        assert_eq!(
            frame
                .read_payload(Instant::now() + Duration::from_secs(5))
                .await
                .unwrap(),
            vec![seq as u8]
        );
    }
    remote.close().await;
    session.wait_closed().await;
    assert!(session.next_frame_stream().await.unwrap().is_none());
}

/// 裸对端用 v1 `Welcome` 的字节回答 v2 `Hello`：主控端必须报版本错误。
/// （被控端方向的 v1 `Hello` 由 controlled_session 的
/// `version_1_hello_is_rejected_with_version` 钉死，这里是反方向。）
#[tokio::test]
async fn version_1_welcome_is_refused_with_a_version_error() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    // 裸对端：答完 Authorizing，再发一条 version = 1 的 Welcome。
    let responder = tokio::spawn(async move {
        let incoming = controlled.endpoint.accept().await.unwrap();
        let accepting = incoming.accept().unwrap();
        let conn = accepting.await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        assert!(matches!(
            read_control(&mut recv).await.unwrap(),
            ControlMessage::Hello { .. }
        ));
        write_control(&mut send, &ControlMessage::Authorizing)
            .await
            .unwrap();
        write_control(
            &mut send,
            &ControlMessage::Welcome {
                version: 1,
                display: DisplayInfo {
                    display_id: 0,
                    width: 1920,
                    height: 1080,
                },
                codec: Codec::H264.as_u8(),
                width: 1920,
                height: 1080,
                granted: permission::VIEW,
            },
        )
        .await
        .unwrap();
        // 写完别急着丢端点：句柄一掉，没打包出去的答复跟着被丢。主控端
        // 读完版本错误就会关连接，等它关（有限时间）再收尾。
        let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
    });
    let ticket = new_ticket(addr, TOKEN, TICKET_TTL).unwrap();
    let err = connect_controller(&controller, &ticket, test_caps(), permission::CONTROL, None)
        .await
        .unwrap_err();
    responder.await.unwrap();
    assert!(
        matches!(&err, ConnectError::Handshake(msg) if msg.contains("version 1")),
        "a v1 Welcome must be refused with the version error: {err:?}"
    );
}

#[tokio::test]
async fn second_controller_is_told_busy() {
    let (controlled, controller) = build_pair().await;
    let (accepted, text) = accept_and_ticket(&controlled).await;
    let ticket = Ticket::decode_from_string(&text).unwrap();
    let session = connect_controller(&controller, &ticket, test_caps(), permission::VIEW, None)
        .await
        .unwrap();
    let AcceptOutcome::Session(remote) = accepted.await.unwrap() else {
        panic!("expected a session")
    };

    // 被控端再次受理，busy = true
    let second = tokio::spawn({
        let controlled = controlled.clone();
        async move {
            accept_controller(&controlled, TOKEN, offer(), true)
                .await
                .unwrap()
        }
    });
    let err = connect_controller(&controller, &ticket, test_caps(), permission::VIEW, None)
        .await
        .unwrap_err();
    assert!(matches!(err, ConnectError::Busy));
    assert!(matches!(second.await.unwrap(), AcceptOutcome::Busy));

    // 第一条会话不受影响
    push_frame(&remote, 0, FLAG_KEYFRAME, 9).await;
    let frame = session
        .next_frame_stream()
        .await
        .unwrap()
        .expect("frame stream");
    assert_eq!(frame.header.seq, 0);
    assert_eq!(
        frame
            .read_payload(Instant::now() + Duration::from_secs(5))
            .await
            .unwrap(),
        vec![9]
    );
}

#[tokio::test]
async fn expired_ticket_is_refused_without_dialing() {
    let (controlled, controller) = build_pair().await;
    let ticket = new_ticket(controlled.addr.clone(), TOKEN, Duration::ZERO).unwrap();
    std::thread::sleep(Duration::from_millis(5));
    let err = connect_controller(&controller, &ticket, test_caps(), permission::VIEW, None)
        .await
        .unwrap_err();
    assert!(matches!(err, ConnectError::Expired));
}

#[tokio::test]
async fn identity_pin_is_enforced() {
    let (controlled, controller) = build_pair().await;
    let dir = tempfile::tempdir().unwrap();
    let pins = PinStore::open(dir.path()).unwrap();
    let (accepted, text) = accept_and_ticket(&controlled).await;
    let ticket = Ticket::decode_from_string(&text).unwrap();
    let session = connect_controller(
        &controller,
        &ticket,
        test_caps(),
        permission::VIEW,
        Some((&pins, "pc")),
    )
    .await
    .unwrap();
    let AcceptOutcome::Session(_remote) = accepted.await.unwrap() else {
        panic!("expected a session")
    };
    // 第一次连接以 New 通过，之后 check 变成 Known
    assert_eq!(pins.check("pc", &ticket.addr.id).unwrap(), PinCheck::Known);

    // 把 "pc" 的记录换成另一把公钥
    let path = dir.path().join("pinned_nodes.json");
    let text = std::fs::read_to_string(&path).unwrap();
    let mut map: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&text).unwrap();
    let impostor = SecretKey::generate().public();
    map.insert("pc".to_string(), serde_json::to_value(impostor).unwrap());
    std::fs::write(&path, serde_json::to_string(&map).unwrap()).unwrap();
    drop(session);

    // 第二次连接被拒：QUIC 层仍需有人 accept 握手才能完成
    let quic_accept = tokio::spawn({
        let controlled = controlled.clone();
        async move {
            if let Some(incoming) = controlled.endpoint.accept().await
                && let Ok(accepting) = incoming.accept()
            {
                let _ = accepting.await;
            }
        }
    });
    let err = connect_controller(
        &controller,
        &ticket,
        test_caps(),
        permission::VIEW,
        Some((&pins, "pc")),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ConnectError::IdentityChanged { .. }));
    let _ = quic_accept.await;
}

#[tokio::test]
async fn unknown_stream_kind_is_skipped() {
    let (controlled, controller) = build_pair().await;
    let (accepted, text) = accept_and_ticket(&controlled).await;
    let ticket = Ticket::decode_from_string(&text).unwrap();
    let session = connect_controller(&controller, &ticket, test_caps(), permission::VIEW, None)
        .await
        .unwrap();
    let AcceptOutcome::Session(remote) = accepted.await.unwrap() else {
        panic!("expected a session")
    };

    // 一条首字节不认识（9）的流，后面跟着一条正常的视频流
    let mut raw = remote.open_raw_uni(9).await.unwrap();
    raw.write_all(b"junk").await.unwrap();
    raw.finish().unwrap();
    push_frame(&remote, 7, FLAG_KEYFRAME, 7).await;

    let frame = session
        .next_frame_stream()
        .await
        .unwrap()
        .expect("video stream");
    assert_eq!(frame.header.seq, 7);
    assert_eq!(
        frame
            .read_payload(Instant::now() + Duration::from_secs(5))
            .await
            .unwrap(),
        vec![7]
    );
}

#[tokio::test]
async fn a_kind_beyond_video_shard_is_stopped() {
    let (controlled, controller) = build_pair().await;
    let (accepted, text) = accept_and_ticket(&controlled).await;
    let ticket = Ticket::decode_from_string(&text).unwrap();
    let session = connect_controller(&controller, &ticket, test_caps(), permission::VIEW, None)
        .await
        .unwrap();
    let AcceptOutcome::Session(remote) = accepted.await.unwrap() else {
        panic!("expected a session")
    };

    // 一条首字节比分片流（5）更后（6）的流，后面跟着一条正常的视频流
    let mut raw = remote.open_raw_uni(6).await.unwrap();
    raw.write_all(b"junk").await.unwrap();
    push_frame(&remote, 8, FLAG_KEYFRAME, 8).await;

    let stopped = tokio::time::timeout(Duration::from_secs(2), raw.stopped()).await;
    assert!(
        matches!(stopped, Ok(Ok(Some(_)))),
        "the stream of kind 6 was not stopped: {stopped:?}"
    );
    let frame = session
        .next_frame_stream()
        .await
        .unwrap()
        .expect("video stream");
    assert_eq!(frame.header.seq, 8);
    assert_eq!(
        frame
            .read_payload(Instant::now() + Duration::from_secs(5))
            .await
            .unwrap(),
        vec![8]
    );
}

#[tokio::test]
async fn late_frame_is_stopped() {
    let (controlled, controller) = build_pair().await;
    let (accepted, text) = accept_and_ticket(&controlled).await;
    let ticket = Ticket::decode_from_string(&text).unwrap();
    let session = connect_controller(&controller, &ticket, test_caps(), permission::VIEW, None)
        .await
        .unwrap();
    let AcceptOutcome::Session(remote) = accepted.await.unwrap() else {
        panic!("expected a session")
    };

    // 负载一直不写，读到截止时刻就是 Late
    let header = FrameHeader {
        seq: 1,
        capture_ns: 1,
        codec: 0,
        flags: 0,
        display_id: 0,
        width: 1920,
        height: 1080,
        payload_len: 100,
    };
    let mut writer = remote.open_video(&header).await.unwrap();
    let frame = session
        .next_frame_stream()
        .await
        .unwrap()
        .expect("frame stream");
    let err = frame
        .read_payload(Instant::now() + Duration::from_millis(50))
        .await
        .unwrap_err();
    assert!(matches!(err, FrameReadError::Late));
    // 被控端在 2 秒内观察到流被停止
    let stopped = tokio::time::timeout(Duration::from_secs(2), writer.stopped())
        .await
        .unwrap()
        .unwrap();
    assert!(stopped.is_some());
}

#[tokio::test]
async fn ping_pong_fills_the_clock_view() {
    let (controlled, controller) = build_pair().await;
    let (accepted, text) = accept_and_ticket(&controlled).await;
    let ticket = Ticket::decode_from_string(&text).unwrap();
    let session = connect_controller(&controller, &ticket, test_caps(), permission::VIEW, None)
        .await
        .unwrap();
    let AcceptOutcome::Session(_remote) = accepted.await.unwrap() else {
        panic!("expected a session")
    };

    // 20 次 Ping，间隔 20 ms；后台每秒一次的 Ping 太慢，先手动喂样本
    for _ in 0..20 {
        session
            .send_control(ControlMessage::Ping { t1: monotonic_ns() })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;

    let rtt = session.clock().rtt_ns.expect("rtt known");
    assert!(rtt < 5_000_000, "rtt {rtt} ns should be under 5 ms");

    let off1 = session.clock().offset_ns.expect("offset known");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let off2 = session.clock().offset_ns.expect("offset known");
    assert!(
        off1.abs_diff(off2) < 1_000_000,
        "offset moved {off1} -> {off2} within 200 ms"
    );
}

#[tokio::test]
async fn oversized_payload_len_is_refused_without_allocating() {
    let (controlled, controller) = build_pair().await;
    let (accepted, text) = accept_and_ticket(&controlled).await;
    let ticket = Ticket::decode_from_string(&text).unwrap();
    let session = connect_controller(&controller, &ticket, test_caps(), permission::VIEW, None)
        .await
        .unwrap();
    let AcceptOutcome::Session(remote) = accepted.await.unwrap() else {
        panic!("expected a session")
    };

    // 一条 payload_len 声明到顶（u32::MAX）的视频流，不写负载
    let oversized = FrameHeader {
        seq: 1,
        capture_ns: 1,
        codec: 0,
        flags: 0,
        display_id: 0,
        width: 1920,
        height: 1080,
        payload_len: u32::MAX,
    };
    let mut bad = remote.open_video(&oversized).await.unwrap();

    // 后面跟着一条正常的视频流
    push_frame(&remote, 2, FLAG_KEYFRAME, 2).await;

    // 主控端跳过超限流，拿到的是正常帧，负载照常读回
    let frame = session
        .next_frame_stream()
        .await
        .unwrap()
        .expect("video stream");
    assert_eq!(frame.header.seq, 2);
    assert_eq!(
        frame
            .read_payload(Instant::now() + Duration::from_secs(5))
            .await
            .unwrap(),
        vec![2]
    );
    // 超限流在 2 秒内被停止
    let stopped = tokio::time::timeout(Duration::from_secs(2), bad.stopped())
        .await
        .unwrap()
        .unwrap();
    assert!(stopped.is_some());
}

#[tokio::test]
async fn authorizing_extends_the_wait_and_ends_in_a_result() {
    let (controlled, controller) = build_pair().await;
    let ticket = new_ticket(controlled.addr.clone(), TOKEN, TICKET_TTL).unwrap();
    let accepted = tokio::spawn(async move {
        accept_controller_with(&controlled, TOKEN, offer(), false, |_| async {
            tokio::time::sleep(Duration::from_millis(600)).await;
            Decision::Allow(permission::VIEW)
        })
        .await
        .unwrap()
    });
    let told = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&told);
    // 连接上界 300 ms：提示花了 600 ms，没有延长等待的话这里早就超时了。
    let session = connect_controller_within(
        &controller,
        &ticket,
        test_caps(),
        permission::CONTROL,
        None,
        Duration::from_millis(300),
        Duration::from_secs(5),
        move || flag.store(true, Ordering::SeqCst),
        our_features(),
    )
    .await
    .unwrap();
    assert!(
        told.load(Ordering::SeqCst),
        "the controller was not told the remote is asking"
    );
    assert_eq!(session.permission(), permission::VIEW);
    let AcceptOutcome::Session(_remote) = accepted.await.unwrap() else {
        panic!("expected a session")
    };
}

#[tokio::test]
async fn a_refused_prompt_is_a_rejected_connect() {
    let (controlled, controller) = build_pair().await;
    let ticket = new_ticket(controlled.addr.clone(), TOKEN, TICKET_TTL).unwrap();
    let accepted = tokio::spawn(async move {
        accept_controller_with(&controlled, TOKEN, offer(), false, |_| async {
            Decision::Reject(RejectReason::Unauthorized)
        })
        .await
        .unwrap()
    });
    let err = connect_controller(&controller, &ticket, test_caps(), permission::CONTROL, None)
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ConnectError::Rejected(RejectReason::Unauthorized)
    ));
    assert!(matches!(
        accepted.await.unwrap(),
        AcceptOutcome::Rejected(RejectReason::Unauthorized)
    ));
}

#[tokio::test]
async fn a_prompt_that_never_ends_times_out() {
    let (controlled, controller) = build_pair().await;
    let ticket = new_ticket(controlled.addr.clone(), TOKEN, TICKET_TTL).unwrap();
    let accepted = tokio::spawn(async move {
        accept_controller_with_within(
            &controlled,
            TOKEN,
            offer(),
            false,
            Duration::from_secs(5),
            Duration::from_secs(10), // 被控端自己还没放弃
            |_| std::future::pending::<Decision>(),
            our_features(),
        )
        .await
    });
    let started = Instant::now();
    let err = connect_controller_within(
        &controller,
        &ticket,
        test_caps(),
        permission::CONTROL,
        None,
        Duration::from_millis(300),
        Duration::from_millis(400),
        || {},
        our_features(),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, ConnectError::AuthorizeTimeout));
    assert!(started.elapsed() >= Duration::from_millis(400));
    drop(accepted);
}
