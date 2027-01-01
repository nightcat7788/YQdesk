//! The controller-side receiver pipeline: accept → read → decode → present.
//!
//! Five execution units cooperate through a single pending frame slot,
//! a trace ring buffer and four watch channels, under one rule: latency
//! never accumulates. A late frame is abandoned; every `KeyframeRequest`
//! comes from the report task (unit 5), which re-asks while the receiver
//! waits for a keyframe; a slow decoder only ever holds one frame.
//!
//! 1. **accept task** (`tokio::spawn`): waits for
//!    [`ControllerSession::next_frame_stream`], stamps the header time,
//!    counts the stream as received, detects sequence gaps (a gap records a
//!    break point via [`Pipeline::break_sync`]), records a break point when
//!    the very first accepted header is not a keyframe (the stream opens
//!    without the keyframe everything after it references), and hands
//!    each stream to its own read task. The stream wait races the stop
//!    flag, so `stop()` lands even while parked on an idle connection.
//! 2. **read task** (`tokio::spawn`, one per frame): the payload read chunk
//!    by chunk under `frame_deadline` — or under `keyframe_deadline` for a
//!    keyframe, which is never abandoned for being big: nothing after it can
//!    decode without it and the next one would be just as large. The stream
//!    is consumed: the `RecvStream` drops as soon as the read ends, which
//!    sends STOP(0) and frees one of the 100 unidirectional stream slots
//!    iroh allows per connection — hoarding streams would block the sender's
//!    `open_uni`. A complete frame goes into the slot (newest wins; the
//!    evicted one counts as `dropped_stale` and records a break point)
//!    carrying `recv_done_ns`, the moment its payload was complete — the
//!    report's `capture_to_recv_ms` and `decode_ms` both start there, so
//!    time the decode thread spends on an earlier frame lands in the decode
//!    stage, not in the sender's. A late frame counts as `late`, records a
//!    break point, and is classed by how much of it had arrived at the
//!    deadline: at least half readable is `late_holed` (a hole blocks the
//!    rest), less is `late_starved` (the data had not come). Every other
//!    error is only logged. Breaks only record — sending the request is
//!    unit 5's job.
//! 3. **decode thread** (`std::thread`): takes the newest complete frame,
//!    skips non-keyframes while `awaiting_keyframe` is set (counted nowhere
//!    in [`ReceiverReport`]), decodes, and presents, appending a
//!    [`FrameTrace`] per presented frame. 30 consecutive decode failures
//!    (or 30 consecutive present failures) stop the pipeline and
//!    [`ReceiverHandle::join`] names the last error — a decoder that fails
//!    forever is not a logging matter. A decoded keyframe newer than the
//!    recorded break point clears `awaiting_keyframe`.
//! 4. **render reclaim** (inside the decode thread's loop): drains
//!    `presenter.take_rendered()`, pairs each `(submitted, done)` with its
//!    trace, computes glass-to-glass from `session.clock()`, and advances
//!    the ring buffer; the first confirmation also arms `first_frame`. A
//!    trace unconfirmed 200 ms after submission enters the ring with
//!    `render_done_ns: None` and is never updated again (the window ended
//!    up covered or minimized).
//! 5. **report task** (`tokio::spawn`): each `report_interval` (advanced
//!    when a recovery key is presented to release the sender's gate) sends
//!    [`ControlMessage::ReceiverReport`] followed by
//!    [`ControlMessage::StreamReport`] — the receiver's cumulative account
//!    (completed bytes, late frames holed and starved, the latest decoded
//!    keyframe) — and refreshes the snapshot (p50 of the most recent traces,
//!    fps of the trailing second). It is also the one place that sends
//!    [`ControlMessage::KeyframeRequest`]: woken when the break point
//!    advances (the break paths bump a `watch` epoch), it asks for the newest
//!    recorded break point unless a newer keyframe has already been
//!    presented and restored sync. Only an independently recovered chain can
//!    ask again after [`NEW_BREAK_FLOOR`]. Unanswered requests back off
//!    from [`KEYFRAME_RETRY`] up to [`KEYFRAME_RETRY_MAX`], even as the
//!    break point advances. It also
//!    watches `session.wait_closed()`: when the connection closes every unit
//!    stops.
//!
//! The pipeline holds the `Arc<ControllerSession>` for as long as its tasks
//! run: dropping the last endpoint handle would close the connection
//! ungracefully, possibly mid-frame.
//!
//! Dropping the [`ReceiverHandle`] stops the pipeline too: `Drop` signals the
//! same stop flag (idempotent with [`ReceiverHandle::stop`]) and only
//! signals — it never blocks or joins. The units' threads are detached;
//! every one of them observes the flag within one poll interval (100 ms) and
//! exits on its own, except while parked inside an in-flight transport call
//! or a blocking encode/decode call — see `join`. Between polls it releases
//! the decoder and presenter objects it owns. This is what makes a panic
//! unwinding through a dropped handle safe.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use tracing::{debug, warn};

use crate::clock::monotonic_ns;
use crate::media::assembly::assembly_task;
use crate::media::fec::FecCodec;
use crate::media::freeze::{FreezeMeter, FreezeReport};
use crate::media::slot::DecoderSlot;
use crate::platform::{CodedFrame, Decoder, Presenter};
use crate::protocol::{Codec, ControlMessage, FLAG_STATIC_REFINE, ReceiverReport, StreamReport};
use crate::stats::Samples;
use crate::transport::controller::{ControllerSession, FrameReadError, FrameStream};

/// Every unit polls its slot or stop flag with this period: idle work stays at
/// a handful of wakeups per second.
const POLL: Duration = Duration::from_millis(100);

/// Consecutive decode/present failures after which the pipeline gives up.
const MAX_CONSECUTIVE_FAILURES: u32 = 30;

/// How long a submitted frame may wait for its render confirmation before it
/// is recorded without one (`render_done_ns: None`) and never updated again.
const RENDER_CONFIRM_TIMEOUT_NS: u64 = 200_000_000;

/// Capacity of the trace ring buffer [`ReceiverHandle::drain_traces`] takes;
/// the oldest trace is overwritten once full.
const TRACE_RING_CAPACITY: usize = 4096;

/// How many of the most recent traces the snapshot's p50 is computed over.
const SNAPSHOT_TRACE_WINDOW: usize = 120;

/// The trailing one-second window the per-second statistics are computed over.
const WINDOW_NS: u64 = 1_000_000_000;

/// 已同步：任何帧都可进解码器（[`Pipeline::awaiting`] 为 false）。
const SYNCED: u64 = u64::MAX - 1;

/// 起步态：还没解码过任何关键帧，任何解码成功的关键帧都能重新同步。
const NO_BREAK: u64 = u64::MAX;

/// 重试：还在等同一个断点的关键帧时，隔这么久再要一次——被等的那个关键帧
/// 本身也可能在途中被挤掉，请求发出后可能石沉大海。
const KEYFRAME_RETRY: Duration = Duration::from_millis(200);

/// After a successful IDR a new hole no longer shares the old retry timer.
/// Still allow at most one request per 100 ms, even on a very lossy link.
const NEW_BREAK_FLOOR: Duration = Duration::from_millis(100);

/// 无回音的关键帧请求的重试间隔上界（200 → 400 → 800 → 封顶 1600 ms）。
/// 链路载不动一条关键帧时每条请求都是一帧全尺寸的浪费，倍增把浪费压住；
/// 关键帧一解码立即回 KEYFRAME_RETRY。
const KEYFRAME_RETRY_MAX: Duration = Duration::from_millis(1600);

/// Five `SenderStats` ticks (100 ms each): if sender stats stop arriving,
/// the idle-screen freeze suppression expires so a dead link still counts.
pub const STATS_STALE_NS: u64 = 500_000_000;

/// Maximum out-of-order completed frames held briefly so small P-frames
/// finishing ahead of a large in-flight keyframe (or a few milliseconds ahead
/// of an adjacent stream) decode in exact reference order.
pub(super) const MAX_REORDER_FRAMES: usize = 32;

/// Upper bound on how long `decode_loop` waits for a missing predecessor
/// P-frame when `frame_deadline` is configured very large in synthetic tests.
const MAX_SYNCED_GAP_PATIENCE: Duration = Duration::from_millis(100);

/// Receiver configuration; see [`ReceiverConfig::default`] for the shipped values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReceiverConfig {
    /// How long one frame's payload may take to arrive; past it the frame is
    /// abandoned (`late`) and a keyframe is requested.
    pub frame_deadline: Duration,
    /// How long a keyframe's payload may take to arrive instead: far longer
    /// than [`ReceiverConfig::frame_deadline`], because a keyframe is never
    /// abandoned for being big — nothing after it can decode without it and
    /// the next one would be just as large. Waiting costs time, bounded by
    /// this; it is the bound on cross-frame blocking.
    pub keyframe_deadline: Duration,
    /// How often the report task sends [`ReceiverReport`] and refreshes the
    /// snapshot.
    pub report_interval: Duration,
    /// Optional codec filter (`None` accepts any codec). When `Some(expected)`
    /// is set, stale in-flight frames from another codec are skipped before
    /// `decoder.decode` without counting toward `MAX_CONSECUTIVE_FAILURES`.
    pub expected_codec: Option<Codec>,
}

impl Default for ReceiverConfig {
    fn default() -> Self {
        Self {
            frame_deadline: Duration::from_millis(60),
            keyframe_deadline: Duration::from_secs(1),
            report_interval: Duration::from_millis(100),
            expected_codec: None,
        }
    }
}

/// One presented frame's timings, in nanoseconds.
///
/// `capture_ns` is taken on the controlled clock, the rest on the controller
/// clock; [`FrameTrace::glass_to_glass_ns`] is the cross-clock end-to-end
/// latency and stays `None` until a clock offset exists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameTrace {
    pub seq: u64,
    pub capture_ns: u64,
    /// When the frame's header was read.
    pub header_ns: u64,
    /// When the frame's payload was complete (stamped by the read task,
    /// before the frame enters the decode slot). The report's
    /// `capture_to_recv_ms` ends and `decode_ms` starts here: what the
    /// decode thread does before it takes this frame counts as decode time.
    pub recv_done_ns: u64,
    pub decode_done_ns: u64,
    /// What `presenter.present` returned.
    pub submitted_ns: u64,
    /// What the matching `presenter.take_rendered` pair carried; `None` when
    /// no confirmation arrived within 200 ms of submission.
    pub render_done_ns: Option<u64>,
    /// `render_done_ns − capture_ns + clock offset`; `None` without an offset
    /// or an unconfirmed render.
    pub glass_to_glass_ns: Option<i64>,
}

