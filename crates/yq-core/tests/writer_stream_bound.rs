//! The writer's transport waits are bounded: a sender whose peer holds every
//! unidirectional-stream slot must keep consuming frames (dropping them,
//! newest wins) instead of parking inside `open_uni`, and `stop` + `join`
//! must land within their bound.
//!
//! Red on the unbounded writer: it parked inside `Connection::open_uni` until
//! the peer freed a stream id — which no one here ever does — so `join` never
//! completed and the test hit its 5 s bound. Under loss the bench measured
//! the same park at seconds (loss2 + BBR3 repeated 0.7-5.5 s stalls in
//! `open_video`, m4 + BBR3 one park of 23.3 s); the bounds cap all of them.

use std::sync::Arc;
use std::time::Duration;

use yq_core::media::send::{SenderConfig, run_sender};
use yq_core::protocol::{Codec, FrameHeader};
use yq_core::testutil::{FakeCapture, FakeEncoder, connected_pair_on_with};
use yq_core::transport::CongestionControl;
use yq_core::transport::controlled::SessionError;
use yq_core::transport::impair::Profile;

/// The frame cadence of the fake source: 50 fps, like the bench's synth
/// source, so the writer reaches the peer's stream limit within seconds.
const FRAME_PERIOD: Duration = Duration::from_millis(20);

/// How long the source runs before the stop: 600 frames at 50 fps is 12 s —
/// five times the peer's `max_concurrent_uni_streams` (100), so the writer
/// faces a blocked `open_uni` well before the stop.
const SOURCE_SECONDS: u64 = 12;

/// The profile is irrelevant to the mechanism: any link works, so the clean
/// one keeps the test fast and deterministic.
#[tokio::test]
async fn the_writer_does_not_park_when_the_peer_holds_every_stream_slot() {
    let (controlled, controller, _network) =
        connected_pair_on_with(Profile::CLEAN, CongestionControl::Cubic).await;

    // The controller session stays alive (the connection must not close) but
    // its pipeline never runs: nothing calls `next_frame_stream`, so the uni
    // dispatcher blocks holding a stream and every further frame stream sits
    // unaccepted. The sender side exhausts the peer's
    // `max_concurrent_uni_streams` (100) and `open_uni` blocks for good.
    let _keep_connection = Arc::clone(&controller);

    let (capture, control) = FakeCapture::new(64, 64);
    let sender = run_sender(
        Arc::clone(&controlled),
        capture,
        FakeEncoder {
            delay: Duration::ZERO,
            frame_bytes: 4 * 1024,
        },
        SenderConfig::default(),
    )
    .expect("run_sender inside a runtime");

    // Feed the source at its real cadence: the pipeline's slots hold one
    // frame each, so an unpaced burst would collapse into a handful of
    // frames and never reach the stream limit.
    let source = tokio::spawn(async move {
        let count = SOURCE_SECONDS * 1000 / FRAME_PERIOD.as_millis() as u64;
        for _ in 0..count {
            control.push_frame();
            tokio::time::sleep(FRAME_PERIOD).await;
        }
        count
    });
    let pushed = source.await.expect("the source task did not panic");
    assert!(
        pushed > 100,
        "the source produced fewer frames than the peer's stream limit: {pushed}"
    );

    // The bound is the test's own: stop + join must finish within 5 s. Before
    // the fix the writer sat inside the unbounded `open_uni` and this wait
    // expired (red); with the bounded waits the writer drops the frame it
    // cannot stream and observes the stop flag within one poll interval.
    let joined = tokio::time::timeout(Duration::from_secs(5), async move {
        sender.stop();
        sender.join().await
    })
    .await;
    assert!(
        joined.is_ok(),
        "the writer parked on stream credit: stop+join did not finish within 5 s"
    );
    let joined = joined.expect("within the bound");
    assert!(
        joined.is_ok(),
        "the sender pipeline gave up while the peer held the stream slots: {joined:?}"
    );
}

/// The receiver's STOP is a deliberate drop, never a transport failure: a
/// `write_payload` on a stopped stream comes back as the typed
/// `SessionError::Stopped` (the write's poll reads the stop reason), so the
/// writer can drop the frame and move on without matching strings. Every
/// STOP in this codebase is the receiver's own decision — its 60 ms frame
/// deadline, an abandoned stream, a skip — always with code 0.
#[tokio::test]
async fn write_payload_on_a_stopped_stream_types_the_error_as_stopped() {
    let (controlled, controller, _network) =
        connected_pair_on_with(Profile::CLEAN, CongestionControl::Cubic).await;
    let _keep_connection = Arc::clone(&controller);

    // Open the stream by hand (no pipeline runs here), let the peer abandon
    // it, and give the STOP a moment to arrive: the write then sees the stop
    // reason on its first poll instead of parking on the stream window.
    let mut video = controlled
        .open_video(&FrameHeader {
            seq: 1,
            capture_ns: 0,
            codec: Codec::H264.as_u8(),
            flags: 0,
            display_id: 0,
            width: 64,
            height: 64,
            payload_len: 2 * 1024 * 1024,
        })
        .await
        .expect("open_video inside a runtime");
    let frame_stream = tokio::time::timeout(Duration::from_secs(2), controller.next_frame_stream())
        .await
        .expect("the frame stream arrives within 2s")
        .expect("next_frame_stream does not fail on a live connection")
        .expect("the controller session is alive");
    frame_stream.abandon();
    tokio::time::sleep(Duration::from_millis(200)).await;

    // The payload exceeds the per-stream window (1,250,000 B), so on an
    // unstopped stream this write would park; on a stopped one it must
    // return at once with the typed error.
    let written = tokio::time::timeout(
        Duration::from_secs(2),
        video.write_payload(&vec![0u8; 2 * 1024 * 1024]),
    )
    .await
    .expect("a stopped write resolves at once; it does not park");
    assert!(
        matches!(written, Err(SessionError::Stopped(_))),
        "a stopped stream must type its write as SessionError::Stopped, got {written:?}"
    );
}
