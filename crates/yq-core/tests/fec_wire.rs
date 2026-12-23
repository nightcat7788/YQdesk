//! Sender-side FEC gating and stripe-allocation consistency tests (plan 3B Task 3).

use std::sync::Arc;
use std::time::Duration;

use yq_core::media::fec::{FecConfig, FecMode, FecRatio};
use yq_core::media::recv::{ReceiverConfig, run_receiver};
use yq_core::media::send::{SenderConfig, run_sender};
use yq_core::protocol::{FEATURE_FEC, FramePlan, shards_on_stripe, stripe_of_shard};
use yq_core::testutil::{
    FakeCapture, FakeDecoder, FakeEncoder, FakePresenter, connected_pair_on_with_features,
};
use yq_core::transport::CongestionControl;
use yq_core::transport::impair::Profile;

#[tokio::test]
async fn a_peer_without_the_fec_bit_is_sent_plain_frames() {
    let (remote, session, _net) =
        connected_pair_on_with_features(Profile::CLEAN, CongestionControl::Cubic, 0, 0).await;
    let receiver = run_receiver(
        session,
        FakeDecoder {
            delay: Duration::ZERO,
        },
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        Arc::clone(&remote),
        capture,
        FakeEncoder {
            delay: Duration::ZERO,
            frame_bytes: 4096,
        },
        SenderConfig {
            fec: FecConfig {
                mode: FecMode::Fixed(FecRatio(8)),
                stripes: 8,
            },
            ..SenderConfig::default()
        },
    )
    .unwrap();
    let end = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < end {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let s_snap = sender.snapshot.borrow().clone();
    let r_snap = receiver.snapshot.borrow().clone();
    sender.stop();
    receiver.stop();
    let _ = sender.join().await;
    let _ = receiver.join().await;
    assert!(r_snap.presented > 0);
    assert_eq!(s_snap.fec_frames, 0);
    assert_eq!(s_snap.fec_parity_bytes, 0);
}

#[tokio::test]
async fn plain_frames_still_decode_on_a_new_receiver() {
    let (remote, session, _net) =
        connected_pair_on_with_features(Profile::CLEAN, CongestionControl::Cubic, FEATURE_FEC, 0)
            .await;
    let receiver = run_receiver(
        session,
        FakeDecoder {
            delay: Duration::ZERO,
        },
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();
    let (capture, control) = FakeCapture::new(1920, 1080);
    let sender = run_sender(
        remote,
        capture,
        FakeEncoder {
            delay: Duration::ZERO,
            frame_bytes: 4096,
        },
        SenderConfig {
            fec: FecConfig {
                mode: FecMode::Off,
                stripes: 8,
            },
            ..SenderConfig::default()
        },
    )
    .unwrap();
    let end = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < end {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let s_snap = sender.snapshot.borrow().clone();
    let r_snap = receiver.snapshot.borrow().clone();
    sender.stop();
    receiver.stop();
    let _ = sender.join().await;
    let _ = receiver.join().await;
    assert!(r_snap.presented > 0);
    assert_eq!(s_snap.fec_frames, 0);
}

#[test]
fn the_header_declares_the_stripes_that_actually_opened() {
    let plan = FramePlan::for_payload(64 * 1024, 8, 8).unwrap();
    for (total, stripes) in [(80usize, 8u8), (80, 3), (80, 1), (5, 5), (5, 4)] {
        let mut seen = Vec::new();
        for stripe in 0..stripes {
            let list = shards_on_stripe(total, stripes, stripe);
            for w in list.windows(2) {
                assert!(w[0] < w[1]);
            }
            for &idx in &list {
                assert_eq!(stripe_of_shard(idx, stripes), stripe);
                seen.push(idx);
            }
        }
        seen.sort();
        assert_eq!(seen, (0..total).collect::<Vec<_>>());
        let header = plan.header(0, stripes, 64 * 1024);
        assert!(header.is_valid());
        assert_eq!(header.stripes, stripes);
    }
}
