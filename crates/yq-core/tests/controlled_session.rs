mod common;
use common::*;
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
async fn bad_token_gets_reject() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let session = tokio::spawn(async move {
        accept_controller(&controlled, TOKEN, offer(), false)
            .await
            .unwrap()
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (_, _, reply) = raw_hello(&conn, [7; 32]).await;
    assert_eq!(
        reply,
        ControlMessage::Reject {
            reason: RejectReason::BadToken
        }
    );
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
    let (_, _, reply) = raw_hello(&conn, TOKEN).await;
    assert_eq!(reply, ControlMessage::Busy);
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
    assert!(
        matches!(read_control(&mut recv).await.unwrap(), ControlMessage::Pong { t1: 42, t2, t3 } if t2 <= t3)
    );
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
