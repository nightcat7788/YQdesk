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
            &cache,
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
            our_features(),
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
async fn a_signed_scan_after_the_probe_window_recovers_an_obsolete_directory_port() {
    let host = node(SecretKey::generate(), true, None).await;
    let client = node(SecretKey::generate(), false, None).await;
    let (state, target) = mesh(host.addr.id, "123456789");
    let cache = LanDiscoveryCache::new();
    let stale = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let seed = EndpointAddr::from_parts(
        host.addr.id,
        [TransportAddr::Ip(stale.local_addr().unwrap())],
    );
    let authorizations = std::sync::atomic::AtomicUsize::new(0);
    let (dial, accepted) = tokio::time::timeout(GNB_DIRECT_DIAL_TIMEOUT, async {
        tokio::join!(
            dial_resolved_target(
                &state,
                &cache,
                &client,
                Some(&client),
                &target,
                Some(seed),
                None,
                None,
                None,
                caps(),
                permission::VIEW,
                None,
                None,
                our_features(),
                || {
                    authorizations.fetch_add(1, Ordering::SeqCst);
                },
            ),
            async {
                // Confirm that actual QUIC traffic went to the original
                // endpoint before simulating a delayed signed scan result.
                let mut packet = [0u8; 2048];
                stale.recv_from(&mut packet).await.unwrap();
                tokio::time::sleep(2 * GNB_ON_DEMAND_PROBE_WINDOW).await;
                let addr = *host.addr.ip_addrs().next().unwrap();
                assert!(cache.upsert_gnb_batch(
                    cache.gnb_epoch(),
                    vec![LanDevice {
                        id_b64: txt_id(&host.addr.id),
                        addr,
                        addrs: vec![addr],
                        name: String::new(),
                        platform: String::new(),
                        short_id: "123456789".into(),
                    }],
                    Some(&client.addr.id),
                    Instant::now(),
                    unix_ms_now(),
                ));
                accept_controller(&host, ZERO_TOKEN, offer(), false).await
            },
        )
    })
    .await
    .expect("a newer signed port must be dialed inside the original budget");
    let session = dial.unwrap();
    assert_eq!(session.remote_id(), host.addr.id);
    assert_eq!(authorizations.load(Ordering::SeqCst), 1);
    let AcceptOutcome::Session(peer) = accepted.unwrap() else {
        panic!("expected a single authenticated session");
    };
    assert_eq!(peer.remote_id(), client.addr.id);
    peer.close().await;
    tokio::join!(client.endpoint.close(), host.endpoint.close());
}