/// A point-in-time view of the receiver, refreshed every `report_interval`.
///
/// `Clone` but not `Copy`: [`ReceiverReport`] (Task 2's protocol type) does
/// not implement `Copy`, matching what Task 9 did for `SenderSnapshot`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReceiverSnapshot {
    /// Send to injection receipt, including the return path on the controller clock.
    pub input_ack_rtt_ns: Option<u64>,
    /// Local input to submission of the first capture after sampled injection.
    /// This is not confirmation that the target application handled the input.
    pub input_echo_ns: Option<u64>,
    /// Local submission of the newest distinct capture, independent of render ACKs.
    pub last_submit_ns: Option<u64>,
    /// Last 32 submission intervals, excluding cached frames and known idle gaps.
    pub submit_interval_p95_ns: Option<u64>,
    pub submit_interval_samples: u32,
    pub report: ReceiverReport,
    /// Median glass-to-glass over the most recent [`SNAPSHOT_TRACE_WINDOW`]
    /// traces; `None` until confirmed frames exist.
    pub glass_to_glass_p50_ns: Option<u64>,
    /// Median capture-to-recv over the same window — the payload's arrival
    /// minus the controlled side's capture stamp, converted onto the
    /// controller clock; `None` until a clock offset is estimated.
    pub capture_to_recv_p50_ns: Option<u64>,
    /// Median decode stage (`decode_done_ns − recv_done_ns`) over the same
    /// window.
    pub decode_p50_ns: Option<u64>,
    /// Median render stage (`render_done_ns − submitted_ns`) over the same
    /// window; only frames with a render confirmation count.
    pub render_p50_ns: Option<u64>,
    /// Counts of the actual observations behind each median, excluding
    /// missing confirmations and unavailable cross-clock measurements.
    pub glass_to_glass_samples: u32,
    pub capture_to_recv_samples: u32,
    pub decode_samples: u32,
    pub render_samples: u32,
    /// Newest local submission or render confirmation in this window.
    /// Zero for an empty window. Reporting alone never advances this clock.
    pub latest_trace_ns: u64,
    /// Payload bytes of frames that decoded *and* presented in the last
    /// report period, as bytes per second; 0 on the first report. The
    /// counter sits in the present-success arm: a frame that decoded but was
    /// never presented (the receiver stopped first) does not count.
    pub decoded_bytes_per_sec: u64,
    /// Frames submitted to the presenter in the trailing second.
    pub fps: f32,
    /// True from [`run_receiver`] on: every non-keyframe is skipped (not
    /// decoded, not counted) until a keyframe newer than the last break point
    /// is decoded.
    pub awaiting_keyframe: bool,
    pub last_seq: u64,
    /// Cumulative freeze statistics of the session: a freeze is a gap
    /// between consecutive presentations over max(3 × frame interval,
    /// 50 ms), and the frozen time is the whole gap (M4's quantity). Fed
    /// from the meter's read-and-reset once per report.
    pub freeze: FreezeReport,
    /// The longest interval between consecutive presentations of the whole
    /// session, whether or not it counts as a freeze — the number the
    /// cross-frame blocking bound is checked against.
    pub longest_gap_ns: u64,
    /// Keyframe requests the report task actually sent.
    pub keyframe_requests: u64,
    /// Otherwise eligible requests covered by a newer submitted keyframe.
    pub coalesced_keyframe_requests: u64,
    /// Frames counted as presented: confirmed renders, plus frames whose
    /// confirmation never came (counted at their submission instead).
    pub presented: u64,
    /// FEC-protected frames completed by the shard assembler (plan 3B).
    pub fec_frames: u64,
    /// Frames reconstructed from parity shards (plan 3B).
    pub fec_recovered: u64,
    /// Parity shard bytes received on completed frames (plan 3B).
    pub parity_bytes: u64,
    /// Overdue frames abandoned with at least half their payload/shards present.
    pub late_holed: u64,
    /// Overdue frames abandoned with less than half their payload/shards present.
    pub late_starved: u64,
}

/// [`run_receiver`] was called outside any Tokio runtime.
#[derive(Debug, thiserror::Error)]
#[error("the pipeline must be started inside a Tokio runtime")]
pub struct NoRuntime;

/// A complete frame in the decode slot, carrying the header and the arrival
/// stamps along.
pub(crate) struct CompleteFrame {
    pub(crate) coded: CodedFrame,
    /// When the accept task read the frame's header.
    pub(crate) header_ns: u64,
    /// When the frame's payload was complete.
    pub(crate) recv_done_ns: u64,
}

/// A missing header can be in flight on a different QUIC stream. Bit i
/// denotes a missing sequence `highest - 1 - i`. No payload is buffered here:
/// the decoder already bounds both reorder depth and waiting time.
#[derive(Default)]
struct HeaderWindow {
    highest: Option<u64>,
    missing: u32,
}

impl HeaderWindow {
    fn accept(&mut self, seq: u64, keyframe: bool, awaiting: bool) -> Option<u64> {
        let Some(prev) = self.highest else {
            self.highest = Some(seq);
            return (!keyframe).then(|| seq.saturating_sub(1));
        };
        if seq <= prev {
            if (1..=MAX_REORDER_FRAMES as u64).contains(&(prev - seq)) {
                self.missing &= !(1 << (prev - seq - 1));
            }
            return None;
        }
        self.highest = Some(seq);
        let step = seq - prev;
        // A new keyframe supersedes the reorder buffer. Report a real gap
        // once before that reset. Keep advancing breaks during recovery.
        let oldest = u32::BITS - self.missing.leading_zeros();
        if keyframe || awaiting || step > (MAX_REORDER_FRAMES as u64 - u64::from(oldest)) {
            self.missing = 0;
            if !awaiting && oldest != 0 {
                return Some(prev.saturating_sub(u64::from(oldest) + 1));
            }
            return (step > 1).then_some(prev);
        }
        self.missing =
            self.missing.checked_shl(step as u32).unwrap_or(0) | ((1_u32 << (step - 1)) - 1);
        None
    }
}

/// A paused sender restarts at seq 0 on the same transport. A retransmitted
/// old header can otherwise raise the loss breakpoint above *all* new frames.
/// Both frame and FEC ingress use the same remote timestamp, without comparing
/// clocks on different machines. Bound the wait if the initial IDR is lost.
#[derive(Default)]
struct RestartBoundary {
    waiting_since: Option<Instant>,
    first_capture: Option<u64>,
}

impl RestartBoundary {
    fn accepts(&mut self, header: &crate::protocol::FrameHeader, now: Instant) -> bool {
        if let Some(first) = self.first_capture {
            return header.capture_ns >= first;
        }
        if !(header.seq == 0 && header.is_keyframe())
            && now.duration_since(*self.waiting_since.get_or_insert(now)) < Duration::from_secs(1)
        {
            return false;
        }
        self.first_capture = Some(header.capture_ns);
        true
    }
}

/// State shared by the six execution units.
pub(crate) struct Pipeline {
    pub(super) expected_display_id: Option<u8>,
    restart: Option<Mutex<RestartBoundary>>,
    stop_tx: watch::Sender<bool>,
    /// False once the stop flag fired — via [`Pipeline::signal_stop`], i.e.
    /// `stop()`, a unit giving up, or the accept task stopping the pipeline
    /// after the connection ended. Lets the owner notice "the receiver
    /// stopped itself" without touching the handle.
    running: AtomicBool,
    snapshot_tx: watch::Sender<ReceiverSnapshot>,
    /// Becomes `Some(render_done_ns)` at the first render confirmation and
    /// never changes afterwards.
    first_frame_tx: watch::Sender<Option<u64>>,
    /// A sleeping decoder gets the first arrival directly. While busy it
    /// can have only one pending frame, with the latest arrival winning.
    pub(crate) complete: DecoderSlot<CompleteFrame>,
    pub(crate) received: AtomicU64,
    decoded: AtomicU64,
    /// Out-of-order stale frames dropped before or during decode (folded with
    /// [`DecoderSlot::evicted`] into `ReceiverReport::dropped_stale`).
    dropped_stale: AtomicU64,
    /// 解码成功的帧负载字节累计：接收码率按报告周期之间的差值折算成每秒。
    decoded_bytes: AtomicU64,
    pub(crate) late: AtomicU64,
    /// 计划 3A：完整收齐的帧的载荷字节累计（`StreamReport.completed_bytes`）。
    pub(crate) completed_bytes: AtomicU64,
    /// 截止弃帧的两类（`StreamReport.late_holed` / `late_starved`）：截止时
    /// 已读到至少一半的是洞，不足一半的是饥饿。
    pub(crate) late_holed: AtomicU64,
    pub(crate) late_starved: AtomicU64,
    /// 计划 3B：分片帧完成数、靠校验补全的帧数、已完成帧的校验字节累计。
    pub(crate) fec_frames: AtomicU64,
    pub(crate) fec_recovered: AtomicU64,
    pub(crate) parity_bytes: AtomicU64,
    /// 计划 3A Task 7：发送端报告 `sent_fps == 0.0` 的起点（`monotonic_ns`）；
    /// `None` = 正在发帧或统计已断流。
    sender_silent_since: Mutex<Option<u64>>,
    last_stats_ns: AtomicU64,
    /// Sequence number of the newest accepted frame header.
    pub(crate) last_seq: AtomicU64,
    /// Shared highest accepted sequence across both plain video and FEC shard
    /// streams so `FecMode::Auto` transitions do not trigger spurious sync breaks.
    accepted_seq: Mutex<HeaderWindow>,
    /// Sequence number of the newest frame handed to the presenter.
    last_decoded_seq: AtomicU64,
    /// 解码并呈现成功的关键帧里最新的 seq（`StreamReport.last_keyframe_seq`）。
    last_decoded_keyframe_seq: AtomicU64,
    /// 同步状态，一个原子装下全部三态。只用一个原子是刻意的：轮 2 里
    /// “等待标志”与“断点”是两个原子、两条线程各自读写而没有共同顺序，
    /// 断点会被解码线程在途的清除覆盖掉，请求随之被吞。
    /// - [`SYNCED`]：已同步，任何帧都可进解码器；
    /// - [`NO_BREAK`]：起步态——还没解码过关键帧，任何解码成功的关键帧都能
    ///   重新同步（初值）；
    /// - 其它值：断点——从 point+1 起失步，只有 seq 更大的关键帧能重新同步，
    ///   最新断点胜出。记录的断点一律钳到两个哨兵之下，对端送来的 after_seq
    ///   不会伪装成起步态。
    ///
    /// 写入方只有两个转换，各自在同一次 compare-exchange 里完成：tokio 任务
    /// （accept/read）经 [`Pipeline::break_sync`] 落断点或前移断点，解码线程
    /// 经 [`Pipeline::resync`] 清回 [`SYNCED`]；“在等关键帧”是派生读
    /// [`Pipeline::awaiting`]。
    sync_state: AtomicU64,
    /// 保留通知里的断点，便于报告任务判断它是否已被新提交的关键帧覆盖。
    request_point_tx: watch::Sender<u64>,
    // Coalesce completed recovery keys while control writes are blocked.
    recovery_decoded: tokio::sync::Notify,
    /// (Host capture, local submission) since the last report. A zero capture
    /// counts toward FPS only, including cached refinements with a new stamp.
    submitted_times: Mutex<Vec<(u64, u64)>>,
    /// Freeze meter, fed by the decode thread's render reclaim (confirmed
    /// renders at `render_done_ns`, unconfirmed frames at `submitted_ns`).
    freeze_meter: Mutex<FreezeMeter>,
    /// Cumulative session totals, folded from each report's read-and-reset
    /// of the meter.
    freeze_totals: Mutex<FreezeReport>,
    /// Frames counted as presented (see [`ReceiverSnapshot::presented`]).
    presented: AtomicU64,
    /// Keyframe requests the report task actually sent.
    keyframe_requests: AtomicU64,
    coalesced_keyframe_requests: AtomicU64,
    /// Traces of rendered frames, oldest first, capped at
    /// [`TRACE_RING_CAPACITY`]; drained by `ReceiverHandle::drain_traces`.
    traces: Mutex<VecDeque<FrameTrace>>,
    trace_limit: usize,
    /// Presented frames still waiting for their render confirmation.
    pending: Mutex<Vec<FrameTrace>>,
    /// Read tasks of the in-flight streams; joined by `ReceiverHandle::join`.
    reads: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Why a unit gave up, surfaced by [`ReceiverHandle::join`].
    fatal: Mutex<Option<String>>,
}

impl Pipeline {
    pub(super) fn accepts_generation(&self, header: &crate::protocol::FrameHeader) -> bool {
        self.restart
            .as_ref()
            .is_none_or(|gate| lock_shared(gate).accepts(header, Instant::now()))
    }

    /// Sets the stop flag; every unit observes it within one [`POLL`].
    fn signal_stop(&self) {
        self.running.store(false, Ordering::Relaxed);
        let _ = self.stop_tx.send(true);
    }

    /// A unit gave up (30 straight failures): remember why, then stop
    /// everything. `join` reports the reason.
    fn give_up(&self, why: String) {
        warn!(reason = %why, "receiver pipeline stopping");
        *lock_shared(&self.fatal) = Some(why);
        self.signal_stop();
    }

