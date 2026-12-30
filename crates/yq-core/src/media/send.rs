//! The controlled-side sender pipeline: capture → encode → write.
//!
//! Six execution units cooperate through two [`LatestSlot`]s of capacity 1
//! and a pair of watch channels, under one rule: latency never accumulates.
//! When a stage falls behind, the older frame is dropped, never queued. The
//! sixth, the adapt task, runs only with `SenderConfig::adapt`.
//!
//! 1. **capture thread** (`std::thread`): polls `capture.next_frame` into
//!    the captured slot. With a fps cap set (`SenderConfig::max_fps`,
//!    `SenderHandle::set_fps_cap`) it holds the newest frame and hands it
//!    over when the pacer's grid is due — capture keeps polling, nothing
//!    is dropped; without a cap (the default) every polled frame is handed
//!    over at once. Capture errors are logged and the loop continues;
//!    `DeviceLost` stops the pipeline.
//! 2. **encode thread** (`std::thread`): takes a frame, decides the keyframe
//!    (sequence 0, forced by the controller, or at the configured interval),
//!    encodes, and gives the writer up to [`STREAM_OPEN_BOUND`] to take
//!    the [`CodedFrame`] before encoding again. An eviction after that
//!    wait is counted in `dropped_unsent`. 30 consecutive encode
//!    failures stop the pipeline and [`SenderHandle::join`] names the last
//!    error — after a timeout a hardware encoder stays one frame misaligned,
//!    so logging forever is not an option.
//! 3. **writer task** (`tokio::spawn`): takes each frame asynchronously,
//!    opens one unidirectional stream per frame (the receiver frees the
//!    stream's concurrency slot when it drops its `RecvStream`; iroh allows
//!    100 concurrent uni streams per connection), writes the payload and
//!    finishes. Both transport waits are bounded (`STREAM_OPEN_BOUND`,
//!    `STREAM_WRITE_BOUND`, longer for a keyframe:
//!    `KEYFRAME_STREAM_WRITE_BOUND`): a frame the transport cannot take in
//!    time is dropped — newest wins — instead of parking the writer behind
//!    it, and so is a frame the receiver has stopped (its own deliberate
//!    drop, `SessionError::Stopped`): neither counts as a consecutive
//!    failure. `finish` treats an error as success by design: the receiver
//!    drops the stream right after reading the payload, beating our FIN. The
//!    same 30-in-a-row stop rule applies to `open_video`/`write_payload`.
//! 4. **stats task** (`tokio::spawn`): every 100 ms summarizes the trailing
//!    second (encode p50, queue p50, sent fps, drops), sends
//!    [`ControlMessage::SenderStats`] and refreshes the snapshot. It also
//!    watches `session.wait_closed()`: when the connection closes every unit
//!    is stopped and `running` becomes false in the snapshot.
//! 5. **keyframe task** (`tokio::spawn`): applies the controller's
//!    `KeyframeRequest { after_seq }` as `force_key_from = after_seq + 1`.
//!    Every applied request is counted in `keyframe_requests`.
//! 6. **adapt task** (`tokio::spawn`, only with `SenderConfig::adapt`):
//!    steps a [`Controller`] on every `ReceiverReport` and applies its
//!    decision: the fps cap here and now, the bitrate target and the rebuild
//!    through request slots that the encode thread serves before its next
//!    frame (`apply_encoder_requests`).
//!
//! The pipeline holds the `Arc<ControlledSession>` for as long as its tasks
//! run: dropping the last endpoint handle would close the connection
//! ungracefully, possibly mid-write.
//!
//! Dropping the [`SenderHandle`] stops the pipeline too: `Drop` signals the
//! same stop flag (idempotent with [`SenderHandle::stop`]) and only signals —
//! it never blocks or joins. The units' threads are detached; every one of
//! them observes the flag within one poll interval (100 ms) and exits on its
//! own, except while parked inside an in-flight transport call or a blocking
//! encode/decode call — see `join`. Between polls it releases the capture and
//! encoder objects it owns. This is what makes a panic unwinding through a
//! dropped handle safe.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinSet;
use tracing::{debug, warn};

use crate::clock::monotonic_ns;
use crate::media::adapt::{AdaptConfig, AdaptController, AdaptView, Report as AdaptReport};
use crate::media::control::{ControlConfig, ControlView, Controller, Report};
use crate::media::fec::{FecCodec, FecConfig, FecMode, FecReport, LayoutSweep, RatioController};
use crate::media::pacer::FramePacer;
use crate::media::recovery::Recovery;
use crate::media::refine::{StaticRefineConfig, StaticRefiner};
use crate::media::slot::LatestSlot;
use crate::platform::{Capture, CapturedFrame, CodedFrame, Encoder, PlatformError, ScaleTier};
use crate::protocol::{
    Codec, ControlMessage, FEATURE_FEC, FLAG_KEYFRAME, FrameHeader, FramePlan, SenderStats,
    stripe_of_shard,
};
use crate::stats::Samples;
use crate::transport::controlled::{ControlledSession, SessionError};
use crate::transport::controller::MAX_PAYLOAD_LEN;

/// Every unit polls its slot or stop flag with this period: idle work stays at
/// a handful of wakeups per second.
const POLL: Duration = Duration::from_millis(100);

/// The statistics cadence (summarize, send, refresh the snapshot).
const STATS_INTERVAL: Duration = Duration::from_millis(100);

/// An `open_video` call that took longer than this counts into `uni_open_waits`.
const OPEN_WAIT_THRESHOLD: Duration = Duration::from_millis(5);

/// How long the writer waits for a frame's stream to open. The timed call
/// is [`ControlledSession::open_video`] — `open_uni` (the credit wait) plus
/// the kind byte and the frame-header writes — so the bound covers all
/// three, not only the credit wait. None of them is bounded on its own:
/// when the peer's 100 uni-stream slots are held by frames nothing drains
/// any more (a collapsed congestion window, the receiver's 60 ms frame
/// deadline having STOPped them), the writer used to park here for seconds
/// — measured 0.7-5.5 s repeatedly under 2 % loss, once 23.3 s — and the
/// picture froze with it. The pipeline's own rule (design §7.3) is that
/// latency never accumulates and the newest frame wins: a frame whose
/// stream cannot open in three frame intervals at 60 fps is dropped instead
/// of queueing the writer behind it. On a healthy link an open returns in
/// far less than this, so nothing is ever dropped. The receiver sees the
/// seq gap, records a break (`break_sync` in recv.rs's accept task) and the
/// report task asks for a keyframe — the existing recovery path.
const STREAM_OPEN_BOUND: Duration = Duration::from_millis(50);

/// How long the writer waits to hand a frame's payload to the transport.
/// Normally buffering is instant; the wait appears only when a window is
/// exhausted — the per-stream receive window (1,250,000 B) or the
/// connection-level send window (10,000,000 bytes of buffered-but-unacked
/// data). Dropping the `VideoWriter` releases the stream: a reset frees its
/// unacked share at once, a finish frees it as the acks arrive. The
/// receiver reads a reset only as a logged error (the catch-all `Err` arm
/// of recv.rs's read task), never a protocol error; the break for the lost
/// frame comes from the receiver's own 60 ms read deadline (`Late` →
/// `break_sync`) or the next seq gap, and the keyframe request follows as
/// above. Six frame intervals at 60 fps: nothing is ever dropped on a
/// healthy link.
const STREAM_WRITE_BOUND: Duration = Duration::from_millis(100);

/// How long the writer waits to hand a KEYFRAME's payload to the transport.
/// The receiver gives a keyframe a full second (`keyframe_deadline` in
/// recv.rs — "never abandoned for being big": nothing after it decodes
/// without it, and the next one would be just as large), so the P-frame
/// bound above must not decide the keyframe's fate: at the shipped bitrate
/// a keyframe is 80-170 KB, which drains in 170-340 ms at the ~0.5 MB/s a
/// saturated link returns credit at — under the P-frame bound every
/// keyframe would drop, and each drop forces another keyframe dropped the
/// same way: the keyframe-request loop would never converge. One second
/// mirrors the receiver's patience exactly. The writer still cannot hang:
/// stop is observed between frames, and the wait ends at the bound, at the
/// receiver's STOP, or when the payload is buffered.
const KEYFRAME_STREAM_WRITE_BOUND: Duration = Duration::from_millis(1000);

/// Consecutive failures after which a unit gives up and stops the pipeline.
const MAX_CONSECUTIVE_FAILURES: u32 = 30;

/// The trailing one-second window the per-second statistics are computed over.
const WINDOW_NS: u64 = 1_000_000_000;

/// A peer can stop reporting without closing its session. Expire timestamps
/// on the capture side too, so minutes of silence cost one second of samples.
/// The hard cap also bounds a misbehaving non-blocking capture source.
#[derive(Default)]
struct CaptureWindow(VecDeque<u64>);

impl CaptureWindow {
    const MAX: usize = 1024;

    fn record(&mut self, now: u64) {
        self.count(now);
        if self.0.len() == Self::MAX {
            self.0.pop_front();
        }
        self.0.push_back(now);
    }

    fn count(&mut self, now: u64) -> u32 {
        while self
            .0
            .front()
            .is_some_and(|&at| now.saturating_sub(at) > WINDOW_NS)
        {
            self.0.pop_front();
        }
        self.0.len() as u32
    }
}

/// Gradual intra-refresh period enabled during a recovery episode when opted in.
pub const INTRA_REFRESH_PERIOD: u32 = 60;
/// Hard upper bound on P-frame holding after a requested keyframe (two 1 s deadlines).
pub const HOLD_BOUND_NS: u64 = 2_000_000_000;
/// Floor for the recovery episode's one-shot half-bitrate rebuild (kbps).
pub const RECOVERY_FLOOR_KBPS: u32 = 500;

/// Adaptation controller mode. `Off` (default) leaves the pipeline unchanged;
/// `V1` is the existing fps-first controller; `V2` is the bitrate-first
/// controller ([`crate::media::adapt`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AdaptMode {
    #[default]
    Off,
    V1,
    V2,
}

impl From<bool> for AdaptMode {
    fn from(on: bool) -> Self {
        if on { Self::V1 } else { Self::Off }
    }
}

enum Controllers {
    V1(Controller),
    V2(AdaptController),
}

/// Sender configuration; see [`SenderConfig::default`] for the shipped values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SenderConfig {
    pub codec: Codec,
    pub bitrate_kbps: u32,
    pub keyframe_interval: u64,
    /// Upper bound on the frames the capture thread hands over, in fps
    /// (the design's 120/60/30 levels); `0` — the default — means no cap
    /// and today's behavior.
    pub max_fps: u32,
    /// Adaptation controller mode (`Off` by default).
    pub adapt: AdaptMode,
    /// Whether an encoder rebuilt at a lower bitrate makes plain frames
    /// smaller (one that pads does); only then does the controller ever ask
    /// for a rebuild.
    pub rebuild_shrinks_frames: bool,
    /// Opt-in gradual intra-refresh lever during keyframe-storm recovery.
    pub intra_refresh: bool,
    /// Reed-Solomon video shard redundancy configuration (default: Auto, 8 stripes).
    pub fec: FecConfig,
}

impl Default for SenderConfig {
    fn default() -> Self {
        Self {
            codec: Codec::H264,
            bitrate_kbps: 8000,
            keyframe_interval: 120,
            max_fps: 0,
            adapt: AdaptMode::Off,
            rebuild_shrinks_frames: true,
            intra_refresh: false,
            fec: FecConfig::default(),
        }
    }
}

/// A fps cap as the pacer's interval in ns; `0` fps means no cap and
/// stores `0`.
fn fps_cap_interval_ns(fps: u32) -> u64 {
    if fps == 0 {
        0
    } else {
        1_000_000_000 / u64::from(fps)
    }
}

