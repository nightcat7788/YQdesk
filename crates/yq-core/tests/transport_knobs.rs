//! The two recovery knobs on `transport_config` (plan 3C Task 3, brief
//! §3.6.4): the endpoint asks the peer to acknowledge every ack-eliciting
//! packet at once (`ack_frequency_config` with
//! `ack_eliciting_threshold(VarInt::from_u32(0))`) and starts its RTT
//! estimate at 100 ms instead of noq's 333 ms default (`initial_rtt`).
//!
//! Why the ack knob is safe towards an older peer (Review Focus item 4 of
//! this plan's global constraints): iroh's builder documents that the
//! provided configuration "will be ignored if the peer does not support the
//! acknowledgement frequency QUIC extension" (`iroh-1.7.0
//! src/endpoint/quic.rs:344-349`), and noq-proto's own support is always on
//! (`noq-proto-1.7.0 src/config/transport.rs:256-264`). Both ends of every
//! pair here are this repository's builds, so the loopback test below pins
//! the normal path (ack frames ≈ sent packets on the wire); the harmless
//! fallback towards a non-supporting peer rests on noq's negotiation itself
//! — a read guarantee, cited here, not a behaviour this repository can fake
//! a test for.
//!
//! The negotiated TransportParameters expose no public read (they surface
//! only into qlog; `noq-proto-1.7.0 src/connection/mod.rs:6747`), so the
//! behaviour statistics (`ConnectionStats`) are the only honest observation
//! of whether the request took effect.
//!
//! One observation shapes what the test counts: two of our endpoints
//! negotiate QUIC multipath, and the peer's acknowledgements of data-space
//! packets then arrive as PATH_ACK frames — recorded in
//! `ConnectionStats.frame_rx.path_acks`, while the plain `frame_rx.acks`
//! counter holds only the handshake-space acks (observed: 1–3 frames for a
//! whole 200 KiB transfer). The ratio below therefore counts
//! `frame_rx.acks + frame_rx.path_acks`: both counters are the peer's
//! acknowledgement frames for our packets. Baseline for comparison,
//! recorded and not run: with the default `ack_eliciting_threshold` of 1
//! the peer acknowledges about every other ack-eliciting packet (plus its
//! 25 ms `max_ack_delay`), so the same wire carries roughly half of this
//! test's ack-frame count — measured on the red run: 80 ack frames for 160
//! sent packets.

use std::time::Duration;

mod common;

use common::build_pair;
use yq_core::media::recv::{ReceiverConfig, run_receiver};
use yq_core::media::send::{SenderConfig, run_sender};
use yq_core::protocol::ALPN;
use yq_core::testutil::*;
use yq_core::transport::CongestionControl;
use yq_core::transport::impair::Profile;

/// About 200 KiB of stream payload, so the sender emits a few hundred data
/// packets: enough for the ack ratio to mean something, small enough to
/// stay inside one flow-control window (the stream receive window is
/// 1,250,000 bytes) so the reader never throttles the writer.
const PAYLOAD_BYTES: usize = 200 * 1024;

/// The writer pushes the payload in chunks of this size; noq splits stream
/// data into packets near the MTU itself.
const CHUNK_BYTES: usize = 4096;

/// Loopback delivers an ack in well under a millisecond; this wait only
/// covers the last packets' ack frames still in flight when the FIN was
/// read, before the stats are taken.
const ACK_SETTLE: Duration = Duration::from_millis(250);

/// Every awaited section of these tests runs under this bound.
const TEST_WINDOW: Duration = Duration::from_secs(30);