    /// Shared sequence tracker across plain video (`accept_task`) and FEC
    /// shard streams (`assembly_task`): updates `last_seq` and fires
    /// `break_sync` only on true sequence gaps or a non-keyframe first frame.
    pub(crate) fn record_accepted_seq(&self, seq: u64, is_keyframe: bool) {
        let mut window = lock_shared(&self.accepted_seq);
        let point = window.accept(seq, is_keyframe, self.awaiting());
        self.last_seq
            .store(window.highest.unwrap_or(seq), Ordering::Relaxed);
        drop(window);
        if let Some(point) = point {
            self.break_sync(point);
        }
    }

    /// A slow repair can finish *after* a newer keyframe was presented.
    /// Reject it before it can displace a needed reference in the one-frame
    /// slot. Header arrival alone is not a proof that the frame is obsolete.
    pub(super) fn discard_presented(&self, seq: u64) -> bool {
        let last = self.last_decoded_seq.load(Ordering::Relaxed);
        // Sequence zero is valid, and is also the initial report value.
        if seq <= last && (last != 0 || self.decoded.load(Ordering::Relaxed) != 0) {
            self.dropped_stale.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        false
    }

    /// Marks the stream out of sync from `after_seq + 1` on. Returns whether
    /// the break point advanced in this call (including the first break ever)
    /// — when it did, the request path is woken so the report task asks for a
    /// keyframe; it never sends anything itself.
    pub(crate) fn break_sync(&self, after_seq: u64) -> bool {
        // 断点钳到两个哨兵之下：对端送来的 after_seq 不得伪装成“无断点”，
        // 也不能与已同步态相撞
        // A late read/sweep from the previous GOP must not undo a keyframe
        // already presented. Serialize this check with the keyframe commit.
        let _guard = lock_shared(&self.accepted_seq);
        if self.last_decoded_keyframe_seq.load(Ordering::Relaxed) > after_seq {
            return false;
        }
        let point = after_seq.min(SYNCED - 1);
        let mut current = self.sync_state.load(Ordering::Relaxed);
        loop {
            // 断点取最新：SYNCED/NO_BREAK 都算“没有已记录断点”，直接替换；
            // 已有断点只在更大时前移
            let (next, advanced) = match current {
                SYNCED | NO_BREAK => (point, true),
                old_point if old_point >= point => (old_point, false),
                _ => (point, true),
            };
            match self.sync_state.compare_exchange(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    if advanced {
                        // 唤醒请求路径（report 任务的 select 臂）；接收者全部
                        // 退场也安全
                        self.request_point_tx.send_replace(point);
                    }
                    return advanced;
                }
                // 有并发写入（断点或清除刚落下）：以新值为准重新判断
                Err(actual) => current = actual,
            }
        }
    }

    /// 解码并呈现了一条 seq = keyframe_seq 的关键帧：若它比当前断点新（或尚
    /// 无断点、或已同步），把状态 CAS 回 [`SYNCED`]。与 [`Pipeline::break_sync`]
    /// 在同一个原子上做 compare-exchange，读与清不再分两步：要么清除先落、
    /// 之后记下的断点重新武装请求，要么断点先落、这次清除被拒（断点所在
    /// 位置在关键帧处或其后 ⇒ 不清除）。没有第三种顺序。
    fn resync(&self, keyframe_seq: u64) {
        let _guard = lock_shared(&self.accepted_seq);
        self.last_decoded_keyframe_seq
            .store(keyframe_seq, Ordering::Release);
        let mut current = self.sync_state.load(Ordering::Relaxed);
        loop {
            match current {
                // 已同步，无事可做
                SYNCED => return,
                // 起步态：任何关键帧都重新同步
                NO_BREAK => {}
                // 关键帧比断点新：重新同步
                point if keyframe_seq > point => {}
                // 断点在关键帧处或其后：不得清除（可能在解更旧的关键帧 K 时，
                // 更新的 K+2 已被挤掉——K 完成时不清除）
                _ => {
                    // The key may have answered an earlier request. Revisit
                    // the *current* break without waiting out the old backoff.
                    self.recovery_decoded.notify_one();
                    return;
                }
            }
            match self.sync_state.compare_exchange(
                current,
                SYNCED,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    if current != NO_BREAK {
                        self.recovery_decoded.notify_one();
                    }
                    return;
                }
                // 有断点刚落下：以新值为准重新判断
                Err(actual) => current = actual,
            }
        }
    }

    /// “在等关键帧”：状态不是已同步即为真（起步态与失步态都跳过非关键帧）。
    fn awaiting(&self) -> bool {
        self.sync_state.load(Ordering::Relaxed) != SYNCED
    }
}

/// Locks a mutex, recovering from poisoning the way the decoder slot does.
fn lock_shared<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Glass-to-glass latency on the controller clock: `render_done_ns` is local,
/// `capture_ns` was stamped on the controlled clock and needs the offset.
fn glass_to_glass(
    session: &ControllerSession,
    capture_ns: u64,
    render_done_ns: u64,
) -> Option<i64> {
    let offset = session.clock().offset_ns?;
    i64::try_from(render_done_ns as i128 - capture_ns as i128 + offset as i128).ok()
}

/// Starts the receiver pipeline: five units that turn one unidirectional
/// stream per frame into presented textures, oldest dropped first when anyone
/// falls behind.
///
/// Must be called inside a Tokio runtime. Stop with [`ReceiverHandle::stop`],
/// then wait for [`ReceiverHandle::join`]; when the controlled machine
/// disconnects, the pipeline stops on its own.
pub fn run_receiver<D: Decoder + 'static, P: Presenter + 'static>(
    session: Arc<ControllerSession>,
    decoder: D,
    presenter: P,
    cfg: ReceiverConfig,
) -> Result<ReceiverHandle, NoRuntime> {
    start_receiver(session, decoder, presenter, cfg, TRACE_RING_CAPACITY)
}

/// Starts the same pipeline for interactive playback. Retain exactly the HUD
/// sample window. Use [`run_receiver`] for long diagnostic trace collection.
pub fn run_playback_receiver<D: Decoder + 'static, P: Presenter + 'static>(
    session: Arc<ControllerSession>,
    decoder: D,
    presenter: P,
    cfg: ReceiverConfig,
) -> Result<ReceiverHandle, NoRuntime> {
    start_receiver(session, decoder, presenter, cfg, SNAPSHOT_TRACE_WINDOW)
}

fn start_receiver<D: Decoder + 'static, P: Presenter + 'static>(
    session: Arc<ControllerSession>,
    decoder: D,
    presenter: P,
    cfg: ReceiverConfig,
    trace_limit: usize,
) -> Result<ReceiverHandle, NoRuntime> {
    if tokio::runtime::Handle::try_current().is_err() {
        return Err(NoRuntime);
    }
    let (stop_tx, stop_rx) = watch::channel(false);
    let running = AtomicBool::new(true);
    let (snapshot_tx, snapshot_rx) = watch::channel(ReceiverSnapshot::default());
    let (first_frame_tx, first_frame_rx) = watch::channel(None);
    let (request_point_tx, request_point_rx) = watch::channel(NO_BREAK);
    let pipeline = Arc::new(Pipeline {
        expected_display_id: decoder.expected_display_id(),
        restart: session.take_video_restart().then(Mutex::default),
        stop_tx,
        running,
        snapshot_tx,
        first_frame_tx,
        complete: DecoderSlot::new(),
        received: AtomicU64::new(0),
        decoded: AtomicU64::new(0),
        dropped_stale: AtomicU64::new(0),
        decoded_bytes: AtomicU64::new(0),
        late: AtomicU64::new(0),
        completed_bytes: AtomicU64::new(0),
        late_holed: AtomicU64::new(0),
        late_starved: AtomicU64::new(0),
        fec_frames: AtomicU64::new(0),
        fec_recovered: AtomicU64::new(0),
        parity_bytes: AtomicU64::new(0),
        sender_silent_since: Mutex::new(None),
        last_stats_ns: AtomicU64::new(0),
        last_seq: AtomicU64::new(0),
        accepted_seq: Mutex::new(HeaderWindow::default()),
        last_decoded_seq: AtomicU64::new(0),
        last_decoded_keyframe_seq: AtomicU64::new(0),
        // 起步就在等关键帧（NO_BREAK 态）：解码器要过几百毫秒才建好，起步
        // 积压里的 P 帧没有它引用的帧，解出来也只是垃圾
        sync_state: AtomicU64::new(NO_BREAK),
        request_point_tx,
        recovery_decoded: tokio::sync::Notify::new(),
        submitted_times: Mutex::new(Vec::new()),
        freeze_meter: Mutex::new(FreezeMeter::new(Duration::from_nanos(1_000_000_000 / 60))),
        freeze_totals: Mutex::new(FreezeReport::default()),
        presented: AtomicU64::new(0),
        keyframe_requests: AtomicU64::new(0),
        coalesced_keyframe_requests: AtomicU64::new(0),
        traces: Mutex::new(VecDeque::new()),
        trace_limit,
        pending: Mutex::new(Vec::new()),
        reads: Mutex::new(Vec::new()),
        fatal: Mutex::new(None),
    });

    // Unit 1: accept task; it spawns the per-frame read tasks (unit 2).
    let accept = tokio::spawn(accept_task(
        Arc::clone(&session),
        Arc::clone(&pipeline),
        stop_rx.clone(),
        cfg,
    ));

    // Unit 3 (with unit 4 inside its loop): decode thread.
    let decode_thread = {
        let pipeline = Arc::clone(&pipeline);
        let stop_rx = stop_rx.clone();
        let session = Arc::clone(&session);
        let frame_deadline = cfg.frame_deadline;
        let expected_codec = cfg.expected_codec;
        std::thread::Builder::new()
            .name("yq-recv-decode".into())
            .spawn(move || {
                decode_loop(
                    decoder,
                    presenter,
                    session,
                    pipeline,
                    stop_rx,
                    frame_deadline,
                    expected_codec,
                )
            })
    };
    let decode_thread = match decode_thread {
        Ok(handle) => Some(handle),
        Err(err) => {
            pipeline.give_up(format!("spawning the decode thread failed: {err}"));
            None
        }
    };

    // Unit 6: FEC shard assembly task (plan 3B).
    let assembly = tokio::spawn(assembly_task(
        Arc::clone(&session),
        Arc::clone(&pipeline),
        Arc::new(FecCodec::new()),
        stop_rx.clone(),
        cfg.frame_deadline,
        cfg.keyframe_deadline,
        cfg.expected_codec,
    ));

    // Unit 5: report task; it is also the one unit that sends KeyframeRequests.
    let report = tokio::spawn(report_task(
        Arc::clone(&session),
        Arc::clone(&pipeline),
        stop_rx.clone(),
        request_point_rx,
        cfg,
    ));

    Ok(ReceiverHandle {
        snapshot: snapshot_rx,
        first_frame: first_frame_rx,
        pipeline,
        units: Some(Units {
            accept,
            assembly,
            report,
            decode: decode_thread,
        }),
    })
}

/// The join handles of every unit (read tasks live in [`Pipeline::reads`]).
struct Units {
    accept: tokio::task::JoinHandle<()>,
    assembly: tokio::task::JoinHandle<()>,
    report: tokio::task::JoinHandle<()>,
    decode: Option<std::thread::JoinHandle<()>>,
}

/// Controls one running receiver pipeline.
pub struct ReceiverHandle {
    /// The latest [`ReceiverSnapshot`]; `borrow()` for the current numbers.
    pub snapshot: watch::Receiver<ReceiverSnapshot>,
    /// `Some(render_done_ns)` once the first frame was confirmed rendered;
    /// never changes afterwards.
    pub first_frame: watch::Receiver<Option<u64>>,
    pipeline: Arc<Pipeline>,
    /// `None` once [`ReceiverHandle::join`] has taken the handles; `Drop`
    /// then only re-signals the stop flag, which is idempotent. Wrapped in an
    /// `Option` because a `Drop` impl forbids moving fields out of `self`
    /// (E0509), and `join` must await every unit.
    units: Option<Units>,
}

impl Drop for ReceiverHandle {
    fn drop(&mut self) {
        // 只发信号：丢弃句柄（包括 panic 展开、被取消的 future）必须让全部
        // 单元停工，但 drop 绝不能阻塞——线程是分离的，各自看到标志后退出。
        self.pipeline.signal_stop();
    }
}