/// Combines the adaptation controller's requested fps cap with `SenderConfig::max_fps`:
/// when `max_fps > 0` (`60 | 120 | 144`), it acts as a hard ceiling even when
/// adaptation requests uncapped (`0`) or a higher cap.
fn effective_fps_cap(adapt_fps_cap: u32, max_fps: u32) -> u32 {
    match (adapt_fps_cap, max_fps) {
        (0, m) => m,
        (a, 0) => a,
        (a, m) => a.min(m),
    }
}

/// One encoded frame's timings, in microseconds.
#[derive(Clone, Copy)]
struct StageSample {
    /// When the frame finished encoding (`monotonic_ns`), for window pruning.
    at_ns: u64,
    /// `encode_done_ns − encode_start_ns`.
    encode_us: u64,
    /// `encode_start_ns − capture_ns`.
    queue_us: u64,
}

/// A point-in-time view of the sender, refreshed every 100 ms.
///
/// The brief lists `Copy` among the derives, but [`SenderStats`] (Task 2's
/// protocol type) does not implement `Copy`, so `Clone` is the strongest
/// derive this struct can carry without touching the frozen protocol file
/// (same situation as Task 6's `VideoOffer`); `Default` is a manual impl for
/// the same reason.
#[derive(Clone, Debug, PartialEq)]
pub struct SenderSnapshot {
    pub stats: SenderStats,
    /// Frames the writer dropped because their stream did not open within
    /// [`STREAM_OPEN_BOUND`] (the peer's stream slots were held).
    pub open_bound_drops: u64,
    /// Frames the writer dropped because their payload did not reach the
    /// transport within [`STREAM_WRITE_BOUND`] (the send window was full).
    pub write_bound_drops: u64,
    /// Frames whose write ended at the receiver's STOP
    /// ([`SessionError::Stopped`]) — the receiver's own deliberate drop,
    /// counted like a bound drop, never a consecutive failure.
    pub stopped_writes: u64,
    pub last_seq_sent: u64,
    pub written_frames: u64,
    pub keyframes: u64,
    /// `KeyframeRequest`s the keyframe task applied; the receiver asks for
    /// one every time it loses sync, so this counts that.
    pub keyframe_requests: u64,
    /// The adaptation controller's view of the link; all zeros while
    /// `SenderConfig::adapt` is off.
    pub control: ControlView,
    /// The v2 adaptation controller's view; default while not in `AdaptMode::V2`.
    pub adapt_view: AdaptView,
    /// P-frames held back after a requested keyframe during recovery (plan 3A).
    pub held_frames: u64,
    /// Recovery episodes entered via keyframe-storm detection (plan 3A).
    pub recovery_episodes: u32,
    /// Frames transmitted over FEC shard streams (plan 3B).
    pub fec_frames: u64,
    /// Current FEC ratio numerator (over 32).
    pub fec_ratio_num: u8,
    /// Cumulative parity shard bytes written (plan 3B).
    pub fec_parity_bytes: u64,
    /// Frames the capture delivered in the trailing second, as the adapt
    /// task last measured it; `0` while `SenderConfig::adapt` is off.
    pub source_fps: u32,
    pub running: bool,
}

impl Default for SenderSnapshot {
    fn default() -> Self {
        Self {
            stats: SenderStats {
                target_bitrate_kbps: 0,
                encode_us_p50: 0,
                queue_us_p50: 0,
                sent_fps: 0.0,
                dropped_unsent: 0,
                uni_open_waits: 0,
            },
            open_bound_drops: 0,
            write_bound_drops: 0,
            stopped_writes: 0,
            last_seq_sent: 0,
            written_frames: 0,
            keyframes: 0,
            keyframe_requests: 0,
            control: ControlView::default(),
            adapt_view: AdaptView::default(),
            held_frames: 0,
            recovery_episodes: 0,
            fec_frames: 0,
            fec_ratio_num: 0,
            fec_parity_bytes: 0,
            source_fps: 0,
            running: false,
        }
    }
}

/// [`run_sender`] was called outside any Tokio runtime.
#[derive(Debug, thiserror::Error)]
#[error("the pipeline must be started inside a Tokio runtime")]
pub struct NoRuntime;

type WriterSlot = LatestSlot<(CodedFrame, Option<RecoveryWrite>)>;

/// State shared by the six execution units.
struct Pipeline {
    stop_tx: watch::Sender<bool>,
    snapshot_tx: watch::Sender<SenderSnapshot>,
    /// Encoded frames waiting for the writer; capacity 1, newest wins. Its
    /// eviction counter IS the `dropped_unsent` statistic.
    encoded: Arc<WriterSlot>,
    /// First sequence number that must be encoded as a keyframe because the
    /// controller asked for it; `u64::MAX` while no request is pending.
    force_key_from: AtomicU64,
    keyframes: AtomicU64,
    keyframe_requests: AtomicU64,
    last_seq_sent: AtomicU64,
    uni_open_waits: AtomicU64,
    /// Frames dropped at the two transport bounds: [`STREAM_OPEN_BOUND`] /
    /// [`STREAM_WRITE_BOUND`] — the writer kept going, the frame did not.
    open_bound_drops: AtomicU64,
    write_bound_drops: AtomicU64,
    /// Frames whose write ended at the receiver's STOP
    /// ([`SessionError::Stopped`]) — its own deliberate drop (deadline,
    /// abandon, skip), counted like a bound drop, never a failure.
    stopped_writes: AtomicU64,
    /// The capture pacer's interval in ns; `0` = no cap. Written by
    /// [`Pipeline::set_fps_cap`] — by the handle on request, by the adapt
    /// task on every report — and read by the capture loop every turn.
    fps_cap_ns: AtomicU64,
    pressure_until_ns: AtomicU64,
    /// Frames the writer handed to the transport, and their payload bytes:
    /// what the adaptation controller reads against the receiver's count.
    written_frames: AtomicU64,
    written_bytes: AtomicU64,
    /// Source cadence, independent of how often the peer reports.
    captured_times: Mutex<CaptureWindow>,
    /// The adaptation controller; `None` while `SenderConfig::adapt` is
    /// off. The adapt task steps it, the stats task reads its view.
    controller: Mutex<Option<Controllers>>,
    /// The bitrate target the adapt task left for the encode thread, a
    /// parameterised rebuild request, and an intra-refresh toggle; each is
    /// served before the next frame is encoded, and only once.
    bitrate_request: Mutex<Option<u32>>,
    rebuild_request: Mutex<Option<(u32, ScaleTier)>>,
    /// Encoder's answer (`Some(true)` accepted, `Some(false)` refused) to the
    /// latest rebuild request; consumed by the v2 adapt task.
    rebuild_answer: Mutex<Option<bool>>,
    intra_refresh_request: Mutex<Option<Option<u32>>>,
    /// Capability flags read once from the encoder before spawning its thread.
    caps_intra_refresh: AtomicBool,
    /// Recovery P-frame holding state (plan 3A Task 7).
    hold: Arc<Mutex<RecoveryHold>>,
    stream_report_seen: AtomicBool,
    held_frames: AtomicU64,
    recovery_episodes: AtomicU32,
    recovery_active: AtomicBool,
    /// FEC state and codec (plan 3B Task 3).
    fec_ratio_num: AtomicU8,
    fec_frames: AtomicU64,
    fec_parity_bytes: AtomicU64,
    fec_codec: Arc<FecCodec>,
    /// Latest cumulative values seen in `StreamReport`, fed into v2.
    stream_completed_bytes: AtomicU64,
    stream_late_starved: AtomicU64,
    stream_parity_bytes: AtomicU64,
    /// The encoder's latest answer to `Encoder::set_bitrate_kbps`.
    bitrate_honoured: AtomicBool,
    /// The source rate as the adapt task last measured it.
    source_fps: AtomicU32,
    /// `monotonic_ns` of frames written, pruned by the stats task.
    write_times: Mutex<Vec<u64>>,
    /// One sample per encoded frame, pruned by the stats task.
    stage: Mutex<Vec<StageSample>>,
    /// Why a unit gave up, surfaced by [`SenderHandle::join`].
    fatal: Mutex<Option<String>>,
}

impl Pipeline {
    /// Sets the stop flag; every unit observes it within one [`POLL`].
    fn signal_stop(&self) {
        let _ = self.stop_tx.send(true);
    }

    /// Sets the capture thread's fps cap; `0` removes it. The capture loop
    /// picks the new interval up at its next turn; the pacer keeps the slot
    /// already scheduled, so a change never causes a burst.
    fn set_fps_cap(&self, fps: u32) {
        self.fps_cap_ns
            .store(fps_cap_interval_ns(fps), Ordering::Relaxed);
    }

    /// A unit gave up (30 straight failures, device lost): remember why, then
    /// stop everything. `join` reports the reason.
    fn give_up(&self, why: String) {
        warn!(reason = %why, "sender pipeline stopping");
        *lock_shared(&self.fatal) = Some(why);
        self.signal_stop();
    }
}

/// Locks a mutex, recovering from poisoning the way [`LatestSlot`] does.
fn lock_shared<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Starts the sender pipeline: six units — the sixth only with
/// `SenderConfig::adapt` — that turn captured frames into unidirectional
/// video streams, one stream per frame, oldest dropped first when anyone
/// falls behind.
///
/// Must be called inside a Tokio runtime. Stop with [`SenderHandle::stop`],
/// then wait for [`SenderHandle::join`]; when the controller disconnects, the
/// pipeline stops on its own.
pub fn run_sender<C: Capture + 'static, E: Encoder + 'static>(
    session: Arc<ControlledSession>,
    capture: C,
    encoder: E,
    cfg: SenderConfig,
) -> Result<SenderHandle, NoRuntime> {
    run_sender_with_refine(
        session,
        capture,
        encoder,
        cfg,
        StaticRefineConfig::disabled(),
    )
}

