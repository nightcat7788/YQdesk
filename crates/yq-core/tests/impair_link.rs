//! The impaired link under real QUIC: two endpoints in this process talk
//! through it by address, a ticket and a handshake cross it, and the link's
//! rules show up as the numbers they claim. Nothing here opens a socket.
use std::sync::Arc;
use std::time::{Duration, Instant};

use iroh::{Endpoint, SecretKey};
use yq_core::clock::monotonic_ns;
use yq_core::protocol::{ALPN, ControlMessage};
use yq_core::testutil::{connected_pair_on, endpoint_on};
use yq_core::transport::impair::{ImpairNetwork, Profile, link_address as link_addr};

/// A link with the profile, its delivery thread, and two endpoints on it:
/// `a` accepts, `b` connects.
async fn pair(profile: Profile) -> (Endpoint, Endpoint, Arc<ImpairNetwork>) {
    let network = ImpairNetwork::new(profile);
    network.start();
    let a = endpoint_on(&network, SecretKey::from([1u8; 32]), true)
        .await
        .endpoint;
    let b = endpoint_on(&network, SecretKey::from([2u8; 32]), false)
        .await
        .endpoint;
    (a, b, network)
}

/// Echoes every accepted stream back.
fn echo(a: Endpoint) {
    tokio::spawn(async move {
        while let Some(incoming) = a.accept().await {
            let conn = incoming.accept().unwrap().await.unwrap();
            tokio::spawn(async move {
                while let Ok((mut send, mut recv)) = conn.accept_bi().await {
                    tokio::spawn(async move {
                        tokio::io::copy(&mut recv, &mut send).await.unwrap();
                        send.finish().unwrap();
                    });
                }
            });
        }
    });
}

/// Sends `payload` on one stream and returns the echo.  The writing runs in
/// its own task: an echo larger than the flow-control windows deadlocks
/// otherwise, because the echoer cannot read while its writing is blocked on
/// credit that only a reader grants.
async fn echo_round_trip(conn: &iroh::endpoint::Connection, payload: &[u8]) -> Vec<u8> {
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    let bytes = payload.to_vec();
    let writer = tokio::spawn(async move {
        send.write_all(&bytes).await.unwrap();
        send.finish().unwrap();
    });
    let echoed = recv.read_to_end(payload.len() + 1024).await.unwrap();
    writer.await.unwrap();
    echoed
}

/// The tests of the link's rules under real QUIC come from the probe that
/// established them; only the names of the link's items changed.
#[tokio::test]
async fn endpoints_talk_through_the_link_by_address() {
    let (a, b, link) = pair(Profile::CLEAN).await;
    echo(a.clone());
    // The endpoint itself advertises nothing: a ticket carries the address
    // `link_addr` builds instead.
    assert!(a.addr().addrs.is_empty(), "{:?}", a.addr());
    let addr = link_addr(&a);

    let conn = tokio::time::timeout(Duration::from_secs(30), b.connect(addr, ALPN))
        .await
        .unwrap_or_else(|_| panic!("the clean link's connect did not finish in 30 s"))
        .unwrap();
    let payload = vec![7u8; 1 << 20];
    let echoed = tokio::time::timeout(Duration::from_secs(30), echo_round_trip(&conn, &payload))
        .await
        .unwrap_or_else(|_| {
            panic!(
                "clean link: 1 MiB did not come back in 30 s: {:?}",
                link.stats()
            )
        });
    assert_eq!(echoed, payload);
    let stats = link.stats();
    assert!(stats.delivered > 0 && stats.dropped_loss == 0, "{stats:?}");
    println!("clean link, 1 MiB and back: {stats:?}");
    conn.close(0u32.into(), b"done");
}

#[tokio::test]
async fn the_delay_is_the_round_trip() {
    let (a, b, _link) = pair(Profile {
        delay: Duration::from_millis(15),
        ..Profile::CLEAN
    })
    .await;
    echo(a.clone());
    let conn = tokio::time::timeout(Duration::from_secs(30), b.connect(link_addr(&a), ALPN))
        .await
        .unwrap_or_else(|_| panic!("the 15 ms link's connect did not finish in 30 s"))
        .unwrap();
    for _ in 0..10 {
        let started = Instant::now();
        let echoed = tokio::time::timeout(Duration::from_secs(30), echo_round_trip(&conn, &[1u8]))
            .await
            .unwrap_or_else(|_| panic!("the 15 ms link did not answer a ping in 30 s"));
        assert_eq!(echoed, [1u8]);
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(29), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(200), "{elapsed:?}");
    }
    conn.close(0u32.into(), b"done");
}

#[tokio::test]
async fn a_clean_link_carries_four_mebibytes() {
    let (a, b, link) = pair(Profile::CLEAN).await;
    echo(a.clone());
    let conn = tokio::time::timeout(Duration::from_secs(30), b.connect(link_addr(&a), ALPN))
        .await
        .unwrap_or_else(|_| panic!("the clean link's connect did not finish in 30 s"))
        .unwrap();
    let payload = vec![8u8; 4 << 20];
    let started = Instant::now();
    let echoed = tokio::time::timeout(Duration::from_secs(20), echo_round_trip(&conn, &payload))
        .await
        .unwrap_or_else(|_| panic!("clean link: 4 MiB did not come back: {:?}", link.stats()));
    assert_eq!(echoed.len(), payload.len());
    println!("clean link, 4 MiB and back in {:?}", started.elapsed());
    conn.close(0u32.into(), b"done");
}

