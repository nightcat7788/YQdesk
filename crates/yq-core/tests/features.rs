//! Feature negotiation: what each end announces in `ControlMessage::Features`
//! and what the other end reads back through `peer_features`.

mod common;
use common::*;
use std::time::{Duration, Instant};
use yq_core::protocol::*;
use yq_core::ticket::*;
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

/// This build speaks file transfer: plan 2B's Task 8 turned the bit on once
/// an end-to-end transfer, pause, cancel, the queue, resume after a
/// reconnect, the controlled side's wiring and the priority on a rate-capped
/// link all worked (`tests/file_engine.rs`, `tests/file_priority.rs`). It
/// speaks audio (plan 2C's Task 6 turned the bit on once the controller's
/// receive path, the sender, and the in-process loop over a real session
/// all worked, `tests/audio_loop.rs`) and multi-display (Task 10: the
/// mixed-DPI mapping and the switch paths work — the pure geometry tests in
/// the platform's `input.rs` and the app's switch wiring). Every other
/// feature stays off until its own plan turns it on, the same rule.
#[test]
fn the_product_announces_all_the_bits_we_speak() {
    assert!(
        our_features() & FEATURE_FILE_TRANSFER != 0,
        "file transfer works end to end; the bit must be on"
    );
    assert!(
        our_features() & FEATURE_AUDIO != 0,
        "audio works end to end; the bit must be on"
    );
    assert!(
        our_features() & FEATURE_MULTI_DISPLAY != 0,
        "multi-display works end to end; the bit must be on"
    );
    assert!(
        our_features() & FEATURE_FEC != 0,
        "FEC works end to end; the bit must be on"
    );
    assert!(
        our_features() & FEATURE_QUALITY_TIER != 0,
        "quality tier switching works end to end; the bit must be on"
    );
    assert!(
        our_features() & FEATURE_PRIVACY_MODE != 0,
        "privacy curtain mode works end to end; the bit must be on"
    );
    assert!(
        our_features() & FEATURE_TERMINAL != 0,
        "remote terminal works end to end; the bit must be on"
    );
    assert!(
        our_features() & FEATURE_WOL_RELAY != 0,
        "WOL relay works end to end; the bit must be on"
    );
    assert!(
        our_features() & FEATURE_GAMEPAD != 0,
        "gamepad passthrough bit must be on"
    );
    assert!(
        our_features() & FEATURE_PORT_FORWARD != 0,
        "port forwarding bit must be on"
    );
    assert!(
        our_features() & FEATURE_TRUE_COLOR_444 != 0,
        "true color 4:4:4 bit must be on"
    );
    assert!(
        our_features() & FEATURE_HIGH_FPS != 0,
        "high FPS bit must be on"
    );
    assert!(
        our_features() & FEATURE_RICH_CLIPBOARD != 0,
        "rich clipboard bit must be on"
    );
    assert!(
        our_features() & FEATURE_CURSOR_SHAPE != 0,
        "cursor shape sync bit must be on"
    );
    assert!(
        our_features() & FEATURE_FOLDER_TRANSFER != 0,
        "folder transfer bit must be on"
    );
    assert!(
        our_features() & FEATURE_VIRTUAL_DISPLAY != 0,
        "virtual display bit must be on"
    );
    assert!(
        our_features() & FEATURE_AUDIO_RED != 0,
        "audio forward redundancy bit must be on"
    );
    assert!(
        our_features() & FEATURE_VIRTUAL_CLIPBOARD != 0,
        "virtual streaming clipboard bit must be on"
    );
    assert!(
        our_features() & FEATURE_AGENT_CONTROL != 0,
        "AI Agent control bit must be on"
    );
    assert!(
        our_features() & FEATURE_ULTRA_FILE_TRANSFER != 0,
        "ultra file transfer bit must be on"
    );
    assert!(
        our_features() & FEATURE_WEBRTC_P2P != 0,
        "WebRTC P2P signaling bit must be on"
    );
    assert_eq!(
        our_features(),
        FEATURE_FILE_TRANSFER
            | FEATURE_AUDIO
            | FEATURE_MULTI_DISPLAY
            | FEATURE_FEC
            | FEATURE_QUALITY_TIER
            | FEATURE_PRIVACY_MODE
            | FEATURE_TERMINAL
            | FEATURE_WOL_RELAY
            | FEATURE_GAMEPAD
            | FEATURE_PORT_FORWARD
            | FEATURE_TRUE_COLOR_444
            | FEATURE_HIGH_FPS
            | FEATURE_RICH_CLIPBOARD
            | FEATURE_CURSOR_SHAPE
            | FEATURE_FOLDER_TRANSFER
            | FEATURE_VIRTUAL_DISPLAY
            | FEATURE_AUDIO_RED
            | FEATURE_VIRTUAL_CLIPBOARD
            | FEATURE_AGENT_CONTROL
            | FEATURE_ULTRA_FILE_TRANSFER
            | FEATURE_WEBRTC_P2P,
        "every announced feature flag must match"
    );
}