/// Starts the sender pipeline with an explicit post-motion static text
/// refinement policy ([`StaticRefineConfig`]).
pub fn run_sender_with_refine<C: Capture + 'static, E: Encoder + 'static>(
    session: Arc<ControlledSession>,
    capture: C,
    encoder: E,
    cfg: SenderConfig,
    refine_cfg: StaticRefineConfig,
) -> Result<SenderHandle, NoRuntime> {
    if tokio::runtime::Handle::try_current().is_err() {
        return Err(NoRuntime);
    }
    let enc_caps = encoder.capabilities();
    let adapt_on = cfg.adapt != AdaptMode::Off;
    let initial_fec_ratio = match cfg.fec.mode {
        FecMode::Off | FecMode::Auto => 0,
        FecMode::Fixed(ratio) => ratio.0,
    };
    let captured = Arc::new(LatestSlot::new(1));
    let encoded = Arc::new(LatestSlot::new(1));
    let (stop_tx, stop_rx) = watch::channel(false);
    let initial = SenderSnapshot {
        stats: SenderStats {
            target_bitrate_kbps: cfg.bitrate_kbps,
            encode_us_p50: 0,
            queue_us_p50: 0,
            sent_fps: 0.0,
            dropped_unsent: 0,
            uni_open_waits: 0,
        },
        open_bound_drops: 0,
        write_bound_drops: 0,
        stopped_writes: 0,
        last_seq_sent: 0,
        written_frames: 0,
        keyframes: 0,
        keyframe_requests: 0,
        control: ControlView::default(),
        adapt_view: AdaptView::default(),
        held_frames: 0,
        recovery_episodes: 0,
        fec_frames: 0,
        fec_ratio_num: initial_fec_ratio,
        fec_parity_bytes: 0,
        source_fps: 0,
        running: true,
    };
    let (snapshot_tx, snapshot_rx) = watch::channel(initial);
    let controller = match cfg.adapt {
        AdaptMode::Off => None,
        AdaptMode::V1 => Some(Controllers::V1(Controller::new(ControlConfig {
            bitrate_kbps: cfg.bitrate_kbps,
            bitrate_honoured: false,
            rebuild_shrinks_frames: cfg.rebuild_shrinks_frames,
        }))),
        AdaptMode::V2 => Some(Controllers::V2(AdaptController::new(AdaptConfig {
            bitrate_kbps: cfg.bitrate_kbps,
            scaled_rebuild: enc_caps.scaled_rebuild,
        }))),
    };
    let pipeline = Arc::new(Pipeline {
        stop_tx,
        snapshot_tx,
        encoded: Arc::clone(&encoded),
        force_key_from: AtomicU64::new(u64::MAX),
        keyframes: AtomicU64::new(0),
        keyframe_requests: AtomicU64::new(0),
        last_seq_sent: AtomicU64::new(0),
        uni_open_waits: AtomicU64::new(0),
        open_bound_drops: AtomicU64::new(0),
        write_bound_drops: AtomicU64::new(0),
        stopped_writes: AtomicU64::new(0),
        fps_cap_ns: AtomicU64::new(fps_cap_interval_ns(cfg.max_fps)),
        pressure_until_ns: AtomicU64::new(0),
        written_frames: AtomicU64::new(0),
        written_bytes: AtomicU64::new(0),
        captured_times: Mutex::new(CaptureWindow::default()),
        controller: Mutex::new(controller),
        bitrate_request: Mutex::new(None),
        rebuild_request: Mutex::new(None),
        rebuild_answer: Mutex::new(None),
        intra_refresh_request: Mutex::new(None),
        caps_intra_refresh: AtomicBool::new(enc_caps.intra_refresh),
        hold: Arc::default(),
        stream_report_seen: AtomicBool::new(false),
        held_frames: AtomicU64::new(0),
        recovery_episodes: AtomicU32::new(0),
        recovery_active: AtomicBool::new(false),
        fec_ratio_num: AtomicU8::new(initial_fec_ratio),
        fec_frames: AtomicU64::new(0),
        fec_parity_bytes: AtomicU64::new(0),
        fec_codec: Arc::new(FecCodec::new()),
        stream_completed_bytes: AtomicU64::new(0),
        stream_late_starved: AtomicU64::new(0),
        stream_parity_bytes: AtomicU64::new(0),
        bitrate_honoured: AtomicBool::new(enc_caps.bitrate_honoured),
        source_fps: AtomicU32::new(0),
        write_times: Mutex::new(Vec::new()),
        stage: Mutex::new(Vec::new()),
        fatal: Mutex::new(None),
    });

    // Unit 1: capture thread.
    let captured_for_encode = Arc::clone(&captured);
    let capture_thread = {
        let pipeline = Arc::clone(&pipeline);
        let stop_rx = stop_rx.clone();
        std::thread::Builder::new()
            .name("yq-send-capture".into())
            .spawn(move || capture_loop(capture, captured, pipeline, stop_rx, adapt_on))
    };
    let capture_thread = match capture_thread {
        Ok(handle) => Some(handle),
        Err(err) => {
            pipeline.give_up(format!("spawning the capture thread failed: {err}"));
            None
        }
    };

    // Unit 2: encode thread.
    let encode_thread = {
        let pipeline = Arc::clone(&pipeline);
        let stop_rx = stop_rx.clone();
        std::thread::Builder::new()
            .name("yq-send-encode".into())
            .spawn(move || {
                encode_loop(
                    encoder,
                    captured_for_encode,
                    encoded,
                    pipeline,
                    cfg,
                    refine_cfg,
                    stop_rx,
                )
            })
    };
    let encode_thread = match encode_thread {
        Ok(handle) => Some(handle),
        Err(err) => {
            pipeline.give_up(format!("spawning the encode thread failed: {err}"));
            None
        }
    };

    // Units 3–7: writer, stats, keyframe request, optional adapt, optional fec.
    let writer = tokio::spawn(writer_task(
        Arc::clone(&session),
        Arc::clone(&pipeline),
        cfg.fec,
        stop_rx.clone(),
    ));
    let keyframes = tokio::spawn(keyframe_task(
        session.subscribe_control(),
        Arc::clone(&pipeline),
        stop_rx.clone(),
    ));
    let adapt = adapt_on.then(|| {
        tokio::spawn(adapt_task(
            Arc::clone(&session),
            Arc::clone(&pipeline),
            cfg.max_fps,
            stop_rx.clone(),
        ))
    });
    let fec = (cfg.fec.mode == FecMode::Auto).then(|| {
        tokio::spawn(fec_task(
            Arc::clone(&session),
            Arc::clone(&pipeline),
            stop_rx.clone(),
        ))
    });
    let stats = tokio::spawn(stats_task(session, Arc::clone(&pipeline), stop_rx, cfg));

    Ok(SenderHandle {
        snapshot: snapshot_rx,
        pipeline,
        units: Some(Units {
            capture: capture_thread,
            encode: encode_thread,
            writer,
            stats,
            keyframes,
            adapt,
            fec,
        }),
    })
}

/// The join handles of all units.
struct Units {
    capture: Option<std::thread::JoinHandle<()>>,
    encode: Option<std::thread::JoinHandle<()>>,
    writer: tokio::task::JoinHandle<()>,
    stats: tokio::task::JoinHandle<()>,
    keyframes: tokio::task::JoinHandle<()>,
    /// `None` while `SenderConfig::adapt` is `Off`.
    adapt: Option<tokio::task::JoinHandle<()>>,
    /// `None` while `SenderConfig::fec.mode` is not `Auto`.
    fec: Option<tokio::task::JoinHandle<()>>,
}

/// Controls one running sender pipeline.
pub struct SenderHandle {
    /// The latest [`SenderSnapshot`]; `borrow()` for the current numbers.
    pub snapshot: watch::Receiver<SenderSnapshot>,
    pipeline: Arc<Pipeline>,
    /// `None` once [`SenderHandle::join`] has taken the handles; `Drop` then
    /// only re-signals the stop flag, which is idempotent. Wrapped in an
    /// `Option` because a `Drop` impl forbids moving fields out of `self`
    /// (E0509), and `join` must await every unit.
    units: Option<Units>,
}

impl Drop for SenderHandle {
    fn drop(&mut self) {
        // 只发信号：丢弃句柄（包括 panic 展开、被取消的 future）必须让全部
        // 单元停工，但 drop 绝不能阻塞——线程是分离的，各自看到标志后退出。
        self.pipeline.signal_stop();
    }
}

impl SenderHandle {
    /// Asks every unit to stop. Returns at once; [`SenderHandle::join`] waits
    /// for them to finish.
    pub fn stop(&self) {
        self.pipeline.signal_stop();
    }

    /// Sets the capture thread's fps cap (the design's 120/60/30 levels);
    /// `0` removes the cap. The capture loop picks the new interval up at
    /// its next turn; the pacer keeps the slot already scheduled, so a cap
    /// change never causes a burst. With `SenderConfig::adapt` on the
    /// controller sets the same cap on every report and overrides this.
    pub fn set_fps_cap(&self, fps: u32) {
        self.pipeline.set_fps_cap(fps);
    }

    /// Waits for all six units to end.
    ///
    /// `Err` names the reason a unit gave up (30 consecutive failures, lost
    /// capture device) or which unit panicked. Call [`SenderHandle::stop`]
    /// first — or let the connection close — otherwise this waits until one
    /// of those happens. The writer's transport waits are bounded
    /// ([`STREAM_OPEN_BOUND`], [`STREAM_WRITE_BOUND`]), so `stop` alone
    /// always lands: a stopped writer never parks on the transport.
    ///
    /// A stop signal arriving while `join` is already waiting — the
    /// connection closing, or a unit giving up — is harmless: every unit
    /// observes it and the wait ends once they are done. Nothing is joined
    /// twice: the unit handles are taken out of `self` exactly once. Returning
    /// early (a unit already failed) drops the rest of the handle, whose
    /// `Drop` signals stop for the remaining units.
    pub async fn join(self) -> Result<(), String> {
        // `Drop` 禁止把字段从 self 里 move 出来（E0509）：单元句柄装在
        // Option 里用 take 拿走，Pipeline 改用 Arc 克隆借用，其余字段留在
        // self 里随函数结束正常析构（Drop 再发一次停止信号，幂等无害）。
        let mut this = self;
        let Some(units) = this.units.take() else {
            // join 按签名只会被调用一次，实际到不了这里；真到了也按停好处理
            return Ok(());
        };
        let pipeline = Arc::clone(&this.pipeline);
        if let Err(err) = units.writer.await {
            return Err(format!("writer task: {err}"));
        }
        if let Err(err) = units.stats.await {
            return Err(format!("stats task: {err}"));
        }
        if let Some(adapt) = units.adapt
            && let Err(err) = adapt.await
        {
            return Err(format!("adapt task: {err}"));
        }
        if let Some(fec) = units.fec
            && let Err(err) = fec.await
        {
            return Err(format!("fec task: {err}"));
        }
        if let Err(err) = units.keyframes.await {
            return Err(format!("keyframe task: {err}"));
        }
        // Joining the two OS threads blocks; keep that off the async workers.
        let thread_failures = tokio::task::spawn_blocking(move || {
            let mut errs = Vec::new();
            for (name, handle) in [("capture", units.capture), ("encode", units.encode)] {
                if let Some(handle) = handle
                    && handle.join().is_err()
                {
                    errs.push(format!("{name} thread panicked"));
                }
            }
            errs
        })
        .await;
        if let Some(why) = lock_shared(&pipeline.fatal).take() {
            return Err(why);
        }
        match thread_failures {
            Ok(errs) if errs.is_empty() => Ok(()),
            Ok(mut errs) => Err(errs.remove(0)),
            Err(err) => Err(format!("joining threads: {err}")),
        }
    }
}

/// Unit 1: polls the capture into the captured slot, newest wins. With a
/// cap the loop holds the newest frame and hands it over on a due slot of
/// the pacer's grid — capture keeps polling, nothing is dropped (R36);
/// without a cap every polled frame is handed over at once, as before.
fn capture_loop<C: Capture>(
    mut capture: C,
    captured: Arc<LatestSlot<CapturedFrame>>,
    pipeline: Arc<Pipeline>,
    stop_rx: watch::Receiver<bool>,
    adapt: bool,
) {
    let mut pacer = FramePacer::new(Duration::ZERO);
    let mut held: Option<CapturedFrame> = None;
    loop {
        if *stop_rx.borrow() {
            return;
        }
        // The cap can change mid-run: pick it up every turn.
        let cap_ns = pipeline.fps_cap_ns.load(Ordering::Relaxed);
        let mut interval = cap_ns;
        let until = pipeline.pressure_until_ns.load(Ordering::Relaxed);
        if until != 0 {
            let remaining = until.saturating_sub(monotonic_ns());
            // Only hold raw captures. Dropping an encoded delta would break
            // the reference chain. Expire even if feedback stops entirely.
            if remaining != 0 {
                interval = interval.max(fps_cap_interval_ns(if remaining > 500_000_000 {
                    20
                } else {
                    30
                }));
            }
        }
        pacer.set_interval(Duration::from_nanos(interval));
        let pressured = interval > cap_ns;
        if pressured && pipeline.force_key_from.load(Ordering::Relaxed) != u64::MAX {
            pacer.expedite_refresh(monotonic_ns(), cap_ns);
        }
        // A held frame only waits for its next slot, and never longer than
        // POLL: the stop flag and a cap change stay one poll away.
        let timeout = match held.as_ref() {
            Some(_) => pacer.wait_from(monotonic_ns()).unwrap_or(POLL).min(POLL),
            None => POLL,
        };
        match capture.next_frame(timeout) {
            Ok(Some(frame)) => {
                // Newest wins: the frame held back so far is dropped.
                held = Some(frame);
                // The source's own rate, counted whatever a cap does to the
                // frames handed over: the controller sizes its ladder by it.
                // Only recorded with `adapt`: the controller is this list's
                // only reader and `source_fps` is specified as 0 without it,
                // so the default path keeps the old pipeline's per-frame cost
                // and an unbounded list never builds up behind it.
                if adapt {
                    lock_shared(&pipeline.captured_times).record(monotonic_ns());
                }
            }
            Ok(None) => {}
            // 采集错误只记日志，下一轮继续；设备丢了才有止损的意义
            Err(err @ PlatformError::DeviceLost(_)) => {
                pipeline.give_up(format!("capture device lost: {err}"));
                return;
            }
            Err(err) => warn!(error = %err, "capture failed; skipping this cycle"),
        }
        // A request can also arrive while the platform waits for a capture.
        // Bypass only the temporary pressure slot, never the user/adaptive cap.
        if pressured
            && held.is_some()
            && pipeline.force_key_from.load(Ordering::Relaxed) != u64::MAX
        {
            pacer.expedite_refresh(monotonic_ns(), cap_ns);
        }
        // Hand the held frame over only on a due slot; asking the pacer
        // with nothing held would move the grid for nothing.
        if let Some(frame) = held.take_if(|_| pacer.due(monotonic_ns())) {
            let _ = captured.put(frame);
        }
    }
}

