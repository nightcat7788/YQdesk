//! Integration tests for recovery episodes and P-frame holding (plan 3A Task 7).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use yq_core::clock::monotonic_ns;
use yq_core::media::send::{
    AdaptMode, HOLD_BOUND_NS, INTRA_REFRESH_PERIOD, RECOVERY_FLOOR_KBPS, SenderConfig, run_sender,
};
use yq_core::platform::{
    CapturedFrame, EncodedBytes, Encoder, EncoderCapabilities, PlatformError, ScaleTier,
};
use yq_core::protocol::{Codec, ControlMessage, StreamReport};
use yq_core::testutil::{FakeCapture, connected_pair};

#[derive(Default)]
struct EncLedger {
    rebuilds: Vec<(u32, ScaleTier)>,
    intra_refresh: Vec<Option<u32>>,
}

struct RecordingIrEncoder {
    caps: EncoderCapabilities,
    ledger: Arc<Mutex<EncLedger>>,
}

impl Encoder for RecordingIrEncoder {
    fn encode(
        &mut self,
        frame: CapturedFrame,
        force_keyframe: bool,
    ) -> Result<EncodedBytes, PlatformError> {
        Ok(EncodedBytes {
            width: frame.display.width,
            height: frame.display.height,
            keyframe: force_keyframe,
            codec: Codec::H264,
            data: vec![1u8; 2048],
            encode_done_ns: monotonic_ns(),
        })
    }

    fn rebuild_scaled(&mut self, bitrate_kbps: u32, scale: ScaleTier) -> Result<(), PlatformError> {
        self.ledger
            .lock()
            .unwrap()
            .rebuilds
            .push((bitrate_kbps, scale));
        Ok(())
    }

    fn set_intra_refresh(&mut self, period: Option<u32>) -> Result<bool, PlatformError> {
        self.ledger.lock().unwrap().intra_refresh.push(period);
        Ok(self.caps.intra_refresh)
    }

    fn capabilities(&self) -> EncoderCapabilities {
        self.caps
    }
}

