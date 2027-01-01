//! Exercise the production reconnect supervisor and dialer across a real
//! socket change. Only GNB mesh membership and address observations are injected.
use super::*;
use crate::gnb_dial::loopback::{LocalDirectory, caps, mesh, node, offer};
use yq_core::transport::RouteKind;
use yq_core::transport::controlled::{AcceptOutcome, ZERO_TOKEN, accept_controller};
use yq_core::transport::endpoint::NodeEndpoint;

#[tokio::test]
async fn disconnect_stops_the_host_overlay_before_media_drains_and_revokes_only_manual_resume() {
    use yq_core::auth::GraceTrust;
    use yq_core::transport::controller::{RESUME_GRACE, connect_controller_addr};

    for upgrade in [false, true] {
        let host = node(SecretKey::generate(), true, None).await;
        let client = node(SecretKey::generate(), false, None).await;
        let (shutdown, stop) = watch::channel(false);
        let (events_tx, mut events) = mpsc::channel(4);
        supervise_sessions(
            {
                let client = client.clone();
                let addr = host.addr.clone();
                move || {
                    let client = client.clone();
                    let addr = addr.clone();
                    async move {
                        connect_controller_addr(
                            &client,
                            &addr,
                            caps(),
                            permission::VIEW,
                            None,
                            None,
                            || {},
                            yq_core::protocol::our_features(),
                        )
                        .await
                    }
                }
            },
            events_tx,
            stop,
        );
        let (event, accepted) = tokio::join!(
            events.recv(),
            accept_controller(&host, ZERO_TOKEN, offer(), false)
        );
        let Some(SessionEvent::Connected(viewer)) = event else {
            panic!("expected a controller session")
        };
        let AcceptOutcome::Session(peer) = accepted.unwrap() else {
            panic!("expected a controlled session")
        };
        let state = AppState::default();
        state.update(|s| s.being_controlled = true);
        let grace = GraceTrust::new();
        grace.remember(&peer.remote_id(), peer.granted(), RESUME_GRACE);
        // Simulate a join that cannot complete until the overlay is dismissed.
        let (stopped, drain) = tokio::sync::oneshot::channel();
        let observe = crate::controlled_host::observe_controlled_session(
            &peer,
            &state,
            &grace,
            async { drain.await.unwrap() },
            || {
                assert!(!state.lock().being_controlled);
                assert_eq!(grace.granted(&client.addr.id).is_some(), upgrade);
                stopped.send(()).unwrap();
            },
        );
        if upgrade {
            viewer.close_for_upgrade();
        } else {
            shutdown.send(true).unwrap();
        }
        tokio::time::timeout(Duration::from_secs(2), observe)
            .await
            .expect("host must stop while the viewer and both endpoints still exist");
        peer.close().await;
        assert_eq!(peer.controller_disconnected(), !upgrade);
        if upgrade {
            assert!(matches!(
                events.recv().await,
                Some(SessionEvent::Down { .. })
            ));
            shutdown.send(true).unwrap();
        } else {
            assert!(events.recv().await.is_none());
        }
        tokio::join!(client.endpoint.close(), host.endpoint.close());
    }
}