/// Unit 2: encodes frames into the encoded slot, newest wins. Sequence
/// numbers are assigned here, in encoding order, counting from 0.
fn encode_loop<E: Encoder>(
    mut encoder: E,
    captured: Arc<LatestSlot<CapturedFrame>>,
    encoded: Arc<WriterSlot>,
    pipeline: Arc<Pipeline>,
    cfg: SenderConfig,
    refine_cfg: StaticRefineConfig,
    stop_rx: watch::Receiver<bool>,
) {
    let mut next_seq: u64 = 0;
    let mut consecutive: u32 = 0;
    let mut refiner = StaticRefiner::new(refine_cfg);
    loop {
        if *stop_rx.borrow() {
            return;
        }
        let poll_wait = refiner.next_poll_timeout(monotonic_ns(), POLL);
        let (mut frame, mut is_refine) = match captured.take(poll_wait) {
            Some(frame) => (frame, false),
            None => match refiner.poll_refine(monotonic_ns()) {
                Some(refine_frame) => (refine_frame, true),
                None => continue,
            },
        };
        // Keep the newest raw image while waiting for a recovery ACK.
        // Encoding and then discarding it would advance the reference chain
        // and strand the final screen update if capture goes idle. Only a
        // pending hold needs a short poll; normal encoding never sleeps here.
        let mut counted = false;
        let refresh = loop {
            let wait = {
                let mut hold = lock_shared(&pipeline.hold);
                let forced = next_seq >= pipeline.force_key_from.load(Ordering::Relaxed);
                let wait = hold.wait_before_encode(forced);
                if wait.is_zero() {
                    break hold.needs_refresh;
                }
                wait
            };
            if !counted {
                pipeline.held_frames.fetch_add(1, Ordering::Relaxed);
                counted = true;
            }
            if let Some(newer) = captured.take(wait) {
                frame = newer;
                is_refine = false;
                counted = false;
            }
            if *stop_rx.borrow() {
                return;
            }
        };
        let refine_copy = (!is_refine && refiner.is_enabled()).then(|| frame.clone());
        let seq = next_seq;
        next_seq += 1;
        // The adaptation's requests are served first: a rebuild makes this
        // very frame the keyframe the receiver is waiting for.
        apply_encoder_requests(&mut encoder, &pipeline, seq);
        let capture_ns = frame.capture_ns;
        let display_id = frame.display.display_id;
        // 关键帧判定：序号 0、控制器强制（after_seq + 1）、或到达配置间隔；
        // is_multiple_of(0) 恒为 false，所以间隔配 0 就是没有周期关键帧；
        // 静止残差补画质帧不主动触发周期关键帧，避免静止画面关键帧脉冲闪烁。
        let forced_from = pipeline.force_key_from.load(Ordering::Relaxed);
        let keyframe = seq == 0
            || refresh
            || seq >= forced_from
            || (!is_refine && seq.is_multiple_of(cfg.keyframe_interval));
        let started_ns = monotonic_ns();
        match encoder.encode(frame, keyframe) {
            Ok(bytes) => {
                if bytes.data.is_empty() {
                    // Encoder buffered a warmup frame without emitting coded
                    // bytes yet: keep `next_seq` and `force_key_from` intact so
                    // the first real frame still claims `seq = 0` + keyframe.
                    next_seq = seq;
                    continue;
                }
                // 超过 MAX_PAYLOAD_LEN 的帧接收端在读头部时就会拒收整条流，
                // 发出去也是浪费：直接丢弃并告警，绝不截断、绝不发送
                //（`payload_len` 的 u32 转换在这道检查之后才不会悄悄溢出）。
                if bytes.data.len() > MAX_PAYLOAD_LEN as usize {
                    warn!(
                        seq,
                        len = bytes.data.len(),
                        "encoded frame exceeds MAX_PAYLOAD_LEN; dropping it"
                    );
                    continue;
                }
                consecutive = 0;
                // 强制关键帧只作用于它覆盖的第一帧：这一帧编码完就清除标记，
                // 让周期节奏恢复（`keyframes` 也不再膨胀）。CAS 对着读到的值
                // 比较——期间新到的 KeyframeRequest 不会被覆盖掉。
                if seq >= forced_from {
                    let _ = pipeline.force_key_from.compare_exchange(
                        forced_from,
                        u64::MAX,
                        Ordering::Relaxed,
                        Ordering::Relaxed,
                    );
                }
                if keyframe {
                    pipeline.keyframes.fetch_add(1, Ordering::Relaxed);
                }
                let done_ns = bytes.encode_done_ns;
                let encoded_len = bytes.data.len();
                if is_refine {
                    refiner.on_refine_encoded(encoded_len, done_ns);
                } else if let Some(cached) = refine_copy {
                    refiner.on_motion(cached, done_ns);
                }
                lock_shared(&pipeline.stage).push(StageSample {
                    at_ns: done_ns,
                    encode_us: done_ns.saturating_sub(started_ns) / 1_000,
                    queue_us: started_ns.saturating_sub(capture_ns) / 1_000,
                });
                let header = FrameHeader {
                    seq,
                    capture_ns,
                    codec: bytes.codec.as_u8(),
                    flags: if bytes.keyframe { FLAG_KEYFRAME } else { 0 },
                    display_id,
                    width: bytes.width,
                    height: bytes.height,
                    payload_len: bytes.data.len() as u32,
                };
                // 槽满时挤掉旧帧：LatestSlot 的挤掉计数就是 dropped_unsent
                // Reserve before publishing the key. The writer taking it
                // does not mean its bytes have reached the transport yet.
                let recovery = if header.is_keyframe()
                    && pipeline.stream_report_seen.load(Ordering::Relaxed)
                    && pipeline.recovery_active.load(Ordering::Relaxed)
                {
                    RecoveryWrite::reserve(&pipeline.hold, seq)
                } else {
                    None
                };
                let _ = encoded.put((
                    CodedFrame {
                        header,
                        data: bytes.data,
                    },
                    recovery,
                ));
                // Let the writer take this reference before numbering another
                // frame. During a short scheduling stall the capture slot can
                // coalesce raw frames without breaking the coded chain. Wait
                // only for pickup, never for transmission. If the writer is
                // blocked for a full open budget, resume newest-wins eviction.
                if !*stop_rx.borrow() {
                    encoded.wait_until_empty(STREAM_OPEN_BOUND);
                }
            }
            Err(err) => {
                refiner.clear();
                consecutive += 1;
                warn!(error = %err, consecutive, "encode failed");
                // 第 30 连败的那次错误就是最后一条错误，直接进 give_up
                if consecutive >= MAX_CONSECUTIVE_FAILURES {
                    pipeline.give_up(format!(
                        "encode gave up after {MAX_CONSECUTIVE_FAILURES} consecutive failures; last error: {err}"
                    ));
                    return;
                }
            }
        }
    }
}

/// The encode thread's share of the adaptation: serves the rebuild and the
/// bitrate request the adapt task left, before `seq` is encoded. A rebuild
/// makes that frame a keyframe: `Encoder::rebuild_at` promises as much (the
/// GPU test pins it), and the header's flag faithfully reports the encoder's
/// own answer (`bytes.keyframe`) — so the receiver resynchronizes on it. A
/// request the encoder refuses is not retried: the pipeline goes on at the
/// bitrate it has.
fn apply_encoder_requests<E: Encoder>(encoder: &mut E, pipeline: &Pipeline, seq: u64) {
    if let Some(period) = lock_shared(&pipeline.intra_refresh_request).take()
        && let Err(err) = encoder.set_intra_refresh(period)
    {
        warn!(error = %err, period = ?period, "setting intra refresh failed");
    }
    let rebuild = lock_shared(&pipeline.rebuild_request).take();
    let bitrate = lock_shared(&pipeline.bitrate_request).take();
    match (rebuild, bitrate) {
        (Some((kbps, scale)), _) => match encoder.rebuild_scaled(kbps, scale) {
            Ok(()) => {
                pipeline.force_key_from.fetch_min(seq, Ordering::Relaxed);
                *lock_shared(&pipeline.rebuild_answer) = Some(true);
                debug!(seq, kbps, scale = ?scale, "the encoder was rebuilt");
            }
            Err(err) => {
                *lock_shared(&pipeline.rebuild_answer) = Some(false);
                warn!(error = %err, kbps, scale = ?scale, "rebuilding the encoder failed");
            }
        },
        (None, Some(kbps)) => match encoder.set_bitrate_kbps(kbps) {
            Ok(honoured) => {
                pipeline.bitrate_honoured.store(honoured, Ordering::Relaxed);
            }
            Err(err) => warn!(error = %err, kbps, "the encoder refused the bitrate request"),
        },
        (None, None) => {}
    }
}

/// Accumulate fractional parity in units of 1/FEC_RATIO_DEN of a byte.
/// Rounding every small frame up to a whole parity shard can turn a 1/32
/// setting into 25% overhead. Keep at most one plan's worth of credit or
/// debt, and let a keyframe borrow once. Fixed-mode probes keep their exact
/// stripe layout and never go through the budget.
#[derive(Default)]
struct ParityBudget {
    ratio: u8,
    balance: i64,
}

impl ParityBudget {
    fn allows(&mut self, plan: FramePlan, bytes: u32, ratio: u8, keyframe: bool) -> bool {
        if ratio != self.ratio {
            self.ratio = ratio;
            self.balance = 0;
        }
        let price = plan.parity_bytes() as i64 * i64::from(crate::protocol::FEC_RATIO_DEN);
        self.balance = self.balance.clamp(-price, price) + i64::from(bytes) * i64::from(ratio);
        if self.balance >= price || (keyframe && self.balance >= 0) {
            self.balance -= price;
            true
        } else {
            false
        }
    }
}

/// A temporary limit before encoding when loss coincides with a growing
/// playout queue. A sequence gap alone can be ordinary frames in flight.
/// Use the newest decode acknowledgement, not cumulative delivery debt.
#[derive(Default)]
struct PlayoutPressure {
    previous_lag: u64,
    previous_losses: u64,
    over_budget: bool,
}

impl PlayoutPressure {
    fn update(&mut self, sent: u64, decoded: u64, losses: u64, budget: u64) -> bool {
        let lag = sent.saturating_sub(decoded);
        let behind = lag > budget;
        let congested = behind
            && self.over_budget
            && (losses > self.previous_losses || lag > self.previous_lag);
        self.previous_lag = lag;
        self.previous_losses = losses;
        self.over_budget = behind;
        congested
    }
}

