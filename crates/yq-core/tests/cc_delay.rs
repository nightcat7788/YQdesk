//! The delay-based controller's wiring: `CongestionControl::Delay` as the
//! third congestion-control choice, carrying frames over a clean impaired
//! link.
//!
//! The unit-level evidence for the controller's decisions lives in the
//! `#[cfg(test)]` module of `cc_delay.rs`, and this file only proves the
//! wiring. The reason: every real decision runs through `on_ack`, whose
//! `rtt` argument is a `noq_proto::RttEstimator` — and that type's
//! constructor is `pub(crate)` (noq-proto `paths.rs:787`), so no test
//! outside noq-proto can build one and a unit test cannot drive the ACK
//! path. A real connection over the in-process impaired link hands the
//! controller real estimators, which is what this file exercises.

use std::sync::Arc;
use std::time::Duration;

use yq_core::media::recv::*;
use yq_core::media::send::*;
use yq_core::testutil::*;
use yq_core::transport::endpoint::CongestionControl;
use yq_core::transport::impair::Profile;

/// One encoded frame of the fake source: the brief's 8192 bytes, about
/// 4 Mbit/s offered at 60 fps.
const FRAME_BYTES: usize = 8192;

/// Frames pushed, at 60 fps: two seconds of stream.
const FRAMES: u64 = 120;

/// The whole run - the link, the pushes, the drain, the report and the
/// shutdown - must finish inside this window. Every await of the test
/// sits under it, so a hung pipeline fails instead of hanging.
const RUN_WINDOW: Duration = Duration::from_secs(30);

/// Frames must flow with the delay controller selected on both ends: at
/// least 100 of the 120 frames received and at least 60 decoded. Pure
/// facts in every build - this suite measures no timing bound.
#[tokio::test]
async fn frames_flow_over_a_clean_pair_with_the_delay_controller() {
    let run = tokio::time::timeout(RUN_WINDOW, async {
        let (remote, session, _network) =
            connected_pair_on_with(Profile::CLEAN, CongestionControl::Delay).await;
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
        let snap = receiver.snapshot.clone();
        let (capture, control) = FakeCapture::new(1920, 1080);
        let sender = run_sender(
            Arc::clone(&remote),
            capture,
            FakeEncoder {
                delay: Duration::ZERO,
                frame_bytes: FRAME_BYTES,
            },
            SenderConfig::default(),
        )
        .unwrap();

        // 120 frames, each into its 16 ms slot on one absolute timeline.
        let start = tokio::time::Instant::now();
        for i in 0..FRAMES {
            control.push_frame();
            tokio::time::sleep_until(start + Duration::from_millis(16) * (i as u32 + 1)).await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let report = snap.borrow().report.clone();

        sender.stop();
        let sender_stopped = tokio::time::timeout(Duration::from_secs(10), sender.join()).await;
        receiver.stop();
        let receiver_stopped = tokio::time::timeout(Duration::from_secs(10), receiver.join()).await;
        (report, sender_stopped, receiver_stopped)
    })
    .await;

    let (report, sender_stopped, receiver_stopped) = run.expect("the run must finish within 30 s");
    assert!(
        sender_stopped.is_ok(),
        "the sender did not stop within 10 s"
    );
    assert!(
        receiver_stopped.is_ok(),
        "the receiver did not stop within 10 s"
    );
    assert!(
        report.received >= 100,
        "only {} of {FRAMES} frames arrived with the delay controller",
        report.received
    );
    assert!(
        report.decoded >= 60,
        "only {} of {FRAMES} frames decoded with the delay controller",
        report.decoded
    );
}
