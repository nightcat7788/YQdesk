#![allow(dead_code)]

use yq_core::protocol::{Capabilities, Codec};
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