impl ReceiverHandle {
    /// Takes and clears the trace ring buffer (at most
    /// [`TRACE_RING_CAPACITY`] entries, oldest overwritten when full).
    pub fn drain_traces(&self) -> Vec<FrameTrace> {
        std::mem::take(&mut *lock_shared(&self.pipeline.traces))
            .into_iter()
            .collect()
    }

    /// Asks every unit to stop. Returns at once; [`ReceiverHandle::join`]
    /// waits for them to finish.
    pub fn stop(&self) {
        self.pipeline.signal_stop();
    }

    /// Whether the pipeline is still running: false once the stop flag fired
    /// — via [`ReceiverHandle::stop`], a unit giving up (30 consecutive
    /// decode/present failures), or the accept task stopping the pipeline
    /// after the connection ended. Lets the owner notice "the receiver
    /// stopped itself" and run its teardown without consuming the handle.
    pub fn running(&self) -> bool {
        self.pipeline.running.load(Ordering::Relaxed)
    }

    /// Waits for all units to end.
    ///
    /// `Err` names the reason a unit gave up (30 consecutive decode or
    /// present failures), a task that panicked, or why joining the decode
    /// thread failed. Call [`ReceiverHandle::stop`] first — or let the
    /// connection close — otherwise this waits until one of those happens.
    /// `stop` works on an open idle connection too: the accept task races
    /// its stream wait against the stop flag and returns as soon as the
    /// flag is set.
    ///
    /// A stop signal arriving while `join` is already waiting — the
    /// connection closing, or a unit giving up — is harmless: every unit
    /// observes it and the wait ends once they are done. Nothing is joined
    /// twice: the unit handles are taken out of `self` exactly once.
    /// Returning early (a unit already failed) drops the rest of the handle,
    /// whose `Drop` signals stop for the remaining units.
    pub async fn join(self) -> Result<(), String> {
        // `Drop` 禁止把字段从 self 里 move 出来（E0509）：单元句柄装在
        // Option 里用 take 拿走，Pipeline 一律通过 self 里的字段借用，其余
        // 字段随函数结束正常析构（Drop 再发一次停止信号，幂等无害）。
        let mut this = self;
        let Some(units) = this.units.take() else {
            // join 按签名只会被调用一次，实际到不了这里；真到了也按停好处理
            return Ok(());
        };
        if let Err(err) = units.accept.await {
            return Err(format!("accept task: {err}"));
        }
        if let Err(err) = units.assembly.await {
            return Err(format!("assembly task: {err}"));
        }
        if let Err(err) = units.report.await {
            return Err(format!("report task: {err}"));
        }
        // The accept task is done, so no new read tasks can appear.
        let reads = std::mem::take(&mut *lock_shared(&this.pipeline.reads));
        for handle in reads {
            if let Err(err) = handle.await {
                return Err(format!("frame read task: {err}"));
            }
        }
        // Joining the OS thread blocks; keep that off the async workers.
        let thread_failures = tokio::task::spawn_blocking(move || {
            let mut errs = Vec::new();
            if let Some(handle) = units.decode
                && handle.join().is_err()
            {
                errs.push("decode thread panicked".to_string());
            }
            errs
        })
        .await;
        if let Some(why) = lock_shared(&this.pipeline.fatal).take() {
            return Err(why);
        }
        match thread_failures {
            Ok(errs) if errs.is_empty() => Ok(()),
            Ok(mut errs) => Err(errs.remove(0)),
            Err(err) => Err(format!("joining threads: {err}")),
        }
    }
}

/// Unit 1: accepts one stream per frame, tracks the sequence numbers, and
/// hands each stream to a fresh read task. The stream wait races the stop
/// flag: `stop()` ends the task even while it is parked on an idle
/// connection.
async fn accept_task(
    session: Arc<ControllerSession>,
    pipeline: Arc<Pipeline>,
    mut stop_rx: watch::Receiver<bool>,
    cfg: ReceiverConfig,
) {
    loop {
        // 先读当前值再等变更：watch 的 changed() 只对之后的变化苏醒，
        // 首次停靠之前就已发出的 stop 不能漏掉
        if *stop_rx.borrow() {
            return;
        }
        let stream = tokio::select! {
            stream = session.next_frame_stream() => stream,
            // Any change is stop (the flag only goes false → true); a dropped
            // sender means the handle is gone — stop either way. Dropping the
            // parked `next_frame_stream()` drops the `RecvStream` it may hold,
            // which sends STOP(0) and frees the peer's uni-stream slot.
            _ = stop_rx.changed() => return,
        };
        match stream {
            Ok(Some(mut stream)) => {
                if let Err(reason) = stream.header.validate_video_bounds() {
                    warn!(
                        seq = stream.header.seq,
                        width = stream.header.width,
                        height = stream.header.height,
                        payload_len = stream.header.payload_len,
                        reason,
                        "stopping video stream with out-of-bounds frame header"
                    );
                    let _ = stream.recv.stop(0u32.into());
                    continue;
                }
                if pipeline
                    .expected_display_id
                    .is_some_and(|id| stream.header.display_id != id)
                {
                    let _ = stream.recv.stop(0u32.into());
                    continue;
                }
                if !codec_matches(cfg.expected_codec, stream.header.codec) {
                    debug!(
                        seq = stream.header.seq,
                        got = stream.header.codec,
                        expected = ?cfg.expected_codec,
                        "stopping stale video stream with mismatched codec at ingress"
                    );
                    let _ = stream.recv.stop(0u32.into());
                    continue;
                }
                if !pipeline.accepts_generation(&stream.header) {
                    let _ = stream.recv.stop(0u32.into());
                    continue;
                }
                let header_ns = monotonic_ns();
                pipeline.received.fetch_add(1, Ordering::Relaxed);
                pipeline.record_accepted_seq(stream.header.seq, stream.header.is_keyframe());
                let read = tokio::spawn(read_task(
                    Arc::clone(&pipeline),
                    stream,
                    header_ns,
                    cfg.frame_deadline,
                    cfg.keyframe_deadline,
                ));
                let mut reads = lock_shared(&pipeline.reads);
                reads.retain(|handle| !handle.is_finished());
                reads.push(read);
            }
            // 连接结束了：不会再有帧到来；这里直接止损，报告任务也会看到
            // 同一个事实。
            Ok(None) => {
                debug!("the video connection is finished; stopping the receiver");
                pipeline.signal_stop();
                return;
            }
            // 头部读不出或解不开：连接已断，或对端违反了协议——不值得继续
            Err(err) => {
                warn!(error = %err, "reading a frame header failed; stopping the receiver");
                pipeline.signal_stop();
                return;
            }
        }
    }
}

/// Returns whether an incoming frame's wire `codec` matches `expected_codec`
/// (`true` when no filter is configured).
pub(crate) fn codec_matches(expected_codec: Option<Codec>, header_codec: u8) -> bool {
    expected_codec.is_none_or(|expected| Codec::from_u8(header_codec) == Some(expected))
}

/// Unit 2: reads one frame's payload under its deadline, then drops the
/// stream right away to free its concurrency slot.
async fn read_task(
    pipeline: Arc<Pipeline>,
    mut stream: FrameStream,
    header_ns: u64,
    frame_deadline: Duration,
    keyframe_deadline: Duration,
) {
    // 关键帧不因大而作废：它之后的帧没有它都解不了，再要一条也一样大。
    // 等它的代价只是时间，有自己的上界
    let budget = if stream.header.is_keyframe() {
        keyframe_deadline
    } else {
        frame_deadline
    };
    let deadline = Instant::now() + budget;
    let result = stream.read_payload_counting(deadline).await;
    let header = stream.header;
    drop(stream.recv);
    let payload_len = header.payload_len;
    match result {
        Ok(data) => {
            let recv_done_ns = monotonic_ns();
            pipeline
                .completed_bytes
                .fetch_add(u64::from(payload_len), Ordering::Relaxed);
            if pipeline.discard_presented(header.seq) {
                return;
            }
            // 槽满时挤掉旧帧：DecoderSlot 的挤掉计数就是 dropped_stale。被挤掉
            // 的帧没进过解码器，它之后的 P 帧链就断了：按失步记断点（断点
            // 前进会唤醒请求路径）；请求本身由 report 任务统一发（R35b）
            if let Some(evicted) = pipeline.complete.put(CompleteFrame {
                coded: CodedFrame { header, data },
                header_ns,
                recv_done_ns,
            }) {
                pipeline.break_sync(evicted.coded.header.seq);
            }
        }
        Err((FrameReadError::Late, read_bytes)) => {
            pipeline.late.fetch_add(1, Ordering::Relaxed);
            // 截止时已读到的字节数说出弃帧的形状：至少一半可读是洞（丢包挡住
            // 了后面的），不足一半是饥饿（数据还没到）——发送端的两种控制器
            // 据此分头行动
            if read_bytes * 2 >= payload_len as usize {
                pipeline.late_holed.fetch_add(1, Ordering::Relaxed);
            } else {
                pipeline.late_starved.fetch_add(1, Ordering::Relaxed);
            }
            let after_seq = header.seq.saturating_sub(1);
            debug!(
                seq = header.seq,
                after_seq, read_bytes, "a frame arrived late"
            );
            // 迟到即失步：只记断点，请求由 report 任务统一发（R35b）
            pipeline.break_sync(after_seq);
        }
        Err((err, _)) => {
            warn!(error = %err, seq = header.seq, "reading a frame payload failed");
        }
    }
}

/// The budget belongs to the missing predecessor, not the current head of
/// the reorder map. Later completions can move that head backwards.
#[derive(Default)]
struct GapWait {
    started: Option<Instant>,
    checked_pending: bool,
}

enum GapAction<T> {
    Wait(Duration),
    Recheck(T),
    Expired,
}

impl GapWait {
    fn check<T>(
        &mut self,
        arrived_at: Instant,
        now: Instant,
        patience: Duration,
        slot: &DecoderSlot<T>,
    ) -> GapAction<T> {
        let started = *self.started.get_or_insert(arrived_at);
        let remaining = patience.saturating_sub(now.saturating_duration_since(started));
        if !remaining.is_zero() {
            return GapAction::Wait(POLL.min(remaining).max(Duration::from_millis(1)));
        }
        // While a waiter was being scheduled, the missing frame might have
        // landed behind its reserved completion. Check once without waiting.
        if !self.checked_pending {
            self.checked_pending = true;
            if let Some(frame) = slot.try_take() {
                return GapAction::Recheck(frame);
            }
        }
        GapAction::Expired
    }
}

