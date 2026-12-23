#![allow(dead_code)]

use yq_core::protocol::{
    Capabilities, Codec, ControlMessage, DisplayInfo, PROTOCOL_VERSION, permission, read_control,
    write_control,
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
    // 被控端在给最终答复（Welcome/Reject/Busy）之前先发一条 Authorizing，
    // 这里跳过它：读回第一条不是 `Authorizing` 的控制消息。
    let reply = loop {
        let msg = read_control(&mut recv).await.unwrap();
        if msg != ControlMessage::Authorizing {
            break msg;
        }
    };
    (send, recv, reply)
}

/// 以裸客户端身份发一个请求 `permission` 的 Hello，读回 Authorizing 和它后面的那一条。
pub async fn hello_and_two_replies(
    conn: &iroh::endpoint::Connection,
    token: [u8; 32],
    permission: u8,
) -> (
    iroh::endpoint::SendStream,
    iroh::endpoint::RecvStream,
    ControlMessage,
    ControlMessage,
) {
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    write_control(
        &mut send,
        &ControlMessage::Hello {
            version: PROTOCOL_VERSION,
            token,
            capabilities: test_caps(),
            permission,
        },
    )
    .await
    .unwrap();
    let first = read_control(&mut recv).await.unwrap();
    let second = read_control(&mut recv).await.unwrap();
    (send, recv, first, second)
}

/// 一条 1080p、H.264、授予 `granted` 的 Welcome。
pub fn welcome(granted: u8) -> ControlMessage {
    ControlMessage::Welcome {
        version: PROTOCOL_VERSION,
        display: DisplayInfo {
            display_id: 0,
            width: 1920,
            height: 1080,
        },
        codec: 0,
        width: 1920,
        height: 1080,
        granted,
    }
}
