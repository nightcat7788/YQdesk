//! The impaired-link scenario, in one process (plan C Task 8): the sender
//! and receiver pipelines both run here, connected through
//! `yq_core::testutil`'s in-process impaired link — no second process, no
//! window, no desktop session. The two-process `stream` scenario films a
//! scene window and needs the user away; the impaired scenarios measure how
//! the *pipelines* behave under loss, delay and a rate cap, and neither a
//! window nor the compositor takes part in that, so the receiver presents
//! into `testutil`'s [`FakePresenter`] (render delay zero). The report says
//! so — `presented_by: "fake-presenter"` — and glass-to-glass here ends at
//! "decoded and handed to the presenter": no window, no vsync. The clean
//! two-process numbers stay the reference for end-to-end latency.
//!
//! Both ends share the process's one monotonic clock; there is no clock
//! sync. The capture sources are the same the two-process scenario has:
//! `--source synth` (the GPU-side `SynthCapture`; the recommended one — it
//! opens no window at all), `--source desktop` (the real desktop) and
//! `--source scene` (the animated scene window — that combination opens a
//! window, so its runs are user-away runs).
//!
//! The stop order is the reference adaptation test's: sender first, then
//! receiver, both joins bounded — a sender whose writer is parked on flow
//! control (a run that overloaded its link) is released only by the
//! connection closing. A bounded stop that still does not finish is an
//! error: the scenario records and exits non-zero, never hangs.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use yq_core::clock::monotonic_ns;
use yq_core::media::fec::{FecConfig, FecMode};
use yq_core::media::recv::{FrameTrace, ReceiverConfig, ReceiverSnapshot, run_receiver};
use yq_core::media::send::{AdaptMode, SenderConfig, SenderSnapshot, run_sender};
use yq_core::platform::{RateControl, ScaleTier};
use yq_core::protocol::{Codec, ControlMessage, StreamReport};
use yq_core::stats::{Samples, StageStat};
use yq_core::testutil::{FakeDecoder, FakePresenter, connected_pair_on_with};
use yq_core::transport::CongestionControl;
use yq_core::transport::impair::{LinkStats, Profile};
use yq_platform_windows::media::{
    ControlledMedia, controlled_media_synth_with_rate_control, controlled_media_with_rate_control,
};
use yq_platform_windows::synth_capture::SynthDetail;

use crate::report::{Report, write_json};
use crate::stream::{Detail, Source, StreamOpts, create_parent_dirs, load_note};

/// How often both ends are sampled into the report's timeline.
const SAMPLE_EVERY: Duration = Duration::from_millis(500);

/// The settle window of the cap4 gate: the first seconds of a capped run
/// are the controller learning the link (the reference test's first cut
/// lands inside 2 s) *and* the keyframe-request storm's resync transient.
/// Lane measurement with real 1080p frames at a 8000 kbps construction on
/// cap4: about 6 s of transient - late climbing to 76, 61 on-demand
/// requests, 58 keyframes - before late freezes and every window decodes;
/// 8 KiB fake frames have no such transient (their 94-97% settled numbers
/// come from a run without it). The gate judges the steady state after
/// this window, so 10 s leaves margin for it. Initial value - Task 13
/// tightens. How LONG the transient itself lasts is not this gate's
/// business: Task 13 reads `receiver.steady_after_ms` and writes it into
/// the results document.
pub(crate) const SETTLE_MS: u64 = 10_000;

/// The length of the sliding window `receiver.steady_after_ms` judges: two
/// seconds, one GOP at the 60 fps baseline. Windows with no frames
/// received have nothing to judge and count as satisfied.
pub(crate) const STEADY_WINDOW_MS: u64 = 2_000;

/// A gap between two consecutive presentations over this many milliseconds
/// is a freeze: the head's freeze definition at the 60 fps baseline —
/// max(3 × frame interval, 50 ms) is 50 ms there. Exactly 50.0 ms is not a
/// freeze; the gap must exceed it.
pub(crate) const FREEZE_GAP_MS: f64 = 50.0;

/// cap4 + `--adapt`, after the settle window: at least this fraction of the
/// frames the receiver took in must decode and reach the presenter.
/// Provenance: on 8 KiB fake frames the settled runs decoded 94-97% and
/// kept the sender's queue at 0-3 frames (the lane's and the reference
/// adaptation test's measurements, the same 90% line). On real 1080p
/// frames the first seconds are a keyframe-request storm: the sender
/// answers every on-demand request with a keyframe at once (plan A's
/// rule), a keyframe is much larger than a delta frame, and under overload
/// that is an amplifier - cap4+adapt's first ~6 s took 61 requests and 58
/// keyframes, and on loss2 10 s took 88-93 requests (CUBIC decoding zero
/// frames, BBR3 presenting 55% of what it received). This plan does not
/// change the answering rule; request throttling is step 3's first
/// candidate. Initial value — Task 13 tightens it on the first formal
/// runs and the results document records it.
pub(crate) const SETTLED_PRESENTED_MIN: f64 = 0.9;

/// cap4 + `--adapt`, after the settle window: the sender's backlog (frames
/// written and not yet received, beyond those on the wire) never exceeds
/// this many frames. Provenance: the same lane runs settled at 0-3 frames;
/// 12 leaves room for one probe's overshoot (a probe sits above what the
/// link carries until the cut that follows). Initial value — Task 13
/// tightens.
pub(crate) const SETTLED_BACKLOG_MAX: f32 = 12.0;

/// loss2 without `--adapt`: the longest interval between two consecutive
/// presentations of the whole session stays under one second — plan C's
/// provisional cross-frame-blocking bound (the 60 ms frame deadline + one
/// STOP round trip + one keyframe round trip, with margin; the receiver's
/// keyframe deadline is the same 1 s and `impaired_stream.rs` measures the
/// same bound). Known outcome: CUBIC's slow-start overshoot put 6 of 16
/// release runs of the reference suite over it — `--check` failing here is
/// a measured result, not a defect; report the number. Initial value —
/// Task 13 tightens.
pub(crate) const LOSS2_MAX_GAP_MS: f64 = 1000.0;

/// The synthetic source's cadence: the design's 60 fps baseline (M7).
const SYNTH_FPS: u32 = 60;

/// Which impaired link `--impaired` names. `None` keeps today's
/// two-process scenario; the others run the in-process weak-net scenario
/// over the testutil link's profile of the same shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum ImpairedProfile {
    /// The clean link: the two-process scenario, unchanged.
    None,
    /// 2% loss, 15 ms one-way, no jitter - the probe's CUBIC/BBR3 table's
    /// network (`Profile::m4` without the jitter).
    Loss2,
    /// The design's reference weak network: 2% loss, ±30 ms jitter
    /// (`Profile::m4`).
    M4,
    /// A 4 Mbit/s cap with a 100 ms buffer (`Profile::capped(4, ..)`).
    Cap4,
}

/// Which congestion controller the impaired run's endpoints use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Cc {
    /// iroh's default.
    Cubic,
    /// BBR3, through `yq-core`'s `CongestionControl::Bbr3`.
    Bbr3,
    /// GCC-style delay-based controller (`yq-core`'s `CongestionControl::Delay`).
    Delay,
}

/// The encoder's rate-control mode (`--rc`; Task 4's `RateControl`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum RateMode {
    /// Constant bitrate: cheap frames are padded to the constructed
    /// budget; rich content is not held to the bitrate either way.
    Cbr,
    /// Unconstrained VBR: no padding; a rebuild makes plain frames no
    /// smaller, so the controller never asks for one.
    Uvbr,
}