/// Unit 3: writes one frame per unidirectional stream (or interleaved FEC
/// shard streams when the peer announced `FEATURE_FEC` and the ratio > 0).
async fn writer_task(
    session: Arc<ControlledSession>,
    pipeline: Arc<Pipeline>,
    fec_cfg: FecConfig,
    mut stop_rx: watch::Receiver<bool>,
) {
    let mut consecutive: u32 = 0;
    let mut last_error: Option<String> = None;
    let mut parity_buffer = Vec::new();
    let mut budget = ParityBudget::default();
    loop {
        if *stop_rx.borrow() {
            return;
        }
        let (frame, mut recovery) = tokio::select! {
            frame = pipeline.encoded.take_async() => frame,
            _ = stop_rx.changed() => return,
        };

        // An encoder may decline a forced keyframe. Never transmit
        // a delta referencing a skipped frame in that case.
        {
            let mut hold = lock_shared(&pipeline.hold);
            if frame.header.is_keyframe() {
                hold.needs_refresh = false;
            } else if !hold.remaining(monotonic_ns()).is_zero() {
                pipeline.held_frames.fetch_add(1, Ordering::Relaxed);
                hold.needs_refresh = true;
                continue;
            } else if hold.needs_refresh {
                pipeline
                    .force_key_from
                    .fetch_min(frame.header.seq.saturating_add(1), Ordering::Relaxed);
                continue;
            }
        }

        // Plan 3B FEC shard branch: taken only when the peer announced
        // FEATURE_FEC, the effective ratio > 0, and a valid plan exists.
        let ratio_num = match fec_cfg.mode {
            FecMode::Off => 0,
            FecMode::Fixed(ratio) => ratio.0,
            FecMode::Auto => pipeline.fec_ratio_num.load(Ordering::Relaxed),
        };
        if ratio_num == 0 {
            budget = ParityBudget::default();
        }
        if ratio_num > 0
            && session.peer_features().has(FEATURE_FEC)
            && let Some(plan) =
                FramePlan::for_payload(frame.header.payload_len, ratio_num, fec_cfg.stripes)
            && (fec_cfg.mode != FecMode::Auto
                || budget.allows(
                    plan,
                    frame.header.payload_len,
                    ratio_num,
                    frame.header.is_keyframe(),
                ))
        {
            match write_sharded_frame(
                &session,
                &pipeline,
                &frame.header,
                frame.data,
                plan,
                &mut parity_buffer,
            )
            .await
            {
                ShardWrite::Sent => {
                    if let Some(write) = recovery.as_mut() {
                        write.sent = true;
                    }
                    consecutive = 0;
                    continue;
                }
                ShardWrite::Dropped => continue,
                ShardWrite::Failed(err) => {
                    consecutive += 1;
                    last_error = Some(err);
                    if consecutive >= MAX_CONSECUTIVE_FAILURES {
                        let last = last_error.as_deref().unwrap_or("no error recorded");
                        pipeline.give_up(format!(
                            "writer gave up after {MAX_CONSECUTIVE_FAILURES} consecutive failures; last error: {last}"
                        ));
                        return;
                    }
                    continue;
                }
            }
        }

        // 两段有界的等待（STREAM_OPEN_BOUND / STREAM_WRITE_BOUND）：传输层
        // 接不走的帧按“最新一帧优先”丢掉，写单元绝不在旧帧后面停上几秒
        // （不设界时实测停过 0.7-23.3 s，画面随之冻结）。丢帧不计入连续
        // 失败：30 连败给停是给真故障的，不是给堵塞的。
        let wait_started = Instant::now();
        let opened = match tokio::time::timeout(
            STREAM_OPEN_BOUND,
            session.open_video(&frame.header),
        )
        .await
        {
            Ok(opened) => opened,
            Err(_) => {
                pipeline.uni_open_waits.fetch_add(1, Ordering::Relaxed);
                pipeline.open_bound_drops.fetch_add(1, Ordering::Relaxed);
                debug!(
                    seq = frame.header.seq,
                    bound_ms = STREAM_OPEN_BOUND.as_millis() as u64,
                    "frame dropped: its stream did not open within the bound"
                );
                continue;
            }
        };
        if wait_started.elapsed() > OPEN_WAIT_THRESHOLD {
            pipeline.uni_open_waits.fetch_add(1, Ordering::Relaxed);
        }
        match opened {
            Ok(mut video) => {
                // 关键帧用更长的写界限（对齐接收端给关键帧的 1 s
                // keyframe_deadline，见 KEYFRAME_STREAM_WRITE_BOUND 的注释）。
                let write_bound = if frame.header.is_keyframe() {
                    KEYFRAME_STREAM_WRITE_BOUND
                } else {
                    STREAM_WRITE_BOUND
                };
                let written =
                    match tokio::time::timeout(write_bound, video.write_owned_payload(frame.data))
                        .await
                    {
                        Ok(written) => written,
                        Err(_) => {
                            // 丢下 writer：传输层把它 finish，或接收端已 STOP 时
                            // reset——reset 立刻归还未确认份额，finish 则随确认
                            // 逐步归还。接收端那头只是把这条流读成一个错误记进
                            // 日志（recv.rs read_task 的 Err 臂），不当协议错误；
                            // 失步断点由接收端自己的 60 ms 读截止（Late →
                            // break_sync）或下一个 seq 缺口记下，关键帧请求照旧。
                            pipeline.write_bound_drops.fetch_add(1, Ordering::Relaxed);
                            debug!(
                                seq = frame.header.seq,
                                bound_ms = write_bound.as_millis() as u64,
                                "frame dropped: its payload did not buffer within the bound"
                            );
                            continue;
                        }
                    };
                match written {
                    Ok(()) => {
                        // finish 的错误一律当成功（见模块注释）
                        let _ = video.finish();
                        pipeline
                            .last_seq_sent
                            .store(frame.header.seq, Ordering::Relaxed);
                        pipeline.written_frames.fetch_add(1, Ordering::Relaxed);
                        pipeline
                            .written_bytes
                            .fetch_add(u64::from(frame.header.payload_len), Ordering::Relaxed);
                        lock_shared(&pipeline.write_times).push(monotonic_ns());
                        if let Some(write) = recovery.as_mut() {
                            write.sent = true;
                        }
                        consecutive = 0;
                    }
                    Err(err @ SessionError::Stopped(_)) => {
                        // 接收端的 STOP 永远是它自己的主动丢帧（60 ms 帧截
                        // 止、弃读、等关键帧时的跳帧，code 0）：按丢帧处理、
                        // 写单元继续走，不计入连续失败。STOP 醒的是 stopped
                        // 通知者、不是停着的写——这个错误要等下一个额度唤
                        // 醒才浮出来，链路堵死时额度唤醒正是常态，所以饱和
                        // 状态下每一帧都可能从这里离开。
                        pipeline.stopped_writes.fetch_add(1, Ordering::Relaxed);
                        debug!(
                            seq = frame.header.seq,
                            error = %err,
                            "frame dropped: the receiver stopped its stream"
                        );
                        continue;
                    }
                    Err(err) => {
                        consecutive += 1;
                        last_error = Some(err.to_string());
                        warn!(error = %err, seq = frame.header.seq, "writing a frame failed");
                    }
                }
            }
            Err(err) => {
                consecutive += 1;
                last_error = Some(err.to_string());
                warn!(error = %err, seq = frame.header.seq, "opening a video stream failed");
            }
        }
        if consecutive >= MAX_CONSECUTIVE_FAILURES {
            let last = last_error.as_deref().unwrap_or("no error recorded");
            pipeline.give_up(format!(
                "writer gave up after {MAX_CONSECUTIVE_FAILURES} consecutive failures; last error: {last}"
            ));
            return;
        }
    }
}

enum ShardWrite {
    Sent,
    Dropped,
    Failed(String),
}

/// The first recovery key in an episode reserves the raw frame gate
/// before publication. On any writer error, stop or eviction the guard
/// releases the encoder and requires a clean reference. The ACK timeout
/// starts only on successful handoff, as before.
struct RecoveryWrite {
    hold: Arc<Mutex<RecoveryHold>>,
    seq: u64,
    sent: bool,
}

impl RecoveryWrite {
    fn reserve(hold: &Arc<Mutex<RecoveryHold>>, seq: u64) -> Option<Self> {
        let mut state = lock_shared(hold);
        if state.used || state.writing.is_some() {
            return None;
        }
        state.writing = Some(seq);
        state.early_ack = false;
        Some(Self {
            hold: Arc::clone(hold),
            seq,
            sent: false,
        })
    }
}

impl Drop for RecoveryWrite {
    fn drop(&mut self) {
        let mut hold = lock_shared(&self.hold);
        hold.writing = None;
        hold.needs_refresh = !self.sent;
        if self.sent {
            hold.used = true;
            if !hold.early_ack {
                hold.pending = Some((self.seq, monotonic_ns().saturating_add(HOLD_BOUND_NS)));
            }
        }
    }
}

#[derive(Default)]
struct RecoveryHold {
    writing: Option<u64>,
    early_ack: bool,
    pending: Option<(u64, u64)>,
    needs_refresh: bool,
    used: bool,
}

impl RecoveryHold {
    fn confirm(&mut self, seq: u64) {
        // Match only this in-flight key. Zero is also the wire default,
        // and old high sequence numbers can survive an encoder restart.
        self.early_ack |= seq != 0 && self.writing == Some(seq);
        if self.pending.is_some_and(|(key, _)| seq >= key) {
            self.pending = None;
        }
    }

    fn wait_before_encode(&mut self, forced: bool) -> Duration {
        const CHECK: Duration = Duration::from_millis(5);
        if self.writing.is_some() {
            return CHECK;
        }
        if forced || self.pending.is_none() {
            return Duration::ZERO;
        }
        self.remaining(monotonic_ns()).min(CHECK)
    }

    fn remaining(&mut self, now: u64) -> Duration {
        let Some((_, deadline)) = self.pending else {
            return Duration::ZERO;
        };
        if now >= deadline {
            self.pending = None;
            self.needs_refresh = true;
        }
        Duration::from_nanos(deadline.saturating_sub(now))
    }
}