/// Unit 3: decodes the newest complete frame and presents it; unit 4's render
/// reclaim runs at the top of every loop iteration, idle ones included.
fn decode_loop<D: Decoder, P: Presenter>(
    mut decoder: D,
    mut presenter: P,
    session: Arc<ControllerSession>,
    pipeline: Arc<Pipeline>,
    stop_rx: watch::Receiver<bool>,
    frame_deadline: Duration,
    expected_codec: Option<Codec>,
) {
    enum FrontAction {
        Decode,
        Drop { count_stale: bool },
        Wait(Duration),
    }

    // Wait slightly past `frame_deadline` so `read_task`/`assembly_task`
    // classifies late frames (`late_holed` vs `late_starved`) or finishes
    // in-budget QUIC/FEC recovery before `decode_loop` declares a gap break.
    let gap_patience = frame_deadline
        .saturating_add(Duration::from_millis(15))
        .min(MAX_SYNCED_GAP_PATIENCE);

    let mut consecutive_decode: u32 = 0;
    let mut consecutive_present: u32 = 0;
    let mut last_decoded: Option<u64> = None;
    let mut reorder: BTreeMap<u64, (CompleteFrame, Instant)> = BTreeMap::new();
    let mut gap = GapWait::default();
    let mut next_wait = POLL;

    let enqueue = |frame: CompleteFrame,
                   last_decoded: Option<u64>,
                   reorder: &mut BTreeMap<u64, (CompleteFrame, Instant)>| {
        if let Some(expected) = expected_codec
            && Codec::from_u8(frame.coded.header.codec) != Some(expected)
        {
            debug!(
                seq = frame.coded.header.seq,
                got = frame.coded.header.codec,
                ?expected,
                "skipping stale frame with mismatched codec"
            );
            return;
        }
        let seq = frame.coded.header.seq;
        let is_keyframe = frame.coded.header.is_keyframe();
        let sync_now = pipeline.sync_state.load(Ordering::Relaxed);
        if is_keyframe {
            if last_decoded.is_some_and(|last| seq <= last) {
                pipeline.dropped_stale.fetch_add(1, Ordering::Relaxed);
            } else {
                reorder.retain(|&k, _| k >= seq);
                reorder.insert(seq, (frame, Instant::now()));
            }
        } else if last_decoded.is_some_and(|last| seq <= last) {
            pipeline.dropped_stale.fetch_add(1, Ordering::Relaxed);
        } else if sync_now != SYNCED && sync_now != NO_BREAK && seq <= sync_now.saturating_add(1) {
            // Pre-break P-frame: skip without counting (protocol awaiting rule).
        } else {
            reorder.insert(seq, (frame, Instant::now()));
            while reorder.len() > MAX_REORDER_FRAMES {
                if let Some((ev_seq, (ev_frame, _))) = reorder.pop_first()
                    && !ev_frame.coded.header.is_keyframe()
                    && sync_now == SYNCED
                {
                    pipeline.break_sync(last_decoded.unwrap_or(ev_seq.saturating_sub(1)));
                }
            }
        }
    };

    loop {
        if *stop_rx.borrow() {
            return;
        }
        reclaim_rendered(&session, &mut presenter, &pipeline);

        let incoming = if next_wait.is_zero() {
            pipeline.complete.try_take()
        } else {
            pipeline.complete.take(next_wait)
        };
        if let Some(frame) = incoming {
            enqueue(frame, last_decoded, &mut reorder);
        }

        next_wait = POLL;
        loop {
            if *stop_rx.borrow() {
                return;
            }
            let Some((&seq, (front, arrived_at))) = reorder.first_key_value() else {
                break;
            };
            let is_keyframe = front.coded.header.is_keyframe();
            let sync_now = pipeline.sync_state.load(Ordering::Relaxed);
            let now = Instant::now();
            let elapsed = now.saturating_duration_since(*arrived_at);

            let action = if last_decoded.is_some_and(|last| seq <= last) {
                FrontAction::Drop { count_stale: true }
            } else if is_keyframe {
                FrontAction::Decode
            } else if sync_now == SYNCED {
                if last_decoded == Some(seq.saturating_sub(1)) {
                    FrontAction::Decode
                } else {
                    match gap.check(*arrived_at, now, gap_patience, &pipeline.complete) {
                        GapAction::Wait(wait) => FrontAction::Wait(wait),
                        GapAction::Recheck(frame) => {
                            enqueue(frame, last_decoded, &mut reorder);
                            continue;
                        }
                        GapAction::Expired => {
                            if let Some(last) = last_decoded {
                                pipeline.break_sync(last);
                            }
                            FrontAction::Drop { count_stale: false }
                        }
                    }
                }
            } else if sync_now == NO_BREAK {
                let hold = Duration::from_secs(1);
                if elapsed >= hold {
                    FrontAction::Drop { count_stale: false }
                } else {
                    FrontAction::Wait(POLL.min(hold.saturating_sub(elapsed)))
                }
            } else {
                let hold = Duration::from_millis(250);
                if seq <= sync_now.saturating_add(1) || elapsed >= hold {
                    FrontAction::Drop { count_stale: false }
                } else {
                    FrontAction::Wait(POLL.min(hold.saturating_sub(elapsed)))
                }
            };

            match action {
                FrontAction::Drop { count_stale } => {
                    reorder.pop_first();
                    if count_stale {
                        pipeline.dropped_stale.fetch_add(1, Ordering::Relaxed);
                    }
                    continue;
                }
                FrontAction::Wait(wait) => {
                    next_wait = wait;
                    break;
                }
                FrontAction::Decode => {}
            }

            let Some((_, (frame, _))) = reorder.pop_first() else {
                break;
            };
            reclaim_rendered(&session, &mut presenter, &pipeline);
            match decoder.decode(&frame.coded) {
                Ok(texture) => {
                    consecutive_decode = 0;
                    last_decoded = Some(seq);
                    gap = GapWait::default();
                    let decode_done_ns = monotonic_ns();
                    // 解码器还在缓冲（例如关键帧前的 P 帧），没有纹理可呈现
                    let Some(texture) = texture else {
                        continue;
                    };
                    match presenter.present(&texture) {
                        Ok(submitted_ns) => {
                            consecutive_present = 0;
                            pipeline.decoded.fetch_add(1, Ordering::Relaxed);
                            pipeline.decoded_bytes.fetch_add(
                                frame.coded.header.payload_len as u64,
                                Ordering::Relaxed,
                            );
                            pipeline
                                .last_decoded_seq
                                .store(frame.coded.header.seq, Ordering::Relaxed);
                            lock_shared(&pipeline.pending).push(FrameTrace {
                                seq: frame.coded.header.seq,
                                capture_ns: frame.coded.header.capture_ns,
                                header_ns: frame.header_ns,
                                recv_done_ns: frame.recv_done_ns,
                                decode_done_ns,
                                submitted_ns,
                                render_done_ns: None,
                                glass_to_glass_ns: None,
                            });
                            let header = &frame.coded.header;
                            let capture_ns = if header.flags & FLAG_STATIC_REFINE == 0 {
                                header.capture_ns
                            } else {
                                0
                            };
                            lock_shared(&pipeline.submitted_times).push((capture_ns, submitted_ns));
                            // 解码成功的关键帧让管线重新同步：resync 与 break_sync
                            // 在同一个原子上做 compare-exchange——比断点旧的关键帧
                            //（K 对 K+2 的断点）清不掉，刚落下的断点也不会被在途
                            // 的清除吞掉。解码成功的序号同时记下：StreamReport 报
                            // 它，请求的退避见它回头
                            if frame.coded.header.is_keyframe() {
                                pipeline.resync(frame.coded.header.seq);
                            }
                        }
                        Err(err) => {
                            consecutive_present += 1;
                            warn!(
                                error = %err,
                                consecutive = consecutive_present,
                                seq = frame.coded.header.seq,
                                "present failed"
                            );
                            // 第 30 连败的那次错误就是最后一条错误，直接进 give_up
                            if consecutive_present >= MAX_CONSECUTIVE_FAILURES {
                                pipeline.give_up(format!(
                                    "presenter gave up after {MAX_CONSECUTIVE_FAILURES} consecutive failures; last error: {err}"
                                ));
                                return;
                            }
                        }
                    }
                }
                Err(err) => {
                    consecutive_decode += 1;
                    // Even a delta may be the last update after a click. There
                    // may be no next frame to reveal the broken reference chain.
                    pipeline.break_sync(frame.coded.header.seq);
                    warn!(
                        error = %err,
                        consecutive = consecutive_decode,
                        seq = frame.coded.header.seq,
                        "decode failed"
                    );
                    if consecutive_decode >= MAX_CONSECUTIVE_FAILURES {
                        pipeline.give_up(format!(
                            "decoder gave up after {MAX_CONSECUTIVE_FAILURES} consecutive failures; last error: {err}"
                        ));
                        return;
                    }
                }
            }
            if let Some(f) = pipeline.complete.try_take() {
                enqueue(f, last_decoded, &mut reorder);
            }
        }
    }
}

/// Unit 4: pairs render confirmations with their traces, records them in the
/// ring buffer, and expires the ones no confirmation reached in time.
fn reclaim_rendered<P: Presenter>(
    session: &ControllerSession,
    presenter: &mut P,
    pipeline: &Pipeline,
) {
    while let Some((submitted_ns, render_done_ns)) = presenter.take_rendered() {
        let trace = {
            let mut pending = lock_shared(&pipeline.pending);
            pending
                .iter()
                .position(|trace| trace.submitted_ns == submitted_ns)
                .map(|pos| pending.remove(pos))
        };
        // 没有记录与之配对：那条记录早已按超时入缓冲、按约定不再更新
        if let Some(mut trace) = trace {
            trace.render_done_ns = Some(render_done_ns);
            trace.glass_to_glass_ns = glass_to_glass(session, trace.capture_ns, render_done_ns);
            feed_freeze(pipeline, render_done_ns);
            record_rendered(pipeline, trace);
        }
    }
    let now_ns = monotonic_ns();
    let mut expired = Vec::new();
    {
        let mut pending = lock_shared(&pipeline.pending);
        pending.retain(|trace| {
            if now_ns.saturating_sub(trace.submitted_ns) > RENDER_CONFIRM_TIMEOUT_NS {
                expired.push(*trace);
                return false;
            }
            true
        });
    }
    for trace in expired {
        debug!(
            seq = trace.seq,
            "no render confirmation; recording the trace without one"
        );
        // A frame without a confirmation within 200 ms counts as presented
        // at its submitted_ns: nothing more precise will ever arrive for
        // it, and the picture did change at the submission.
        feed_freeze(pipeline, trace.submitted_ns);
        record_rendered(pipeline, trace);
    }
}

/// Feeds the freeze meter for one presented frame; the first presentation
/// arms the meter, so it is live from the first presentation until the
/// pipeline stops. Also counts the frame as presented and advances the
/// session-wide longest-gap tracking (inside the meter).
fn feed_freeze(pipeline: &Pipeline, presented_ns: u64) {
    pipeline.presented.fetch_add(1, Ordering::Relaxed);
    let silent = {
        let guard = lock_shared(&pipeline.sender_silent_since);
        let last = pipeline.last_stats_ns.load(Ordering::Relaxed);
        guard.is_some() && monotonic_ns().saturating_sub(last) <= STATS_STALE_NS
    };
    let mut meter = lock_shared(&pipeline.freeze_meter);
    if silent {
        // Drop the open baseline: the sender explicitly reported sent_fps == 0
        // and stats are still fresh, so this gap is an idle screen, not a freeze.
        meter.set_live(false);
    }
    meter.set_live(true);
    meter.feed(presented_ns);
}

/// Appends a trace to the ring buffer (oldest overwritten when full) and
/// arms `first_frame` on the very first render confirmation.
fn record_rendered(pipeline: &Pipeline, trace: FrameTrace) {
    {
        let mut traces = lock_shared(&pipeline.traces);
        if traces.len() >= pipeline.trace_limit {
            traces.pop_front();
        }
        traces.push_back(trace);
    }
    if let Some(render_done_ns) = trace.render_done_ns {
        pipeline.first_frame_tx.send_if_modified(|current| {
            if current.is_none() {
                *current = Some(render_done_ns);
                true
            } else {
                false
            }
        });
    }
}

/// Keep timing values, sample counts and freshness on the same trace window.
fn trace_snapshot(traces: &VecDeque<FrameTrace>, offset_ns: Option<i64>) -> ReceiverSnapshot {
    let mut g2g = Samples::new();
    let mut capture_to_recv = Samples::new();
    let mut decode = Samples::new();
    let mut render = Samples::new();
    let mut latest_trace_ns = 0;
    for trace in traces.iter().rev().take(SNAPSHOT_TRACE_WINDOW) {
        // A timed-out submission can enter the ring after a newer confirmed frame.
        latest_trace_ns = latest_trace_ns.max(trace.submitted_ns);
        if let Some(glass) = trace.glass_to_glass_ns {
            g2g.push(glass.max(0) as f64);
        }
        if let Some(offset) = offset_ns {
            // Use signed wide arithmetic across clocks, clamping negative jitter to zero.
            let stage =
                i128::from(trace.recv_done_ns) - i128::from(trace.capture_ns) + i128::from(offset);
            capture_to_recv.push(stage.max(0) as f64);
        }
        decode.push(trace.decode_done_ns.saturating_sub(trace.recv_done_ns) as f64);
        if let Some(render_done_ns) = trace.render_done_ns {
            latest_trace_ns = latest_trace_ns.max(render_done_ns);
            render.push(render_done_ns.saturating_sub(trace.submitted_ns) as f64);
        }
    }
    let p50 = |samples: &Samples| samples.percentile(50.0).map(|p| p as u64);
    ReceiverSnapshot {
        glass_to_glass_p50_ns: p50(&g2g),
        capture_to_recv_p50_ns: p50(&capture_to_recv),
        decode_p50_ns: p50(&decode),
        render_p50_ns: p50(&render),
        glass_to_glass_samples: g2g.len() as u32,
        capture_to_recv_samples: capture_to_recv.len() as u32,
        decode_samples: decode.len() as u32,
        render_samples: render.len() as u32,
        latest_trace_ns,
        ..ReceiverSnapshot::default()
    }
}