/// M4's network for a QUIC stream: the link loses 2 % of the packets and
/// the stream still completes.  The share itself is pinned by the link's
/// unit test; here there are too few packets for a tight band.  The payload
/// is small on purpose: CUBIC makes about 2 Mbit/s of this network.
#[tokio::test]
async fn two_percent_loss_leaves_the_stream_completing() {
    let (a, b, link) = pair(Profile::m4(7)).await;
    echo(a.clone());
    let conn = tokio::time::timeout(Duration::from_secs(30), b.connect(link_addr(&a), ALPN))
        .await
        .unwrap_or_else(|_| panic!("the M4 link's connect did not finish in 30 s"))
        .unwrap();
    let payload = vec![9u8; 256 << 10];
    let started = Instant::now();
    let echoed = tokio::time::timeout(Duration::from_secs(30), echo_round_trip(&conn, &payload))
        .await
        .unwrap_or_else(|_| {
            panic!(
                "M4 link: 256 KiB did not come back in 30 s: link {:?}, quic {:#?}",
                link.stats(),
                conn.stats()
            )
        });
    assert_eq!(echoed, payload);
    let elapsed = started.elapsed();
    let stats = link.stats();
    let loss = stats.dropped_loss as f64 / stats.sent as f64;
    assert!(stats.dropped_loss >= 2, "{stats:?}");
    assert!(loss < 0.1, "{loss:.4} of {} packets", stats.sent);
    let quic = conn.stats();
    assert!(quic.lost_packets > 0, "QUIC saw no loss");
    println!(
        "256 KiB and back in {elapsed:?}; {} packets, {loss:.4} lost, QUIC lost {}",
        stats.sent, quic.lost_packets
    );
    conn.close(0u32.into(), b"done");
}

#[tokio::test]
async fn the_rate_cap_holds_the_link_to_its_rate() {
    let (a, b, link) = pair(Profile::capped(4, 3)).await;
    echo(a.clone());
    let conn = tokio::time::timeout(Duration::from_secs(30), b.connect(link_addr(&a), ALPN))
        .await
        .unwrap_or_else(|_| panic!("the capped link's connect did not finish in 30 s"))
        .unwrap();
    let payload = vec![5u8; 400 * 1024];
    let started = Instant::now();
    let echoed = tokio::time::timeout(Duration::from_secs(30), echo_round_trip(&conn, &payload))
        .await
        .unwrap_or_else(|_| {
            panic!(
                "capped link: 400 KiB did not come back in 30 s: {:?}",
                link.stats()
            )
        });
    assert_eq!(echoed, payload);
    let elapsed = started.elapsed();
    let stats = link.stats();
    let mbps = stats.delivered_bytes as f64 * 8.0 / elapsed.as_secs_f64() / 1e6;
    println!(
        "400 KiB and back in {elapsed:?}; {} KiB delivered at {mbps:.2} Mbit/s; {stats:?}",
        stats.delivered_bytes / 1024
    );
    assert!(
        elapsed >= Duration::from_millis(1500),
        "{elapsed:?}: 800 KiB at 4 Mbit/s is 1.6 s"
    );
    assert!(mbps <= 4.6, "{mbps:.2} Mbit/s through a 4 Mbit/s link");
    conn.close(0u32.into(), b"done");
}

#[tokio::test]
async fn a_blackout_drops_everything_in_its_window_and_the_session_survives() {
    let (a, b, link) = pair(Profile::m4(11)).await;
    echo(a.clone());
    let conn = tokio::time::timeout(Duration::from_secs(30), b.connect(link_addr(&a), ALPN))
        .await
        .unwrap_or_else(|_| panic!("the blackout link's connect did not finish in 30 s"))
        .unwrap();
    let payload = vec![3u8; 256 * 1024];
    // The transfer runs while the link goes away for 300 ms.
    let stream = {
        let (send, recv) = conn.open_bi().await.unwrap();
        (send, recv)
    };
    let (mut send, mut recv) = stream;
    let bytes = payload.clone();
    let writer = tokio::spawn(async move {
        send.write_all(&bytes).await.unwrap();
        send.finish().unwrap();
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    link.blackout(Duration::from_millis(300));
    let echoed = tokio::time::timeout(Duration::from_secs(30), recv.read_to_end(1 << 20))
        .await
        .unwrap()
        .unwrap();
    writer.await.unwrap();
    assert_eq!(echoed, payload);
    let stats = link.stats();
    assert!(stats.dropped_blackout > 0, "{stats:?}");
    println!("after a 300 ms blackout: {stats:?}");
    conn.close(0u32.into(), b"done");
}

#[tokio::test]
async fn the_handshake_and_the_ping_cross_the_link() {
    let (_controlled, controller, link) =
        tokio::time::timeout(Duration::from_secs(30), connected_pair_on(Profile::m4(3)))
            .await
            .unwrap_or_else(|_| panic!("the M4 pair did not come up in 30 s"));
    for _ in 0..10 {
        tokio::time::timeout(
            Duration::from_secs(30),
            controller.send_control(ControlMessage::Ping { t1: monotonic_ns() }),
        )
        .await
        .unwrap_or_else(|_| panic!("a Ping did not go out within 30 s"))
        .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // 每个 Ping 都要过链路到被控端，Pong 要回来：回来的 Pong 给主控端时钟。
    let clock = controller.clock();
    println!("clock after ten pings over M4: {:?}", clock.rtt_ns);
    assert!(clock.rtt_ns.is_some(), "no Pong came back: {clock:?}");
    assert!(link.stats().sent > 0, "{:?}", link.stats());
}
