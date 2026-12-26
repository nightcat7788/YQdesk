mod common;
use common::*;

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use yq_core::port_forward::{
    NON_LOOPBACK_DENIED_MSG, PortForwardError, PortForwardRule, open_port_forward_tunnel,
    run_controlled_port_forward, run_controlled_port_forward_within, start_port_forward_listener,
};
use yq_core::protocol::{
    Codec, DisplayInfo, FEATURE_PORT_FORWARD, PROTOCOL_VERSION, StreamKind, our_features,
    permission,
};
use yq_core::ticket::{TICKET_TTL, new_ticket};
use yq_core::transport::controlled::{AcceptOutcome, VideoOffer, accept_controller_within};
use yq_core::transport::controller::{AUTHORIZE_WAIT, CONNECT_TIMEOUT, connect_controller_within};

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

async fn establish_session(
    perm: u8,
    features: u64,
) -> (
    Arc<yq_core::transport::controlled::ControlledSession>,
    Arc<yq_core::transport::controller::ControllerSession>,
) {
    let (controlled_ep, controller_ep) = build_pair().await;
    let token = [0x42u8; 32];
    let ticket = new_ticket(controlled_ep.addr.clone(), token, TICKET_TTL).unwrap();

    let server_ep = controlled_ep.clone();
    let server = tokio::spawn(async move {
        accept_controller_within(
            &server_ep,
            token,
            offer(),
            false,
            Duration::from_secs(5),
            features,
        )
        .await
        .unwrap()
    });
    let client = connect_controller_within(
        &controller_ep,
        &ticket,
        test_caps(),
        perm,
        None,
        CONNECT_TIMEOUT,
        AUTHORIZE_WAIT,
        || {},
        features,
    )
    .await
    .unwrap();

    let controlled = match server.await.unwrap() {
        AcceptOutcome::Session(s) => Arc::new(s),
        other => panic!("expected session, got {other:?}"),
    };
    let controller = Arc::new(client);

    // Wait briefly so Features exchange completes on both sides.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if controlled.peer_features().bits() == features
            && controller.peer_features().bits() == features
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    (controlled, controller)
}

#[tokio::test]
async fn tcp_over_quic_port_forward_loopback_echo() {
    let (controlled, controller) = establish_session(permission::CONTROL, our_features()).await;

    // Target TCP echo server on controlled side.
    let echo_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let echo_port = echo_listener.local_addr().unwrap().port();
    let echo_task = tokio::spawn(async move {
        let (mut sock, _) = echo_listener.accept().await.unwrap();
        let mut buf = [0u8; 256];
        loop {
            let n = sock.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            sock.write_all(&buf[..n]).await.unwrap();
        }
    });

    let (stop_tx, stop_rx) = watch::channel(false);
    let pf_server = tokio::spawn(run_controlled_port_forward(
        Arc::clone(&controlled),
        stop_rx,
    ));

    let rule = PortForwardRule {
        id: "pf-echo".into(),
        name: "Echo".into(),
        local_port: 0,
        remote_host: "127.0.0.1".into(),
        remote_port: echo_port,
        enabled: true,
    };
    let handle = start_port_forward_listener(Arc::clone(&controller), rule)
        .await
        .unwrap();
    let local_port = handle.bound_port();
    assert_ne!(local_port, 0);

    let mut client_tcp = TcpStream::connect(("127.0.0.1", local_port)).await.unwrap();
    let payload = b"hello yqdesk port forward 444!";
    client_tcp.write_all(payload).await.unwrap();
    let mut got = vec![0u8; payload.len()];
    client_tcp.read_exact(&mut got).await.unwrap();
    assert_eq!(got.as_slice(), payload);

    drop(client_tcp);
    // Give copy_bidirectional a moment to flush EOF and update stats.
    tokio::time::sleep(Duration::from_millis(60)).await;
    let status = handle.status();
    assert_eq!(status.bound_port, local_port);
    assert!(
        status.total_bytes_tx >= payload.len() as u64
            && status.total_bytes_rx >= payload.len() as u64,
        "expected byte counters updated, got {status:?}"
    );
    assert!(status.last_error.is_empty());

    handle.shutdown().await;
    let _ = stop_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(2), pf_server).await;
    echo_task.abort();
}

#[tokio::test]
async fn view_only_session_rejects_port_forward_on_both_sides() {
    let (controlled, controller) = establish_session(permission::VIEW, our_features()).await;
    assert_eq!(PROTOCOL_VERSION, 2);

    let (stop_tx, stop_rx) = watch::channel(false);
    let pf_server = tokio::spawn(run_controlled_port_forward(
        Arc::clone(&controlled),
        stop_rx,
    ));

    // Controller-side API must refuse VIEW sessions locally.
    let res = open_port_forward_tunnel(&controller, "127.0.0.1", 8080).await;
    assert!(matches!(res, Err(PortForwardError::Unauthorized)));

    // Even if a rogue peer opens a PortForward bi-stream directly, controlled side rejects it.
    let (mut send, mut recv) = controller.open_bi().await.unwrap();
    let host = b"127.0.0.1";
    let mut hdr = Vec::new();
    hdr.push(StreamKind::PortForward as u8);
    hdr.extend_from_slice(&8080u16.to_le_bytes());
    hdr.extend_from_slice(&(host.len() as u16).to_le_bytes());
    hdr.extend_from_slice(host);
    send.write_all(&hdr).await.unwrap();

    let mut status = [0u8; 1];
    recv.read_exact(&mut status).await.unwrap();
    assert_eq!(status[0], 1, "VIEW session must be rejected with status 1");
    let mut len_buf = [0u8; 2];
    recv.read_exact(&mut len_buf).await.unwrap();
    let err_len = u16::from_le_bytes(len_buf) as usize;
    let mut err_buf = vec![0u8; err_len];
    recv.read_exact(&mut err_buf).await.unwrap();
    let err_msg = std::str::from_utf8(&err_buf).unwrap();
    assert!(err_msg.contains("CONTROL"), "unexpected error: {err_msg}");
    assert!(controlled.refused_streams() >= 1);

    let _ = stop_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(2), pf_server).await;
}

