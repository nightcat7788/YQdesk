//! Real YQdesk handshakes over loopback. Only mesh assignment is simulated.
use super::*;
use iroh::endpoint::{PortmapperConfig, presets};
use iroh::{Endpoint, RelayMode, RelayUrl};
use std::sync::Arc;
use yq_core::directory::{Directory, HttpDirectory};
use yq_core::gnb::GnbMeshPeer;
use yq_core::protocol::{ALPN, Codec, DisplayInfo, RejectReason, permission};
use yq_core::transport::RouteKind;
use yq_core::transport::controlled::{AcceptOutcome, VideoOffer, ZERO_TOKEN, accept_controller};
use yq_core::transport::controller::PathKind;
use yq_core::transport::endpoint::ONLINE_TIMEOUT;

/// Configure exactly one transport. In particular, a same-machine LAN upgrade
/// must not make a successful relay test ambiguous.
pub(crate) async fn node(secret: SecretKey, accept: bool, relay: Option<&str>) -> NodeEndpoint {
    let mut builder = Endpoint::builder(presets::Minimal)
        .secret_key(secret)
        .clear_ip_transports()
        .clear_relay_transports()
        .clear_address_lookup()
        .portmapper_config(PortmapperConfig::Disabled);
    if accept {
        builder = builder.alpns(vec![ALPN.to_vec()]);
    }
    builder = if let Some(url) = relay {
        let url = url.parse::<RelayUrl>().unwrap();
        assert_eq!(url.host_str(), Some("127.0.0.1"));
        builder.relay_mode(RelayMode::custom([url]))
    } else {
        builder.bind_addr((Ipv4Addr::LOCALHOST, 0)).unwrap()
    };
    let endpoint = builder.bind().await.unwrap();
    let addr = if relay.is_some() {
        tokio::time::timeout(ONLINE_TIMEOUT, endpoint.online())
            .await
            .unwrap();
        assert!(endpoint.bound_sockets().is_empty());
        let addr = endpoint.addr();
        assert_eq!(addr.relay_urls().count(), 1);
        assert_eq!(addr.ip_addrs().count(), 0);
        addr
    } else {
        let sockets = endpoint.bound_sockets();
        assert_eq!(sockets.len(), 1);
        assert!(sockets[0].ip().is_loopback());
        EndpointAddr::from_parts(endpoint.id(), [TransportAddr::Ip(sockets[0])])
    };
    NodeEndpoint { endpoint, addr }
}

pub(crate) struct LocalDirectory {
    _db: tempfile::TempDir,
    pub server: yq_server::RunningServer,
    pub controlled: NodeEndpoint,
    pub relay: NodeEndpoint,
    pub direct: NodeEndpoint,
    pub handle: DirectoryHandle,
    pub short_id: String,
}

impl LocalDirectory {
    pub async fn start() -> Self {
        let db = tempfile::tempdir().unwrap();
        let code = "reg-fb";
        let (server, _) = yq_server::run_api(yq_server::ServerOpts {
            http_bind: "127.0.0.1:0".parse().unwrap(),
            db_path: db.path().join("fallback.sqlite"),
            registration_code: Some(code.to_owned()),
            relay: Some(yq_server::RelayOpts {
                http_bind: Some("127.0.0.1:0".parse().unwrap()),
                quic_bind: None,
                public_host: Some("127.0.0.1".to_owned()),
                restrict_relay: false,
            }),
            trust_proxy: false,
        })
        .await
        .unwrap();
        let url = server.relay.as_ref().unwrap().relay_url.as_deref().unwrap();
        let host = SecretKey::generate();
        let secret = SecretKey::generate();
        let (controlled, relay, direct) = tokio::join!(
            node(host.clone(), true, Some(url)),
            node(secret.clone(), false, Some(url)),
            node(secret.clone(), false, None),
        );
        let base = format!("http://{}", server.http_addr);
        let dir = Arc::new(HttpDirectory::new(&base, code).unwrap());
        let short_id = dir.register(&host, "Host", "windows", code).await.unwrap();
        dir.publish(&host, &controlled.addr).await.unwrap();
        dir.register(&secret, "Viewer", "windows", code)
            .await
            .unwrap();
        Self {
            _db: db,
            server,
            controlled,
            relay,
            direct,
            handle: DirectoryHandle { dir, secret },
            short_id,
        }
    }

