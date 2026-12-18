mod common;
use common::*;
use yq_core::protocol::ALPN;
use yq_core::transport::*;

#[tokio::test]
async fn loopback_endpoint_reports_an_ip_address() {
    let node = build_endpoint(&EndpointConfig {
        bind: Some("127.0.0.1:0".parse().unwrap()),
        accept: true,
        ..Default::default()
    })
    .await
    .unwrap();
    assert!(node.addr.addrs.iter().any(|a| match a {
        iroh::TransportAddr::Ip(sock) => sock.ip().is_loopback() && sock.port() != 0,
        _ => false,
    }));
}

#[tokio::test]
async fn two_endpoints_talk_on_loopback() {
    let (controlled, controller) = build_pair().await;
    let addr = controlled.addr.clone();
    let server = tokio::spawn(async move {
        let conn = controlled
            .endpoint
            .accept()
            .await
            .unwrap()
            .accept()
            .unwrap()
            .await
            .unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        let mut buf = [0u8; 4];
        recv.read_exact(&mut buf).await.unwrap();
        send.write_all(&buf).await.unwrap();
        send.finish().unwrap();
        (controlled, conn)
    });
    let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    send.write_all(b"ping").await.unwrap();
    send.finish().unwrap();
    let mut echoed = [0u8; 4];
    recv.read_exact(&mut echoed).await.unwrap();
    assert_eq!(&echoed, b"ping");
    let (_controlled, _conn) = server.await.unwrap();
}