async fn write_sharded_frame(
    session: &Arc<ControlledSession>,
    pipeline: &Arc<Pipeline>,
    header: &FrameHeader,
    payload: Vec<u8>,
    plan: FramePlan,
    parity_buffer: &mut Vec<u8>,
) -> ShardWrite {
    let sb = plan.shard_bytes as usize;
    let payload_len = header.payload_len;
    if payload.len() != payload_len as usize {
        return ShardWrite::Failed("fec payload length mismatch".into());
    }
    let codec = Arc::clone(&pipeline.fec_codec);
    let mut parity = std::mem::take(parity_buffer);
    let encoded = tokio::task::spawn_blocking(move || {
        codec.encode_parity(plan, &payload, &mut parity)?;
        Ok::<_, crate::media::fec::FecError>((payload, parity))
    })
    .await;
    let Ok(Ok((payload, parity))) = encoded else {
        return ShardWrite::Failed("fec shard encoding failed".into());
    };

    let want = plan.stripe_count() as usize;
    let wait_started = Instant::now();
    let mut opens = JoinSet::new();
    for _ in 0..want {
        let s = Arc::clone(session);
        let h = header.clone();
        opens.spawn(async move { s.open_shard_prefix(&h).await });
    }
    let mut streams = Vec::with_capacity(want);
    let open_deadline = tokio::time::Instant::now() + STREAM_OPEN_BOUND;
    let mut last_err = None;
    while streams.len() < want {
        match tokio::time::timeout_at(open_deadline, opens.join_next()).await {
            Ok(Some(Ok(Ok(stream)))) => streams.push(stream),
            Ok(Some(Ok(Err(err)))) => last_err = Some(err.to_string()),
            Ok(Some(Err(join_err))) => last_err = Some(join_err.to_string()),
            Ok(None) | Err(_) => break,
        }
    }
    opens.abort_all();
    if wait_started.elapsed() > OPEN_WAIT_THRESHOLD {
        pipeline.uni_open_waits.fetch_add(1, Ordering::Relaxed);
    }
    if streams.is_empty() {
        pipeline.open_bound_drops.fetch_add(1, Ordering::Relaxed);
        return if let Some(err) = last_err {
            ShardWrite::Failed(err)
        } else {
            ShardWrite::Dropped
        };
    }

    let opened = streams.len() as u8;
    let write_bound = if header.is_keyframe() {
        KEYFRAME_STREAM_WRITE_BOUND
    } else {
        STREAM_WRITE_BOUND
    };
    let write_result = tokio::time::timeout(write_bound, async {
        for (i, stream) in streams.iter_mut().enumerate() {
            let shard_header = plan.header(i as u8, opened, payload_len);
            ControlledSession::write_shard_header(stream, &shard_header).await?;
        }
        // Preserve the stripe rotation and short final data chunk. Ordinary
        // frames can share their encoder buffer with QUIC. Avoid pinning a
        // multi-MiB IDR until the final outstanding stripe is acknowledged.
        let share = payload.capacity() <= 64 * 1024;
        let payload = bytes::Bytes::from(payload);
        for index in 0..plan.total_shards() {
            let stream = &mut streams[usize::from(stripe_of_shard(index, opened))];
            let k = usize::from(plan.k);
            let written = if index < k {
                let range = index * sb..((index + 1) * sb).min(payload.len());
                if share {
                    stream.write_chunk(payload.slice(range)).await
                } else {
                    stream.write_all(&payload[range]).await
                }
            } else {
                let at = (index - k) * sb;
                stream.write_all(&parity[at..at + sb]).await
            };
            written.map_err(|e| match e {
                iroh::endpoint::WriteError::Stopped(code) => SessionError::Stopped(code),
                other => SessionError::Write(other.to_string()),
            })?;
        }
        Ok::<(), SessionError>(())
    })
    .await;

    // Cache ordinary frames only. A large keyframe must not pin a large
    // allocation through a long static interval or a return to zero FEC.
    if parity.capacity() <= 64 * 1024 {
        *parity_buffer = parity;
    }
    match write_result {
        Ok(Ok(())) => {
            for mut stream in streams {
                let _ = stream.finish();
            }
            let parity = plan.parity_bytes();
            pipeline.last_seq_sent.store(header.seq, Ordering::Relaxed);
            pipeline.written_frames.fetch_add(1, Ordering::Relaxed);
            pipeline
                .written_bytes
                .fetch_add(u64::from(payload_len) + parity, Ordering::Relaxed);
            pipeline.fec_frames.fetch_add(1, Ordering::Relaxed);
            pipeline
                .fec_parity_bytes
                .fetch_add(parity, Ordering::Relaxed);
            lock_shared(&pipeline.write_times).push(monotonic_ns());
            ShardWrite::Sent
        }
        Ok(Err(SessionError::Stopped(_))) => {
            for mut stream in streams {
                let _ = stream.reset(0u32.into());
            }
            pipeline.stopped_writes.fetch_add(1, Ordering::Relaxed);
            ShardWrite::Dropped
        }
        Ok(Err(err)) => {
            for mut stream in streams {
                let _ = stream.reset(0u32.into());
            }
            warn!(error = %err, seq = header.seq, "writing a sharded frame failed");
            ShardWrite::Failed(err.to_string())
        }
        Err(_) => {
            for mut stream in streams {
                let _ = stream.reset(0u32.into());
            }
            pipeline.write_bound_drops.fetch_add(1, Ordering::Relaxed);
            ShardWrite::Dropped
        }
    }
}

/// Unit 4: summarizes the trailing second, reports it, drives recovery
/// episodes, refreshes the snapshot, and stops everything when the connection closes.
async fn stats_task(
    session: Arc<ControlledSession>,
    pipeline: Arc<Pipeline>,
    mut stop_rx: watch::Receiver<bool>,
    cfg: SenderConfig,
) {
    let mut ticker = tokio::time::interval(STATS_INTERVAL);
    let mut control = session.subscribe_control();
    let mut control_open = true;
    let mut layouts = LayoutSweep::new(Instant::now());
    let mut recovery = Recovery::new();
    let mut delivery = DeliveryWatch::default();
    let mut deficit = DeliveryDeficit::default();
    let mut loss = VideoLoss::default();
    let mut closed = false;
    let mut stopping = false;
    while !closed && !stopping {
        tokio::select! {
            _ = ticker.tick() => {}
            msg = control.recv(), if control_open => {
                match msg {
                    Ok(ControlMessage::ReceiverReport(rr)) => {
                        // Progress is reported even by peers without FEC. Keep
                        // fixed parity probes and explicit bitrate controllers
                        // independent of the plain-stream pacing fallback.
                        let auto_fec = cfg.fec.mode == FecMode::Auto && session.peer_features().has(FEATURE_FEC);
                        if auto_fec || (cfg.adapt == AdaptMode::Off && !matches!(cfg.fec.mode, FecMode::Fixed(_))) {
                            let now = monotonic_ns();
                            let newly_late = rr.late > delivery.late;
                            let (pressure, refresh) = delivery.observe(
                                now,
                                rr.received,
                                rr.decoded,
                                rr.late,
                                pipeline.keyframes.load(Ordering::Relaxed),
                            );
                            let written = pipeline.written_frames.load(Ordering::Relaxed);
                            let limited = deficit.observe(written, rr.received);
                            // Auto starts without parity. A hole can therefore
                            // leave its first recovery frame queued behind a
                            // full burst before the FEC ladder has even moved.
                            // Count recent writes instead of extrapolating a
                            // frame rate from an incomplete first second.
                            let slow = (auto_fec && (pressure || refresh || deficit.loss_with_backlog(newly_late)))
                                || (limited || newly_late || refresh) && outside_flight_window(
                                    &lock_shared(&pipeline.write_times),
                                    written.saturating_sub(rr.received),
                                    now,
                                    session.rtt(),
                                );
                            if slow {
                                pipeline
                                    .pressure_until_ns
                                    .store(now.saturating_add(WINDOW_NS), Ordering::Relaxed);
                            }
                            if refresh {
                                let next = pipeline
                                    .last_seq_sent
                                    .load(Ordering::Relaxed)
                                    .saturating_add(1);
                                pipeline.force_key_from.fetch_min(next, Ordering::Relaxed);
                            }
                        }
                    }
                    Ok(ControlMessage::StreamReport(sr)) => {
                        pipeline.stream_report_seen.store(true, Ordering::Relaxed);
                        pipeline.stream_completed_bytes.store(sr.completed_bytes, Ordering::Relaxed);
                        pipeline.stream_late_starved.store(sr.late_starved, Ordering::Relaxed);
                        pipeline.stream_parity_bytes.store(sr.parity_bytes, Ordering::Relaxed);
                        lock_shared(&pipeline.hold).confirm(sr.last_keyframe_seq);
                    }
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => control_open = false,
                }
                continue;
            }
            _ = session.wait_closed(), if !closed => {
                closed = true;
                // 连接一关，所有单元都要停下来
                pipeline.signal_stop();
            }
            changed = stop_rx.changed() => {
                stopping = changed.is_err() || *stop_rx.borrow();
            }
        }

        let now_ns = monotonic_ns();
        layouts.tick(&pipeline.fec_codec, Instant::now());
        // A new burst can hit QUIC before the receiver has expired a
        // payload and returned its next report. Slow the *raw* capture
        // cadence briefly; never shorten an existing playout guard.
        if cfg.fec.mode == FecMode::Auto
            && session.peer_features().has(FEATURE_FEC)
            && loss.observe(
                session.connection().stats().lost_packets,
                pipeline.written_frames.load(Ordering::Relaxed),
            )
        {
            pipeline
                .pressure_until_ns
                .fetch_max(now_ns.saturating_add(WINDOW_NS / 2), Ordering::Relaxed);
        }
        let was_active = recovery.is_active();
        let is_active = recovery.step(now_ns, pipeline.keyframe_requests.load(Ordering::Relaxed));
        if !was_active && is_active {
            pipeline.recovery_episodes.fetch_add(1, Ordering::Relaxed);
            lock_shared(&pipeline.hold).used = false;
            pipeline.recovery_active.store(true, Ordering::Relaxed);
            if cfg.intra_refresh && pipeline.caps_intra_refresh.load(Ordering::Relaxed) {
                *lock_shared(&pipeline.intra_refresh_request) = Some(Some(INTRA_REFRESH_PERIOD));
            }
            let mut controller = lock_shared(&pipeline.controller);
            match controller.as_mut() {
                Some(Controllers::V2(v2)) => {
                    let cur = v2.decision_now().bitrate_kbps;
                    let target = (cur / 2).max(RECOVERY_FLOOR_KBPS);
                    v2.recovery_cut(now_ns, target);
                    let d = v2.decision_now();
                    *lock_shared(&pipeline.rebuild_request) = Some((d.bitrate_kbps, d.scale));
                }
                Some(Controllers::V1(_)) | None => {
                    let target = (cfg.bitrate_kbps / 2).max(RECOVERY_FLOOR_KBPS);
                    *lock_shared(&pipeline.rebuild_request) = Some((target, ScaleTier::Full));
                }
            }
        } else if was_active && !is_active {
            pipeline.recovery_active.store(false, Ordering::Relaxed);
            if cfg.intra_refresh && pipeline.caps_intra_refresh.load(Ordering::Relaxed) {
                *lock_shared(&pipeline.intra_refresh_request) = Some(None);
            }
        }

        // p50 用 crate 里现成的 Samples（线性插值百分位）计算；窗口里没有
        // 样本就是 0。字段单位保持微秒。
        let (encode_us_p50, queue_us_p50) = {
            let mut stage = lock_shared(&pipeline.stage);
            stage.retain(|sample| now_ns.saturating_sub(sample.at_ns) <= WINDOW_NS);
            let mut encodes = Samples::new();
            let mut queues = Samples::new();
            for sample in stage.iter() {
                encodes.push(sample.encode_us as f64);
                queues.push(sample.queue_us as f64);
            }
            (
                encodes.percentile(50.0).unwrap_or(0.0) as u32,
                queues.percentile(50.0).unwrap_or(0.0) as u32,
            )
        };
        let sent_fps = {
            let mut times = lock_shared(&pipeline.write_times);
            times.retain(|t| now_ns.saturating_sub(*t) <= WINDOW_NS);
            times.len() as f32
        };
        let (control, adapt_view, target_bitrate_kbps) = {
            let controller = lock_shared(&pipeline.controller);
            match controller.as_ref() {
                // 自适应关着时目标就是配置的码率；开着时随控制器
                None => (
                    ControlView::default(),
                    AdaptView::default(),
                    cfg.bitrate_kbps,
                ),
                Some(Controllers::V1(c)) => (
                    c.view(),
                    AdaptView::default(),
                    c.decision_now().bitrate_kbps,
                ),
                Some(Controllers::V2(c)) => (
                    ControlView::default(),
                    c.view(),
                    c.decision_now().bitrate_kbps,
                ),
            }
        };
        let stats = SenderStats {
            target_bitrate_kbps,
            encode_us_p50,
            queue_us_p50,
            sent_fps,
            dropped_unsent: pipeline.encoded.evicted(),
            uni_open_waits: pipeline.uni_open_waits.load(Ordering::Relaxed),
        };
        if let Err(err) = session
            .send_control(ControlMessage::SenderStats(stats.clone()))
            .await
        {
            debug!(error = %err, "sending SenderStats failed");
        }
        pipeline.snapshot_tx.send_replace(SenderSnapshot {
            stats,
            open_bound_drops: pipeline.open_bound_drops.load(Ordering::Relaxed),
            write_bound_drops: pipeline.write_bound_drops.load(Ordering::Relaxed),
            stopped_writes: pipeline.stopped_writes.load(Ordering::Relaxed),
            last_seq_sent: pipeline.last_seq_sent.load(Ordering::Relaxed),
            written_frames: pipeline.written_frames.load(Ordering::Relaxed),
            keyframes: pipeline.keyframes.load(Ordering::Relaxed),
            keyframe_requests: pipeline.keyframe_requests.load(Ordering::Relaxed),
            control,
            adapt_view,
            held_frames: pipeline.held_frames.load(Ordering::Relaxed),
            recovery_episodes: pipeline.recovery_episodes.load(Ordering::Relaxed),
            fec_frames: pipeline.fec_frames.load(Ordering::Relaxed),
            fec_ratio_num: pipeline.fec_ratio_num.load(Ordering::Relaxed),
            fec_parity_bytes: pipeline.fec_parity_bytes.load(Ordering::Relaxed),
            source_fps: pipeline.source_fps.load(Ordering::Relaxed),
            running: !closed && !stopping,
        });
    }
}

