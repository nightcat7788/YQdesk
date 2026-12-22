//! A keyframe is never abandoned for being big. Nothing after it can
//! decode without it, and asking for another one only brings a frame just
//! as large: on a link slower than roughly 13 Mbit/s a 96 KB H.264 keyframe
//! cannot arrive within the 60 ms frame deadline, and a stream that lost
//! sync could never get it back — measured on the impaired link, with a
//! 96 KB keyframe on a 4 Mbit/s link no frame was ever decoded while the
//! keyframe requests kept going out. A keyframe therefore gets its own
//! deadline, the bound on cross-frame blocking (1 s), and ordinary frames
//! keep the 60 ms one.
//!
//! The fake platform streams through `connected_pair_on` onto a rate-capped
//! link, and an encoder of this file's own gives keyframes and ordinary
//! frames different sizes. The counts assert in every build; the timing
//! bounds assert in release only — a debug build runs the pipeline an order
//! of magnitude slower and would measure the machine (R47). Two of them are
//! the first frame landing within the keyframe deadline and the
//! nothing-abandoned zeros of the first test: whether a frame counts as
//! `late` is decided against a wall-clock deadline in the read task, and a
//! loaded machine can push a debug build's payload read past the 60 ms
//! frame deadline long after the link has carried it — the zero then
//! measures scheduling, not the pipeline (and every `late` also records a
//! break point whose keyframe request would follow).

use std::time::Duration;

use yq_core::clock::monotonic_ns;
use yq_core::media::recv::*;
use yq_core::media::send::*;
use yq_core::platform::{CapturedFrame, EncodedBytes, Encoder, PlatformError};
use yq_core::protocol::{Codec, ReceiverReport};
use yq_core::testutil::*;
use yq_core::transport::impair::Profile;

/// A keyframe on the wire: about what the hardware H.264 encoder puts out
/// for a rich 1080p frame (96 KB), 190 ms on a 4 Mbit/s link — three frame
/// deadlines.
const KEYFRAME_BYTES: usize = 96 * 1024;

/// An ordinary frame small enough to arrive in a few milliseconds on the
/// same link.
const FRAME_BYTES: usize = 4 * 1024;

/// An ordinary frame too big for its own deadline: 80 ms on a 4 Mbit/s
/// link.
const BIG_FRAME_BYTES: usize = 40 * 1024;

/// A keyframe no link of this file can carry in a second: 1.6 s on
/// 4 Mbit/s.
const HUGE_KEYFRAME_BYTES: usize = 800 * 1024;

/// The slot between two frames of a run, in ms: 30 fps.
const SLOT_MS: u64 = 33;

/// Frames pushed per run: 2 s at [`SLOT_MS`], 6 s at [`SLOW_SLOT_MS`].
const FRAMES: u64 = 60;

/// The slot of the run that must not overload the link: 40 KiB frames
/// every 100 ms are 3.2 Mbit/s, under the link's 4.
const SLOW_SLOT_MS: u64 = 100;

/// A 4 Mbit/s link with a 100 ms buffer, nothing else impaired.
fn link() -> Profile {
    Profile::capped(4, 7)
}

/// An encoder whose keyframes and other frames have different sizes.
struct SizedEncoder {
    keyframe_bytes: usize,
    frame_bytes: usize,
}

impl Encoder for SizedEncoder {
    fn encode(
        &mut self,
        frame: CapturedFrame,
        force_keyframe: bool,
    ) -> Result<EncodedBytes, PlatformError> {
        let size = if force_keyframe {
            self.keyframe_bytes
        } else {
            self.frame_bytes
        };
        Ok(EncodedBytes {
            width: frame.display.width,
            height: frame.display.height,
            keyframe: force_keyframe,
            codec: Codec::H264,
            data: vec![0u8; size],
            encode_done_ns: monotonic_ns(),
        })
    }
}

struct Stream {
    control: FakeCaptureControl,
    sender: SenderHandle,
    receiver: ReceiverHandle,
    snap: tokio::sync::watch::Receiver<ReceiverSnapshot>,
}

async fn stream_on(keyframe_bytes: usize, frame_bytes: usize) -> Stream {
    let (remote, session, _network) = connected_pair_on(link()).await;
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
        SizedEncoder {
            keyframe_bytes,
            frame_bytes,
        },
        SenderConfig::default(),
    )
    .unwrap();
    Stream {
        control,
        sender,
        snap: receiver.snapshot.clone(),
        receiver,
    }
}

/// Pushes `FRAMES` frames, one every `slot_ms`, lets what is in flight
/// land for a while, and returns when the first frame was presented (on
/// the local clock, from the run's start), the receiver's counters, and
/// when the run ended.
async fn run(stream: &Stream, slot_ms: u64) -> (Option<u64>, ReceiverReport, u64) {
    let started_ns = monotonic_ns();
    let start = tokio::time::Instant::now();
    for i in 0..FRAMES {
        stream.control.push_frame();
        let slot = Duration::from_millis(slot_ms * (i + 1));
        tokio::time::sleep_until(start + slot).await;
    }
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    let first_presented_ns = stream
        .receiver
        .drain_traces()
        .iter()
        .map(|trace| trace.submitted_ns)
        .min();
    let ended_ns = monotonic_ns();
    let snapshot = stream.snap.borrow();
    (
        first_presented_ns.map(|at| at.saturating_sub(started_ns)),
        snapshot.report.clone(),
        ended_ns.saturating_sub(started_ns),
    )
}

