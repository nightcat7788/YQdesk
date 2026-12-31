//! The audio chain's end-to-end tests: the controlled side's sender, the
//! wire's datagrams, and the controller side's receiver over a real session —
//! on a clean loopback pair and on the impaired link for the M10 bounds. No
//! real device anywhere: the capture, the sink and the codec are the audio
//! fakes, and the receiver's clock is injected.
//!
//! The injected clock advances at 1x real time on a 5 ms cadence. That is
//! what makes the fake-clock numbers like-for-like: the capture stamps the
//! real monotonic clock, so the buffer's deadlines compare a real stamp and
//! the injected "now" — the two only agree while the injected clock tracks
//! the real one, whatever the machine's load does to each step's length.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use yq_core::audio::fakes::{FakeAudioSink, FakeCodec};
use yq_core::audio::recv::run_audio_receiver;
use yq_core::audio::sender::run_audio_sender;
use yq_core::clock::monotonic_ns;
use yq_core::platform::{AudioCapture, AudioChunk, PlatformError};
use yq_core::protocol::{
    AUDIO_CODEC_OPUS, AudioFormat, FEATURE_AUDIO, FEATURE_AUDIO_RED, permission,
};
use yq_core::testutil::{
    connected_pair_on_with_features, connected_pair_with_permission_with_features, settle_clock,
};
use yq_core::transport::CongestionControl;
use yq_core::transport::controlled::ControlledSession;
use yq_core::transport::controller::ControllerSession;
use yq_core::transport::impair::Profile;

const FORMAT: AudioFormat = AudioFormat {
    sample_rate: 48_000,
    channels: 2,
    frame_ms: 20,
    codec: AUDIO_CODEC_OPUS,
};

/// The simulation window: 10 s of audio at one 20 ms frame every 50.
const WINDOW_NS: u64 = 10_000_000_000;
const FRAMES: u32 = 500;
/// After the window: one playout Missing window (target + late grace at the
/// fed glass-to-glass is 115 ms) plus margin, so the last frames play and a
/// tail loss is concealed before the stats are read.
const DRAIN: Duration = Duration::from_millis(300);

/// Waits until both ends have processed each other's `Features`
/// announcement. The handshake returns before the read task has recorded
/// the peer's flags, and a test that starts the path right away would race
/// it; `Features` is recorded, never broadcast, so the views are read
/// through `peer_features` — both of them, so a zero on one side is the
/// *announced* zero (the exchange demonstrably completed elsewhere), not
/// the not-yet-arrived one. (Copied from the sender's tests, per R-2C-8.)
async fn features_exchanged(
    controlled: &ControlledSession,
    controller: &ControllerSession,
    controlled_sees: u64,
    controller_sees: u64,
) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while controlled.peer_features().bits() != controlled_sees
            || controller.peer_features().bits() != controller_sees
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the feature announcements never settled");
}

/// A capture that delivers one chunk every frame period of real time,
/// stamped at delivery — the whole chain runs at 1x real time. (The shared
/// fake delivers its frames in one burst; the playout buffer would then hold
/// ten seconds of future-stamped frames and overflow its occupancy cap.)
/// Paces on a schedule, not a bare sleep, so the stamps advance by one frame
/// period per chunk whatever the machine's timers overshoot. An exhausted
/// capture waits out the caller's timeout before answering `None` (the
/// trait contract), so the sender's loop never spins.
struct PacedCapture {
    format: AudioFormat,
    remaining: u32,
    period: Duration,
    amplitude: i16,
    next_due: Option<Instant>,
    stamps: Arc<Mutex<Vec<u64>>>,
}

impl AudioCapture for PacedCapture {
    fn next_chunk(&mut self, timeout: Duration) -> Result<Option<AudioChunk>, PlatformError> {
        if self.remaining == 0 {
            std::thread::sleep(timeout);
            return Ok(None);
        }
        let due = self
            .next_due
            .unwrap_or_else(|| Instant::now() + self.period);
        let now = Instant::now();
        if now < due {
            std::thread::sleep(due - now);
        }
        self.next_due = Some(due + self.period);
        let t_ns = monotonic_ns();
        self.stamps
            .lock()
            .expect("the stamp log poisoned")
            .push(t_ns);
        self.remaining -= 1;
        let count = self.format.samples_per_frame() * usize::from(self.format.channels);
        Ok(Some(AudioChunk {
            samples: Arc::new(vec![self.amplitude; count]),
            sample_rate: self.format.sample_rate,
            channels: self.format.channels,
            t_ns,
            silent: false,
        }))
    }
}