#[tokio::test]
async fn stalled_bi_stream_does_not_block_subsequent_tunnels() {
    let (controlled, controller) = establish_session(permission::CONTROL, our_features()).await;
    assert_ne!(controlled.peer_features().bits() & FEATURE_PORT_FORWARD, 0);

    let echo_listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let echo_port = echo_listener.local_addr().unwrap().port();
    let echo_task = tokio::spawn(async move {
        let (mut sock, _) = echo_listener.accept().await.unwrap();
        let mut buf = [0u8; 64];
        let n = sock.read(&mut buf).await.unwrap();
        sock.write_all(&buf[..n]).await.unwrap();
    });

    let (stop_tx, stop_rx) = watch::channel(false);
    let pf_server = tokio::spawn(run_controlled_port_forward_within(
        Arc::clone(&controlled),
        stop_rx,
        Duration::from_millis(300),
        Duration::from_secs(2),
    ));

    // Open a stalled bi-stream that sends 1 byte and never finishes its header.
    let (mut stalled_send, _stalled_recv) = controller.open_bi().await.unwrap();
    stalled_send
        .write_all(&[StreamKind::PortForward as u8])
        .await
        .unwrap();

    // Immediately open a valid tunnel; it must succeed without waiting on the stalled stream.
    let mut tunnel = tokio::time::timeout(
        Duration::from_millis(1500),
        open_port_forward_tunnel(&controller, "127.0.0.1", echo_port),
    )
    .await
    .expect("valid tunnel must not block behind stalled bi-stream")
    .unwrap();

    tunnel.write_all(b"fast-path").await.unwrap();
    let mut buf = [0u8; 9];
    tunnel.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"fast-path");

    let _ = stop_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(2), pf_server).await;
    echo_task.abort();
}

#[tokio::test]
async fn non_loopback_targets_are_rejected_by_default_security_policy() {
    let (controlled, controller) = establish_session(permission::CONTROL, our_features()).await;
    let (stop_tx, stop_rx) = watch::channel(false);
    let pf_server = tokio::spawn(run_controlled_port_forward(
        Arc::clone(&controlled),
        stop_rx,
    ));

    for target_host in [
        "192.0.2.1",
        "169.254.169.254",
        "10.0.0.1",
        "2001:db8::1",
        "::ffff:169.254.169.254",
    ] {
        let err = open_port_forward_tunnel(&controller, target_host, 80)
            .await
            .err()
            .unwrap_or_else(|| panic!("non-loopback target {target_host} must be rejected"));
        match err {
            PortForwardError::RemoteRejected(msg) => {
                assert_eq!(msg, NON_LOOPBACK_DENIED_MSG, "host={target_host}");
            }
            other => panic!("expected RemoteRejected for {target_host}, got {other:?}"),
        }
    }
    assert!(controlled.refused_streams() >= 5);

    let _ = stop_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(2), pf_server).await;
}

#[tokio::test]
async fn stop_signal_immediately_terminates_active_in_flight_tunnels() {
    let (controlled, controller) = establish_session(permission::CONTROL, our_features()).await;

    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let target_port = listener.local_addr().unwrap().port();
    let (eof_tx, eof_rx) = tokio::sync::oneshot::channel::<usize>();
    let target_server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut first = [0u8; 4];
        sock.read_exact(&mut first).await.unwrap();
        assert_eq!(&first, b"ping");
        sock.write_all(b"pong").await.unwrap();
        // Hold connection open waiting for controlled-side tunnel teardown EOF.
        let mut rest = [0u8; 16];
        let n = sock.read(&mut rest).await.unwrap_or(0);
        let _ = eof_tx.send(n);
    });

    let (stop_tx, stop_rx) = watch::channel(false);
    let pf_server = tokio::spawn(run_controlled_port_forward(
        Arc::clone(&controlled),
        stop_rx,
    ));

    let mut tunnel = open_port_forward_tunnel(&controller, "127.0.0.1", target_port)
        .await
        .unwrap();
    tunnel.write_all(b"ping").await.unwrap();
    let mut reply = [0u8; 4];
    tunnel.read_exact(&mut reply).await.unwrap();
    assert_eq!(&reply, b"pong");

    // Signal stop while `tunnel` is still held open on the controller side:
    // the controlled-side `copy_bidirectional` MUST abort immediately and drop its TcpStream.
    stop_tx.send(true).unwrap();
    let eof_bytes = tokio::time::timeout(Duration::from_secs(1), eof_rx)
        .await
        .expect("in-flight TCP socket must close promptly when stop fires")
        .unwrap();
    assert_eq!(eof_bytes, 0);

    let _ = tokio::time::timeout(Duration::from_secs(2), pf_server).await;
    let _ = target_server.await;
}
