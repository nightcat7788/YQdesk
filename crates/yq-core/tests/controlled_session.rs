mod common;
use common::*;
use std::sync::Arc;
use std::time::Duration;
use yq_core::protocol::*;
use yq_core::transport::controlled::*;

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

#[tokio::test]
async fn valid_hello_gets_welcome() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        accept_controller(&controlled, TOKEN, offer(), false)
            .await
            .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_, _, reply) = raw_hello(&conn, TOKEN).await;
    assert_eq!(
        reply,
        ControlMessage::Welcome {
            version: PROTOCOL_VERSION,
            display: DisplayInfo {
                display_id: 0,
                width: 1920,
                height: 1080
            },
            codec: 0,
            width: 1920,
            height: 1080,
            granted: permission::VIEW,
        }
    );
    let AcceptOutcome::Session(session) = session.await.unwrap() else {
        panic!("expected a session")
    };
    assert_eq!(session.remote_id(), controller.addr.id);
    assert_eq!(session.capabilities(), &test_caps());
    assert_eq!(session.permission(), permission::VIEW);
}

#[tokio::test]
async fn version_1_hello_is_rejected_with_version() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        accept_controller(&controlled, TOKEN, offer(), false)
            .await
            .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    write_control(
        &mut send,
        &ControlMessage::Hello {
            version: 1,
            token: TOKEN,
            capabilities: test_caps(),
            permission: permission::VIEW,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        read_control(&mut recv).await.unwrap(),
        ControlMessage::Reject {
            reason: RejectReason::Version
        }
    );
    assert!(matches!(
        session.await.unwrap(),
        AcceptOutcome::Rejected(RejectReason::Version)
    ));
}

#[tokio::test]
async fn bad_token_gets_reject() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        accept_controller(&controlled, TOKEN, offer(), false)
            .await
            .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_, mut recv, reply) = raw_hello(&conn, [7; 32]).await;
    assert_eq!(
        reply,
        ControlMessage::Reject {
            reason: RejectReason::BadToken
        }
    );
    // 拒绝是最后一句话：特性协商只跟在 Welcome 后面，绝不跟在 Reject 后面。
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), read_control(&mut recv)).await,
        Ok(Err(ControlReadError::Closed))
    ));
    conn.close(0u32.into(), b"");
    assert!(matches!(
        session.await.unwrap(),
        AcceptOutcome::Rejected(RejectReason::BadToken)
    ));
}

#[tokio::test]
async fn busy_when_flag_set() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        accept_controller(&controlled, TOKEN, offer(), true)
            .await
            .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_, mut recv, reply) = raw_hello(&conn, TOKEN).await;
    assert_eq!(reply, ControlMessage::Busy);
    // Busy 是最后一句话：特性协商只跟在 Welcome 后面，绝不跟在 Busy 后面。
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), read_control(&mut recv)).await,
        Ok(Err(ControlReadError::Closed))
    ));
    conn.close(0u32.into(), b"");
    assert!(matches!(session.await.unwrap(), AcceptOutcome::Busy));
}

#[tokio::test]
async fn ping_is_answered_with_pong() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        accept_controller(&controlled, TOKEN, offer(), false)
            .await
            .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (mut send, mut recv, _) = raw_hello(&conn, TOKEN).await;
    write_control(&mut send, &ControlMessage::Ping { t1: 42 })
        .await
        .unwrap();
    // Welcome 之后跟着一条 Features（特性协商）；读到 Pong 为止。
    let pong = loop {
        let msg = tokio::time::timeout(Duration::from_secs(5), read_control(&mut recv))
            .await
            .expect("the Pong never arrived")
            .unwrap();
        if let ControlMessage::Pong { t1: 42, t2, t3 } = msg {
            assert!(t2 <= t3);
            break msg;
        }
    };
    assert!(matches!(pong, ControlMessage::Pong { .. }));
    session.await.unwrap();
}

#[tokio::test]
async fn video_stream_carries_header_and_payload() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        match accept_controller(&controlled, TOKEN, offer(), false)
            .await
            .unwrap()
        {
            AcceptOutcome::Session(s) => s,
            _ => panic!("expected a session"),
        }
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let _ = raw_hello(&conn, TOKEN).await;
    let session = session.await.unwrap();
    let header = FrameHeader {
        seq: 3,
        capture_ns: 99,
        codec: 0,
        flags: FLAG_KEYFRAME,
        display_id: 0,
        width: 1920,
        height: 1080,
        payload_len: 3,
    };
    let mut writer = session.open_video(&header).await.unwrap();
    writer.write_payload(b"abc").await.unwrap();
    writer.finish().unwrap();
    let mut recv = conn.accept_uni().await.unwrap(); // 单条 RecvStream，不是元组
    let mut kind = [0u8; 1];
    recv.read_exact(&mut kind).await.unwrap();
    assert_eq!(kind[0], StreamKind::Video as u8);
    let mut bytes = [0u8; FRAME_HEADER_LEN];
    recv.read_exact(&mut bytes).await.unwrap();
    assert_eq!(FrameHeader::decode(&bytes).unwrap(), header);
    let mut payload = [0u8; 3];
    recv.read_exact(&mut payload).await.unwrap();
    assert_eq!(&payload, b"abc");
}