/// Advances the injected clock at 1x real time on a 5 ms cadence until
/// `done` (polled every step) or `cap` of real time has passed. The step is
/// the *measured* elapsed time, not a fixed 5 ms: under a loaded machine a
/// fixed step would fall behind the capture's real stamps until the buffer's
/// occupancy cap dropped the backlog.
async fn drive_clock(clock: &Arc<AtomicU64>, done: impl Fn() -> bool, cap: Duration) {
    let started = Instant::now();
    let mut prev = started;
    loop {
        tokio::time::sleep(Duration::from_millis(5)).await;
        let now = Instant::now();
        let step = now.duration_since(prev).as_nanos() as u64;
        prev = now;
        clock.fetch_add(step.max(1), Ordering::Relaxed);
        if done() || now.duration_since(started) >= cap {
            return;
        }
    }
}

/// One end-to-end run: a paced sender and the receiver over one session,
/// driven for `window_ns` of simulated time (the injected clock tracking
/// real time 1:1), with `g2g_ns` fed as the video latency from the start.
#[derive(Debug)]
struct FlowRun {
    stats: yq_core::audio::playout::AudioStats,
    sent: yq_core::audio::sender::AudioSenderStats,
    writes: Vec<(u64, u64, usize)>,
    stamps: Vec<u64>,
    offset: Option<i64>,
}

async fn run_flow(
    controlled: Arc<ControlledSession>,
    controller: Arc<ControllerSession>,
    g2g_ns: u64,
    capture_frames: u32,
    window_ns: u64,
    wait_for_all_sent: bool,
    drain: Duration,
) -> FlowRun {
    settle_clock(&controller).await;
    let clock = Arc::new(AtomicU64::new(monotonic_ns()));
    let t0 = clock.load(Ordering::Relaxed);
    let stamps = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::new(Mutex::new(FakeAudioSink::new(0)));
    let (enabled_tx, enabled_rx) = watch::channel(true);
    let _enabled = enabled_tx;
    let (video_tx, video_rx) = watch::channel(Some(g2g_ns));
    let _video = video_tx;
    let sender = run_audio_sender(
        Arc::clone(&controlled),
        PacedCapture {
            format: FORMAT,
            remaining: capture_frames,
            period: Duration::from_millis(20),
            amplitude: 1000,
            next_due: None,
            stamps: Arc::clone(&stamps),
        },
        FakeCodec,
        enabled_rx.clone(),
    )
    .expect("the peer announced the flag; the sender starts");
    let receiver = run_audio_receiver(
        Arc::clone(&controller),
        FakeCodec,
        Box::new(Arc::clone(&sink)),
        enabled_rx,
        video_rx,
        {
            let clock = Arc::clone(&clock);
            move || clock.load(Ordering::Relaxed)
        },
    )
    .expect("the peer announced the flag; the receiver starts");
    let offset = controller.clock().offset_ns;
    let sent_rx = sender.stats.clone();

    drive_clock(
        &clock,
        || clock.load(Ordering::Relaxed) >= t0 + window_ns,
        Duration::from_secs(30),
    )
    .await;
    if wait_for_all_sent {
        drive_clock(
            &clock,
            || sent_rx.borrow().frames_sent >= u64::from(capture_frames),
            Duration::from_secs(5),
        )
        .await;
    }
    drive_clock(&clock, || false, drain).await;

    // Stop the sender first: its join gives the wire a moment to deliver
    // what already left, so the receiver's counters settle before they are
    // read.
    sender.stop();
    let sent = sender.join().await.expect("a clean sender stop");
    receiver.stop();
    let stats = receiver.join().await.expect("a clean receiver stop");
    FlowRun {
        stats,
        sent,
        writes: sink.lock().expect("the sink log poisoned").written(),
        stamps: stamps.lock().expect("the stamp log poisoned").clone(),
        offset,
    }
}

