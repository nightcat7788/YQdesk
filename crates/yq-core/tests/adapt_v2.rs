//! Integration tests for adaptation controller v2 wired into the sender (plan 3A Tasks 5-6).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use yq_core::clock::monotonic_ns;
use yq_core::media::adapt::AdaptView;
use yq_core::media::recv::{ReceiverConfig, run_receiver};
use yq_core::media::send::{AdaptMode, SenderConfig, run_sender};
use yq_core::platform::{
    CapturedFrame, EncodedBytes, Encoder, EncoderCapabilities, PlatformError, ScaleTier,
};
use yq_core::protocol::Codec;
use yq_core::testutil::{
    FakeCapture, FakeDecoder, FakePresenter, connected_pair, connected_pair_on,
};
use yq_core::transport::impair::Profile;

#[derive(Default)]
struct Ledger {
    rebuilds: Vec<(u32, ScaleTier)>,
    post_rebuild_frames: Vec<(bool, u16, u16)>,
}

struct PadsNotFollowsEncoder {
    frame_bytes: usize,
    scale: ScaleTier,
    caps: EncoderCapabilities,
    fail_rebuild: bool,
    rebuilt_pending: bool,
    ledger: Arc<Mutex<Ledger>>,
}

impl PadsNotFollowsEncoder {
    fn new(frame_bytes: usize, ledger: Arc<Mutex<Ledger>>) -> Self {
        Self {
            frame_bytes,
            scale: ScaleTier::Full,
            caps: EncoderCapabilities {
                bitrate_honoured: false,
                scaled_rebuild: true,
                intra_refresh: false,
            },
            fail_rebuild: false,
            rebuilt_pending: false,
            ledger,
        }
    }
}

impl Encoder for PadsNotFollowsEncoder {
    fn encode(
        &mut self,
        frame: CapturedFrame,
        force_keyframe: bool,
    ) -> Result<EncodedBytes, PlatformError> {
        let (w, h) = self.scale.scaled(frame.display.width, frame.display.height);
        let keyframe = force_keyframe || self.rebuilt_pending;
        if self.rebuilt_pending {
            self.ledger
                .lock()
                .unwrap()
                .post_rebuild_frames
                .push((keyframe, w, h));
            self.rebuilt_pending = false;
        }
        Ok(EncodedBytes {
            width: w,
            height: h,
            keyframe,
            codec: Codec::H264,
            data: vec![0u8; self.frame_bytes],
            encode_done_ns: monotonic_ns(),
        })
    }

    fn set_bitrate_kbps(&mut self, _bitrate_kbps: u32) -> Result<bool, PlatformError> {
        Ok(false)
    }

    fn rebuild_scaled(&mut self, bitrate_kbps: u32, scale: ScaleTier) -> Result<(), PlatformError> {
        self.ledger
            .lock()
            .unwrap()
            .rebuilds
            .push((bitrate_kbps, scale));
        if self.fail_rebuild {
            return Err(PlatformError::Unsupported("refused by test".into()));
        }
        self.scale = scale;
        self.rebuilt_pending = true;
        Ok(())
    }

    fn capabilities(&self) -> EncoderCapabilities {
        self.caps
    }
}

async fn pump_frames(control: yq_core::testutil::FakeCaptureControl, ms_total: u64) {
    let end = tokio::time::Instant::now() + Duration::from_millis(ms_total);
    while tokio::time::Instant::now() < end {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(16)).await;
    }
}

#[tokio::test]
async fn v2_on_a_clean_loopback_never_cuts_and_climbs_without_rebuild() {
    let (remote, session) = connected_pair().await;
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
    let ledger = Arc::new(Mutex::new(Ledger::default()));
    let sender = run_sender(
        remote,
        capture,
        PadsNotFollowsEncoder::new(4096, Arc::clone(&ledger)),
        SenderConfig {
            adapt: AdaptMode::V2,
            ..SenderConfig::default()
        },
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(15), pump_frames(control, 3200))
        .await
        .expect("pump timeout");
    let snap = sender.snapshot.borrow().clone();
    sender.stop();
    receiver.stop();
    let _ = sender.join().await;
    let _ = receiver.join().await;
    assert_eq!(snap.adapt_view.cuts, 0);
    assert_eq!(snap.adapt_view.rebuilds, 0);
    assert_eq!(snap.adapt_view.fps_cap, 0);
    assert!(ledger.lock().unwrap().rebuilds.is_empty());
}