/// Unit 5: applies `KeyframeRequest { after_seq }` as `force_key_from`.
async fn keyframe_task(
    mut control: broadcast::Receiver<ControlMessage>,
    pipeline: Arc<Pipeline>,
    mut stop_rx: watch::Receiver<bool>,
) {
    loop {
        let message = tokio::select! {
            received = control.recv() => received,
            // Any change is stop (the flag only goes false → true); a dropped
            // sender means the handle is gone — stop either way.
            _ = stop_rx.changed() => return,
        };
        match message {
            Ok(ControlMessage::KeyframeRequest { after_seq }) => {
                let target = after_seq.saturating_add(1);
                debug!(after_seq, "the controller asked for a keyframe");
                // Keep the earliest requested target and never let `u64::MAX`
                // overwrite and disarm an active keyframe request.
                if target < u64::MAX {
                    pipeline.force_key_from.fetch_min(target, Ordering::Relaxed);
                }
                pipeline.keyframe_requests.fetch_add(1, Ordering::Relaxed);
            }
            Ok(_) => {}
            Err(RecvError::Lagged(missed)) => {
                warn!(missed, "the keyframe task fell behind the control stream");
            }
            // Closed: the session is gone; the stats task stops the rest.
            Err(_) => return,
        }
    }
}

/// Unit 6: steps the adaptation controller (v1 or v2) on every receiver report
/// and applies its decision.
async fn adapt_task(
    session: Arc<ControlledSession>,
    pipeline: Arc<Pipeline>,
    max_fps: u32,
    mut stop_rx: watch::Receiver<bool>,
) {
    let mut control = session.subscribe_control();
    let mut asked_kbps: Option<u32> = None;
    loop {
        let message = tokio::select! {
            received = control.recv() => received,
            _ = stop_rx.changed() => return,
        };
        let report = match message {
            Ok(ControlMessage::ReceiverReport(report)) => report,
            Ok(_) => continue,
            Err(RecvError::Lagged(missed)) => {
                warn!(missed, "the adapt task fell behind the control stream");
                continue;
            }
            Err(_) => return,
        };
        let now_ns = monotonic_ns();
        let source_fps = lock_shared(&pipeline.captured_times).count(now_ns);
        pipeline.source_fps.store(source_fps, Ordering::Relaxed);
        let written = pipeline.written_frames.load(Ordering::Relaxed);
        let written_bytes = pipeline.written_bytes.load(Ordering::Relaxed);
        let keyframe_requests = pipeline.keyframe_requests.load(Ordering::Relaxed);
        let rtt_ns = session.rtt().map_or(0, |rtt| rtt.as_nanos() as u64);
        let answer = lock_shared(&pipeline.rebuild_answer).take();

        enum StepOut {
            V1 {
                bitrate_kbps: u32,
                fps_cap: u32,
                rebuild: bool,
            },
            V2 {
                bitrate_kbps: u32,
                fps_cap: u32,
                rebuild: bool,
                scale: ScaleTier,
            },
        }
        let step_out = {
            let mut controller = lock_shared(&pipeline.controller);
            match controller.as_mut() {
                None => return,
                Some(Controllers::V1(v1)) => {
                    v1.set_bitrate_honoured(pipeline.bitrate_honoured.load(Ordering::Relaxed));
                    let d = v1.step(&Report {
                        now_ns,
                        written,
                        written_bytes,
                        received: report.received,
                        keyframe_requests,
                        rtt_ns,
                        source_fps,
                    });
                    StepOut::V1 {
                        bitrate_kbps: d.bitrate_kbps,
                        fps_cap: d.fps_cap,
                        rebuild: d.rebuild,
                    }
                }
                Some(Controllers::V2(v2)) => {
                    if let Some(done) = answer {
                        v2.on_encoder_answer(now_ns, done);
                    }
                    let d = v2.step(&AdaptReport {
                        now_ns,
                        written,
                        written_bytes,
                        received: report.received,
                        completed_bytes: pipeline.stream_completed_bytes.load(Ordering::Relaxed),
                        late_starved: pipeline.stream_late_starved.load(Ordering::Relaxed),
                        parity_bytes: pipeline.stream_parity_bytes.load(Ordering::Relaxed),
                        keyframe_requests,
                        rtt_ns,
                        source_fps,
                    });
                    StepOut::V2 {
                        bitrate_kbps: d.bitrate_kbps,
                        fps_cap: d.fps_cap,
                        rebuild: d.rebuild,
                        scale: d.scale,
                    }
                }
            }
        };
        match step_out {
            StepOut::V1 {
                bitrate_kbps,
                fps_cap,
                rebuild,
            } => {
                pipeline.set_fps_cap(effective_fps_cap(fps_cap, max_fps));
                if asked_kbps != Some(bitrate_kbps) {
                    asked_kbps = Some(bitrate_kbps);
                    *lock_shared(&pipeline.bitrate_request) = Some(bitrate_kbps);
                }
                if rebuild {
                    *lock_shared(&pipeline.rebuild_request) = Some((bitrate_kbps, ScaleTier::Full));
                }
            }
            StepOut::V2 {
                bitrate_kbps,
                fps_cap,
                rebuild,
                scale,
            } => {
                pipeline.set_fps_cap(effective_fps_cap(fps_cap, max_fps));
                if asked_kbps != Some(bitrate_kbps) {
                    asked_kbps = Some(bitrate_kbps);
                    *lock_shared(&pipeline.bitrate_request) = Some(bitrate_kbps);
                }
                if rebuild {
                    *lock_shared(&pipeline.rebuild_request) = Some((bitrate_kbps, scale));
                }
            }
        }
    }
}

/// Feedback is sampled every 100 ms. Leave at least two report
/// intervals in flight, or one RTT plus one interval on longer paths.
fn outside_flight_window(times: &[u64], outstanding: u64, now: u64, rtt: Option<Duration>) -> bool {
    let allowance = rtt
        .unwrap_or_default()
        .max(Duration::from_millis(100))
        .saturating_add(Duration::from_millis(100));
    outstanding > writes_in_flight(times, now, allowance)
}

// The first few reports and changes of pace make a one-second average a
// poor estimate. Count exactly the recent writes in this path's RTT window.
fn writes_in_flight(times: &[u64], now: u64, allowance: Duration) -> u64 {
    times
        .iter()
        .rev()
        .take_while(|&&t| Duration::from_nanos(now.saturating_sub(t)) <= allowance)
        .count() as u64
}

/// Ignore connection setup, idle periods, isolated losses and traffic
/// from a concurrent file transfer when video is not actually flowing.
#[derive(Default)]
struct VideoLoss {
    previous: Option<(u64, u64)>,
}

impl VideoLoss {
    fn observe(&mut self, lost_packets: u64, written: u64) -> bool {
        let Some((lost, frames)) = self.previous.replace((lost_packets, written)) else {
            return false;
        };
        written.saturating_sub(frames) >= 3 && lost_packets.saturating_sub(lost) >= 2
    }
}

/// Single-stream senders without a bitrate controller can outpace a
/// bandwidth cap before the first late payload. Consider only *new* frames
/// per report. Two consecutive delivery deficits reject startup transit,
/// one delayed report and permanent debt left by a previous loss.
#[derive(Default)]
struct DeliveryDeficit {
    previous: Option<(u64, u64)>,
    limited: bool,
}

impl DeliveryDeficit {
    // On Auto, a newly expired frame corroborates a sudden delivery drop.
    // No change to the flight allowance for report jitter or a lone loss.
    fn loss_with_backlog(&self, newly_late: bool) -> bool {
        newly_late && self.limited
    }

    fn observe(&mut self, written: u64, received: u64) -> bool {
        let Some((sent, arrived)) = self.previous.replace((written, received)) else {
            return false;
        };
        let offered = written.saturating_sub(sent);
        let delivered = received.saturating_sub(arrived);
        let falling_behind =
            offered >= 3 && delivered.saturating_mul(4) < offered.saturating_mul(3);
        let overloaded = self.limited && falling_behind;
        self.limited = falling_behind;
        overloaded
    }
}

/// Track *recent* receiver progress, independently of the bitrate ladder.
/// A burst of expired frames, or a loss while fresh headers arrive with
/// no new decode, is actionable before the sender's backlog becomes large.
#[derive(Default)]
struct DeliveryWatch {
    received: u64,
    decoded: u64,
    late: u64,
    keyframes: u64,
    last_progress: u64,
    refreshed: bool,
}

impl DeliveryWatch {
    fn observe(
        &mut self,
        now: u64,
        received: u64,
        decoded: u64,
        late: u64,
        keys: u64,
    ) -> (bool, bool) {
        let fresh = received > self.received;
        let stalled = fresh && decoded == self.decoded;
        let expired = late.saturating_sub(self.late);
        let pressure = expired > 1 || (expired > 0 && stalled);
        if self.received == 0 || decoded != self.decoded || !fresh {
            self.last_progress = now;
            self.refreshed = false;
        }
        if keys != self.keyframes {
            self.last_progress = now;
        }
        // One independent refresh per continuous stall. A requested or
        // periodic IDR already in flight gets the same time to arrive.
        let refresh =
            stalled && !self.refreshed && now.saturating_sub(self.last_progress) >= 250_000_000;
        self.refreshed |= refresh;
        self.received = received;
        self.decoded = decoded;
        self.late = late;
        self.keyframes = keys;
        (pressure, refresh)
    }
}

