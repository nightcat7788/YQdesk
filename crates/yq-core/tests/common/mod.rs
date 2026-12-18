#![allow(dead_code)]

use yq_core::protocol::{
    Capabilities, Codec, ControlMessage, PROTOCOL_VERSION, permission, read_control, write_control,
};
use yq_core::transport::{EndpointConfig, NodeEndpoint, build_endpoint};

/// A controlled-side and a controller-side endpoint on loopback.
///
/// Both bind `127.0.0.1:0` with relays disabled (no network needed); the
/// controlled side accepts connections for the YQdesk ALPN.
pub async fn build_pair() -> (NodeEndpoint, NodeEndpoint) {
    let controlled = build_endpoint(&EndpointConfig {
        bind: Some("127.0.0.1:0".parse().unwrap()),
        accept: true,
        ..Default::default()
    })
    .await
    .unwrap();
    let controller = build_endpoint(&EndpointConfig {
        bind: Some("127.0.0.1:0".parse().unwrap()),
        ..Default::default()
    })
    .await
    .unwrap();
    (controlled, controller)
}

/// The capability set a loopback peer advertises.
pub fn test_caps() -> Capabilities {
    Capabilities {
        codecs: vec![Codec::H264.as_u8()],
        max_width: 3840,
        max_height: 2160,
    }
}

/// 以"裸客户端"的身份打开控制流、发 Hello、读回第一条控制消息。
pub async fn raw_hello(
    conn: &iroh::endpoint::Connection,
    token: [u8; 32],
) -> (
    iroh::endpoint::SendStream,
    iroh::endpoint::RecvStream,
    ControlMessage,
) {
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    write_control(
        &mut send,
        &ControlMessage::Hello {
            version: PROTOCOL_VERSION,
            token,
            capabilities: test_caps(),
            permission: permission::VIEW,
        },
    )
    .await
    .unwrap();
    let reply = read_control(&mut recv).await.unwrap();
    (send, recv, reply)
}