impl ImpairedProfile {
    /// The lowercase label used in CLI values, the report's network label
    /// and the default file name.
    pub fn as_label(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Loss2 => "loss2",
            Self::M4 => "m4",
            Self::Cap4 => "cap4",
        }
    }

    /// The link profile this name stands for, seeded with `seed`:
    /// `loss2` is 2% loss with a 15 ms one-way delay and no jitter (the
    /// reference suite's network and the probe's CUBIC/BBR3 table's), `m4`
    /// is the design's reference weak network (2% loss, ±30 ms jitter),
    /// `cap4` is a 4 Mbit/s cap with a 100 ms buffer, and `none` is the
    /// clean link (the two-process scenario's path, not this one).
    pub fn profile(self, seed: u64) -> Profile {
        match self {
            Self::None => Profile::CLEAN,
            Self::Loss2 => Profile {
                jitter: Duration::ZERO,
                ..Profile::m4(seed)
            },
            Self::M4 => Profile::m4(seed),
            Self::Cap4 => Profile::capped(4, seed),
        }
    }
}

impl Cc {
    /// The lowercase label used in CLI values and the report.
    pub fn as_label(self) -> &'static str {
        match self {
            Self::Cubic => "cubic",
            Self::Bbr3 => "bbr3",
            Self::Delay => "delay",
        }
    }
}

impl From<Cc> for CongestionControl {
    fn from(cc: Cc) -> Self {
        match cc {
            Cc::Cubic => CongestionControl::Cubic,
            Cc::Bbr3 => CongestionControl::Bbr3,
            Cc::Delay => CongestionControl::Delay,
        }
    }
}

pub(crate) fn adapt_label(mode: AdaptMode) -> &'static str {
    match mode {
        AdaptMode::Off => "off",
        AdaptMode::V1 => "v1",
        AdaptMode::V2 => "v2",
    }
}

pub(crate) fn fec_label(mode: FecMode) -> String {
    match mode {
        FecMode::Off => "off".to_string(),
        FecMode::Auto => "auto".to_string(),
        FecMode::Fixed(r) => match r.0 {
            0 => "fixed-0".to_string(),
            1 => "fixed-1/32".to_string(),
            2 => "fixed-1/16".to_string(),
            4 => "fixed-1/8".to_string(),
            8 => "fixed-1/4".to_string(),
            n => format!("fixed-{n}/32"),
        },
    }
}

pub(crate) fn fec_file_label(mode: FecMode) -> String {
    match mode {
        FecMode::Off => "off".to_string(),
        FecMode::Auto => "auto".to_string(),
        FecMode::Fixed(r) => match r.0 {
            0 => "0".to_string(),
            1 => "1-32".to_string(),
            2 => "1-16".to_string(),
            4 => "1-8".to_string(),
            8 => "1-4".to_string(),
            n => format!("{n}-32"),
        },
    }
}

fn scale_label(tier: ScaleTier) -> &'static str {
    match tier {
        ScaleTier::Full => "full",
        ScaleTier::S85 => "s85",
        ScaleTier::S66 => "s66",
        ScaleTier::S50 => "s50",
    }
}

impl RateMode {
    /// The lowercase label used in CLI values and the report.
    pub fn as_label(self) -> &'static str {
        match self {
            Self::Cbr => "cbr",
            Self::Uvbr => "uvbr",
        }
    }
}

impl From<RateMode> for RateControl {
    fn from(rc: RateMode) -> Self {
        match rc {
            RateMode::Cbr => RateControl::Cbr,
            RateMode::Uvbr => RateControl::UnconstrainedVbr,
        }
    }
}

/// Everything one impaired run needs; all of it comes from `StreamOpts`.
#[derive(Debug, Clone)]
pub struct WeakNetOpts {
    pub seconds: u64,
    pub width: u16,
    pub height: u16,
    pub bitrate_kbps: u32,
    pub source: Source,
    pub detail: Detail,
    pub impaired: ImpairedProfile,
    pub cc: Cc,
    pub fps_cap: u32,
    pub adapt: AdaptMode,
    pub fec: FecMode,
    pub intra_refresh: bool,
    pub rc: RateMode,
    pub seed: u64,
    pub out: PathBuf,
}

impl From<&StreamOpts> for WeakNetOpts {
    fn from(opts: &StreamOpts) -> Self {
        Self {
            seconds: opts.seconds,
            width: opts.width,
            height: opts.height,
            bitrate_kbps: opts.bitrate_kbps,
            source: opts.source,
            detail: opts.detail,
            impaired: opts.impaired,
            cc: opts.cc,
            fps_cap: opts.fps_cap,
            adapt: opts.adapt,
            fec: opts.fec,
            intra_refresh: opts.intra_refresh,
            rc: opts.rc,
            seed: opts.seed,
            out: opts.out.clone(),
        }
    }
}

/// The weak-net section of the report (`Report::extra`): every counter the
/// gate and the results document read, plus the 500 ms timeline.
#[derive(Serialize)]
pub struct WeakNetFacts {
    /// `"weaknet"` — a run of this scenario.
    kind: &'static str,
    /// `"fake-presenter"` — the run presented into the test presenter, so
    /// its glass-to-glass ends at decode → presenter (no window, no vsync).
    presented_by: &'static str,
    impaired: &'static str,
    cc: &'static str,
    adapt: &'static str,
    fec: String,
    intra_refresh: bool,
    seed: u64,
    /// The link's rule, in whole numbers (loss in percent, the rest in the
    /// unit the design writes).
    profile: ProfileFacts,
    stream_report: StreamReportFacts,
    sender: SenderFacts,
    receiver: ReceiverFacts,
    link: LinkFacts,
    /// Both ends every 500 ms, in order.
    timeline: Vec<TimelineSample>,
}

/// Latest cumulative `StreamReport` observed on the sender's control stream.
#[derive(Serialize)]
struct StreamReportFacts {
    completed_bytes: u64,
    late_holed: u64,
    late_starved: u64,
    last_keyframe_seq: u64,
    fec_recovered: u64,
    parity_bytes: u64,
}

#[derive(Serialize)]
struct AdaptViewFacts {
    tier: u32,
    bitrate_kbps: u32,
    fps_cap: u32,
    scale: &'static str,
    capacity_kbps: u32,
    queue_frames: f32,
    cuts: u32,
    climbs: u32,
    rebuilds: u32,
    episodes: u32,
}

#[derive(Serialize)]
struct ProfileFacts {
    loss_percent: f64,
    one_way_delay_ms: u64,
    jitter_ms: u64,
    rate_mbps: Option<u64>,
    buffer_bytes: Option<u64>,
    correlated_jitter: bool,
}

/// The sender's totals at the end of the run. The written *bytes* are not
/// in the sender's snapshot — the link's `sent_bytes` (all bytes handed to
/// the transport, protocol overhead included) stands in for them in
/// [`LinkFacts`].
#[derive(Serialize)]
struct SenderFacts {
    /// Frames the sender wrote to the wire (`last_seq_sent + 1`).
    written_frames: u64,
    keyframes: u64,
    keyframe_requests: u64,
    final_sent_fps: f32,
    final_target_kbps: u32,
    final_fps_cap: u32,
    final_capacity_fps: f32,
    final_queue_frames: f32,
    dropped_unsent: u64,
    uni_open_waits: u64,
    /// Frames the writer dropped at its two transport bounds — the stream
    /// did not open within 50 ms (`open_bound_drops`) or the payload did not
    /// buffer within 100 ms (`write_bound_drops`): the run's record of how
    /// often the transport could not take a frame in time and newest-wins
    /// dropped it instead of parking the writer.
    open_bound_drops: u64,
    write_bound_drops: u64,
    /// Frames whose write ended at the receiver's STOP — the receiver's own
    /// deliberate drop (its deadline, an abandoned stream, a skip), counted
    /// like the bound drops above, never a transport failure.
    stopped_writes: u64,
    cuts: u32,
    probes: u32,
    rebuilds: u32,
    source_fps: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    adapt_view: Option<AdaptViewFacts>,
    held_frames: u64,
    recovery_episodes: u32,
    fec_ratio_num: u8,
    fec_frames: u64,
    fec_parity_bytes: u64,
}