/// 知道节点 id 的任何人都能 QUIC 连上来然后一个字节不发：握手上限必须让
/// `accept_controller_within` 以 `Transport` 报错收场（错误信息点名上限），
/// 而且循环不能被卡死——真正的控制器随后仍能被接受。
#[tokio::test]
async fn silent_client_hits_the_handshake_bound_and_the_loop_stays_live() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let bound = Duration::from_millis(300);
    let controlled = Arc::new(controlled);
    // 先把 accept 端挂上去（真实场景里 accept 循环本来就在等），
    // 裸客户端再连上来：连上 ALPN 后一个字节也不发。
    let accepting = tokio::spawn({
        let controlled = Arc::clone(&controlled);
        async move {
            accept_controller_within(&controlled, TOKEN, offer(), false, bound, our_features())
                .await
        }
    });
    let started = std::time::Instant::now();
    let _silent = controller
        .endpoint
        .connect(addr.clone(), ALPN)
        .await
        .unwrap();
    let result = accepting.await.unwrap();
    let elapsed = started.elapsed();
    match result {
        Err(AcceptError::Transport(msg)) => {
            assert!(
                msg.contains("handshake"),
                "the expiry message must name the handshake, got: {msg}"
            );
        }
        other => panic!("expected AcceptError::Transport, got {other:?}"),
    }
    // 上限到点才报错（不会提前），也不会拖到秒级（证明确实是这个上限在工作）。
    assert!(
        elapsed >= bound,
        "the handshake error fired at {elapsed:?}, before the {bound:?} bound"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "the handshake bound fired at {elapsed:?}, far past the {bound:?} bound"
    );
    // 循环没被卡死：真控制器随后照常完成握手并拿到 Welcome。
    let session = tokio::spawn({
        let controlled = Arc::clone(&controlled);
        async move {
            accept_controller(&controlled, TOKEN, offer(), false)
                .await
                .unwrap()
        }
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_, _, reply) = raw_hello(&conn, TOKEN).await;
    assert!(
        matches!(reply, ControlMessage::Welcome { .. }),
        "the real controller was not accepted afterwards: {reply:?}"
    );
    session.await.unwrap();
}

#[tokio::test]
async fn the_grant_never_exceeds_the_request() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let controller_id = controller.addr.id;
    let session = tokio::spawn(async move {
        accept_controller_with(
            &controlled,
            TOKEN,
            offer(),
            false,
            move |request| async move {
                assert_eq!(request.remote, controller_id);
                assert_eq!(request.requested, permission::VIEW);
                // 用户点的按钮是"允许控制"，但对方只请求了"看"
                Decision::Allow(permission::CONTROL)
            },
        )
        .await
        .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_send, _recv, first, second) = hello_and_two_replies(&conn, TOKEN, permission::VIEW).await;
    assert_eq!(first, ControlMessage::Authorizing);
    assert_eq!(second, welcome(permission::VIEW));
    let AcceptOutcome::Session(session) = session.await.unwrap() else {
        panic!("expected a session")
    };
    assert_eq!(session.permission(), permission::VIEW);
    assert_eq!(session.granted(), permission::VIEW);
}

#[tokio::test]
async fn an_unknown_grant_byte_is_view_only() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let _session = tokio::spawn(async move {
        accept_controller_with(&controlled, TOKEN, offer(), false, |_| async {
            Decision::Allow(0x80)
        })
        .await
        .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_send, _recv, _first, second) =
        hello_and_two_replies(&conn, TOKEN, permission::CONTROL).await;
    assert_eq!(second, welcome(permission::VIEW));
}

#[tokio::test]
async fn the_user_may_downgrade_to_view_only() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        accept_controller_with(&controlled, TOKEN, offer(), false, |_| async {
            Decision::Allow(permission::VIEW)
        })
        .await
        .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_send, _recv, first, second) =
        hello_and_two_replies(&conn, TOKEN, permission::CONTROL).await;
    assert_eq!(first, ControlMessage::Authorizing);
    assert_eq!(second, welcome(permission::VIEW));
    let AcceptOutcome::Session(session) = session.await.unwrap() else {
        panic!("expected a session")
    };
    assert_eq!(session.granted(), permission::VIEW);
    assert_eq!(session.permission(), permission::CONTROL);
}

#[tokio::test]
async fn a_refused_prompt_is_replied_with_the_reason() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        accept_controller_with(&controlled, TOKEN, offer(), false, |_| async {
            Decision::Reject(RejectReason::Unauthorized)
        })
        .await
        .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_send, _recv, first, second) =
        hello_and_two_replies(&conn, TOKEN, permission::CONTROL).await;
    assert_eq!(first, ControlMessage::Authorizing);
    assert_eq!(
        second,
        ControlMessage::Reject {
            reason: RejectReason::Unauthorized
        }
    );
    assert!(matches!(
        session.await.unwrap(),
        AcceptOutcome::Rejected(RejectReason::Unauthorized)
    ));
}

#[tokio::test]
async fn unanswered_prompt_becomes_a_reject() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        accept_controller_with_within(
            &controlled,
            TOKEN,
            offer(),
            false,
            Duration::from_secs(5),
            Duration::from_millis(300),
            |_| std::future::pending::<Decision>(),
            our_features(),
        )
        .await
        .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_send, _recv, first, second) =
        hello_and_two_replies(&conn, TOKEN, permission::CONTROL).await;
    assert_eq!(first, ControlMessage::Authorizing);
    assert_eq!(
        second,
        ControlMessage::Reject {
            reason: RejectReason::Unauthorized
        }
    );
    assert!(matches!(
        session.await.unwrap(),
        AcceptOutcome::Rejected(RejectReason::Unauthorized)
    ));
}

#[tokio::test]
async fn auto_accept_announces_authorizing_then_grants_what_was_asked() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        accept_controller(&controlled, TOKEN, offer(), false)
            .await
            .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_send, _recv, first, second) = hello_and_two_replies(&conn, TOKEN, permission::VIEW).await;
    assert_eq!(first, ControlMessage::Authorizing);
    assert_eq!(second, welcome(permission::VIEW));
    assert!(matches!(session.await.unwrap(), AcceptOutcome::Session(_)));
}