/// Both ends of a real session announce chosen flags and each reads back
/// exactly the other end's bits. The controller's `Features` goes out right
/// after its `Hello`, the controlled's right after its `Welcome` — so on
/// both ends the announcement is recorded by the steady-state control loop,
/// not by the handshake.
#[tokio::test]
async fn each_end_sees_the_other_ends_announced_flags() {
    let (controlled_ep, controller_ep) = build_pair().await;
    let addr = controlled_ep.addr.clone();
    let controller_flags = FEATURE_FILE_TRANSFER | FEATURE_AUDIO;
    let controlled_flags = FEATURE_MULTI_DISPLAY;
    let accepted = tokio::spawn(async move {
        accept_controller_within(
            &controlled_ep,
            TOKEN,
            offer(),
            false,
            Duration::from_secs(5),
            // A Windows host can offer power operations, but this viewer
            // must never be offered them in its negotiated features.
            controlled_flags | FEATURE_REMOTE_POWER,
        )
        .await
        .unwrap()
    });
    let ticket = new_ticket(addr, TOKEN, TICKET_TTL).unwrap();
    let session = connect_controller_within(
        &controller_ep,
        &ticket,
        test_caps(),
        permission::VIEW,
        None,
        Duration::from_secs(5),
        Duration::from_secs(5),
        || {},
        controller_flags,
    )
    .await
    .unwrap();
    let AcceptOutcome::Session(remote) = tokio::time::timeout(Duration::from_secs(5), accepted)
        .await
        .expect("the accept never finished")
        .unwrap()
    else {
        panic!("expected a session")
    };
    // The controller reads the controlled end's announcement.
    let peer = wait_for_bits(|| session.peer_features(), controlled_flags).await;
    assert!(peer.has(FEATURE_MULTI_DISPLAY));
    assert!(!peer.has(FEATURE_REMOTE_POWER));
    assert!(!peer.has(FEATURE_FILE_TRANSFER));
    assert!(!peer.has(FEATURE_AUDIO));
    assert!(!peer.is_empty());
    // The controlled end reads the controller's announcement.
    let peer = wait_for_bits(|| remote.peer_features(), controller_flags).await;
    assert!(peer.has(FEATURE_FILE_TRANSFER));
    assert!(peer.has(FEATURE_AUDIO));
    assert!(!peer.has(FEATURE_MULTI_DISPLAY));
    remote.close().await;
}