#[derive(Serialize)]
struct ReceiverFacts {
    received: u64,
    decoded: u64,
    dropped_stale: u64,
    late: u64,
    presented: u64,
    keyframe_requests: u64,
    awaiting_keyframe: bool,
    /// The worst backlog (frames) over the whole run's samples.
    max_backlog_frames: f32,
    /// The worst backlog among the samples at or after the settle window.
    settled_max_backlog_frames: f32,
    /// Frames received, and of them frames presented, from the settle
    /// sample to the end — the pair the cap4 gate reads.
    settled_received: u64,
    settled_presented: u64,
    /// Gaps between consecutive presentations (ms), over the whole run.
    gap_p50_ms: f64,
    gap_p99_ms: f64,
    gap_max_ms: f64,
    /// Gaps over [`FREEZE_GAP_MS`]: how many, and the longest of them.
    freezes: u64,
    longest_freeze_ms: f64,
    /// The session's longest presentation interval, from the receiver's
    /// own counter (whole session; the gap percentiles above come from the
    /// trace ring, capacity 4096).
    longest_gap_ms: f64,
    /// `capture_ns` to the presentation instant, p50 and p99 (same process,
    /// one clock; the presenter's render delay is zero).
    capture_to_present_p50_ms: Option<f64>,
    capture_to_present_p99_ms: Option<f64>,
    /// First presentation minus the pipelines' start (both handles in
    /// hand); `None` when nothing was ever presented.
    first_present_ms: Option<u64>,
    /// The first timeline sample from which every following 2 s sliding
    /// window presented at least [`SETTLED_PRESENTED_MIN`] of what it
    /// received; `None` when no such point exists (the run never
    /// stabilized). Machine-readable length of the resync transient:
    /// Task 13's scripts read this instead of deriving it from the
    /// timeline.
    steady_after_ms: Option<u64>,
    /// The receiver's own freeze meter (M4's quantity:
    /// max(3 × frame interval, 50 ms)); beside the bench's
    /// [`FREEZE_GAP_MS`] count above, since the two definitions differ
    /// while the stream rate differs from 60 fps.
    freeze_meter_count: u64,
    freeze_meter_frozen_ms: u64,
    freeze_meter_longest_ms: u64,
    fec_frames: u64,
    fec_recovered: u64,
    parity_bytes: u64,
    late_holed: u64,
    late_starved: u64,
}

#[derive(Serialize)]
struct LinkFacts {
    sent_packets: u64,
    sent_bytes: u64,
    delivered_packets: u64,
    delivered_bytes: u64,
    dropped_loss: u64,
    dropped_buffer: u64,
    dropped_blackout: u64,
    dropped_inbox: u64,
    /// The longest a packet waited for the rate cap.
    longest_cap_wait_ms: u64,
    /// The most bytes waiting for the rate cap at once.
    peak_buffer_bytes: u64,
}

#[derive(Serialize)]
struct TimelineSample {
    at_ms: u64,
    sent_fps: f32,
    written_frames: u64,
    queue_frames: f32,
    fps_cap: u32,
    target_kbps: u32,
    capacity_fps: f32,
    cuts: u32,
    probes: u32,
    rebuilds: u32,
    received: u64,
    decoded: u64,
    late: u64,
    dropped_stale: u64,
    presented: u64,
    freezes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    adapt_tier: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    adapt_cuts: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    adapt_climbs: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    adapt_rebuilds: Option<u32>,
}

/// What one run produced, before it is dressed into a [`Report`].
struct RunOutcome {
    facts: WeakNetFacts,
    /// Notes beside the table: load, presented_by, the first-present
    /// anchor, the actual bitrate, and any pipeline error.
    notes: Vec<String>,
    stages: Vec<yq_core::stats::StageStat>,
}

/// Runs one impaired scenario in this process and writes the report to
/// `opts.out`. No printing (the caller owns the table).
pub fn run_weaknet(opts: &WeakNetOpts) -> Result<Report, String> {
    let load = load_note(false);
    let profile = opts.impaired.profile(opts.seed);
    let rate_control = RateControl::from(opts.rc);

    // 媒体硬件在运行时之前建好：纯 D3D11/MF 的工作，不需要 tokio，失败就
    // 在任何会话建立之前失败。`--source scene` 会开窗口：正式测量只能由
    // 用户离开时跑。
    let stop_scene = Arc::new(AtomicBool::new(false));
    let scene = match opts.source {
        Source::Scene => Some(crate::controlled::spawn_scene_thread(Arc::clone(
            &stop_scene,
        ))?),
        _ => None,
    };
    if let Some((_, created)) = &scene {
        match created.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return Err(format!("scene window: {e}")),
            Err(_) => return Err("the scene thread never reported its window".to_string()),
        }
    }

    let detail = match opts.detail {
        Detail::Plain => SynthDetail::Plain,
        Detail::Rich => SynthDetail::Rich,
    };
    let media = match opts.source {
        Source::Synth => controlled_media_synth_with_rate_control(
            Codec::H264,
            opts.width,
            opts.height,
            opts.bitrate_kbps,
            120,
            detail,
            SYNTH_FPS,
            rate_control,
        ),
        _ => controlled_media_with_rate_control(
            Codec::H264,
            opts.width,
            opts.height,
            opts.bitrate_kbps,
            120,
            0,
            false,
            rate_control,
        ),
    }
    .map_err(|e| format!("building the media hardware: {e}"))?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;
    let outcome = rt.block_on(run_pipelines(opts, media, profile));

    stop_scene.store(true, Ordering::Relaxed);
    if let Some((thread, _)) = &scene {
        // 有界等待：线程卡住也不能拖住进程退出。
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !thread.is_finished() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(failure) => {
            // 停不下来的运行先把收集到的部分报告写出去（模块头承诺“记录并
            // 以非零退出”），错误照常返回。写报告自身失败时，返回的错误必须
            // 两件事都点名：停不下来（报告为什么只是部分）和写失败（哪个路
            // 径、什么错）——不掩盖原因，也不落一份占位报告。
            if let Some(partial) = failure.partial
                && let Err(write_err) = dress_and_write(opts, *partial, &load)
            {
                return Err(format!(
                    "{}; besides, writing the partial report to {} failed: {write_err}",
                    failure.why,
                    opts.out.display()
                ));
            }
            return Err(failure.why);
        }
    };
    dress_and_write(opts, outcome, &load)
}

/// 把一次运行的产物穿上报告的外衣并写到 `opts.out`。正常运行与停不下来
/// 的部分产物走同一条路：标题、环境、网络标签、load 和码率注记只有一份。
fn dress_and_write(opts: &WeakNetOpts, outcome: RunOutcome, load: &str) -> Result<Report, String> {
    let RunOutcome {
        facts,
        notes: base_notes,
        stages,
    } = outcome;
    let mut notes = base_notes;
    notes.insert(0, format!("load: {load}"));
    notes.extend(proposed_gate_notes(opts));
    notes.push(format!(
        "bitrate: {} kbps (constructed; this MFT reads it once, as a padding budget)",
        opts.bitrate_kbps
    ));

    create_parent_dirs(&opts.out)?;
    let report = Report {
        title: format!(
            "stream {}x{} {} in-process {} cc {} {} s",
            opts.width,
            opts.height,
            opts.source.as_label(),
            opts.impaired.as_label(),
            opts.cc.as_label(),
            opts.seconds,
        ),
        env: crate::report::collect_env(),
        network_label: format!("in-process-{}", opts.impaired.as_label()),
        stages,
        notes,
        extra: Some(
            serde_json::to_value(&facts)
                .map_err(|e| format!("serializing the weak-net facts: {e}"))?,
        ),
    };
    write_json(&opts.out, &report).map_err(|e| format!("writing {}: {e}", opts.out.display()))?;
    Ok(report)
}

/// What `run_pipelines` fails with: the reason, and — on a stop time-out —
/// the partial run built from what was collected before the stop, which
/// the caller writes as a report before propagating the error (the module
/// header promises "records and exits non-zero"). Every number in a
/// partial run was measured; nothing in it is a placeholder zero.
struct RunFailure {
    why: String,
    /// Boxed: the facts carry the whole timeline, and the error variant
    /// must stay small.
    partial: Option<Box<RunOutcome>>,
}