/// Unit 7 (plan 3B, only when `FecMode::Auto`): steps the FEC ratio controller
/// from `StreamReport` holes/recoveries and current backlog.
async fn fec_task(
    session: Arc<ControlledSession>,
    pipeline: Arc<Pipeline>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let mut control = session.subscribe_control();
    let mut ratio = RatioController::new();
    let mut last_holed = 0u64;
    let mut last_recovered = 0u64;
    let mut last_starved = 0u64;
    const CONGESTION_HOLD_NS: u64 = 2_000_000_000;
    let mut last_open_drops = 0u64;
    let mut last_write_drops = 0u64;
    let mut last_dropped_unsent = 0u64;
    let mut congested_until_ns = 0u64;
    let mut last_received = 0u64;
    let mut pressure = PlayoutPressure::default();
    let mut progress = None;
    loop {
        let message = tokio::select! {
            received = control.recv() => received,
            _ = stop_rx.changed() => return,
        };
        match message {
            Ok(ControlMessage::ReceiverReport(rr)) => {
                last_received = rr.received;
                progress = Some((
                    rr.last_decoded_seq,
                    rr.late.saturating_add(rr.dropped_stale),
                ));
            }
            Ok(ControlMessage::StreamReport(sr)) => {
                let now_ns = monotonic_ns();
                let late_holed_delta = sr.late_holed.saturating_sub(last_holed);
                let fec_recovered_delta = sr.fec_recovered.saturating_sub(last_recovered);
                let starved_delta = sr.late_starved.saturating_sub(last_starved);
                last_holed = sr.late_holed;
                last_recovered = sr.fec_recovered;
                last_starved = sr.late_starved;
                let open_drops = pipeline.open_bound_drops.load(Ordering::Relaxed);
                let write_drops = pipeline.write_bound_drops.load(Ordering::Relaxed);
                let dropped_unsent = pipeline.encoded.evicted();
                if open_drops > last_open_drops
                    || write_drops > last_write_drops
                    || dropped_unsent > last_dropped_unsent
                {
                    congested_until_ns = now_ns.saturating_add(CONGESTION_HOLD_NS);
                }
                last_open_drops = open_drops;
                last_write_drops = write_drops;
                last_dropped_unsent = dropped_unsent;
                let mut backlog_frames = {
                    let ctrl = lock_shared(&pipeline.controller);
                    match ctrl.as_ref() {
                        Some(Controllers::V1(c)) => c.view().queue_frames.max(0.0) as u64,
                        Some(Controllers::V2(c)) => c.view().queue_frames.max(0.0) as u64,
                        None => {
                            let outstanding = pipeline
                                .written_frames
                                .load(Ordering::Relaxed)
                                .saturating_sub(last_received);
                            let allowance = session
                                .rtt()
                                .unwrap_or_default()
                                .max(Duration::from_millis(50))
                                .saturating_add(STATS_INTERVAL);
                            let in_flight_budget = {
                                let times = lock_shared(&pipeline.write_times);
                                writes_in_flight(&times, now_ns, allowance)
                            };
                            if let Some((decoded, losses)) = progress.take()
                                && session.peer_features().has(FEATURE_FEC)
                                && pressure.update(
                                    pipeline.last_seq_sent.load(Ordering::Relaxed),
                                    decoded,
                                    losses,
                                    in_flight_budget + 2,
                                )
                            {
                                pipeline
                                    .pressure_until_ns
                                    .store(now_ns.saturating_add(WINDOW_NS), Ordering::Relaxed);
                            }
                            outstanding.saturating_sub(in_flight_budget)
                        }
                    }
                };
                let dominated_by_starvation = starved_delta > late_holed_delta.saturating_mul(4)
                    && sr.late_holed.saturating_mul(4) < sr.late_starved;
                if dominated_by_starvation || now_ns < congested_until_ns {
                    // Sender overflow drops or starvation-dominated loss must not raise FEC parity.
                    backlog_frames = backlog_frames.max(3);
                }
                let next = ratio.step(&FecReport {
                    now_ns,
                    late_holed_delta,
                    fec_recovered_delta,
                    backlog_frames,
                    report_seen: true,
                });
                pipeline.fec_ratio_num.store(next.0, Ordering::Relaxed);
            }
            Ok(_) => {}
            Err(RecvError::Lagged(missed)) => {
                warn!(missed, "the fec task fell behind the control stream");
            }
            Err(_) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_history_stays_bounded_for_a_silent_peer_and_resumes_at_current_fps() {
        let mut window = CaptureWindow::default();
        // Thirty minutes at 120 Hz without a single report.
        let frames = 30 * 60 * 120;
        for i in 0..frames {
            window.record(i * WINDOW_NS / 120);
        }
        assert_eq!(window.0.len(), 121);
        assert!(window.0.capacity() <= 256);
        eprintln!(
            "capture history: {frames} samples, retained {}, capacity {}, {} bytes",
            window.0.len(),
            window.0.capacity(),
            window.0.capacity() * size_of::<u64>()
        );
        let next = 1802 * WINDOW_NS;
        assert_eq!(window.count(next), 0);
        for i in 0..60 {
            window.record(next + i * WINDOW_NS / 60);
        }
        assert_eq!(window.count(next + WINDOW_NS), 60);
        assert_eq!(window.count(next + WINDOW_NS + 1), 59);
        for _ in 0..(2 * CaptureWindow::MAX) {
            window.record(next + WINDOW_NS + 2);
        }
        assert_eq!(window.0.len(), CaptureWindow::MAX);
    }

    #[test]
    fn recovery_ack_races_and_expiration_preserve_references() {
        let gate: Arc<Mutex<RecoveryHold>> = Arc::default();
        lock_shared(&gate).confirm(100);
        let mut key = RecoveryWrite::reserve(&gate, 17).unwrap();
        assert!(!lock_shared(&gate).wait_before_encode(false).is_zero());
        lock_shared(&gate).confirm(17);
        key.sent = true;
        drop(key);
        assert!(RecoveryWrite::reserve(&gate, 18).is_none());
        let mut hold = lock_shared(&gate);
        assert!(hold.wait_before_encode(false).is_zero());
        assert!(!hold.needs_refresh);
        hold.pending = Some((18, 9 + HOLD_BOUND_NS));
        hold.confirm(16);
        assert_eq!(hold.remaining(8 + HOLD_BOUND_NS), Duration::from_nanos(1));
        assert!(hold.remaining(9 + HOLD_BOUND_NS).is_zero());
        assert!(hold.needs_refresh);
    }

    #[test]
    fn slow_or_cancelled_recovery_write_cannot_orphan_the_last_update() {
        let gate: Arc<Mutex<RecoveryHold>> = Arc::default();
        let key = RecoveryWrite::reserve(&gate, 0).unwrap();
        lock_shared(&gate).confirm(0);
        assert!(!lock_shared(&gate).wait_before_encode(true).is_zero());
        drop(key);
        {
            let mut hold = lock_shared(&gate);
            assert!(hold.wait_before_encode(false).is_zero());
            assert!(hold.needs_refresh);
        }
        let mut key = RecoveryWrite::reserve(&gate, 1).unwrap();
        lock_shared(&gate).confirm(90);
        key.sent = true;
        drop(key);
        let mut hold = lock_shared(&gate);
        assert!(!hold.wait_before_encode(false).is_zero());
        hold.confirm(1);
        assert!(hold.wait_before_encode(false).is_zero());
        assert!(!hold.needs_refresh);
    }

    #[test]
    fn automatic_parity_charges_actual_bytes_and_limits_keyframe_debt() {
        let mut budget = ParityBudget::default();
        let plan = FramePlan::for_payload(4096, 1, 8).unwrap();
        for ratio in [1, 2, 4, 8] {
            let protected = (0..32)
                .filter(|_| budget.allows(plan, 4096, ratio, false))
                .count();
            assert_eq!(
                protected as u64 * plan.parity_bytes(),
                4096 * u64::from(ratio)
            );
        }
        assert!(budget.allows(plan, 4096, 1, true));
        for _ in 0..6 {
            assert!(!budget.allows(plan, 4096, 1, true));
        }
        assert!(budget.allows(plan, 4096, 1, true));
        assert!(!budget.allows(plan, 4096, 2, false));
        let aligned = FramePlan::for_payload(65536, 2, 8).unwrap();
        assert!(budget.allows(aligned, 65536, 2, false));
    }

    #[test]
    fn playout_guard_needs_consecutive_pressure_and_ignores_draining_queues() {
        let mut guard = PlayoutPressure::default();
        assert!(!guard.update(6, 4, 1, 9));
        assert!(!guard.update(18, 7, 2, 9));
        assert!(!guard.update(24, 14, 2, 9));
        assert!(guard.update(30, 15, 2, 9));
        assert!(guard.update(36, 21, 3, 9));
        assert!(!guard.update(39, 37, 4, 9));
        assert!(!guard.update(60, 38, 5, 9));
        assert!(!guard.update(91, 95, 6, 9));
    }

    #[test]
    fn recent_writes_follow_a_change_of_pace_and_include_boundary_writes() {
        let ms = 1_000_000;
        let sent = [1, 2, 3, 4, 850, 900, 950, 1000].map(|at| at * ms);
        let rtt_plus_report = Duration::from_millis(150);
        assert_eq!(writes_in_flight(&sent, 1000 * ms, rtt_plus_report), 4);
        assert_eq!(writes_in_flight(&sent, 1000 * ms + 1, rtt_plus_report), 3);
        assert_eq!(writes_in_flight(&sent, 1200 * ms, rtt_plus_report), 0);
        assert_eq!(writes_in_flight(&sent[..4], 10 * ms, rtt_plus_report), 4);
    }

    #[test]
    fn a_delayed_report_during_a_file_transfer_is_not_video_congestion() {
        let ms = 1_000_000;
        let sent = (0..20).map(|i| i * 16 * ms).collect::<Vec<_>>();
        let now = 19 * 16 * ms;
        assert!(!outside_flight_window(&sent, 10, now, None));
        assert!(outside_flight_window(&sent, 14, now, None));
        assert!(!outside_flight_window(
            &sent,
            14,
            now,
            Some(Duration::from_millis(150))
        ));
    }

    #[test]
    fn only_a_fresh_transport_burst_during_video_triggers_early_pacing() {
        let mut loss = VideoLoss::default();
        assert!(!loss.observe(20, 9));
        assert!(!loss.observe(30, 9));
        assert!(!loss.observe(31, 15));
        assert!(loss.observe(33, 21));
        assert!(!loss.observe(33, 27));
        assert!(!loss.observe(0, 33));
        assert!(!loss.observe(4, 34));
    }

    #[test]
    fn auto_can_react_to_a_correlated_loss_before_the_second_deficit() {
        let mut q = DeliveryDeficit::default();
        assert!(!q.observe(0, 0));
        assert!(!q.loss_with_backlog(true));
        assert!(!q.observe(5, 2));
        assert!(!q.loss_with_backlog(false));
        assert!(q.loss_with_backlog(true));
        assert!(q.observe(9, 3));
        assert!(!q.observe(13, 6));
        assert!(!q.loss_with_backlog(true));
    }

    #[test]
    fn plain_delivery_requires_a_sustained_deficit_and_clears_on_drain() {
        let mut q = DeliveryDeficit::default();
        assert!(!q.observe(6, 2));
        assert!(!q.observe(12, 5));
        assert!(!q.observe(18, 13));
        assert!(!q.observe(24, 16));
        assert!(q.observe(30, 19));
        assert!(!q.observe(32, 23));
        assert!(!q.observe(38, 29));
        assert!(!q.observe(44, 35));
    }

    #[test]
    fn delivery_watch_distinguishes_loss_stall_and_idle() {
        let mut watch = DeliveryWatch::default();
        let ms = 1_000_000;
        assert_eq!(watch.observe(0, 6, 5, 0, 1), (false, false));
        assert_eq!(watch.observe(100 * ms, 12, 11, 0, 1), (false, false));
        // New headers with a late frame but a stalled decoder: pace now.
        assert_eq!(watch.observe(200 * ms, 16, 11, 1, 1), (true, false));
        // Another request just produced a keyframe. Give it time to arrive.
        assert_eq!(watch.observe(350 * ms, 18, 11, 1, 2), (false, false));
        assert_eq!(watch.observe(599 * ms, 20, 11, 1, 2), (false, false));
        assert_eq!(watch.observe(600 * ms, 21, 11, 1, 2), (false, true));
        assert_eq!(watch.observe(950 * ms, 24, 11, 1, 3), (false, false));
        assert_eq!(watch.observe(1500 * ms, 28, 11, 1, 3), (false, false));
        assert_eq!(watch.observe(1600 * ms, 30, 13, 3, 3), (true, false));
        assert_eq!(watch.observe(2000 * ms, 30, 13, 3, 3), (false, false));
        assert_eq!(watch.observe(2100 * ms, 31, 14, 3, 3), (false, false));
    }

    #[test]
    fn effective_fps_cap_enforces_max_fps_ceiling() {
        assert_eq!(effective_fps_cap(0, 0), 0);
        assert_eq!(effective_fps_cap(0, 60), 60);
        assert_eq!(effective_fps_cap(0, 120), 120);
        assert_eq!(effective_fps_cap(0, 144), 144);
        assert_eq!(effective_fps_cap(30, 120), 30);
        assert_eq!(effective_fps_cap(60, 0), 60);
        assert_eq!(effective_fps_cap(60, 30), 30);
    }
}