/// The product entry points announce `our_features()` — file transfer, audio
/// and multi-display, since plan 2B's Task 8 and plan 2C's Tasks 6 and 10 —
/// and each end reads back exactly the other end's bits.
#[tokio::test]
async fn the_product_announcement_reads_back_on_both_ends() {
    let (controlled_ep, controller_ep) = build_pair().await;
    let addr = controlled_ep.addr.clone();
    let accepted = tokio::spawn(async move {
        accept_controller(&controlled_ep, TOKEN, offer(), false)
            .await
            .unwrap()
    });
    let ticket = new_ticket(addr, TOKEN, TICKET_TTL).unwrap();
    let session = connect_controller(&controller_ep, &ticket, test_caps(), permission::VIEW, None)
        .await
        .unwrap();
    let AcceptOutcome::Session(remote) = tokio::time::timeout(Duration::from_secs(5), accepted)
        .await
        .expect("the accept never finished")
        .unwrap()
    else {
        panic!("expected a session")
    };
    // `Features` is recorded by each end's background read loop, so the
    // announcement may land a tick after the connect returns: poll, like the
    // other cross-view tests in this file.
    let peer = wait_for_bits(|| session.peer_features(), our_features()).await;
    let remote_peer = wait_for_bits(|| remote.peer_features(), our_features()).await;
    for peer in [peer, remote_peer] {
        assert_eq!(
            peer.bits(),
            our_features(),
            "each end reads exactly the other end's announcement"
        );
        assert!(peer.has(FEATURE_FILE_TRANSFER));
        assert!(peer.has(FEATURE_AUDIO));
        assert!(peer.has(FEATURE_MULTI_DISPLAY));
        assert!(peer.has(FEATURE_FEC));
        assert!(peer.has(FEATURE_QUALITY_TIER));
        assert!(peer.has(FEATURE_PRIVACY_MODE));
        assert!(peer.has(FEATURE_TERMINAL));
        assert!(peer.has(FEATURE_WOL_RELAY));
        assert!(peer.has(FEATURE_GAMEPAD));
        assert!(peer.has(FEATURE_PORT_FORWARD));
        assert!(peer.has(FEATURE_TRUE_COLOR_444));
        assert!(peer.has(FEATURE_HIGH_FPS));
        assert!(peer.has(FEATURE_RICH_CLIPBOARD));
        assert!(peer.has(FEATURE_CURSOR_SHAPE));
        assert!(peer.has(FEATURE_FOLDER_TRANSFER));
        assert!(peer.has(FEATURE_VIRTUAL_DISPLAY));
        assert!(!peer.is_empty());
    }
    remote.close().await;
}

/// A bare responder sees `Hello` and then — before any answer — the
/// controller's feature announcement, carrying exactly what this build
/// speaks (`our_features()`).
#[tokio::test]
async fn the_controller_announces_right_after_its_hello() {
    let (controlled_ep, controller_ep) = build_pair().await;
    let addr = controlled_ep.addr.clone();
    let responder = tokio::spawn(async move {
        let incoming = controlled_ep.endpoint.accept().await.unwrap();
        let accepting = incoming.accept().unwrap();
        let conn = accepting.await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        let hello = tokio::time::timeout(Duration::from_secs(5), read_control(&mut recv))
            .await
            .expect("no Hello arrived")
            .unwrap();
        assert!(
            matches!(hello, ControlMessage::Hello { .. }),
            "the first frame was not the Hello: {hello:?}"
        );
        let features = tokio::time::timeout(Duration::from_secs(5), read_control(&mut recv))
            .await
            .expect("no frame after the Hello")
            .unwrap();
        assert!(
            matches!(features, ControlMessage::Features { flags } if flags == our_features()),
            "the controller must announce its features right after the Hello, got {features:?}"
        );
        // Answer the way the real controlled end does, so the connect
        // completes; this responder announces nothing itself.
        write_control(&mut send, &ControlMessage::Authorizing)
            .await
            .unwrap();
        write_control(&mut send, &welcome(permission::VIEW))
            .await
            .unwrap();
        // Wait (bounded) for the controller to close before the endpoint
        // handles drop.
        let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
    });
    let ticket = new_ticket(addr, TOKEN, TICKET_TTL).unwrap();
    let session = connect_controller(&controller_ep, &ticket, test_caps(), permission::VIEW, None)
        .await
        .unwrap();
    // The responder sent no `Features`: an older build, so the view is empty.
    assert!(session.peer_features().is_empty());
    // Drop the session so the responder's `conn.closed()` fires before its
    // bounded wait is up.
    drop(session);
    responder.await.unwrap();
}

