//! Exercise the production reconnect supervisor and dialer across a real
//! socket change. Only GNB mesh membership and address observations are injected.
use super::*;
use crate::gnb_dial::loopback::{LocalDirectory, caps, mesh, node, offer};
use yq_core::transport::RouteKind;
use yq_core::transport::controlled::{AcceptOutcome, ZERO_TOKEN, accept_controller};
use yq_core::transport::endpoint::NodeEndpoint;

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
    tokio::time::timeout(Duration::from_secs(25), exercise_switches())
        .await
        .expect("three real handshakes and two reconnects");
}

async fn exercise_switches() {
    let net = LocalDirectory::start().await;
    let host = net.controlled.endpoint.secret_key().clone();
    let host_id = host.public();
    let viewer = net.direct.addr.id;
    let direct_host = node(host.clone(), true, None).await;
    // Reserve the replacement socket now, while the old port is still bound.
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
                    first_directory_addr: first.take(),
                    browsed_epoch: None,
                    rebrowse_on_miss: false,
                    lan_fallback_sid: None,
                    upgrade: None,
                };
                async move {
                    let (_, rx) = mpsc::unbounded_channel();
                    dial_once(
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
    let (fallback, fallback_peer) = connected(
        &mut events,
        &net.controlled,
        viewer,
        RouteKind::SelfRelay,
        &state,
        &cache,
    )
    .await;
    let mut packet = [0u8; 2048];
    let (_, from) = hole
        .try_recv_from(&mut packet)
        .expect("reconnect skipped the new address");
    assert!(net.direct.endpoint.bound_sockets().contains(&from));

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
    recovered.endpoint.close().await;
    net.close().await;
}