async fn fixed_rebuilds(
    bitrate_kbps: u32,
    requests: u64,
    duration: Duration,
) -> Vec<(u32, ScaleTier)> {
    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let ledger = Arc::new(Mutex::new(EncLedger::default()));
    let sender = run_sender(
        remote,
        capture,
        RecordingIrEncoder {
            caps: EncoderCapabilities {
                bitrate_honoured: false,
                scaled_rebuild: true,
                intra_refresh: true,
            },
            ledger: Arc::clone(&ledger),
        },
        SenderConfig {
            bitrate_kbps,
            adapt: AdaptMode::Off,
            ..SenderConfig::default()
        },
    )
    .unwrap();
    for i in 0..requests {
        session
            .send_control(ControlMessage::KeyframeRequest { after_seq: i })
            .await
            .unwrap();
    }
    let end = tokio::time::Instant::now() + duration;
    while tokio::time::Instant::now() < end {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let snap = sender.snapshot.borrow().clone();
    sender.stop();
    let _ = sender.join().await;
    assert_eq!(snap.keyframe_requests, requests);
    assert_eq!(snap.recovery_episodes, u32::from(requests >= 3));
    let guard = ledger.lock().unwrap();
    let applied = guard
        .rebuilds
        .last()
        .map_or(bitrate_kbps, |&(kbps, _)| kbps);
    assert_eq!(snap.stats.target_bitrate_kbps, applied);
    assert!(
        guard.intra_refresh.is_empty(),
        "intra_refresh defaults off; lever must not fire"
    );
    guard.rebuilds.clone()
}

#[tokio::test]
async fn a_keyframe_storm_rebuilds_once_at_half_the_constructed_bitrate() {
    assert_eq!(
        fixed_rebuilds(4000, 3, Duration::from_secs(1)).await,
        vec![((4000 / 2).max(RECOVERY_FLOOR_KBPS), ScaleTier::Full)]
    );
}

#[tokio::test]
async fn fixed_quality_recovers_after_the_storm_without_repeated_rebuilds() {
    // Observe encoder calls beyond the two-second quiet tail. The configured
    // target in SenderStats alone cannot prove that the encoder was restored.
    let calls = fixed_rebuilds(4000, 3, Duration::from_secs(5)).await;
    assert_eq!(
        calls,
        [
            (2000, ScaleTier::Full),
            (3000, ScaleTier::Full),
            (4000, ScaleTier::Full)
        ]
    );
}

#[tokio::test]
async fn fixed_quality_ignores_isolated_keyframe_requests() {
    let calls = fixed_rebuilds(4000, 2, Duration::from_millis(600)).await;
    assert!(calls.is_empty(), "{calls:?}");
}

#[tokio::test]
async fn fixed_quality_never_raises_a_low_target_to_the_recovery_floor() {
    let calls = fixed_rebuilds(RECOVERY_FLOOR_KBPS / 2, 3, Duration::from_secs(3)).await;
    assert!(calls.is_empty(), "{calls:?}");
}

#[tokio::test]
async fn the_intra_refresh_lever_follows_the_config_and_the_episode() {
    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let ledger = Arc::new(Mutex::new(EncLedger::default()));
    let sender = run_sender(
        remote,
        capture,
        RecordingIrEncoder {
            caps: EncoderCapabilities {
                bitrate_honoured: false,
                scaled_rebuild: true,
                intra_refresh: true,
            },
            ledger: Arc::clone(&ledger),
        },
        SenderConfig {
            intra_refresh: true,
            ..SenderConfig::default()
        },
    )
    .unwrap();
    for i in 0..3u64 {
        session
            .send_control(ControlMessage::KeyframeRequest { after_seq: i })
            .await
            .unwrap();
    }
    let end = tokio::time::Instant::now() + Duration::from_millis(2600);
    while tokio::time::Instant::now() < end {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    sender.stop();
    let _ = sender.join().await;
    let ir = ledger.lock().unwrap().intra_refresh.clone();
    assert_eq!(ir.first(), Some(&Some(INTRA_REFRESH_PERIOD)));
    assert_eq!(ir.last(), Some(&None));
}

#[tokio::test]
async fn an_old_receiver_is_never_held() {
    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let ledger = Arc::new(Mutex::new(EncLedger::default()));
    let sender = run_sender(
        remote,
        capture,
        RecordingIrEncoder {
            caps: EncoderCapabilities::default(),
            ledger,
        },
        SenderConfig::default(),
    )
    .unwrap();
    for i in 0..3u64 {
        session
            .send_control(ControlMessage::KeyframeRequest { after_seq: i })
            .await
            .unwrap();
    }
    let end = tokio::time::Instant::now() + Duration::from_millis(600);
    while tokio::time::Instant::now() < end {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let snap = sender.snapshot.borrow().clone();
    sender.stop();
    let _ = sender.join().await;
    assert_eq!(snap.held_frames, 0);
}

#[tokio::test]
async fn p_frames_are_held_until_stream_report_confirms_then_release_cleanly() {
    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let ledger = Arc::new(Mutex::new(EncLedger::default()));
    let sender = run_sender(
        remote,
        capture,
        RecordingIrEncoder {
            caps: EncoderCapabilities::default(),
            ledger,
        },
        SenderConfig::default(),
    )
    .unwrap();
    // Arm StreamReport awareness first.
    session
        .send_control(ControlMessage::StreamReport(StreamReport {
            completed_bytes: 1,
            ..StreamReport::default()
        }))
        .await
        .unwrap();
    // Start a keyframe-storm recovery episode (3 requests in 2 s).
    for i in 0..3u64 {
        session
            .send_control(ControlMessage::KeyframeRequest { after_seq: i })
            .await
            .unwrap();
    }
    // Wait one stats tick (100 ms) so the recovery episode activates before frames push.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let hold_end = tokio::time::Instant::now() + Duration::from_millis(600);
    while tokio::time::Instant::now() < hold_end {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let held_during = sender.snapshot.borrow().held_frames;
    assert!(
        held_during >= 1,
        "expected P-frames to be held until confirm"
    );
    // Confirm a newer keyframe decoded -> release hold and stop growing.
    session
        .send_control(ControlMessage::StreamReport(StreamReport {
            completed_bytes: 4096,
            last_keyframe_seq: 100,
            ..StreamReport::default()
        }))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let held_at_release = sender.snapshot.borrow().held_frames;
    let post_end = tokio::time::Instant::now() + Duration::from_millis(400);
    while tokio::time::Instant::now() < post_end {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let held_after = sender.snapshot.borrow().held_frames;
    sender.stop();
    let _ = sender.join().await;
    assert_eq!(
        held_after, held_at_release,
        "confirmed hold must not re-arm"
    );
}

#[tokio::test]
async fn lost_ack_resends_the_final_change_as_a_key_in_under_one_second() {
    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let mut sender = run_sender(
        remote,
        capture,
        RecordingIrEncoder {
            caps: EncoderCapabilities::default(),
            ledger: Arc::default(),
        },
        SenderConfig::default(),
    )
    .unwrap();
    session
        .send_control(ControlMessage::StreamReport(StreamReport {
            completed_bytes: 1,
            ..StreamReport::default()
        }))
        .await
        .unwrap();
    for after_seq in 0..3 {
        session
            .send_control(ControlMessage::KeyframeRequest { after_seq })
            .await
            .unwrap();
    }
    tokio::time::timeout(Duration::from_secs(1), async {
        while sender.snapshot.borrow().recovery_episodes == 0 {
            sender.snapshot.changed().await.unwrap();
        }
        while sender.snapshot.borrow().held_frames < 2 {
            control.push_frame();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("recovery must start before the hold deadline");
    // Neither another capture nor an ACK will wake the sender.
    let key = sender.snapshot.borrow().last_seq_sent;
    let update = tokio::time::timeout(Duration::from_millis(900), async {
        loop {
            let stream = session.next_frame_stream().await.unwrap().unwrap();
            if stream.header.seq > key {
                break stream.header;
            }
        }
    })
    .await
    .expect("the last change must not wait for the two-second bound");
    assert_eq!(update.seq, key + 1);
    assert!(update.is_keyframe());
    sender.stop();
    let _ = sender.join().await;
}

#[tokio::test]
async fn ack_releases_the_last_capture_even_if_the_screen_stops_changing() {
    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let mut sender = run_sender(
        remote,
        capture,
        RecordingIrEncoder {
            caps: EncoderCapabilities::default(),
            ledger: Arc::default(),
        },
        SenderConfig::default(),
    )
    .unwrap();
    session
        .send_control(ControlMessage::StreamReport(StreamReport {
            completed_bytes: 1,
            ..StreamReport::default()
        }))
        .await
        .unwrap();
    for after_seq in 0..3 {
        session
            .send_control(ControlMessage::KeyframeRequest { after_seq })
            .await
            .unwrap();
    }
    tokio::time::timeout(Duration::from_secs(1), async {
        while sender.snapshot.borrow().recovery_episodes == 0 {
            sender.snapshot.changed().await.unwrap();
        }
        while sender.snapshot.borrow().held_frames < 2 {
            control.push_frame();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("recovery must start before the hold deadline");
    let last_key = sender.snapshot.borrow().last_seq_sent;
    session
        .send_control(ControlMessage::StreamReport(StreamReport {
            completed_bytes: 4096,
            last_keyframe_seq: last_key,
            ..StreamReport::default()
        }))
        .await
        .unwrap();
    // No push_frame after the ACK. A paused desktop might not change again.
    tokio::time::timeout(Duration::from_millis(500), async {
        while sender.snapshot.borrow().last_seq_sent == last_key {
            sender.snapshot.changed().await.unwrap();
        }
    })
    .await
    .expect("last update stranded until the next capture");
    assert_eq!(sender.snapshot.borrow().last_seq_sent, last_key + 1);
    let resumed = tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            let frame = session.next_frame_stream().await.unwrap().unwrap();
            if frame.header.seq > last_key {
                break frame.header;
            }
        }
    })
    .await
    .unwrap();
    assert!(
        !resumed.is_keyframe(),
        "ACK release must not rely on the timeout IDR"
    );
    sender.stop();
    let _ = sender.join().await;
}

#[tokio::test]
async fn a_hold_never_outlives_two_keyframe_deadlines() {
    let (remote, session) = connected_pair().await;
    let (capture, control) = FakeCapture::new(1920, 1080);
    let ledger = Arc::new(Mutex::new(EncLedger::default()));
    let sender = run_sender(
        remote,
        capture,
        RecordingIrEncoder {
            caps: EncoderCapabilities::default(),
            ledger,
        },
        SenderConfig::default(),
    )
    .unwrap();
    session
        .send_control(ControlMessage::StreamReport(StreamReport {
            completed_bytes: 1,
            ..StreamReport::default()
        }))
        .await
        .unwrap();
    // Start a keyframe-storm recovery episode (3 requests in 2 s).
    for i in 0..3u64 {
        session
            .send_control(ControlMessage::KeyframeRequest { after_seq: i })
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    let bound = Duration::from_nanos(HOLD_BOUND_NS) + Duration::from_millis(900);
    let end = tokio::time::Instant::now() + bound;
    let mut seq_before_expire = 0u64;
    let mut captured_mid = false;
    while tokio::time::Instant::now() < end {
        control.push_frame();
        tokio::time::sleep(Duration::from_millis(25)).await;
        if !captured_mid && sender.snapshot.borrow().held_frames >= 2 {
            seq_before_expire = sender.snapshot.borrow().last_seq_sent;
            captured_mid = true;
        }
    }
    let seq_after = sender.snapshot.borrow().last_seq_sent;
    // Deltas encoded during the hold are not on the wire. The first frame
    // that follows them must not reference any of those suppressed deltas.
    let resumed = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let frame = session.next_frame_stream().await.unwrap().unwrap();
            if frame.header.seq > seq_before_expire {
                break frame.header;
            }
        }
    })
    .await
    .unwrap();
    assert!(
        resumed.is_keyframe(),
        "resumed on a dangling delta: {resumed:?}"
    );
    sender.stop();
    let _ = sender.join().await;
    assert!(captured_mid, "hold should have engaged");
    assert!(
        seq_after > seq_before_expire,
        "frames must flow again after hold bound expires: {seq_before_expire} -> {seq_after}"
    );
}