/// The controlled end announces right after its `Welcome`, carrying exactly
/// `our_features()`; a controller that never announced (an older build) is
/// met with an empty view on the controlled side.
#[tokio::test]
async fn the_controlled_announces_right_after_its_welcome() {
    let (controlled_ep, controller_ep) = build_pair().await;
    let addr = controlled_ep.addr.clone();
    let session = tokio::spawn(async move {
        accept_controller(&controlled_ep, TOKEN, offer(), false)
            .await
            .unwrap()
    });
    let conn = controller_ep.endpoint.connect(addr, ALPN).await.unwrap();
    // An older controller: a bare `Hello`, no `Features` of its own.
    let (_send, mut recv, _welcome) = raw_hello(&conn, TOKEN).await;
    let after = tokio::time::timeout(Duration::from_secs(5), read_control(&mut recv))
        .await
        .expect("no frame after the Welcome")
        .unwrap();
    assert!(
        matches!(after, ControlMessage::Features { flags } if flags == our_features()),
        "the controlled end must announce right after its Welcome, got {after:?}"
    );
    let AcceptOutcome::Session(remote) = tokio::time::timeout(Duration::from_secs(5), session)
        .await
        .expect("the accept never finished")
        .unwrap()
    else {
        panic!("expected a session")
    };
    assert!(remote.peer_features().is_empty());
    remote.close().await;
}

/// A `Features` that arrives after the handshake loop — here, sent by a raw
/// controller once the session is up — is accepted in the steady state and
/// recorded.
#[tokio::test]
async fn a_features_sent_after_the_handshake_is_still_recorded() {
    let (controlled_ep, controller_ep) = build_pair().await;
    let addr = controlled_ep.addr.clone();
    let session = tokio::spawn(async move {
        accept_controller(&controlled_ep, TOKEN, offer(), false)
            .await
            .unwrap()
    });
    let conn = controller_ep.endpoint.connect(addr, ALPN).await.unwrap();
    let (mut send, mut recv, _) = raw_hello(&conn, TOKEN).await;
    // Read the controlled end's own announcement, which follows the Welcome.
    let announcement = tokio::time::timeout(Duration::from_secs(5), read_control(&mut recv))
        .await
        .expect("no frame after the Welcome")
        .unwrap();
    assert!(matches!(announcement, ControlMessage::Features { .. }));
    let AcceptOutcome::Session(remote) = tokio::time::timeout(Duration::from_secs(5), session)
        .await
        .expect("the accept never finished")
        .unwrap()
    else {
        panic!("expected a session")
    };
    // Then announce, once the session is up: the steady-state control loop
    // must accept the message and record the flags.
    let want = FEATURE_AUDIO | FEATURE_MULTI_DISPLAY;
    write_control(&mut send, &ControlMessage::Features { flags: want })
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let peer = loop {
        let peer = remote.peer_features();
        if peer.bits() == want {
            break peer;
        }
        assert!(
            Instant::now() < deadline,
            "the steady-state Features was never recorded"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    assert!(peer.has(FEATURE_AUDIO));
    assert!(peer.has(FEATURE_MULTI_DISPLAY));
    remote.close().await;
}

/// `Features` is recorded by the session's background read loop, so the
/// announcement may land a tick after the connect returns; poll until the
/// named bits show up (2 s at the most) and return the final view.
async fn wait_for_bits(peer: impl Fn() -> PeerFeatures, want: u64) -> PeerFeatures {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let peer = peer();
        if peer.bits() == want {
            return peer;
        }
        assert!(
            Instant::now() < deadline,
            "the peer's Features announcement never showed up"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