    pub async fn close(self) {
        tokio::join!(
            self.direct.endpoint.close(),
            self.relay.endpoint.close(),
            self.controlled.endpoint.close()
        );
        self.server.shutdown().await;
    }
}

pub(crate) fn offer() -> VideoOffer {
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

pub(crate) fn caps() -> Capabilities {
    Capabilities {
        codecs: vec![Codec::H264.as_u8()],
        max_width: 1920,
        max_height: 1080,
    }
}

pub(crate) fn mesh(peer: EndpointId, short_id: &str) -> (AppState, ResolvedTarget) {
    let state = AppState::default();
    state.update(|s| {
        s.network_route_mode = "gnb_first".into();
        s.gnb.running = true;
        s.gnb.enabled = true;
        s.gnb.virtual_ip = "127.0.0.2".into();
        s.gnb.lease_peers = vec![GnbMeshPeer {
            public_key: peer.to_string(),
            virtual_ip: Ipv4Addr::LOCALHOST.to_string(),
            short_id: short_id.into(),
            ..Default::default()
        }]
        .into();
    });
    (
        state,
        ResolvedTarget::Directory {
            peer,
            short_id: short_id.into(),
            code: None,
        },
    )
}

#[tokio::test]
async fn live_direct_path_matches_the_mesh_peer_and_both_session_identities() {
    let host = node(SecretKey::generate(), true, None).await;
    let client = node(SecretKey::generate(), false, None).await;
    let cache = LanDiscoveryCache::new();
    let (state, target) = mesh(host.addr.id, "123456789");
    let candidate = resolve_gnb_direct_endpoint_addr(
        &state,
        &cache,
        "123456789",
        &host.addr,
        Some(&client.addr.id),
    )
    .await
    .expect("lease maps to host socket");
    let (dial, accepted) = tokio::join!(
        dial_resolved_target(
            &state,
            &client,
            Some(&client),
            &target,
            Some(EndpointAddr::new(host.addr.id)),
            Some(candidate),
            None,
            None,
            caps(),
            permission::VIEW,
            None,
            None,
            || {}
        ),
        accept_controller(&host, ZERO_TOKEN, offer(), false),
    );
    let session = dial.unwrap();
    let AcceptOutcome::Session(peer) = accepted.unwrap() else {
        panic!("host refused viewer")
    };
    assert_eq!(session.remote_id(), host.addr.id);
    assert_eq!(peer.remote_id(), client.addr.id);
    assert_eq!(session.permission(), permission::VIEW);
    assert_eq!(peer.granted(), permission::VIEW);
    let (info, path) = session.connection_snapshot(None);
    assert_eq!(info.path, PathKind::Direct);
    assert_eq!(path.remote_ip, Some(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    assert_eq!(
        path.with_gnb_peer(|ip| is_selected_gnb_peer(&state, &cache, &session.remote_id(), ip)),
        RouteKind::Gnb
    );
    peer.close().await;
    tokio::join!(client.endpoint.close(), host.endpoint.close());
}

#[tokio::test]
async fn unreachable_mesh_recovers_to_a_selected_local_relay_for_the_same_peer() {
    let net = LocalDirectory::start().await;
    let target_addr = net
        .handle
        .dir
        .lookup(&net.handle.secret, &net.short_id)
        .await
        .unwrap()
        .endpoint_addr
        .expect("published host");
    assert_eq!(target_addr.id, net.controlled.addr.id);
    assert_eq!(target_addr.ip_addrs().count(), 0);
    let (state, target) = mesh(target_addr.id, &net.short_id);
    let blackhole = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    blackhole.set_nonblocking(true).unwrap();
    let dead = blackhole.local_addr().unwrap();
    let candidate = EndpointAddr::from_parts(target_addr.id, [TransportAddr::Ip(dead)]);
    let t0 = Instant::now();
    let (dial, accepted) = tokio::join!(
        dial_resolved_target(
            &state,
            &net.relay,
            Some(&net.direct),
            &target,
            Some(target_addr),
            Some(candidate),
            None,
            Some(&net.handle),
            caps(),
            permission::VIEW,
            None,
            None,
            || {}
        ),
        accept_controller(&net.controlled, ZERO_TOKEN, offer(), false),
    );
    let elapsed = t0.elapsed();
    let session = dial.unwrap();
    let AcceptOutcome::Session(peer) = accepted.unwrap() else {
        panic!("host refused viewer")
    };
    let mut packet = [0u8; 2048];
    let (_, source) = blackhole
        .recv_from(&mut packet)
        .expect("direct QUIC attempt");
    assert!(net.direct.endpoint.bound_sockets().contains(&source));
    assert!(
        elapsed >= Duration::from_millis(2300) && elapsed < Duration::from_secs(6),
        "fallback took {elapsed:?}"
    );
    assert_eq!(session.remote_id(), net.controlled.addr.id);
    assert_eq!(peer.remote_id(), net.direct.addr.id);
    assert_eq!(session.permission(), permission::VIEW);
    assert_eq!(peer.granted(), permission::VIEW);
    let (info, path) = session.connection_snapshot(Some("127.0.0.1"));
    assert_eq!(info.path, PathKind::Relay);
    assert_eq!(path.remote_ip, None);
    assert_eq!(
        path.with_gnb_peer(|_| panic!("relay cannot be reclassified as GNB")),
        RouteKind::SelfRelay
    );
    peer.close().await;
    net.close().await;
}

#[tokio::test]
async fn changed_directory_or_probe_identity_stops_before_either_dial() {
    let client = node(SecretKey::generate(), false, None).await;
    let chosen = SecretKey::generate().public();
    let other = SecretKey::generate().public();
    let (state, target) = mesh(chosen, "123456789");
    let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_nonblocking(true).unwrap();
    let addr = |id| EndpointAddr::from_parts(id, [TransportAddr::Ip(socket.local_addr().unwrap())]);
    for (directory, probe) in [(chosen, other), (other, chosen)] {
        let err = dial_resolved_target(
            &state,
            &client,
            Some(&client),
            &target,
            Some(addr(directory)),
            Some(addr(probe)),
            None,
            None,
            caps(),
            permission::VIEW,
            None,
            None,
            || panic!("unexpected authorization"),
        )
        .await
        .unwrap_err();
        assert!(!err.is_transient());
        assert!(matches!(err, ConnectError::Handshake(_)));
    }
    assert_eq!(
        socket.recv_from(&mut [0; 1]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    client.endpoint.close().await;
}

#[tokio::test]
async fn direct_authorization_rejection_never_retries_via_relay() {
    let host = node(SecretKey::generate(), true, None).await;
    let client = node(SecretKey::generate(), false, None).await;
    let (dial, accepted) = tokio::join!(
        dial_gnb_first_or_fallback(
            Some(&client),
            Some(&host.addr),
            caps(),
            permission::VIEW,
            None,
            None,
            || {},
            || async { panic!("authorization failure must not trigger fallback") }
        ),
        accept_controller(&host, [1; 32], offer(), false),
    );
    assert!(matches!(
        accepted,
        Ok(AcceptOutcome::Rejected(RejectReason::BadToken))
    ));
    assert!(matches!(
        dial,
        Err(ConnectError::Rejected(RejectReason::BadToken))
    ));
    tokio::join!(client.endpoint.close(), host.endpoint.close());
}