/// The controller writes about 200 KiB over one uni stream to a pair built
/// through `build_pair()` (both endpoints on this task's
/// `transport_config`); the controlled side reads it to the end. With the
/// ack-frequency request in effect the peer acknowledges essentially every
/// packet at once, so the sender's received ack frames reach at least 0.8
/// of its sent packets.
#[tokio::test]
async fn the_peer_acks_every_packet_when_asked() {
    let stats = tokio::time::timeout(TEST_WINDOW, async {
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
            let mut recv = conn.accept_uni().await.unwrap();
            let mut got = 0usize;
            let mut buf = [0u8; 16 * 1024];
            while let Some(n) = recv.read(&mut buf).await.unwrap() {
                got += n;
            }
            assert_eq!(got, PAYLOAD_BYTES, "the reader must reach the stream's end");
            (controlled, conn)
        });

        let conn = controller.endpoint.connect(addr, ALPN).await.unwrap();
        let mut send = conn.open_uni().await.unwrap();
        let chunk = vec![0xA5u8; CHUNK_BYTES];
        let mut remaining = PAYLOAD_BYTES;
        while remaining > 0 {
            let n = remaining.min(CHUNK_BYTES);
            send.write_all(&chunk[..n]).await.unwrap();
            remaining -= n;
        }
        send.finish().unwrap();
        let (_controlled, _controlled_conn) = server.await.unwrap();
        tokio::time::sleep(ACK_SETTLE).await;
        conn.stats()
    })
    .await
    .expect("the loopback transfer finishes within 30 s");

    // u64 arithmetic, no float: acks >= 0.8 * sent_packets. Both ack
    // counters are the peer's acknowledgement frames (see the module doc:
    // multipath carries them as PATH_ACK).
    let acks = stats.frame_rx.acks + stats.frame_rx.path_acks;
    assert!(
        acks * 10 >= stats.sent_packets * 8,
        "the peer acked only {} of {} sent packets ({}%), not the every-packet \
         behaviour the ack-frequency request asks for ({} plain ACK frames, \
         {} PATH_ACK frames)",
        acks,
        stats.sent_packets,
        100 * acks / stats.sent_packets.max(1),
        stats.frame_rx.acks,
        stats.frame_rx.path_acks,
    );
}

/// The regression pin: a pair on the impaired link's `Profile::CLEAN` with
/// `CongestionControl::Cubic` — both endpoints built on the same knob-carrying
/// `transport_config` — handshakes and carries 30 frames as before. The
/// knobs are additive: nothing about the handshake or the flow moved.
#[tokio::test]
async fn initial_rtt_and_ack_frequency_are_additive() {
    const FRAMES: u64 = 30;
    const FRAME_BYTES: usize = 4 * 1024;

    let report = tokio::time::timeout(TEST_WINDOW, async {
        let (remote, session, _network) =
            connected_pair_on_with(Profile::CLEAN, CongestionControl::Cubic).await;
        let mut presenter = FakePresenter::default();
        presenter.render_delay = Duration::ZERO;
        let receiver = run_receiver(
            session,
            FakeDecoder {
                delay: Duration::ZERO,
            },
            presenter,
            ReceiverConfig::default(),
        )
        .unwrap();
        let (capture, control) = FakeCapture::new(1920, 1080);
        let sender = run_sender(
            remote,
            capture,
            FakeEncoder {
                delay: Duration::ZERO,
                frame_bytes: FRAME_BYTES,
            },
            SenderConfig::default(),
        )
        .unwrap();

        // Each push represents a new capture. If this task was descheduled,
        // do not replay missed ticks back-to-back into the latest-frame slot:
        // it intentionally coalesces such bursts before sequence assignment.
        for _ in 0..FRAMES {
            control.push_frame();
            tokio::time::sleep(Duration::from_millis(16)).await;
        }
        // The last frame is pushed mid-flight; give it a bounded wait for
        // its decode instead of a fixed drain, so the count below stays
        // exact without depending on where the push lands. A pair that
        // stopped flowing fails here instead of passing short.
        let drained = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if receiver.snapshot.borrow().report.decoded >= FRAMES {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(
            drained.is_ok(),
            "the {} frames did not all decode within 5 s: {:?}, sender: {:?}",
            FRAMES,
            receiver.snapshot.borrow().report,
            sender.snapshot.borrow().clone()
        );
        let report = receiver.snapshot.borrow().report.clone();

        sender.stop();
        receiver.stop();
        sender.join().await.unwrap();
        receiver.join().await.unwrap();
        report
    })
    .await
    .expect("the clean-link run finishes within 30 s");

    assert_eq!(
        report.decoded, FRAMES,
        "every frame must decode over CLEAN on the knob-carrying config: {report:?}"
    );
    assert_eq!(
        report.dropped_stale, 0,
        "nothing arrives stale over CLEAN: {report:?}"
    );
    assert_eq!(
        report.late, 0,
        "nothing arrives late over CLEAN: {report:?}"
    );
}