#[tokio::test]
async fn known_peer_reconnects_over_lan_or_gnb_without_contacting_the_directory() {
    for overlay in [false, true] {
        // The directory accepts TCP but will never return an HTTP response.
        let stalled = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let secret = SecretKey::generate();
        let directory = DirectoryHandle {
            dir: Arc::new(
                yq_core::directory::HttpDirectory::new(
                    &format!("http://{}", stalled.local_addr().unwrap()),
                    "",
                )
                .unwrap(),
            ),
            secret: secret.clone(),
        };
        let host = node(SecretKey::generate(), true, None).await;
        let client = node(secret, false, None).await;
        let (state, target) = mesh(host.addr.id, "123456789");
        let state = Arc::new(if overlay { state } else { AppState::default() });
        let cache = LanDiscoveryCache::new();
        let addr = *host.addr.ip_addrs().next().unwrap();
        if overlay {
            observe(&cache, host.addr.id, addr);
        } else {
            cache.upsert_batch(
                vec![LanDevice {
                    id_b64: discovery::txt_id(&host.addr.id),
                    addr,
                    addrs: vec![addr],
                    name: "Host".into(),
                    platform: "windows".into(),
                    short_id: "123456789".into(),
                }],
                None,
                std::time::Instant::now(),
                crate::state::unix_ms_now(),
            );
        }
        let (_, rx) = mpsc::unbounded_channel();
        let pin_rx = Arc::new(tokio::sync::Mutex::new(rx));
        let dial = dial_once(
            &client,
            overlay.then_some(&client),
            DialAttempt {
                desktop_control: false,
                first_directory_addr: None,
                browsed_epoch: None,
                rebrowse_on_miss: false,
                lan_fallback_sid: None,
                upgrade: None,
            },
            &cache,
            &target,
            caps(),
            permission::VIEW,
            None,
            Some(&directory),
            &state,
            &pin_rx,
        );
        let elapsed_clock = std::time::Instant::now();
        let (session, accepted) = tokio::select! {
            _ = stalled.accept() => panic!("a known peer waited on a directory request"),
            _ = tokio::time::sleep(Duration::from_secs(2)) => panic!("local reconnect stalled"),
            result = async { tokio::join!(dial, accept_controller(&host, ZERO_TOKEN, offer(), false)) } => result,
        };
        eprintln!(
            "stalled_directory overlay={overlay} ms={:.3}",
            elapsed_clock.elapsed().as_secs_f64() * 1000.0
        );
        let session = session.unwrap();
        assert_eq!(session.remote_id(), host.addr.id);
        assert!(matches!(accepted.unwrap(), AcceptOutcome::Session(_)));
        let (_, selected) = session.connection_snapshot(None);
        assert_eq!(
            crate::p2p_upgrade::session_route(selected, &state, &cache, &session.remote_id()),
            if overlay {
                RouteKind::Gnb
            } else {
                RouteKind::Lan
            },
        );
        tokio::join!(client.endpoint.close(), host.endpoint.close());
    }
}

fn observe(cache: &LanDiscoveryCache, host: EndpointId, addr: std::net::SocketAddr) {
    cache.invalidate_gnb();
    assert!(cache.upsert_gnb_batch(
        cache.gnb_epoch(),
        vec![LanDevice {
            id_b64: discovery::txt_id(&host),
            addr,
            addrs: vec![addr],
            name: "Host".into(),
            platform: "windows".into(),
            short_id: String::new(),
        }],
        None,
        std::time::Instant::now(),
        crate::state::unix_ms_now(),
    ));
}

async fn connected(
    events: &mut mpsc::Receiver<SessionEvent>,
    host: &NodeEndpoint,
    viewer: EndpointId,
    expected: RouteKind,
    state: &AppState,
    cache: &LanDiscoveryCache,
) -> (
    Box<ControllerSession>,
    yq_core::transport::controlled::ControlledSession,
) {
    let (event, accepted) = tokio::join!(
        events.recv(),
        accept_controller(host, ZERO_TOKEN, offer(), false)
    );
    let Some(SessionEvent::Connected(session)) = event else {
        panic!("expected Connected on {expected:?}")
    };
    let AcceptOutcome::Session(remote) = accepted.unwrap() else {
        panic!("host refused the same viewer")
    };
    assert_eq!(session.remote_id(), host.addr.id);
    assert_eq!(remote.remote_id(), viewer);
    assert_eq!(session.permission(), permission::VIEW);
    assert_eq!(remote.granted(), permission::VIEW);
    let (_, selected) = session.connection_snapshot(Some("127.0.0.1"));
    assert_eq!(
        crate::p2p_upgrade::session_route(selected, state, cache, &session.remote_id()),
        expected
    );
    (session, remote)
}

#[tokio::test]
async fn supervisor_recovers_via_relay_then_selects_the_same_peer_on_a_new_mesh_socket() {
    tokio::time::timeout(Duration::from_secs(25), exercise_switches(true))
        .await
        .expect("three real handshakes and two reconnects");
}

#[tokio::test]
async fn app_reconnect_waits_for_the_same_gnb_peer_without_using_a_live_relay() {
    tokio::time::timeout(Duration::from_secs(25), exercise_switches(false))
        .await
        .expect("three real handshakes and two reconnects, with no relay");
}