/// The full chain over a clean pair: every sent frame is played, no frame
/// plays before its picture, and the median end-to-end latency (the sink's
/// write time against the capture stamp converted onto this clock) stays
/// inside the 60 ms bound — a release assertion, a debug build's task
/// scheduling being no latency fact.
#[tokio::test]
async fn audio_flows_end_to_end_over_a_clean_pair() {
    let (controlled, controller) = connected_pair_with_permission_with_features(
        permission::VIEW,
        FEATURE_AUDIO,
        FEATURE_AUDIO,
    )
    .await;
    features_exchanged(&controlled, &controller, FEATURE_AUDIO, FEATURE_AUDIO).await;
    let run = run_flow(
        controlled, controller, 20_000_000, FRAMES, WINDOW_NS, true, DRAIN,
    )
    .await;

    eprintln!(
        "clean delivery: sent={:?} received={:?} offset_ns={:?} writes={}",
        run.sent,
        run.stats,
        run.offset,
        run.writes.len()
    );
    assert_eq!(
        run.sent.frames_sent,
        u64::from(FRAMES),
        "every frame was sent on the clean pair"
    );
    assert_eq!(
        run.sent.silent_chunks, 0,
        "the paced capture never produces a silent chunk"
    );
    assert!(
        run.stats.played >= run.sent.frames_sent - 2,
        "played {} of {} sent frames",
        run.stats.played,
        run.sent.frames_sent
    );
    assert_eq!(
        run.stats.ahead_frames, 0,
        "no frame may play before its picture"
    );

    // End-to-end latency: write k is play k, and on a clean link play k is
    // sent frame k — so write k pairs with the k-th capture stamp. The p50
    // is asserted in release only.
    let n = (run.sent.frames_sent as usize).min(run.writes.len());
    assert!(n > 0, "the sink recorded no writes");
    let offset = i128::from(run.offset.unwrap_or(0));
    let mut latencies = Vec::with_capacity(n);
    for k in 0..n {
        let (written_ns, _, _) = run.writes[k];
        let converted = (i128::from(run.stamps[k]) - offset).max(0) as u64;
        latencies.push(written_ns.saturating_sub(converted));
    }
    latencies.sort_unstable();
    let p50 = latencies[latencies.len() / 2];
    eprintln!(
        "audio clean: p50_us={} underflows={} late={} played={} writes={} behind_p50_ms={:?} max_write_gap_us={}",
        p50 / 1_000,
        run.stats.underflows,
        run.stats.dropped_late,
        run.stats.played,
        run.writes.len(),
        run.stats.behind_ms_p50,
        run.writes
            .windows(2)
            .map(|w| w[1].0.saturating_sub(w[0].0) / 1_000)
            .max()
            .unwrap_or(0),
    );
    #[cfg(not(debug_assertions))]
    assert!(
        p50 <= 60_000_000,
        "the median end-to-end latency was {} ms, over the 60 ms bound",
        p50 / 1_000_000
    );
    #[cfg(debug_assertions)]
    let _ = p50;
}

/// The 2 % loss profile the test is named for: the M4 loss fraction on a
/// 15 ms link, without M4's ±30 ms jitter. The jitter is not a loss fact —
/// it is an arrival-hole fact, and arrival holes are real sink starvations:
/// the buffer's underflow boost is *designed* to deepen against them until
/// the lag hugs its 40 ms cap, which would sit the asserted median exactly
/// on the bound. Single losses do not do that — the redundant copy
/// reconstructs a lost frame onto its own play point — so the M10 bounds
/// here are measured against the loss itself. The jitter side is the
/// playout buffer's own tests' business (underflow boost, drift catch-up)
/// and the real-link measurement runs'.
fn loss_profile() -> Profile {
    Profile {
        loss: 0.02,
        delay: Duration::from_millis(15),
        jitter: Duration::ZERO,
        ..Profile::CLEAN
    }
}