#[tokio::test]
async fn slow_cached_gnb_keeps_its_full_quic_budget_and_prompts_only_once() {
    let host = node(SecretKey::generate(), true, None).await;
    let client = node(SecretKey::generate(), false, None).await;
    let (state, target) = mesh(host.addr.id, "123456789");
    let cache = LanDiscoveryCache::new();
    let addr = *host.addr.ip_addrs().next().unwrap();
    assert!(cache.upsert_gnb_batch(
        cache.gnb_epoch(),
        vec![LanDevice {
            id_b64: txt_id(&host.addr.id),
            addr,
            addrs: vec![addr],
            name: String::new(),
            platform: String::new(),
            short_id: "123456789".into(),
        }],
        Some(&client.addr.id),
        Instant::now(),
        unix_ms_now(),
    ));
    let authorizations = std::sync::atomic::AtomicUsize::new(0);
    let started = Instant::now();
    let (dial, accepted) = tokio::time::timeout(GNB_DIRECT_DIAL_TIMEOUT, async {
        tokio::join!(
            dial_resolved_target(
                &state,
                &cache,
                &client,
                Some(&client),
                &target,
                Some(EndpointAddr::new(host.addr.id)),
                None,
                None,
                None,
                caps(),
                permission::VIEW,
                None,
                None,
                our_features(),
                || {
                    authorizations.fetch_add(1, Ordering::SeqCst);
                },
            ),
            async {
                // A still-valid cached socket responds after the old
                // 1.25 s cutoff, with no other authenticated socket.
                tokio::time::sleep(Duration::from_millis(1400)).await;
                accept_controller(&host, ZERO_TOKEN, offer(), false).await
            },
        )
    })
    .await
    .expect("the initial dial must survive a silent refresh");
    assert!(started.elapsed() >= Duration::from_millis(1400));
    let session = dial.unwrap();
    assert_eq!(session.remote_id(), host.addr.id);
    assert_eq!(authorizations.load(Ordering::SeqCst), 1);
    let AcceptOutcome::Session(peer) = accepted.unwrap() else {
        panic!("expected a single authenticated session");
    };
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

    let blackhole = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    blackhole.set_nonblocking(true).unwrap();
    let dead = blackhole.local_addr().unwrap();
    let candidate = EndpointAddr::from_parts(target_addr.id, [TransportAddr::Ip(dead)]);
    let t0 = Instant::now();
    let (dial, accepted) = tokio::join!(
        async {
            // Deliberately exercise the old transport outside the app dialer.
            match dial_path(
                &net.direct,
                &candidate,
                None,
                caps(),
                permission::VIEW,
                None,
                None,
                our_features(),
                || {},
            )
            .await
            {
                Err(e) if e.is_transient() => {
                    dial_path(
                        &net.relay,
                        &target_addr,
                        None,
                        caps(),
                        permission::VIEW,
                        None,
                        None,
                        our_features(),
                        || {},
                    )
                    .await
                }
                result => result,
            }
        },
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
            &LanDiscoveryCache::new(),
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
            our_features(),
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
    let state = AppState::default();
    let cache = LanDiscoveryCache::new();
    let (_, target) = mesh(host.addr.id, "123456789");
    let (dial, accepted) = tokio::join!(
        dial_resolved_target(
            &state,
            &cache,
            &client,
            Some(&client),
            &target,
            Some(host.addr.clone()),
            None,
            None,
            None,
            caps(),
            permission::VIEW,
            None,
            None,
            our_features(),
            || {},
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

#[tokio::test]
async fn app_rejects_relay_only_and_public_addresses_for_directory_lan_and_ticket() {
    let client = node(SecretKey::generate(), false, None).await;
    let peer = SecretKey::generate().public();
    let public: SocketAddr = "203.0.113.1:9000".parse().unwrap();
    let addr = EndpointAddr::from_parts(
        peer,
        [
            TransportAddr::Ip(public),
            TransportAddr::Ip("[::ffff:8.8.8.8]:443".parse().unwrap()),
            TransportAddr::Relay("https://127.0.0.1:9".parse().unwrap()),
        ],
    );
    let ticket =
        yq_core::ticket::new_ticket(addr.clone(), [42; 32], yq_core::ticket::TICKET_TTL).unwrap();
    let targets = [
        mesh(peer, "123456789").1,
        ResolvedTarget::Ticket(ticket),
        ResolvedTarget::Lan {
            device: LanDevice {
                id_b64: txt_id(&peer),
                addr: public,
                addrs: vec![public],
                name: String::new(),
                platform: String::new(),
                short_id: String::new(),
            },
            code: None,
        },
    ];
    let state = AppState::default();
    let cache = LanDiscoveryCache::new();
    for target in &targets {
        state.update(|s| {
            s.connection_trace = Some(crate::connection_trace::ConnectionTrace::start())
        });
        let err = dial_resolved_target(
            &state,
            &cache,
            &client,
            None,
            target,
            Some(addr.clone()),
            None,
            None,
            None,
            caps(),
            permission::VIEW,
            None,
            None,
            our_features(),
            || panic!("unexpected authorization"),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("局域网") && err.contains("GNB 未运行"),
            "{err}"
        );
        let trace = serde_json::to_value(&state.lock().connection_trace).unwrap();
        assert_eq!(trace["events"][1]["reason"], "no_lan_address");
        assert_eq!(trace["events"][2]["reason"], "gnb_not_running");
        assert_eq!(trace["events"].as_array().unwrap().len(), 3);
        assert!(!trace.to_string().contains("203.0.113"));
    }
    assert!(crate::intranet::advertised(&state, addr).addrs.is_empty());
    client.endpoint.close().await;
}

#[tokio::test]
async fn app_does_not_use_a_live_relay_when_the_mesh_times_out() {
    let net = LocalDirectory::start().await;
    let peer = net.controlled.addr.id;
    let (state, target) = mesh(peer, &net.short_id);
    let cache = LanDiscoveryCache::new();
    let blackhole = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut advertised = refresh_peer(peer, &net.handle, &net.short_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(advertised.relay_urls().count(), 1);
    advertised
        .addrs
        .insert(TransportAddr::Ip(blackhole.local_addr().unwrap()));
    let start = Instant::now();
    let dial = dial_resolved_target(
        &state,
        &cache,
        &net.relay,
        Some(&net.direct),
        &target,
        Some(advertised),
        None,
        None,
        Some(&net.handle),
        caps(),
        permission::VIEW,
        None,
        None,
        our_features(),
        || panic!("unexpected authorization"),
    );
    tokio::select! {
        result = dial => {
            let err = result.unwrap_err().to_string();
            assert!(err.contains("GNB 连接失败"), "{err}");
        }
        _ = net.controlled.endpoint.accept() => panic!("a relay session bypassed policy"),
        _ = tokio::time::sleep(Duration::from_secs(6)) => panic!("unbounded fallback"),
    }
    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_millis(2300) && elapsed < Duration::from_secs(6));
    net.close().await;
}

#[tokio::test]
async fn signed_lan_restart_recovers_inside_the_original_dial_with_gnb_stopped() {
    let host = node(SecretKey::generate(), true, None).await;
    let client = node(SecretKey::generate(), false, None).await;
    let state = AppState::default();
    let cache = LanDiscoveryCache::new();
    let silent = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let device = |addr| LanDevice {
        id_b64: txt_id(&host.addr.id),
        addr,
        addrs: vec![addr],
        name: "Host".into(),
        platform: "windows".into(),
        short_id: "123456789".into(),
    };
    let old = device(silent.local_addr().unwrap());
    cache.upsert_batch(vec![old.clone()], None, Instant::now(), 0);
    let target = ResolvedTarget::Lan {
        device: old,
        code: None,
    };
    let prompts = std::sync::atomic::AtomicUsize::new(0);
    let (dial, accepted, ()) = tokio::time::timeout(GNB_DIRECT_DIAL_TIMEOUT, async {
        tokio::join!(
            dial_resolved_target(
                &state,
                &cache,
                &client,
                None,
                &target,
                Some(EndpointAddr::new(host.addr.id)),
                None,
                None,
                None,
                caps(),
                permission::VIEW,
                None,
                None,
                our_features(),
                || {
                    prompts.fetch_add(1, Ordering::SeqCst);
                },
            ),
            accept_controller(&host, ZERO_TOKEN, offer(), false),
            async {
                let mut buf = [0; 2048];
                silent.recv_from(&mut buf).await.unwrap();
                let fresh = device(*host.addr.ip_addrs().next().unwrap());
                cache.upsert_batch(vec![fresh], None, Instant::now(), 1);
            },
        )
    })
    .await
    .expect("stale port consumed the entire LAN deadline");
    assert!(matches!(accepted.unwrap(), AcceptOutcome::Session(_)));
    let session = dial.unwrap();
    assert_eq!(session.remote_id(), host.addr.id);
    assert_eq!(prompts.load(Ordering::SeqCst), 1);
    assert_eq!(session.connection_snapshot(None).0.path, PathKind::Direct);
    tokio::join!(client.endpoint.close(), host.endpoint.close());
}

#[tokio::test]
async fn silent_lan_is_the_primary_failure_when_gnb_is_stopped() {
    let client = node(SecretKey::generate(), false, None).await;
    let state = AppState::default();
    state.update(|s| s.connection_trace = Some(crate::connection_trace::ConnectionTrace::start()));
    let peer = SecretKey::generate().public();
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let target = ResolvedTarget::Directory {
        peer,
        short_id: "123456789".into(),
        code: None,
    };
    let result = dial_resolved_target(
        &state,
        &LanDiscoveryCache::new(),
        &client,
        None,
        &target,
        Some(EndpointAddr::from_parts(
            peer,
            [TransportAddr::Ip(silent.local_addr().unwrap())],
        )),
        None,
        None,
        None,
        caps(),
        permission::VIEW,
        None,
        None,
        our_features(),
        || panic!("a silent LAN cannot request authorization"),
    )
    .await
    .unwrap_err();
    assert!(result.to_string().contains("局域网 UDP"));
    let s = state.lock();
    assert_eq!(
        s.failure_reason(FailureReason::connection(&result)),
        FailureReason::LanFailed
    );
    let trace = serde_json::to_value(&s.connection_trace).unwrap();
    assert_eq!(trace["events"][2]["route"], "lan");
    assert_eq!(trace["events"][2]["reason"], "timeout");
    assert_eq!(trace["events"][3]["reason"], "gnb_not_running");
    drop(s);
    client.endpoint.close().await;
}

#[tokio::test]
async fn silent_lan_yields_to_a_current_gnb_socket_before_a_second_full_timeout() {
    let host = node(SecretKey::generate(), true, None).await;
    let key = SecretKey::generate();
    let client = node(key.clone(), false, None).await;
    let overlay = node(key, false, None).await;
    let authorizations = std::sync::atomic::AtomicUsize::new(0);
    let (state, target) = mesh(host.addr.id, "123456789");
    let cache = LanDiscoveryCache::new();
    state.update(|s| s.connection_trace = Some(crate::connection_trace::ConnectionTrace::start()));
    let silent_lan = tokio::net::UdpSocket::bind("127.0.0.3:0").await.unwrap();
    let mut candidates = host.addr.clone();
    candidates
        .addrs
        .insert(TransportAddr::Ip(silent_lan.local_addr().unwrap()));
    let mut packet = [0; 2048];
    let started = Instant::now();
    let (dial, accepted, first_packet) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(
            dial_resolved_target(
                &state,
                &cache,
                &client,
                Some(&overlay),
                &target,
                Some(candidates),
                None,
                None,
                None,
                caps(),
                permission::VIEW,
                None,
                None,
                our_features(),
                || {
                    authorizations.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                },
            ),
            accept_controller(&host, ZERO_TOKEN, offer(), false),
            silent_lan.recv_from(&mut packet),
        )
    })
    .await
    .expect("silent LAN exhausted the full single-route deadline");
    eprintln!(
        "silent_lan_to_gnb ms={:.3}",
        started.elapsed().as_secs_f64() * 1000.0
    );
    assert_eq!(
        first_packet.unwrap().1,
        *client.addr.ip_addrs().next().unwrap()
    );
    assert!(started.elapsed() >= LAN_WITH_BACKUP_TIMEOUT);
    let trace = serde_json::to_value(&state.lock().connection_trace).unwrap();
    assert_eq!(trace["events"][1]["route"], "lan");
    assert_eq!(trace["events"][2]["reason"], "lan_failed");
    assert_eq!(trace["events"][3]["stage"], "candidate");
    assert_eq!(trace["events"][3]["route"], "gnb");
    assert_eq!(authorizations.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(matches!(accepted.unwrap(), AcceptOutcome::Session(_)));
    let session = dial.unwrap();
    assert_eq!(session.remote_id(), host.addr.id);
    let (_, selected) = session.connection_snapshot(None);
    assert_eq!(
        crate::p2p_upgrade::session_route(selected, &state, &cache, &session.remote_id()),
        RouteKind::Gnb,
    );
    tokio::join!(
        client.endpoint.close(),
        overlay.endpoint.close(),
        host.endpoint.close()
    );
}

#[tokio::test]
async fn app_prefers_lan_for_a_ticket_even_when_gnb_and_relay_are_advertised() {
    let host = node(SecretKey::generate(), true, None).await;
    let client = node(SecretKey::generate(), false, None).await;
    let (state, _) = mesh(host.addr.id, "123456789");
    state.update(|s| {
        let mut leases = s.gnb.lease_peers.to_vec();
        leases[0].virtual_ip = "127.0.0.3".into();
        s.gnb.lease_peers = leases.into();
    });
    let cache = LanDiscoveryCache::new();
    let mut mixed = host.addr.clone();
    mixed
        .addrs
        .insert(TransportAddr::Ip("127.0.0.3:1234".parse().unwrap()));
    mixed
        .addrs
        .insert(TransportAddr::Relay("https://127.0.0.1:9".parse().unwrap()));
    let token = [17; 32];
    let target = ResolvedTarget::Ticket(
        yq_core::ticket::new_ticket(mixed, token, yq_core::ticket::TICKET_TTL).unwrap(),
    );
    let (dial, accepted) = tokio::join!(
        dial_resolved_target(
            &state,
            &cache,
            &client,
            Some(&client),
            &target,
            None,
            None,
            None,
            None,
            caps(),
            permission::VIEW,
            None,
            None,
            our_features(),
            || {}
        ),
        accept_controller(&host, token, offer(), false),
    );
    assert!(matches!(accepted.unwrap(), AcceptOutcome::Session(_)));
    let session = dial.unwrap();
    let (_, selected) = session.connection_snapshot(None);
    assert_eq!(
        crate::p2p_upgrade::session_route(selected, &state, &cache, &session.remote_id()),
        RouteKind::Lan
    );
    tokio::join!(client.endpoint.close(), host.endpoint.close());
}