impl RunFailure {
    fn bare(why: String) -> Self {
        Self { why, partial: None }
    }
}

/// One impaired run: the pair on the link, both pipelines, the sampling
/// loop, and the reference stop order.
async fn run_pipelines(
    opts: &WeakNetOpts,
    media: ControlledMedia,
    profile: Profile,
) -> Result<RunOutcome, RunFailure> {
    let cc = CongestionControl::from(opts.cc);
    // In-process link, no network — but the header promises the scenario
    // never hangs, so the connect gets the same bounded treatment as the
    // stop below.
    let (remote, session, network) =
        tokio::time::timeout(Duration::from_secs(30), connected_pair_on_with(profile, cc))
            .await
            .map_err(|_| {
                RunFailure::bare("the impaired pair did not come up within 30 s".into())
            })?;
    let receiver = run_receiver(
        Arc::clone(&session),
        FakeDecoder {
            delay: Duration::ZERO,
        },
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .map_err(|e| RunFailure::bare(format!("starting the receiver pipeline: {e}")))?;
    let snap_rx = receiver.snapshot.clone();
    let first_frame = receiver.first_frame.clone();
    let mut report_rx = remote.subscribe_control();
    let latest_report = Arc::new(Mutex::new(StreamReport::default()));
    let latest_report_task = Arc::clone(&latest_report);
    let report_task = tokio::spawn(async move {
        loop {
            match report_rx.recv().await {
                Ok(ControlMessage::StreamReport(r)) => {
                    *latest_report_task
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()) = r;
                }
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
    let sender = run_sender(
        remote,
        media.capture,
        media.encoder,
        SenderConfig {
            codec: Codec::H264,
            bitrate_kbps: opts.bitrate_kbps,
            keyframe_interval: 120,
            max_fps: opts.fps_cap,
            adapt: opts.adapt,
            // An UnconstrainedVBR encoder does not pad, so a rebuild at a
            // lower bitrate makes plain frames no smaller — tell the
            // controller not to ask for one.
            rebuild_shrinks_frames: opts.rc == RateMode::Cbr,
            intra_refresh: opts.intra_refresh,
            fec: FecConfig {
                mode: opts.fec,
                stripes: 8,
            },
        },
    )
    .map_err(|_| RunFailure::bare("run_sender must be called inside a runtime".to_string()))?;

    // 锚点：两条管线都在手上（发送端开始采集、接收端开始收）的瞬间。
    let started_ns = monotonic_ns();
    let start = tokio::time::Instant::now();
    let deadline = start + Duration::from_secs(opts.seconds);
    let settle_at = start + Duration::from_millis(SETTLE_MS);
    let mut next = start + SAMPLE_EVERY;
    let mut timeline: Vec<TimelineSample> = Vec::new();
    let mut settle: Option<(SenderSnapshot, ReceiverSnapshot)> = None;
    let mut stopped_early: Option<String> = None;
    loop {
        tokio::time::sleep_until(next).await;
        let at_ms = (monotonic_ns().saturating_sub(started_ns)) / 1_000_000;
        let sender_snap = sender.snapshot.borrow().clone();
        let recv_snap = snap_rx.borrow().clone();
        if settle.is_none() && tokio::time::Instant::now() >= settle_at {
            settle = Some((sender_snap.clone(), recv_snap.clone()));
        }
        if stopped_early.is_none() && (!sender_snap.running || !receiver.running()) {
            stopped_early = Some(format!(
                "a pipeline stopped itself at {at_ms} ms (sender running {}, receiver running {})",
                sender_snap.running,
                receiver.running()
            ));
        }
        timeline.push(TimelineSample::of(
            at_ms,
            opts.adapt,
            &sender_snap,
            &recv_snap,
        ));
        next += SAMPLE_EVERY;
        if next >= deadline {
            break;
        }
    }

    // 终值与轨迹先取（句柄随 join 一起交出去），再照参考顺序停。
    let sender_final = sender.snapshot.borrow().clone();
    let receiver_final = snap_rx.borrow().clone();
    let first_present = *first_frame.borrow();
    let traces = receiver.drain_traces();
    sender.stop();
    receiver.stop();
    let stopped = tokio::time::timeout(Duration::from_secs(10), async {
        if let Err(err) = sender.join().await {
            tracing::warn!("the sender gave up: {err}");
        }
        if let Err(err) = receiver.join().await {
            tracing::warn!("the receiver gave up: {err}");
        }
    })
    .await;
    report_task.abort();
    let stream_report = latest_report
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let link_stats = network.stats();
    drop(network);

    let (facts, stages) = assemble(
        opts,
        profile,
        timeline,
        settle,
        sender_final,
        receiver_final,
        stream_report,
        traces,
        first_present,
        started_ns,
        link_stats,
    );
    let mut notes = vec![
        "presented_by: fake-presenter — in-process run: glass-to-glass ends at \
         decode → presenter, no window, no vsync; the clean two-process numbers \
         stay the latency reference"
            .to_string(),
        "first present is anchored at the pipelines' start (both handles in \
         hand), not at the process start"
            .to_string(),
    ];
    if let Some(why) = stopped_early {
        notes.push(why);
    }
    let outcome = RunOutcome {
        facts,
        notes,
        stages,
    };
    if stopped.is_err() {
        // The header promises "records and exits non-zero": the run that
        // could not be stopped still takes its report with it. Everything
        // in the section above was measured before the stop began — the
        // join's confirmation is the only thing missing, and the note says
        // exactly that. Nothing is rewritten into a placeholder zero.
        let mut partial = outcome;
        partial.notes.push(
            "the pipelines did not stop within 10 s (a writer stuck on a \
             transport wait: the stream open or the payload write): this \
             report holds what was collected before the stop, measured; only \
             the stop's confirmation is missing"
                .to_string(),
        );
        return Err(RunFailure {
            why: "the pipelines did not stop within 10 s (a writer stuck on a \
             transport wait: the stream open or the payload write)"
                .into(),
            partial: Some(Box::new(partial)),
        });
    }
    Ok(outcome)
}

#[allow(clippy::too_many_arguments)]
fn assemble(
    opts: &WeakNetOpts,
    profile: Profile,
    timeline: Vec<TimelineSample>,
    settle: Option<(SenderSnapshot, ReceiverSnapshot)>,
    sender_final: SenderSnapshot,
    receiver_final: ReceiverSnapshot,
    stream_report: StreamReport,
    traces: Vec<FrameTrace>,
    first_present: Option<u64>,
    started_ns: u64,
    stats: LinkStats,
) -> (WeakNetFacts, Vec<StageStat>) {
    // 上屏时刻：确认到的渲染完成时刻，没确认的就按提交时刻（与接收端
    // `presented` 计数同一口径）。
    let mut instants_ms: Vec<f64> = traces
        .iter()
        .map(|trace| (trace.render_done_ns.unwrap_or(trace.submitted_ns)) as f64 / 1e6)
        .collect();
    instants_ms.sort_by(|a, b| a.total_cmp(b));
    let gaps_ms: Vec<f64> = instants_ms
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .collect();
    let (gap_p50_ms, gap_p99_ms, gap_max_ms) = gap_summary(&gaps_ms);
    let freezes = gaps_ms.iter().filter(|gap| **gap > FREEZE_GAP_MS).count() as u64;
    let longest_freeze_ms = gaps_ms
        .iter()
        .filter(|gap| **gap > FREEZE_GAP_MS)
        .fold(0.0_f64, |acc, gap| acc.max(*gap));

    let capture_to_present_ms: Vec<f64> = traces
        .iter()
        .filter_map(|trace| {
            trace
                .render_done_ns
                .map(|render| (render.saturating_sub(trace.capture_ns)) as f64 / 1e6)
        })
        .collect();
    let mut capture_to_present = Samples::new();
    for value in &capture_to_present_ms {
        capture_to_present.push(*value);
    }

    let backlog: Vec<(u64, f32)> = timeline
        .iter()
        .map(|sample| (sample.at_ms, sample.queue_frames))
        .collect();
    let max_backlog_frames = max_backlog_after(&backlog, 0);
    let settled_max_backlog_frames = max_backlog_after(&backlog, SETTLE_MS);

    let steady_samples: Vec<(u64, u64, u64)> = timeline
        .iter()
        .map(|sample| (sample.at_ms, sample.received, sample.presented))
        .collect();
    let steady_after_ms = steady_after_ms(&steady_samples, SETTLE_MS);
    let (settled_received, settled_presented) = match &settle {
        Some((_, recv)) => (
            receiver_final
                .report
                .received
                .saturating_sub(recv.report.received),
            receiver_final.presented.saturating_sub(recv.presented),
        ),
        None => (0, 0),
    };

    let mut stages = Vec::new();
    if let Some(stage) = stage_of("present_gap_ms", "ms", &gaps_ms) {
        stages.push(stage);
    }
    if let Some(stage) = stage_of("capture_to_present_ms", "ms", &capture_to_present_ms) {
        stages.push(stage);
    }
    if let Some(stage) = first_present_ms_stage(first_present, started_ns) {
        stages.push(stage);
    }

    let (final_fps_cap, final_queue_frames, cuts, rebuilds) = if opts.adapt == AdaptMode::V2 {
        let v = sender_final.adapt_view;
        (v.fps_cap, v.queue_frames, v.cuts, v.rebuilds)
    } else {
        (
            sender_final.control.fps_cap,
            sender_final.control.queue_frames,
            sender_final.control.cuts,
            sender_final.control.rebuilds,
        )
    };

    // The profile `run_pipelines` actually built the link from — not a
    // second derivation from the seed.
    let facts = WeakNetFacts {
        kind: "weaknet",
        presented_by: "fake-presenter",
        impaired: opts.impaired.as_label(),
        cc: opts.cc.as_label(),
        adapt: adapt_label(opts.adapt),
        fec: fec_label(opts.fec),
        intra_refresh: opts.intra_refresh,
        seed: opts.seed,
        profile: ProfileFacts {
            loss_percent: profile.loss * 100.0,
            one_way_delay_ms: profile.delay.as_millis() as u64,
            jitter_ms: profile.jitter.as_millis() as u64,
            rate_mbps: profile.rate_bps.map(|bps| bps / 1_000_000),
            buffer_bytes: Some(profile.buffer_bytes as u64),
            correlated_jitter: profile.correlated_jitter,
        },
        stream_report: StreamReportFacts {
            completed_bytes: stream_report.completed_bytes,
            late_holed: stream_report.late_holed,
            late_starved: stream_report.late_starved,
            last_keyframe_seq: stream_report.last_keyframe_seq,
            fec_recovered: stream_report.fec_recovered,
            parity_bytes: stream_report.parity_bytes,
        },
        sender: SenderFacts {
            written_frames: sender_final.written_frames,
            keyframes: sender_final.keyframes,
            keyframe_requests: sender_final.keyframe_requests,
            final_sent_fps: sender_final.stats.sent_fps,
            final_target_kbps: sender_final.stats.target_bitrate_kbps,
            final_fps_cap,
            final_capacity_fps: sender_final.control.capacity_fps,
            final_queue_frames,
            dropped_unsent: sender_final.stats.dropped_unsent,
            uni_open_waits: sender_final.stats.uni_open_waits,
            open_bound_drops: sender_final.open_bound_drops,
            write_bound_drops: sender_final.write_bound_drops,
            stopped_writes: sender_final.stopped_writes,
            cuts,
            probes: sender_final.control.probes,
            rebuilds,
            source_fps: sender_final.source_fps,
            adapt_view: (opts.adapt == AdaptMode::V2).then(|| {
                let v = sender_final.adapt_view;
                AdaptViewFacts {
                    tier: v.tier,
                    bitrate_kbps: v.bitrate_kbps,
                    fps_cap: v.fps_cap,
                    scale: scale_label(v.scale),
                    capacity_kbps: v.capacity_kbps,
                    queue_frames: v.queue_frames,
                    cuts: v.cuts,
                    climbs: v.climbs,
                    rebuilds: v.rebuilds,
                    episodes: v.episodes,
                }
            }),
            held_frames: sender_final.held_frames,
            recovery_episodes: sender_final.recovery_episodes,
            fec_ratio_num: sender_final.fec_ratio_num,
            fec_frames: sender_final.fec_frames,
            fec_parity_bytes: sender_final.fec_parity_bytes,
        },
        receiver: ReceiverFacts {
            received: receiver_final.report.received,
            decoded: receiver_final.report.decoded,
            dropped_stale: receiver_final.report.dropped_stale,
            late: receiver_final.report.late,
            presented: receiver_final.presented,
            keyframe_requests: receiver_final.keyframe_requests,
            awaiting_keyframe: receiver_final.awaiting_keyframe,
            max_backlog_frames,
            settled_max_backlog_frames,
            settled_received,
            settled_presented,
            gap_p50_ms,
            gap_p99_ms,
            gap_max_ms,
            freezes,
            longest_freeze_ms,
            longest_gap_ms: receiver_final.longest_gap_ns as f64 / 1e6,
            capture_to_present_p50_ms: capture_to_present.percentile(50.0),
            capture_to_present_p99_ms: capture_to_present.percentile(99.0),
            first_present_ms: first_present.map(|ns| ns.saturating_sub(started_ns) / 1_000_000),
            steady_after_ms,
            freeze_meter_count: receiver_final.freeze.freeze_count,
            freeze_meter_frozen_ms: receiver_final.freeze.frozen_ms,
            freeze_meter_longest_ms: receiver_final.freeze.longest_freeze_ms,
            fec_frames: receiver_final.fec_frames,
            fec_recovered: receiver_final.fec_recovered,
            parity_bytes: receiver_final.parity_bytes,
            late_holed: receiver_final.late_holed,
            late_starved: receiver_final.late_starved,
        },
        link: LinkFacts {
            sent_packets: stats.sent,
            sent_bytes: stats.sent_bytes,
            delivered_packets: stats.delivered,
            delivered_bytes: stats.delivered_bytes,
            dropped_loss: stats.dropped_loss,
            dropped_buffer: stats.dropped_buffer,
            dropped_blackout: stats.dropped_blackout,
            dropped_inbox: stats.dropped_inbox,
            longest_cap_wait_ms: stats.longest_wait.as_millis() as u64,
            peak_buffer_bytes: stats.peak_buffer_bytes as u64,
        },
        timeline,
    };
    (facts, stages)
}

/// Record-only proposed gates written to report `notes` (never `misses`).
pub fn proposed_gate_notes(opts: &WeakNetOpts) -> Vec<String> {
    let mut notes = Vec::new();
    if opts.impaired == ImpairedProfile::Loss2 && opts.cc == Cc::Delay {
        notes.push(
            "proposed gate (record-only): loss2 + --cc delay: longest_gap_ms <= 700 \
             (unmeasured; 正式测量时定)"
                .to_string(),
        );
    }
    if opts.impaired == ImpairedProfile::Loss2 && matches!(opts.fec, FecMode::Fixed(r) if r.0 >= 2)
    {
        notes.push(
            "proposed gate (record-only): loss2 + --fec >=1/16: longest_gap_ms <= 800 \
             (unmeasured; 正式测量时定)"
                .to_string(),
        );
    }
    if opts.impaired == ImpairedProfile::Cap4 && opts.adapt == AdaptMode::V2 {
        notes.push(
            "proposed gate (record-only): cap4 + --adapt v2: settled_presented >= 90% and \
             settled_backlog <= 12 (unmeasured; 正式测量时定)"
                .to_string(),
        );
    }
    notes
}

/// One percent-free pass over the gate's rules; every threshold lives in
/// the named constants above. Only the previously measured configurations
/// (`cap4 + v1` and `loss2 + off + cubic`) are gated; new mechanism cells
/// are record-only. `presented == 0` stays a miss on every profile.
fn weaknet_misses(
    impaired: ImpairedProfile,
    adapt: AdaptMode,
    cc: Cc,
    presented: u64,
    settled_fraction: Option<f64>,
    settled_backlog: f32,
    longest_gap_ms: f64,
) -> Vec<String> {
    let mut misses = Vec::new();
    if presented == 0 {
        misses.push(
            "the run presented nothing: the gates have nothing to judge \
             (under 2% loss CUBIC can collapse the stream entirely - measured)"
                .to_string(),
        );
    }
    if impaired == ImpairedProfile::Cap4 && adapt == AdaptMode::V1 {
        match settled_fraction {
            Some(fraction) if fraction >= SETTLED_PRESENTED_MIN => {}
            Some(fraction) => misses.push(format!(
                "after the settle window only {:.1}% of the received frames \
                 presented (gate {}%)",
                100.0 * fraction,
                100.0 * SETTLED_PRESENTED_MIN
            )),
            None => misses.push(format!(
                "no frames arrived after the settle window, so the \
                 {}% presented gate has nothing to judge",
                100.0 * SETTLED_PRESENTED_MIN
            )),
        }
        if settled_backlog > SETTLED_BACKLOG_MAX {
            misses.push(format!(
                "the sender's backlog after the settle window reached \
                 {settled_backlog:.0} frames (gate {SETTLED_BACKLOG_MAX:.0})"
            ));
        }
    }
    if impaired == ImpairedProfile::Loss2
        && adapt == AdaptMode::Off
        && cc == Cc::Cubic
        && longest_gap_ms > LOSS2_MAX_GAP_MS
    {
        misses.push(format!(
            "the longest presentation gap reached {longest_gap_ms:.0} ms \
             (gate {LOSS2_MAX_GAP_MS:.0} ms)"
        ));
    }
    misses
}

/// The `--check` of an impaired run, on the report's weak-net section.
pub fn check_weaknet(
    report: &Report,
    impaired: ImpairedProfile,
    adapt: AdaptMode,
    cc: Cc,
) -> Result<(), Vec<String>> {
    let extra = report.extra.as_ref().ok_or_else(|| {
        vec!["the report carries no weak-net section: cannot judge any gate".to_string()]
    })?;
    let presented = extra
        .get("receiver")
        .and_then(|r| r.get("presented"))
        .and_then(serde_json::Value::as_u64);
    let settled_received = extra
        .get("receiver")
        .and_then(|r| r.get("settled_received"))
        .and_then(serde_json::Value::as_u64);
    let settled_presented = extra
        .get("receiver")
        .and_then(|r| r.get("settled_presented"))
        .and_then(serde_json::Value::as_u64);
    let settled_backlog = extra
        .get("receiver")
        .and_then(|r| r.get("settled_max_backlog_frames"))
        .and_then(serde_json::Value::as_f64);
    let longest_gap_ms = extra
        .get("receiver")
        .and_then(|r| r.get("longest_gap_ms"))
        .and_then(serde_json::Value::as_f64);
    let (
        Some(presented),
        Some(settled_received),
        Some(settled_presented),
        Some(settled_backlog),
        Some(longest_gap_ms),
    ) = (
        presented,
        settled_received,
        settled_presented,
        settled_backlog,
        longest_gap_ms,
    )
    else {
        return Err(vec![
            "the weak-net section is missing the gate's numbers \
             (presented / settled_received / settled_presented / \
             settled_max_backlog_frames / longest_gap_ms)"
                .to_string(),
        ]);
    };
    let misses = weaknet_misses(
        impaired,
        adapt,
        cc,
        presented,
        settled_fraction(settled_received, settled_presented),
        settled_backlog as f32,
        longest_gap_ms,
    );
    if misses.is_empty() {
        Ok(())
    } else {
        Err(misses)
    }
}

/// Of the frames received from the settle point to the end, the share that
/// reached the presenter; `None` when none arrived (nothing to judge).
fn settled_fraction(settled_received: u64, settled_presented: u64) -> Option<f64> {
    (settled_received > 0).then_some(settled_presented as f64 / settled_received as f64)
}

/// The worst backlog among the samples at or after `settle_ms`; `0.0`
/// without samples (a run shorter than its own settle window).
fn max_backlog_after(samples: &[(u64, f32)], settle_ms: u64) -> f32 {
    samples
        .iter()
        .filter(|(at_ms, _)| *at_ms >= settle_ms)
        .fold(0.0_f32, |acc, (_, backlog)| acc.max(*backlog))
}

/// The first timeline sample from which every consecutive
/// [`STEADY_WINDOW_MS`] window presented at least [`SETTLED_PRESENTED_MIN`]
/// of what it received; `None` when no such point exists. Each candidate is
/// a sample at or after `settle_ms` whose windows are the consecutive 2 s
/// blocks starting at that sample's OWN arrival (the first window's
/// baseline is the previous sample) and tiling to the run's end - so a
/// candidate inside the transient fails: its own lost frame counts against
/// its first window. A window that received nothing has nothing to judge
/// and counts as satisfied. `samples` are `(at_ms, received, presented)`
/// triples with cumulative counters.
fn steady_after_ms(samples: &[(u64, u64, u64)], settle_ms: u64) -> Option<u64> {
    'candidate: for start in 1..samples.len() {
        if samples[start].0 < settle_ms {
            continue;
        }
        let mut b = start - 1;
        while b + 1 < samples.len() {
            // The window runs from the baseline sample to the last sample
            // still inside STEADY_WINDOW_MS of it (the run's final window
            // may be short).
            let until = samples[b].0 + STEADY_WINDOW_MS;
            let mut j = b;
            while j + 1 < samples.len() && samples[j + 1].0 <= until {
                j += 1;
            }
            let received = samples[j].1.saturating_sub(samples[b].1);
            if received > 0 {
                let presented = samples[j].2.saturating_sub(samples[b].2);
                if (presented as f64) < SETTLED_PRESENTED_MIN * (received as f64) {
                    continue 'candidate;
                }
            }
            // A window that swallowed no sample (two consecutive samples
            // more than STEADY_WINDOW_MS apart — a mid-run stall) must not
            // pin the scan here: advance by one sample.
            b = j.max(b + 1);
        }
        return Some(samples[start].0);
    }
    None
}

/// p50/p99/max of the gaps in ms, through the crate's `Samples` (0.0
/// without samples).
fn gap_summary(gaps_ms: &[f64]) -> (f64, f64, f64) {
    let mut samples = Samples::new();
    for gap in gaps_ms {
        samples.push(*gap);
    }
    (
        samples.percentile(50.0).unwrap_or(0.0),
        samples.percentile(99.0).unwrap_or(0.0),
        samples.max().unwrap_or(0.0),
    )
}

/// The one-sample stage for the first presentation, if there was one.
fn first_present_ms_stage(first_present: Option<u64>, started_ns: u64) -> Option<StageStat> {
    let ns = first_present?;
    let mut samples = Samples::new();
    samples.push((ns.saturating_sub(started_ns)) as f64 / 1e6);
    Some(StageStat::new("first_present_ms", "ms", &samples))
}

/// A named stage from raw ms values, when there are any.
fn stage_of(name: &'static str, unit: &'static str, values_ms: &[f64]) -> Option<StageStat> {
    if values_ms.is_empty() {
        return None;
    }
    let mut samples = Samples::new();
    for value in values_ms {
        samples.push(*value);
    }
    Some(StageStat::new(name, unit, &samples))
}

impl TimelineSample {
    fn of(
        at_ms: u64,
        adapt: AdaptMode,
        sender: &SenderSnapshot,
        receiver: &ReceiverSnapshot,
    ) -> Self {
        let v2 = (adapt == AdaptMode::V2).then_some(sender.adapt_view);
        let (queue_frames, fps_cap, cuts, rebuilds) = match v2 {
            Some(v) => (v.queue_frames, v.fps_cap, v.cuts, v.rebuilds),
            None => (
                sender.control.queue_frames,
                sender.control.fps_cap,
                sender.control.cuts,
                sender.control.rebuilds,
            ),
        };
        Self {
            at_ms,
            sent_fps: sender.stats.sent_fps,
            written_frames: sender.written_frames,
            queue_frames,
            fps_cap,
            target_kbps: sender.stats.target_bitrate_kbps,
            capacity_fps: sender.control.capacity_fps,
            cuts,
            probes: sender.control.probes,
            rebuilds,
            received: receiver.report.received,
            decoded: receiver.report.decoded,
            late: receiver.report.late,
            dropped_stale: receiver.report.dropped_stale,
            presented: receiver.presented,
            freezes: receiver.freeze.freeze_count,
            adapt_tier: v2.map(|v| v.tier),
            adapt_cuts: v2.map(|v| v.cuts),
            adapt_climbs: v2.map(|v| v.climbs),
            adapt_rebuilds: v2.map(|v| v.rebuilds),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AdaptMode, Cc, Detail, FREEZE_GAP_MS, FecMode, ImpairedProfile, LOSS2_MAX_GAP_MS,
        LinkStats, RateMode, ReceiverSnapshot, SETTLE_MS, SETTLED_BACKLOG_MAX,
        SETTLED_PRESENTED_MIN, SenderSnapshot, Source, StreamReport, WeakNetOpts, assemble,
        gap_summary, max_backlog_after, settled_fraction, steady_after_ms, weaknet_misses,
    };

    /// 间隔统计与卡顿判定用合成的时间戳，不碰显卡。
    #[test]
    fn presentation_gap_stats_and_freezes_come_from_the_instants() {
        // Instants in ms: steady 16 ms frames, one 200 ms hole, steady
        // again (whole numbers: the gaps must compare exactly).
        let instants = [0.0, 16.0, 32.0, 48.0, 248.0, 264.0];
        let gaps: Vec<f64> = instants.windows(2).map(|pair| pair[1] - pair[0]).collect();
        assert_eq!(gaps, vec![16.0, 16.0, 16.0, 200.0, 16.0]);
        let (p50, p99, max) = gap_summary(&gaps);
        assert!((p50 - 16.0).abs() < 1e-9, "p50 {p50}");
        assert!(
            (p99 - 192.64).abs() < 1e-9,
            "p99 interpolates between 16.0 and 200.0: {p99}"
        );
        assert_eq!(max, 200.0);
        let freezes = gaps.iter().filter(|gap| **gap > FREEZE_GAP_MS).count();
        assert_eq!(freezes, 1, "only the 200 ms hole is over {FREEZE_GAP_MS}");
        // Exactly the floor is not a freeze; over it is.
        let at_floor = [0.0, 50.0, 100.5];
        let gaps: Vec<f64> = at_floor.windows(2).map(|pair| pair[1] - pair[0]).collect();
        let freezes: Vec<f64> = gaps
            .iter()
            .filter(|gap| **gap > FREEZE_GAP_MS)
            .copied()
            .collect();
        assert_eq!(freezes, vec![50.5]);
    }

    #[test]
    fn the_settled_fraction_is_none_without_frames_and_exact_at_the_edges() {
        assert_eq!(settled_fraction(0, 0), None);
        assert_eq!(settled_fraction(100, 100), Some(1.0));
        assert!((settled_fraction(100, 95).unwrap() - 0.95).abs() < 1e-9);
        assert!((settled_fraction(100, 89).unwrap() - 0.89).abs() < 1e-9);
    }

    #[test]
    fn the_backlog_gate_reads_only_the_settled_samples() {
        let samples = [(0u64, 30.0f32), (4_500, 13.0), (5_000, 3.0), (5_500, 1.0)];
        assert_eq!(max_backlog_after(&samples, 0), 30.0);
        assert_eq!(max_backlog_after(&samples, 4_000), 13.0);
        assert_eq!(max_backlog_after(&samples, 6_000), 0.0);
    }

    #[test]
    fn the_gates_fire_exactly_on_the_measured_configurations() {
        // cap4 + V1: both gates pass.
        assert!(
            weaknet_misses(
                ImpairedProfile::Cap4,
                AdaptMode::V1,
                Cc::Cubic,
                100,
                Some(0.95),
                3.0,
                900.0
            )
            .is_empty()
        );
        // cap4 + V1: fraction alone misses.
        let misses = weaknet_misses(
            ImpairedProfile::Cap4,
            AdaptMode::V1,
            Cc::Cubic,
            100,
            Some(0.89),
            3.0,
            900.0,
        );
        assert_eq!(misses.len(), 1);
        assert!(misses[0].contains("% of the received frames"), "{misses:?}");
        // cap4 + V1: backlog alone misses.
        let misses = weaknet_misses(
            ImpairedProfile::Cap4,
            AdaptMode::V1,
            Cc::Cubic,
            100,
            Some(0.95),
            13.0,
            900.0,
        );
        assert_eq!(misses.len(), 1);
        assert!(misses[0].contains("backlog"), "{misses:?}");
        // cap4 + V1: both miss.
        assert_eq!(
            weaknet_misses(
                ImpairedProfile::Cap4,
                AdaptMode::V1,
                Cc::Cubic,
                100,
                Some(0.5),
                20.0,
                900.0
            )
            .len(),
            2
        );
        // cap4 + V1: no frames after settle.
        assert_eq!(
            weaknet_misses(
                ImpairedProfile::Cap4,
                AdaptMode::V1,
                Cc::Cubic,
                100,
                None,
                0.0,
                0.0
            )
            .len(),
            1
        );
        // cap4 + V2 is record-only even with failing metrics.
        assert!(
            weaknet_misses(
                ImpairedProfile::Cap4,
                AdaptMode::V2,
                Cc::Cubic,
                100,
                Some(0.1),
                99.0,
                999_999.0
            )
            .is_empty()
        );
        // loss2 + Off + Cubic: gap gate fires only above bound.
        assert!(
            weaknet_misses(
                ImpairedProfile::Loss2,
                AdaptMode::Off,
                Cc::Cubic,
                100,
                None,
                0.0,
                LOSS2_MAX_GAP_MS
            )
            .is_empty()
        );
        let misses = weaknet_misses(
            ImpairedProfile::Loss2,
            AdaptMode::Off,
            Cc::Cubic,
            100,
            None,
            0.0,
            LOSS2_MAX_GAP_MS + 0.5,
        );
        assert_eq!(misses.len(), 1);
        assert!(misses[0].contains("presentation gap"), "{misses:?}");
        // loss2 + Off + Delay is record-only.
        assert!(
            weaknet_misses(
                ImpairedProfile::Loss2,
                AdaptMode::Off,
                Cc::Delay,
                100,
                None,
                99.0,
                999_999.0
            )
            .is_empty()
        );
        // Other record-only combinations.
        assert!(
            weaknet_misses(
                ImpairedProfile::M4,
                AdaptMode::Off,
                Cc::Cubic,
                100,
                None,
                99.0,
                999_999.0
            )
            .is_empty()
        );
        assert!(
            weaknet_misses(
                ImpairedProfile::Cap4,
                AdaptMode::Off,
                Cc::Cubic,
                100,
                None,
                99.0,
                999_999.0
            )
            .is_empty()
        );
        assert!(
            weaknet_misses(
                ImpairedProfile::Loss2,
                AdaptMode::V1,
                Cc::Cubic,
                100,
                None,
                99.0,
                999_999.0
            )
            .is_empty()
        );
        // A run that presented nothing is a miss on every profile/config.
        for (profile, adapt, cc) in [
            (ImpairedProfile::Loss2, AdaptMode::Off, Cc::Cubic),
            (ImpairedProfile::Loss2, AdaptMode::Off, Cc::Delay),
            (ImpairedProfile::M4, AdaptMode::V2, Cc::Cubic),
            (ImpairedProfile::Cap4, AdaptMode::V2, Cc::Cubic),
        ] {
            let misses = weaknet_misses(profile, adapt, cc, 0, None, 0.0, 0.0);
            assert_eq!(misses.len(), 1, "{profile:?}/{adapt:?}/{cc:?}: {misses:?}");
            assert!(misses[0].contains("presented nothing"), "{misses:?}");
        }
        assert_eq!(SETTLED_PRESENTED_MIN, 0.9);
        assert_eq!(SETTLED_BACKLOG_MAX, 12.0);
        assert_eq!(LOSS2_MAX_GAP_MS, 1000.0);
        assert_eq!(SETTLE_MS, 10_000);
    }

    /// `steady_after_ms` on synthetic timelines: samples are (at_ms,
    /// received, presented), cumulative, 500 ms apart. Stable from the
    /// first candidate at/after the settle window, stable only after the
    /// transient, and never stable.
    #[test]
    fn steady_after_reads_the_three_shapes() {
        // Physical cumulative counters: one frame arrives per 500 ms step;
        // during the transient nothing presents, in the steady state
        // everything does (the counters never jump).
        fn run(transient_until_ms: u64, steps: u64) -> Vec<(u64, u64, u64)> {
            let mut out = Vec::new();
            let mut received = 0u64;
            let mut presented = 0u64;
            for i in 1..=steps {
                let at = i * 500;
                received += 1;
                if at >= transient_until_ms {
                    presented += 1;
                }
                out.push((at, received, presented));
            }
            out
        }
        // Steady from the first candidate at/after the settle window.
        let samples = run(SETTLE_MS - 500, 40);
        assert_eq!(steady_after_ms(&samples, SETTLE_MS), Some(10_000));

        // The transient runs to ~14 s: the first clean window starts at the
        // switch (candidates inside the transient fail their first window).
        let samples = run(14_000, 60);
        assert_eq!(steady_after_ms(&samples, SETTLE_MS), Some(14_000));

        // Never stable: nothing ever presents.
        let samples = run(u64::MAX, 40);
        assert_eq!(steady_after_ms(&samples, SETTLE_MS), None);
    }

    /// 两份相邻采样隔得比 [`STEADY_WINDOW_MS`] 还远（运行中间一次几秒的
    /// 停顿或睡眠）：装不下任何样本的窗口算满足，但扫描本身必须前进一格，
    /// 否则函数在候选上打转、基准跑完之后卡死。
    #[test]
    fn a_gap_wider_than_the_window_cannot_spin_the_scan() {
        // 500 ms 采样到 10 s，然后一次 4 s 的空档（14 s 才有下一份采样），
        // 之后照常。计数器是物理的：每份采样恰好多收一帧、多呈一帧。
        let mut samples: Vec<(u64, u64, u64)> = Vec::new();
        for i in 1..=25u64 {
            let at = if i <= 20 {
                i * 500
            } else {
                10_000 + (i - 20) * 4_000
            };
            samples.push((at, i, i));
        }
        // The gap sits between the first candidate (10 s) and the next
        // sample: the old scan spun there forever.
        assert_eq!(steady_after_ms(&samples, SETTLE_MS), Some(10_000));
    }

    /// assemble 是纯函数，缺的数序列化成 null，绝不序列化成看起来量到了
    /// 的 0——停不下来的运行写出的部分报告就是这一形状。
    #[test]
    fn assemble_serializes_missing_numbers_as_nulls() {
        let opts = WeakNetOpts {
            seconds: 20,
            width: 1920,
            height: 1080,
            bitrate_kbps: 8000,
            source: Source::Synth,
            detail: Detail::Plain,
            impaired: ImpairedProfile::Cap4,
            cc: Cc::Cubic,
            fps_cap: 0,
            adapt: AdaptMode::V1,
            fec: FecMode::Off,
            intra_refresh: false,
            rc: RateMode::Cbr,
            seed: 7,
            out: std::path::PathBuf::from("unused.json"),
        };
        let (facts, stages) = assemble(
            &opts,
            opts.impaired.profile(opts.seed),
            Vec::new(),
            None,
            SenderSnapshot::default(),
            ReceiverSnapshot::default(),
            StreamReport::default(),
            Vec::new(),
            None,
            0,
            LinkStats::default(),
        );
        assert!(stages.is_empty(), "no instants, no stages");
        let json = serde_json::to_value(&facts).unwrap();
        // Nothing presented: the optionals are null, not zero.
        assert!(
            json["receiver"]["first_present_ms"].is_null(),
            "first_present_ms = {}",
            json["receiver"]["first_present_ms"]
        );
        assert!(json["receiver"]["capture_to_present_p50_ms"].is_null());
        assert!(json["receiver"]["capture_to_present_p99_ms"].is_null());
        assert!(json["receiver"]["steady_after_ms"].is_null());
        // The profile's own numbers are present: cap4 carries a rate and
        // its 100 ms buffer in whole packets (42 x 1200 B).
        assert_eq!(json["profile"]["rate_mbps"], 4);
        assert_eq!(json["profile"]["buffer_bytes"], 50_400);
        // The writer's transport-bound and STOP drop counters sit beside the
        // other sender totals; zero on a default snapshot.
        assert_eq!(json["sender"]["dropped_unsent"], 0);
        assert_eq!(json["sender"]["open_bound_drops"], 0);
        assert_eq!(json["sender"]["write_bound_drops"], 0);
        assert_eq!(json["sender"]["stopped_writes"], 0);
    }

    #[test]
    fn adapt_v2_populates_timeline_and_sender_facts_from_adapt_view() {
        use super::TimelineSample;

        let mut sender = SenderSnapshot::default();
        sender.adapt_view.fps_cap = 30;
        sender.adapt_view.queue_frames = 4.5;
        sender.adapt_view.cuts = 3;
        sender.adapt_view.rebuilds = 2;
        sender.adapt_view.tier = 5;
        let recv = ReceiverSnapshot::default();

        let pre_settle = TimelineSample::of(5_000, AdaptMode::V2, &sender, &recv);
        assert_eq!(pre_settle.fps_cap, 30);
        assert_eq!(pre_settle.queue_frames, 4.5);
        assert_eq!(pre_settle.cuts, 3);
        assert_eq!(pre_settle.rebuilds, 2);

        sender.adapt_view.queue_frames = 2.25;
        let post_settle = TimelineSample::of(SETTLE_MS + 500, AdaptMode::V2, &sender, &recv);

        let opts = WeakNetOpts {
            seconds: 20,
            width: 1920,
            height: 1080,
            bitrate_kbps: 8000,
            source: Source::Synth,
            detail: Detail::Plain,
            impaired: ImpairedProfile::Cap4,
            cc: Cc::Cubic,
            fps_cap: 0,
            adapt: AdaptMode::V2,
            fec: FecMode::Off,
            intra_refresh: false,
            rc: RateMode::Cbr,
            seed: 7,
            out: std::path::PathBuf::from("unused.json"),
        };
        let (facts, _) = assemble(
            &opts,
            opts.impaired.profile(opts.seed),
            vec![pre_settle, post_settle],
            None,
            sender,
            recv,
            StreamReport::default(),
            Vec::new(),
            None,
            0,
            LinkStats::default(),
        );
        let json = serde_json::to_value(&facts).unwrap();
        assert_eq!(json["sender"]["final_fps_cap"], 30);
        assert_eq!(json["sender"]["final_queue_frames"], 2.25);
        assert_eq!(json["sender"]["cuts"], 3);
        assert_eq!(json["sender"]["rebuilds"], 2);
        assert_eq!(json["receiver"]["max_backlog_frames"], 4.5);
        assert_eq!(json["receiver"]["settled_max_backlog_frames"], 2.25);
    }
}