/// Owned by one receiver's report task. Switching screens, pausing or
/// reconnecting starts a new receiver, including a fresh interval baseline.
#[derive(Default)]
struct Submissions {
    fps_times: VecDeque<u64>,
    captures: VecDeque<(u64, u64)>,
    idle_until_ns: u64,
    intervals: VecDeque<u64>,
    p95_ns: Option<u64>,
}

impl Submissions {
    fn update(&mut self, batch: &[(u64, u64)], now: u64, snapshot: &mut ReceiverSnapshot) {
        let mut changed = false;
        for &(capture, submitted) in batch {
            self.fps_times.push_back(submitted);
            if capture == 0 || submitted == 0 {
                continue;
            }
            if let Some(&(prev_capture, prev_submit)) = self.captures.back() {
                if capture <= prev_capture || submitted <= prev_submit {
                    continue;
                }
                if prev_submit >= self.idle_until_ns {
                    if self.intervals.len() == 32 {
                        self.intervals.pop_front();
                    }
                    self.intervals.push_back(submitted - prev_submit);
                    changed = true;
                }
            }
            self.captures.push_back((capture, submitted));
        }
        while self
            .fps_times
            .front()
            .is_some_and(|&t| now.saturating_sub(t) > WINDOW_NS)
        {
            self.fps_times.pop_front();
        }
        // Keep the latest real submission even after the echo window expires.
        while self.captures.len() > 1
            && now.saturating_sub(self.captures[0].1) > InputEcho::MATCH_NS
        {
            self.captures.pop_front();
        }
        if changed {
            let mut samples = Samples::new();
            for &ns in &self.intervals {
                samples.push(ns as f64);
            }
            self.p95_ns = samples.percentile(95.0).map(|p| p as u64);
        }
        snapshot.fps = self.fps_times.len() as f32;
        snapshot.last_submit_ns = self.captures.back().map(|&(_, t)| t);
        snapshot.submit_interval_samples = self.intervals.len() as u32;
        snapshot.submit_interval_p95_ns = self.p95_ns;
    }
}

#[derive(Default)]
struct InputEcho {
    last_sent: u64,
    received_ns: Option<u64>,
    pending_applied_ns: Option<u64>,
    submitted_ns: Option<u64>,
}

impl InputEcho {
    // Receipts may trail video. Match clocks on each end separately and never
    // let late receipts from a prior receiver or an idle interval create samples.
    const MATCH_NS: u64 = 2 * WINDOW_NS;

    fn receipt(&mut self, sent: u64, applied: u64, now: u64) {
        if sent > self.last_sent && sent <= now && now - sent <= Self::MATCH_NS && applied != 0 {
            // Publish only one operation. A fresh receipt invalidates the previous frame.
            self.last_sent = sent;
            self.received_ns = Some(now);
            self.pending_applied_ns = Some(applied);
            self.submitted_ns = None;
        }
    }

    fn sample(&mut self, frames: &VecDeque<(u64, u64)>, now: u64) -> (Option<u64>, Option<u64>) {
        let Some(received) = self.received_ns else {
            return (None, None);
        };
        let sent = self.last_sent;
        if let Some(applied) = self.pending_applied_ns {
            // Both clocks increase independently in the distinct capture window.
            let first = frames
                .partition_point(|&(capture, submitted)| capture < applied || submitted < sent);
            if let Some(&(_, submitted)) = frames.get(first)
                && submitted - sent <= Self::MATCH_NS
                && now.saturating_sub(submitted) <= Self::MATCH_NS
            {
                self.submitted_ns = Some(submitted);
            }
            if self.submitted_ns.is_some() || now.saturating_sub(sent) >= Self::MATCH_NS {
                self.pending_applied_ns = None;
            }
        }
        if now.saturating_sub(self.submitted_ns.unwrap_or(received)) >= 5 * WINDOW_NS {
            return (None, None);
        }
        (Some(received - sent), self.submitted_ns.map(|t| t - sent))
    }
}