async fn stop(stream: Stream) {
    stream.sender.stop();
    stream.receiver.stop();
    let stopped = tokio::time::timeout(Duration::from_secs(10), async {
        stream.sender.join().await.unwrap();
        stream.receiver.join().await.unwrap();
    })
    .await;
    assert!(stopped.is_ok(), "the pipelines did not stop within 10 s");
}

/// The first presentation must land within the keyframe deadline; release
/// only (see the module notes).
#[cfg(not(debug_assertions))]
fn assert_first_frame_within(first_presented_ns: Option<u64>, _ended_ns: u64) {
    let first = first_presented_ns.expect("a frame was presented");
    assert!(
        first < 1_000_000_000,
        "the first frame took {} ms",
        first / 1_000_000
    );
}

#[cfg(debug_assertions)]
fn assert_first_frame_within(_first: Option<u64>, _ended: u64) {}

/// Nothing was abandoned and nobody had to re-sync: every frame made its
/// deadline, so the keyframe's patience was never even needed. Release
/// only (see the module notes): the read task's deadlines are wall-clock,
/// and the zeros on a loaded debug build would measure the machine's
/// scheduling rather than the pipeline (R47); debug builds still print the
/// numbers and still keep the every-build counts below.
#[cfg(not(debug_assertions))]
fn assert_nothing_abandoned(report: &ReceiverReport, keyframe_requests: u64) {
    assert_eq!(report.late, 0, "nothing was abandoned as late");
    assert_eq!(keyframe_requests, 0);
}

#[cfg(debug_assertions)]
fn assert_nothing_abandoned(_report: &ReceiverReport, _keyframe_requests: u64) {}

#[tokio::test]
async fn a_keyframe_too_big_for_the_frame_deadline_still_decodes() {
    let stream = stream_on(KEYFRAME_BYTES, FRAME_BYTES).await;
    let (first_presented_ns, report, ended_ns) = run(&stream, SLOT_MS).await;
    println!(
        "keyframe {KEYFRAME_BYTES} B: first presented {:?}, decoded {}, late {}, dropped_stale {}, keyframe requests {}; run {} ms",
        first_presented_ns.map(|ns| ns / 1_000_000),
        report.decoded,
        report.late,
        report.dropped_stale,
        stream.snap.borrow().keyframe_requests,
        ended_ns / 1_000_000,
    );
    assert_first_frame_within(first_presented_ns, ended_ns);
    assert_nothing_abandoned(&report, stream.snap.borrow().keyframe_requests);
    assert!(
        report.decoded >= FRAMES / 2,
        "only {} of {FRAMES} frames decoded",
        report.decoded
    );
    stop(stream).await;
}

#[tokio::test]
async fn an_ordinary_frame_past_its_deadline_is_still_abandoned() {
    let stream = stream_on(KEYFRAME_BYTES, BIG_FRAME_BYTES).await;
    let (first_presented_ns, report, ended_ns) = run(&stream, SLOW_SLOT_MS).await;
    println!(
        "frames {BIG_FRAME_BYTES} B: first presented {:?}, decoded {}, late {}, keyframe requests {}; run {} ms",
        first_presented_ns.map(|ns| ns / 1_000_000),
        report.decoded,
        report.late,
        stream.snap.borrow().keyframe_requests,
        ended_ns / 1_000_000,
    );
    assert_first_frame_within(first_presented_ns, ended_ns);
    // The keyframe's patience does not extend to ordinary frames: each one
    // of these is voided at the frame deadline and breaks the chain.
    assert!(
        report.late >= 3,
        "only {} frames abandoned late",
        report.late
    );
    let requests = stream.snap.borrow().keyframe_requests;
    assert!(requests >= 1, "no keyframe was asked for");
    // The keyframes do decode — the patience is theirs alone — and little
    // else: what decodes is a keyframe asked for after a break.
    assert!(report.decoded >= 1, "no keyframe decoded");
    assert!(
        report.decoded < FRAMES / 2,
        "{} of {FRAMES} frames decoded; the ordinary frames were not abandoned",
        report.decoded
    );
    stop(stream).await;
}

#[tokio::test]
async fn a_keyframe_past_its_own_deadline_is_abandoned() {
    let stream = stream_on(HUGE_KEYFRAME_BYTES, FRAME_BYTES).await;
    let (first_presented_ns, report, ended_ns) = run(&stream, SLOT_MS).await;
    println!(
        "keyframe {HUGE_KEYFRAME_BYTES} B: first presented {:?}, decoded {}, late {}, keyframe requests {}; run {} ms",
        first_presented_ns.map(|ns| ns / 1_000_000),
        report.decoded,
        report.late,
        stream.snap.borrow().keyframe_requests,
        ended_ns / 1_000_000,
    );
    assert_eq!(report.decoded, 0, "nothing can decode before the keyframe");
    assert!(report.late >= 1, "the keyframe was never abandoned");
    let requests = stream.snap.borrow().keyframe_requests;
    assert!(
        requests >= 1,
        "the abandoned keyframe was not asked for again"
    );
    stop(stream).await;
}