#[tokio::test]
async fn v2_survives_a_half_rate_link() {
    let (remote, session, _net) = connected_pair_on(Profile::capped(4, 7)).await;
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
    let ledger = Arc::new(Mutex::new(Ledger::default()));
    let sender = run_sender(
        remote,
        capture,
        PadsNotFollowsEncoder::new(33 * 1024, Arc::clone(&ledger)),
        SenderConfig {
            adapt: AdaptMode::V2,
            ..SenderConfig::default()
        },
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(20), pump_frames(control, 6000))
        .await
        .expect("pump timeout");
    let snap = sender.snapshot.borrow().clone();
    sender.stop();
    receiver.stop();
    let _ = sender.join().await;
    let _ = receiver.join().await;
    assert!(
        snap.adapt_view.rebuilds >= 1,
        "expected v2 rebuild on 4 Mbit link, got {:?}",
        snap.adapt_view
    );
    let first = ledger.lock().unwrap().rebuilds[0];
    assert!(
        first.0 <= 4000,
        "first rebuild must be <= 4000 kbps, got {first:?}"
    );
}

#[tokio::test]
async fn the_rebuild_answer_reaches_the_controller() {
    let (remote, session, _net) = connected_pair_on(Profile::capped(2, 7)).await;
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
    let ledger = Arc::new(Mutex::new(Ledger::default()));
    let mut enc = PadsNotFollowsEncoder::new(33 * 1024, Arc::clone(&ledger));
    enc.fail_rebuild = true;
    let sender = run_sender(
        remote,
        capture,
        enc,
        SenderConfig {
            adapt: AdaptMode::V2,
            ..SenderConfig::default()
        },
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(15), pump_frames(control, 4000))
        .await
        .expect("pump timeout");
    let snap = sender.snapshot.borrow().clone();
    sender.stop();
    receiver.stop();
    let _ = sender.join().await;
    let _ = receiver.join().await;
    let attempts = ledger.lock().unwrap().rebuilds.len();
    assert!(
        (1..=2).contains(&attempts),
        "refused rebuild must trigger 5 s cooldown, got {attempts} attempts"
    );
    assert!(
        snap.adapt_view.bitrate_kbps < 8000,
        "expected bitrate < 8000, got {:?}",
        snap.adapt_view
    );
}

#[tokio::test]
async fn an_encoder_that_cannot_scale_stays_full_on_slow_link() {
    let (remote, session, _net) = connected_pair_on(Profile::capped_bps(500_000, 7)).await;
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
    let ledger = Arc::new(Mutex::new(Ledger::default()));
    let mut enc = PadsNotFollowsEncoder::new(16 * 1024, Arc::clone(&ledger));
    enc.caps.scaled_rebuild = false;
    let sender = run_sender(
        remote,
        capture,
        enc,
        SenderConfig {
            adapt: AdaptMode::V2,
            ..SenderConfig::default()
        },
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(15), pump_frames(control, 4500))
        .await
        .expect("pump timeout");
    let snap = sender.snapshot.borrow().clone();
    sender.stop();
    receiver.stop();
    let _ = sender.join().await;
    let _ = receiver.join().await;
    assert_eq!(snap.adapt_view.scale, ScaleTier::Full);
    assert!(
        snap.adapt_view.bitrate_kbps < 8000,
        "expected bitrate < 8000, got {:?}",
        snap.adapt_view
    );
}

#[tokio::test]
async fn every_post_rebuild_frame_is_a_keyframe_with_header_dimensions() {
    let (remote, session, _net) = connected_pair_on(Profile::capped_bps(700_000, 7)).await;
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
    let ledger = Arc::new(Mutex::new(Ledger::default()));
    let sender = run_sender(
        remote,
        capture,
        PadsNotFollowsEncoder::new(16 * 1024, Arc::clone(&ledger)),
        SenderConfig {
            adapt: AdaptMode::V2,
            ..SenderConfig::default()
        },
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(20), pump_frames(control, 6000))
        .await
        .expect("pump timeout");
    sender.stop();
    receiver.stop();
    let _ = sender.join().await;
    let _ = receiver.join().await;
    let guard = ledger.lock().unwrap();
    assert!(
        !guard.rebuilds.is_empty(),
        "must trigger at least one rebuild"
    );
    for (i, &(keyframe, w, h)) in guard.post_rebuild_frames.iter().enumerate() {
        let (_, tier) = guard.rebuilds[i];
        assert!(keyframe, "post-rebuild frame {i} must be keyframe");
        assert_eq!((w, h), tier.scaled(1920, 1080));
    }
}

#[tokio::test]
async fn without_adapt_nothing_is_asked() {
    let (remote, session) = connected_pair().await;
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
    let ledger = Arc::new(Mutex::new(Ledger::default()));
    let sender = run_sender(
        remote,
        capture,
        PadsNotFollowsEncoder::new(4096, Arc::clone(&ledger)),
        SenderConfig::default(),
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(10), pump_frames(control, 800))
        .await
        .expect("pump timeout");
    let snap = sender.snapshot.borrow().clone();
    sender.stop();
    receiver.stop();
    let _ = sender.join().await;
    let _ = receiver.join().await;
    assert_eq!(snap.adapt_view, AdaptView::default());
    assert!(ledger.lock().unwrap().rebuilds.is_empty());
}