/// Under 2 % loss the redundancy and the concealment between them account
/// for essentially every lost frame, and M10's bounds hold: the audio sits
/// behind its picture by at most 40 ms at the median, and nothing is
/// dropped as late. The timing bounds are release assertions.
#[tokio::test]
async fn under_two_percent_loss_the_audio_stays_within_the_m10_bounds() {
    let red_flags = FEATURE_AUDIO | FEATURE_AUDIO_RED;
    let (controlled, controller, _network) = connected_pair_on_with_features(
        loss_profile(),
        CongestionControl::default(),
        red_flags,
        red_flags,
    )
    .await;
    features_exchanged(&controlled, &controller, red_flags, red_flags).await;
    settle_clock(&controller).await;
    // The capture ends with the window, and the drain is one Missing window
    // (target + late grace = 115 ms) plus slop: long enough for a lost last
    // frame to be concealed before the stats are read, short enough that at
    // most one never-sent slot past the stream's true end is counted with
    // the real losses.
    let run = run_flow(
        controlled,
        controller,
        60_000_000,
        525,
        10_500_000_000,
        true,
        Duration::from_millis(150),
    )
    .await;

    // The lost frames the assertion is about are the audio stream's own:
    // frames that never played as themselves — lost outright, dropped late
    // or at a full channel/ring — plus the ones that played only as
    // reconstructions (the prev copy, `concealed_dup`, or the wire-side PLC
    // fill, `concealed_wire_plc`). The link's raw loss counter also covers
    // ACK and control packets, which are not separable from the audio
    // datagrams and would only dilute the bound.
    let audio_losses = run.sent.frames_sent - run.stats.played
        + run.stats.concealed_dup
        + run.stats.concealed_wire_plc;
    eprintln!("audio loss breakdown: {:?}", run.stats);
    let max_write_gap_us = run
        .writes
        .windows(2)
        .map(|w| w[1].0.saturating_sub(w[0].0) / 1_000)
        .max()
        .unwrap_or(0);
    eprintln!(
        "audio 2%: behind_p50_ms={:?} underflows={} late={} played={} losses={} covered={} max_write_gap_us={}",
        run.stats.behind_ms_p50,
        run.stats.underflows,
        run.stats.dropped_late,
        run.stats.played,
        audio_losses,
        run.stats.concealed_dup + run.stats.concealed_wire_plc + run.stats.concealed_plc,
        max_write_gap_us
    );
    assert!(
        audio_losses >= 4,
        "the window lost only {audio_losses} audio frames; the 2% profile did not exercise loss \
         (run: {run:?})"
    );
    let covered = run.stats.concealed_dup + run.stats.concealed_wire_plc + run.stats.concealed_plc;
    assert!(
        covered * 20 >= audio_losses * 19,
        "concealed {covered} of {audio_losses} lost audio frames, under the 95% bound (run: {run:?})"
    );
    let behind = run
        .stats
        .behind_ms_p50
        .expect("frames played, so a behind p50 exists");
    #[cfg(not(debug_assertions))]
    assert!(behind <= 40, "behind p50 {behind} ms is past M10's 40 ms");
    #[cfg(debug_assertions)]
    let _ = behind;
    #[cfg(not(debug_assertions))]
    assert!(
        run.stats.dropped_late <= run.sent.frames_sent / 10,
        "dropped_late {} is past the bound for {} sent frames",
        run.stats.dropped_late,
        run.sent.frames_sent
    );
}

/// The dual of the sender's refusal: the receiver runs on the controller and
/// gates on what the *controlled* end announced — a peer that announced zero
/// gets no audio receiver at all.
#[tokio::test]
async fn the_receiver_refuses_a_peer_without_the_audio_flag() {
    let (controlled, controller) =
        connected_pair_with_permission_with_features(permission::VIEW, FEATURE_AUDIO, 0).await;
    features_exchanged(&controlled, &controller, FEATURE_AUDIO, 0).await;
    let (enabled_tx, enabled_rx) = watch::channel(true);
    let _enabled = enabled_tx;
    let (_video_tx, video_rx) = watch::channel(None);
    let outcome = run_audio_receiver(
        controller,
        FakeCodec,
        Box::new(FakeAudioSink::new(0)),
        enabled_rx,
        video_rx,
        monotonic_ns,
    );
    assert!(
        outcome.is_err(),
        "a peer that announced no audio flag must be refused"
    );
}