/// Unit 5: reports, refreshes the snapshot, sends every `KeyframeRequest`,
/// and stops everything when the connection closes.
async fn report_task(
    session: Arc<ControllerSession>,
    pipeline: Arc<Pipeline>,
    mut stop_rx: watch::Receiver<bool>,
    mut request_rx: watch::Receiver<u64>,
    cfg: ReceiverConfig,
) {
    let mut ticker = tokio::time::interval(cfg.report_interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_reported_key = 0;
    let mut closed = false;
    let mut stopping = false;
    // 请求步骤的退避状态：距上一条请求的时刻（从没请求过 = “很久以前”）、当前
    // 的退避间隔、上一条请求发出时最新解码成功的关键帧序号
    let mut last_request_ns: Option<Instant> = None;
    let mut retry_interval = KEYFRAME_RETRY;
    let mut deferred: Option<Instant> = None;
    let mut last_request: Option<KeyRequest> = None;
    // 接收码率的上一轮读数：decoded_bytes 与那一轮的时刻。第一轮没有上一轮，
    // 码率是 0；之后每轮按两轮的差值与经过的时间折算成每秒。
    let mut last_decoded: Option<(u64, Instant)> = None;
    let mut zero_decode_ticks: u64 = 0;
    let mut fresh_sent_fps = None;
    let mut batch = Vec::new();
    let mut submissions = Submissions::default();
    let mut echo = InputEcho {
        last_sent: monotonic_ns(),
        ..Default::default()
    };
    let mut control_rx = session.subscribe_control();
    let mut control_open = true;
    while !closed && !stopping {
        tokio::select! {
            // A report tick can miss the backoff deadline by almost one
            // complete reporting period. Wake only for a deferred request,
            // re-read the live break point and never send an extra report.
            _ = async {
                if let Some(at) = deferred {
                    tokio::time::sleep_until(at.into()).await;
                }
            }, if deferred.is_some() => {
                deferred = request_keyframes(
                    &session,
                    &pipeline,
                    None,
                    &mut last_request_ns,
                    &mut retry_interval,
                    &mut last_request,
                ).await;
                continue;
            }
            _ = pipeline.recovery_decoded.notified() => {
                // Request backoff and ACK progress are independent. Another
                // request may already have replaced the one this key answered.
                // Recheck the live break even if a tick raced the notification.
                let key = pipeline.last_decoded_keyframe_seq.load(Ordering::Acquire);
                deferred = request_keyframes(
                    &session,
                    &pipeline,
                    None,
                    &mut last_request_ns,
                    &mut retry_interval,
                    &mut last_request,
                ).await;
                if key <= last_reported_key {
                    continue;
                }
                ticker.reset();
            }
            _ = ticker.tick() => {
                // 统计断流即作废静止判据，避免死链被误判成静态画面。
                let last_stats = pipeline.last_stats_ns.load(Ordering::Relaxed);
                if last_stats != 0 && monotonic_ns().saturating_sub(last_stats) > STATS_STALE_NS {
                    *lock_shared(&pipeline.sender_silent_since) = None;
                    fresh_sent_fps = None;
                }
                // 每次报告前也重新检查，避免遗漏断点变化。
                deferred = request_keyframes(
                    &session,
                    &pipeline,
                    None,
                    &mut last_request_ns,
                    &mut retry_interval,
                    &mut last_request,
                )
                .await;
            }
            msg = control_rx.recv(), if control_open => {
                match msg {
                    Ok(ControlMessage::InputApplied { sent_ns, applied_ns })
                        if session.permission() == crate::protocol::permission::CONTROL => {
                        echo.receipt(sent_ns, applied_ns, monotonic_ns());
                    }
                    Ok(ControlMessage::SenderStats(stats)) => {
                        if pipeline.decoded.load(Ordering::Relaxed) == 0 && zero_decode_ticks % 10 == 1
                        {
                            debug!(
                                sent_fps = stats.sent_fps,
                                encode_us_p50 = stats.encode_us_p50,
                                dropped_unsent = stats.dropped_unsent,
                                target_kbps = stats.target_bitrate_kbps,
                                "等待首帧期间收到对端 SenderStats"
                            );
                        }
                        let now_ns = monotonic_ns();
                        pipeline.last_stats_ns.store(now_ns, Ordering::Relaxed);
                        fresh_sent_fps = Some(stats.sent_fps);
                        let mut silent = lock_shared(&pipeline.sender_silent_since);
                        if stats.sent_fps == 0.0 {
                            submissions.idle_until_ns = now_ns;
                            if silent.is_none() {
                                *silent = Some(now_ns);
                            }
                        } else {
                            *silent = None;
                        }
                    }
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        control_open = false;
                    }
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
            _ = request_rx.changed() => {
                // 断点前进的即时唤醒：只跑请求步骤，不构建报告
                let point = *request_rx.borrow_and_update();
                deferred = request_keyframes(
                    &session,
                    &pipeline,
                    Some(point),
                    &mut last_request_ns,
                    &mut retry_interval,
                    &mut last_request,
                )
                .await;
                continue;
            }
        }

        // Pin the key before sampling the decoded sequence and before
        // either control write can yield. A key presented mid-write will
        // advance the next pair, never acknowledge beyond this report.
        last_reported_key = pipeline.last_decoded_keyframe_seq.load(Ordering::Acquire);
        let report = ReceiverReport {
            received: pipeline.received.load(Ordering::Relaxed),
            decoded: pipeline.decoded.load(Ordering::Relaxed),
            dropped_stale: pipeline
                .complete
                .evicted()
                .saturating_add(pipeline.dropped_stale.load(Ordering::Relaxed)),
            late: pipeline.late.load(Ordering::Relaxed),
            last_decoded_seq: pipeline.last_decoded_seq.load(Ordering::Relaxed),
        };
        if report.decoded == 0 {
            zero_decode_ticks = zero_decode_ticks.saturating_add(1);
            if zero_decode_ticks == 1 || zero_decode_ticks.is_multiple_of(10) {
                debug!(
                    received = report.received,
                    decoded = report.decoded,
                    dropped_stale = report.dropped_stale,
                    last_seq = pipeline.last_seq.load(Ordering::Relaxed),
                    awaiting_kf = pipeline.awaiting(),
                    kf_requests = pipeline.keyframe_requests.load(Ordering::Relaxed),
                    "等待首帧解码诊断"
                );
            }
        }
        let offset = session.clock().offset_ns;
        let mut timings = trace_snapshot(&lock_shared(&pipeline.traces), offset);
        // Release the presenter's lock before matching receipts or computing percentiles.
        std::mem::swap(&mut *lock_shared(&pipeline.submitted_times), &mut batch);
        let now_ns = monotonic_ns();
        submissions.update(&batch, now_ns, &mut timings);
        batch.clear();
        (timings.input_ack_rtt_ns, timings.input_echo_ns) =
            echo.sample(&submissions.captures, now_ns);
        // 接收码率：本轮与上一轮 decoded_bytes 读数的差，按两轮之间经过的
        // 时间折算成每秒；第一轮没有上一轮，是 0。
        let now_bytes = pipeline.decoded_bytes.load(Ordering::Relaxed);
        let decoded_bytes_per_sec = match last_decoded {
            Some((prev_bytes, prev_at)) => {
                let elapsed = prev_at.elapsed().as_secs_f64();
                if elapsed > 0.0 {
                    (now_bytes.saturating_sub(prev_bytes) as f64 / elapsed) as u64
                } else {
                    0
                }
            }
            None => 0,
        };
        last_decoded = Some((now_bytes, Instant::now()));
        if let Err(err) = session
            .send_control(ControlMessage::ReceiverReport(report.clone()))
            .await
        {
            debug!(error = %err, "sending ReceiverReport failed");
        }
        // 流级账目与报告同拍：先报告后账目，旧对端把账目按不认识的消息跳过。
        // 全部是会话累计值，丢一份只损失时间分辨率，不损失正确性
        let stream_report = StreamReport {
            completed_bytes: pipeline.completed_bytes.load(Ordering::Relaxed),
            late_holed: pipeline.late_holed.load(Ordering::Relaxed),
            late_starved: pipeline.late_starved.load(Ordering::Relaxed),
            last_keyframe_seq: last_reported_key,
            fec_recovered: pipeline.fec_recovered.load(Ordering::Relaxed),
            parity_bytes: pipeline.parity_bytes.load(Ordering::Relaxed),
        };
        if let Err(err) = session
            .send_control(ControlMessage::StreamReport(stream_report))
            .await
        {
            debug!(error = %err, "sending StreamReport failed");
        }
        // Public FPS can fall to one on a lone recovery frame. The meter
        // keeps its last reference rate until normal spacing resumes.
        let (longest_gap_ns, interval_report) = {
            let mut meter = lock_shared(&pipeline.freeze_meter);
            let interval_report = meter.take_at_rate(timings.fps, fresh_sent_fps);
            (meter.longest_gap_ns(), interval_report)
        };
        {
            let mut totals = lock_shared(&pipeline.freeze_totals);
            totals.freeze_count += interval_report.freeze_count;
            totals.frozen_ms += interval_report.frozen_ms;
            totals.longest_freeze_ms = totals
                .longest_freeze_ms
                .max(interval_report.longest_freeze_ms);
        }
        pipeline.snapshot_tx.send_replace(ReceiverSnapshot {
            report,
            decoded_bytes_per_sec,
            awaiting_keyframe: pipeline.awaiting(),
            last_seq: pipeline.last_seq.load(Ordering::Relaxed),
            freeze: *lock_shared(&pipeline.freeze_totals),
            longest_gap_ns,
            keyframe_requests: pipeline.keyframe_requests.load(Ordering::Relaxed),
            coalesced_keyframe_requests: pipeline
                .coalesced_keyframe_requests
                .load(Ordering::Relaxed),
            presented: pipeline.presented.load(Ordering::Relaxed),
            fec_frames: pipeline.fec_frames.load(Ordering::Relaxed),
            fec_recovered: pipeline.fec_recovered.load(Ordering::Relaxed),
            parity_bytes: pipeline.parity_bytes.load(Ordering::Relaxed),
            late_holed: pipeline.late_holed.load(Ordering::Relaxed),
            late_starved: pipeline.late_starved.load(Ordering::Relaxed),
            ..timings
        });
    }
}

/// 新断点的首次通知不依赖 report 与解码线程的调度顺序。周期重试只看实时状态。
fn request_point(state: u64, notified: Option<u64>) -> Option<u64> {
    match state {
        SYNCED => notified,
        NO_BREAK => None,
        point => Some(point),
    }
}

// The existing retry floor is unchanged. Only an unresolved gap can
// schedule a wakeup. A notification for a recovered gap is one-shot.
fn deferred_retry(state: u64, last: Instant, interval: Duration, now: Instant) -> Option<Instant> {
    let at = last + interval;
    (request_point(state, None).is_some() && now < at).then_some(at)
}

#[derive(Clone, Copy)]
struct KeyRequest {
    decoded: u64,
    after: u64,
}

impl KeyRequest {
    /// A later key is an answer only if it covered the requested break.
    /// A key still in flight when another delta expires may be too old.
    fn answered_by(self, key: u64) -> bool {
        key > self.decoded && key > self.after
    }
}

fn request_spacing(
    previous: Option<KeyRequest>,
    key: u64,
    state: u64,
    retry: Duration,
) -> Duration {
    if state < SYNCED && state >= key && previous.is_some_and(|r| r.answered_by(key)) {
        NEW_BREAK_FLOOR
    } else {
        retry
    }
}

/// Only this task sends requests. Keep retry backoff separate from the
/// first request after a successful recovery followed by a new break.
async fn request_keyframes(
    session: &ControllerSession,
    pipeline: &Pipeline,
    notified: Option<u64>,
    last_request_ns: &mut Option<Instant>,
    retry_interval: &mut Duration,
    previous: &mut Option<KeyRequest>,
) -> Option<Instant> {
    // Take a coherent pair under the same lock as break_sync and resync.
    // A key only enters this pair after present() succeeds on this receiver.
    let (state, decoded_keyframe) = {
        let _guard = lock_shared(&pipeline.accepted_seq);
        (
            pipeline.sync_state.load(Ordering::Relaxed),
            pipeline.last_decoded_keyframe_seq.load(Ordering::Relaxed),
        )
    };
    // 上一条请求之后又解码成功过一条关键帧（或此刻已同步）：上一场等待结束
    // 了，退避从头开始。按解码出来的序号判断而不只看 SYNCED——解码与紧随其
    // 后的新断点落在同一拍里时，SYNCED 那一瞬没人看见，回头路也不能丢
    if state == SYNCED || previous.is_none_or(|r| r.answered_by(decoded_keyframe)) {
        *retry_interval = KEYFRAME_RETRY;
    }
    let wanted = request_point(state, notified)?;
    let now = Instant::now();
    let spacing = request_spacing(*previous, decoded_keyframe, state, *retry_interval);
    if let Some(last) = *last_request_ns
        && now.saturating_duration_since(last) < spacing
    {
        return deferred_retry(state, last, spacing, now);
    }
    // Count only requests that the normal retry floor would have allowed.
    // A stale notification must not delay a subsequent, independent break.
    if state == SYNCED && decoded_keyframe > wanted {
        pipeline
            .coalesced_keyframe_requests
            .fetch_add(1, Ordering::Relaxed);
        return None;
    }
    *last_request_ns = Some(now);
    if let Err(err) = session
        .send_control(ControlMessage::KeyframeRequest { after_seq: wanted })
        .await
    {
        debug!(error = %err, after_seq = wanted, "sending KeyframeRequest failed");
    } else {
        // Counted where the request actually left: a failed send (the
        // session closing) never reached the peer and must not count.
        pipeline.keyframe_requests.fetch_add(1, Ordering::Relaxed);
        // 按请求次数翻倍，不区分断点新旧：断点连续前进的慢链路上，只有按次
        // 翻倍能把间隔真正抬起来
        *previous = Some(KeyRequest {
            decoded: decoded_keyframe,
            after: wanted,
        });
        if state != SYNCED {
            *retry_interval = (*retry_interval * 2).min(KEYFRAME_RETRY_MAX);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        FLAG_KEYFRAME, FrameHeader, MAX_VIDEO_FRAME_BYTES, MAX_VIDEO_FRAME_DIM,
        VIDEO_PAYLOAD_STREAM_INIT_CAP,
    };

    #[test]
    fn input_echo_matches_late_receipts_without_comparing_different_clocks() {
        let mut echo = InputEcho {
            last_sent: 50,
            ..Default::default()
        };
        echo.receipt(49, 1, 100);
        echo.receipt(501, 1, 100);
        echo.receipt(90, 0, 100);
        assert_eq!(echo.sample(&VecDeque::new(), 100), (None, None));
        echo.receipt(100, 90_000, 300);
        echo.receipt(100, 89_999, 301);
        let mut frames = VecDeque::from([(89_999, 160)]);
        assert_eq!(echo.sample(&frames, 305), (Some(200), None));
        frames.extend([(90_001, 180), (90_002, 200)]);
        assert_eq!(echo.sample(&frames, 320), (Some(200), Some(80)));
        assert_eq!(echo.sample(&frames, 180 + 5 * WINDOW_NS), (None, None));
        echo.receipt(6 * WINDOW_NS, 100_000, 6 * WINDOW_NS);
        frames.push_back((100_010, 9 * WINDOW_NS));
        assert_eq!(echo.sample(&frames, 9 * WINDOW_NS), (Some(0), None));
        // The age indicator retains the last frame after the match window closes.
        echo.receipt(9 * WINDOW_NS, 100_010, 9 * WINDOW_NS);
        assert_eq!(echo.sample(&frames, 12 * WINDOW_NS), (Some(0), None));
        assert_eq!(echo.sample(&frames, 14 * WINDOW_NS), (None, None));
    }

    #[test]
    fn input_echo_never_pairs_a_new_receipt_with_an_older_frame() {
        let mut echo = InputEcho::default();
        let mut frames = VecDeque::from([(500, 160)]);
        echo.receipt(100, 500, 140);
        assert_eq!(echo.sample(&frames, 160), (Some(40), Some(60)));
        echo.receipt(105, 501, 170);
        echo.receipt(110, 502, 180);
        echo.receipt(109, 501, 181);
        frames.push_back((501, 200));
        assert_eq!(echo.sample(&frames, 205), (Some(70), None));
        frames.push_back((502, 220));
        assert_eq!(echo.sample(&frames, 230), (Some(70), Some(110)));
    }

    #[test]
    fn submission_window_skips_repeats_and_silence_but_retains_the_last_real_stamp() {
        let mut window = Submissions::default();
        let mut snap = ReceiverSnapshot::default();
        window.update(&[(10, 100), (10, 105), (0, 110), (9, 115)], 120, &mut snap);
        assert_eq!(snap.fps, 4.0);
        assert_eq!(snap.last_submit_ns, Some(100));
        assert_eq!(snap.submit_interval_samples, 0);
        assert_eq!(snap.submit_interval_p95_ns, None);
        window.update(&[(11, 120)], 120, &mut snap);
        assert_eq!(snap.submit_interval_p95_ns, Some(20));
        let later = 10 * WINDOW_NS;
        window.idle_until_ns = later;
        window.update(&[], later, &mut snap);
        assert_eq!(snap.fps, 0.0);
        assert_eq!(snap.last_submit_ns, Some(120));
        window.update(&[(12, later + 1)], later + 1, &mut snap);
        assert_eq!(snap.submit_interval_samples, 1);
        assert_eq!(snap.submit_interval_p95_ns, Some(20));
        assert_eq!(snap.last_submit_ns, Some(later + 1));
        Submissions::default().update(&[], later + 2, &mut snap);
        assert_eq!(snap, ReceiverSnapshot::default());
    }

    #[test]
    fn submission_p95_uses_only_the_latest_32_adjacent_intervals() {
        let mut window = Submissions::default();
        let mut snap = ReceiverSnapshot::default();
        let mut t = 1;
        window.update(&[(1, t)], t, &mut snap);
        for i in 1..=35 {
            t += if i <= 3 { 100_000 } else { (i - 3) * 100 };
            window.update(&[(i + 1, t)], t, &mut snap);
        }
        assert_eq!(snap.submit_interval_samples, 32);
        assert_eq!(snap.submit_interval_p95_ns, Some(3045));
    }

    #[test]
    fn trace_snapshot_keeps_missing_times_absent_and_idle_samples_stable() {
        let mut traces = VecDeque::new();
        assert_eq!(trace_snapshot(&traces, None), ReceiverSnapshot::default());
        traces.push_back(FrameTrace {
            capture_ns: 110,
            recv_done_ns: 100,
            decode_done_ns: 100,
            submitted_ns: 120,
            ..FrameTrace::default()
        });
        let first = trace_snapshot(&traces, None);
        assert_eq!(first.decode_p50_ns, Some(0));
        assert_eq!(first.decode_samples, 1);
        assert_eq!(first.capture_to_recv_p50_ns, None);
        assert_eq!(first.capture_to_recv_samples, 0);
        assert_eq!(first.render_p50_ns, None);
        assert_eq!(first.render_samples, 0);
        assert_eq!(first.glass_to_glass_p50_ns, None);
        assert_eq!(first.glass_to_glass_samples, 0);
        assert_eq!(first.latest_trace_ns, 120);
        assert_eq!(trace_snapshot(&traces, None), first);

        // A clock estimate can arrive without a new video event.
        let synced = trace_snapshot(&traces, Some(17));
        assert_eq!(synced.capture_to_recv_p50_ns, Some(7));
        assert_eq!(synced.capture_to_recv_samples, 1);
        assert_eq!(synced.latest_trace_ns, first.latest_trace_ns);
        traces.push_back(FrameTrace {
            submitted_ns: 130,
            ..traces[0]
        });
        assert_eq!(trace_snapshot(&traces, Some(17)).latest_trace_ns, 130);
    }

    #[test]
    fn trace_snapshot_counts_only_eligible_samples_in_the_recent_window() {
        // An old confirmed outlier must not contribute to any statistic.
        let mut traces = VecDeque::from([FrameTrace {
            render_done_ns: Some(u64::MAX),
            glass_to_glass_ns: Some(i64::MAX),
            ..FrameTrace::default()
        }]);
        for n in 0..120 {
            traces.push_back(FrameTrace {
                capture_ns: 5,
                recv_done_ns: 10,
                decode_done_ns: 40_000_010,
                submitted_ns: 40_000_020 + n,
                render_done_ns: (n < 2).then_some(40_000_220 + n),
                glass_to_glass_ns: (n == 1).then_some(40_000_216),
                ..FrameTrace::default()
            });
        }
        let sample = trace_snapshot(&traces, Some(0));
        assert_eq!(sample.capture_to_recv_samples, 120);
        assert_eq!(sample.capture_to_recv_p50_ns, Some(5));
        assert_eq!(sample.decode_samples, 120);
        assert_eq!(sample.decode_p50_ns, Some(40_000_000));
        assert_eq!(sample.render_samples, 2);
        assert_eq!(sample.render_p50_ns, Some(200));
        assert_eq!(sample.glass_to_glass_samples, 1);
        assert_eq!(sample.glass_to_glass_p50_ns, Some(40_000_216));
        assert_eq!(sample.latest_trace_ns, 40_000_221);
    }

    #[test]
    fn reverse_completions_do_not_restart_the_same_gap_budget() {
        let mut gap = GapWait::default();
        let slot = DecoderSlot::<u64>::new();
        let start = Instant::now();
        let patience = Duration::from_millis(75);
        // After decoding 10, receive 14, 13, 12 in reverse order. We are
        // still waiting for 11 throughout, despite three distinct heads.
        for ms in [0, 30, 60] {
            let elapsed = Duration::from_millis(ms);
            let now = start + elapsed;
            assert!(matches!(
                gap.check(now, now, patience, &slot),
                GapAction::Wait(wait) if wait == patience - elapsed
            ));
        }
        let deadline = start + patience;
        assert!(matches!(
            gap.check(start + Duration::from_millis(60), deadline, patience, &slot),
            GapAction::Expired
        ));
    }

    #[test]
    fn expired_gap_checks_the_pending_slot_once_without_extending_the_deadline() {
        let mut gap = GapWait::default();
        let slot = DecoderSlot::new();
        let start = Instant::now();
        let patience = Duration::from_millis(75);
        let deadline = start + patience;
        assert_eq!(slot.put(11), None);
        assert!(matches!(
            gap.check(start, deadline, patience, &slot),
            GapAction::Recheck(11)
        ));
        // An unrelated or stale frame must not allow a busy producer to
        // keep the receiver in the retry path indefinitely.
        assert_eq!(slot.put(15), None);
        assert!(matches!(
            gap.check(deadline, deadline, patience, &slot),
            GapAction::Expired
        ));
        assert_eq!(slot.try_take(), Some(15));
    }

    #[test]
    fn header_gaps_within_the_reorder_window_can_heal_before_decode() {
        let mut window = HeaderWindow::default();
        for (seq, keyframe) in [
            (0, true),
            (4, false),
            (2, false),
            (3, false),
            (1, false),
            (5, true),
        ] {
            assert_eq!(window.accept(seq, keyframe, false), None);
        }
        assert_eq!(window.accept(7, false, false), None);
        assert_eq!(window.accept(8, true, false), Some(5));
        assert_eq!(window.accept(10, false, true), Some(8));
        assert_eq!(window.accept(u64::MAX, false, false), Some(10));
        assert_eq!(window.accept(0, false, false), None);
    }

    #[test]
    fn a_new_hole_after_a_recovered_chain_has_its_own_request_floor() {
        let prior = Some(KeyRequest {
            decoded: 3,
            after: 8,
        });
        let retry = KEYFRAME_RETRY * 4;
        // Newer than 3 does not imply the previous request was answered.
        for key in [3, 5, 8] {
            assert_eq!(request_spacing(prior, key, 10, retry), retry);
        }
        for state in [8, NO_BREAK, SYNCED] {
            assert_eq!(request_spacing(prior, 9, state, retry), retry);
        }
        let spacing = request_spacing(prior, 9, 9, retry);
        assert_eq!(spacing, Duration::from_millis(100));
        let start = Instant::now();
        let due = start + spacing;
        assert_eq!(
            deferred_retry(9, start, spacing, due - Duration::from_nanos(1)),
            Some(due)
        );
        assert_eq!(deferred_retry(9, start, spacing, due), None);
        assert_eq!(deferred_retry(SYNCED, start, spacing, start), None);
        let sent = Some(KeyRequest {
            decoded: 9,
            after: 9,
        });
        assert_eq!(request_spacing(sent, 9, 14, retry), retry);
    }

    #[test]
    fn deferred_requests_follow_exact_backoff_and_cancel_after_sync() {
        let start = Instant::now();
        for ms in [200, 400, 800, 1600] {
            let backoff = Duration::from_millis(ms);
            let due = start + backoff;
            let before = due - Duration::from_nanos(1);
            assert_eq!(deferred_retry(7, start, backoff, before), Some(due));
            assert_eq!(deferred_retry(7, start, backoff, due), None);
            assert_eq!(deferred_retry(SYNCED, start, backoff, before), None);
            assert_eq!(deferred_retry(NO_BREAK, start, backoff, before), None);
        }
    }

    #[test]
    fn a_gap_resolved_before_report_still_notifies_once_but_never_retries() {
        assert_eq!(request_point(SYNCED, Some(6)), Some(6));
        assert_eq!(request_point(SYNCED, None), None);
        assert_eq!(request_point(8, Some(6)), Some(8));
        assert_eq!(request_point(8, None), Some(8));
        assert_eq!(request_point(NO_BREAK, None), None);
    }

    #[tokio::test]
    async fn a_presented_key_coalesces_only_the_old_notification_and_deltas_keep_decoding() {
        use crate::testutil::{FakeDecoder, FakePresenter, connected_pair};

        let (remote, session) = connected_pair().await;
        let mut control = remote.subscribe_control();
        let receiver = run_receiver(
            session,
            FakeDecoder {
                delay: Duration::ZERO,
            },
            FakePresenter::default(),
            ReceiverConfig::default(),
        )
        .unwrap();
        let mut snapshots = receiver.snapshot.clone();
        let send = async |seq: u64, flags| {
            let header = FrameHeader {
                seq,
                flags,
                capture_ns: monotonic_ns(),
                payload_len: 8,
                ..base_header()
            };
            let mut frame = remote.open_video(&header).await.unwrap();
            frame.write_payload(&seq.to_le_bytes()).await.unwrap();
            frame.finish().unwrap();
        };

        tokio::time::timeout(Duration::from_secs(3), async {
            send(7, FLAG_KEYFRAME).await;
            snapshots.wait_for(|s| s.report.decoded == 1).await.unwrap();
            // Deliver the watch event after present(7), independent of the
            // scheduler's ordering of the decode thread and report task.
            receiver.pipeline.request_point_tx.send_replace(6);
            send(8, 0).await;
            let snapshot = snapshots
                .wait_for(|s| s.coalesced_keyframe_requests == 1 && s.report.decoded == 2)
                .await
                .unwrap()
                .clone();
            assert_eq!(snapshot.keyframe_requests, 0);
            assert_eq!(snapshot.report.last_decoded_seq, 8);
            assert!(!snapshot.awaiting_keyframe);

            // Presenting delta 8 does not make key 7 newer than point 7.
            receiver.pipeline.request_point_tx.send_replace(7);
            loop {
                if let ControlMessage::KeyframeRequest { after_seq } = control.recv().await.unwrap()
                {
                    assert_eq!(after_seq, 7);
                    break;
                }
            }

            // A new break still needs an IDR. A late wakeup for point 6
            // cannot suppress or replace the new request on the wire.
            assert!(receiver.pipeline.break_sync(8));
            receiver.pipeline.request_point_tx.send_replace(6);
            loop {
                if let ControlMessage::KeyframeRequest { after_seq } = control.recv().await.unwrap()
                {
                    assert_eq!(after_seq, 8);
                    break;
                }
            }
            send(10, FLAG_KEYFRAME).await;
            snapshots.wait_for(|s| s.report.decoded == 3).await.unwrap();
            send(11, 0).await;
            let snapshot = snapshots.wait_for(|s| s.report.decoded == 4).await.unwrap();
            assert_eq!(snapshot.report.last_decoded_seq, 11);
            assert_eq!(snapshot.coalesced_keyframe_requests, 1);
            assert!(!snapshot.awaiting_keyframe);
        })
        .await
        .expect("old request was sent or the fresh break did not recover");
        receiver.stop();
        receiver.join().await.unwrap();
    }

    fn base_header() -> FrameHeader {
        FrameHeader {
            seq: 1,
            capture_ns: 100,
            codec: Codec::H264.as_u8(),
            flags: FLAG_KEYFRAME,
            display_id: 0,
            width: 1920,
            height: 1080,
            payload_len: 4096,
        }
    }

    #[test]
    fn restart_allows_sibling_stripes_and_eventually_recovers_a_lost_initial_header() {
        let mut gate = RestartBoundary::default();
        let start = Instant::now();
        let mut hdr = base_header();
        assert!(!gate.accepts(&hdr, start));
        hdr.seq = 0;
        hdr.flags = 0;
        assert!(!gate.accepts(&hdr, start));
        hdr.flags = FLAG_KEYFRAME;
        assert!(gate.accepts(&hdr, start));
        assert!(gate.accepts(&hdr, start)); // Another FEC stripe of the same IDR.
        hdr.capture_ns -= 1;
        assert!(!gate.accepts(&hdr, start + Duration::from_secs(2)));

        let mut fallback = RestartBoundary::default();
        hdr.seq = 2;
        assert!(!fallback.accepts(&hdr, start));
        hdr.seq = 70;
        hdr.capture_ns += 100;
        assert!(fallback.accepts(&hdr, start + Duration::from_secs(1)));
        hdr.capture_ns -= 50;
        assert!(!fallback.accepts(&hdr, start + Duration::from_secs(2)));
    }

    #[test]
    fn frame_header_bounds_reject_over_16_mib_and_invalid_dimensions() {
        assert_eq!(MAX_VIDEO_FRAME_BYTES, 16 * 1024 * 1024);
        assert_eq!(VIDEO_PAYLOAD_STREAM_INIT_CAP, 64 * 1024);

        let mut ok = base_header();
        assert!(ok.validate_video_bounds().is_ok());
        ok.payload_len = MAX_VIDEO_FRAME_BYTES;
        ok.width = MAX_VIDEO_FRAME_DIM;
        ok.height = MAX_VIDEO_FRAME_DIM;
        assert!(ok.validate_video_bounds().is_ok());

        let mut too_big = base_header();
        too_big.payload_len = MAX_VIDEO_FRAME_BYTES + 1;
        assert!(too_big.validate_video_bounds().is_err());

        for (w, h) in [
            (0, 1080),
            (1920, 0),
            (MAX_VIDEO_FRAME_DIM + 1, 1080),
            (1920, MAX_VIDEO_FRAME_DIM + 1),
        ] {
            let mut bad_dim = base_header();
            bad_dim.width = w;
            bad_dim.height = h;
            assert!(
                bad_dim.validate_video_bounds().is_err(),
                "expected ({w}x{h}) to be rejected"
            );
        }
    }
}