async fn exercise_switches(legacy_transport: bool) {
    let net = LocalDirectory::start().await;
    let host = net.controlled.endpoint.secret_key().clone();
    let host_id = host.public();
    let viewer = net.direct.addr.id;
    let direct_host = node(host.clone(), true, None).await;
    // Reserve the replacement socket now, while the old port is still bound.
    let intermediate = node(host.clone(), true, None).await;
    let recovered = node(host, true, None).await;
    let old_addr = *direct_host.addr.ip_addrs().next().unwrap();
    let (mesh_state, target) = mesh(host_id, &net.short_id);
    let state = Arc::new(mesh_state);
    let cache = Arc::new(LanDiscoveryCache::new());
    observe(&cache, host_id, old_addr);

    let (events_tx, mut events) = mpsc::channel(4);
    let (shutdown, shutdown_rx) = watch::channel(false);
    supervise_sessions(
        {
            let state = state.clone();
            let cache = cache.clone();
            let relay = net.relay.clone();
            let direct = net.direct.clone();
            let directory = Arc::new(DirectoryHandle {
                dir: net.handle.dir.clone(),
                secret: net.handle.secret.clone(),
            });
            let mut first = Some(net.controlled.addr.clone());
            move || {
                let (relay, direct, target) = (relay.clone(), direct.clone(), target.clone());
                let (directory, state, cache) = (directory.clone(), state.clone(), cache.clone());
                let attempt = DialAttempt {
                    desktop_control: false,
                    first_directory_addr: first.take(),
                    browsed_epoch: None,
                    rebrowse_on_miss: false,
                    lan_fallback_sid: None,
                    upgrade: None,
                };
                async move {
                    let (_, rx) = mpsc::unbounded_channel();
                    let result = dial_once(
                        &relay,
                        Some(&direct),
                        attempt,
                        &cache,
                        &target,
                        caps(),
                        permission::VIEW,
                        None,
                        Some(&directory),
                        &state,
                        &Arc::new(tokio::sync::Mutex::new(rx)),
                    )
                    .await;
                    if !legacy_transport || !result.as_ref().is_err_and(ConnectError::is_transient)
                    {
                        return result;
                    }
                    // Compatibility harness only. The application returns the
                    // transport error above and never performs this relay dial.
                    let ResolvedTarget::Directory { short_id, peer, .. } = &target else {
                        panic!("expected directory target")
                    };
                    let reply = directory
                        .dir
                        .lookup(&directory.secret, short_id)
                        .await
                        .unwrap();
                    let addr = reply.endpoint_addr.unwrap();
                    assert!(reply.online);
                    assert_eq!(addr.id, *peer);
                    assert!(addr.ip_addrs().next().is_none());
                    yq_core::transport::controller::connect_controller_addr(
                        &relay,
                        &addr,
                        caps(),
                        permission::VIEW,
                        None,
                        None,
                        || {},
                        yq_core::protocol::our_features(),
                    )
                    .await
                }
            }
        },
        events_tx,
        shutdown_rx,
    );

    let (first, first_peer) = connected(
        &mut events,
        &direct_host,
        viewer,
        RouteKind::Gnb,
        &state,
        &cache,
    )
    .await;
    // Remove the real listener and publish a black hole before the retry.
    let hole = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    observe(&cache, host_id, hole.local_addr().unwrap());
    direct_host.endpoint.close().await;
    assert!(matches!(
        events.recv().await,
        Some(SessionEvent::Down { .. })
    ));
    drop((first, first_peer));
    let mut packet = [0u8; 2048];
    let (_, from) = hole.recv_from(&mut packet).await.unwrap();
    assert!(net.direct.endpoint.bound_sockets().contains(&from));
    let (next_host, next_kind) = if legacy_transport {
        (&net.controlled, RouteKind::SelfRelay)
    } else {
        // Keep the directory's live relay available for longer than the
        // 2.5s direct dial deadline. A bypass must fail this test immediately.
        tokio::select! {
            _ = net.controlled.endpoint.accept() => panic!("reconnect reached a forbidden relay"),
            e = events.recv() => panic!("unexpected event before GNB recovered: {}", e.is_some()),
            _ = tokio::time::sleep(Duration::from_secs(3)) => {}
        }
        observe(
            &cache,
            host_id,
            *intermediate.addr.ip_addrs().next().unwrap(),
        );
        (&intermediate, RouteKind::Gnb)
    };
    let (fallback, fallback_peer) =
        connected(&mut events, next_host, viewer, next_kind, &state, &cache).await;
    // Only the newly published direct socket can accept this final connection.
    let new_addr = *recovered.addr.ip_addrs().next().unwrap();
    assert_ne!(old_addr, new_addr);
    observe(&cache, host_id, new_addr);
    fallback_peer.close().await;
    assert!(matches!(
        events.recv().await,
        Some(SessionEvent::Down { .. })
    ));
    drop(fallback);
    let (_last, last_peer) = connected(
        &mut events,
        &recovered,
        viewer,
        RouteKind::Gnb,
        &state,
        &cache,
    )
    .await;
    shutdown.send(true).unwrap();
    last_peer.close().await;
    intermediate.endpoint.close().await;
    recovered.endpoint.close().await;
    net.close().await;
}
