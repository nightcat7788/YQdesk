//! The controller-side receiver pipeline: accept → read → decode → present.
//!
//! Five execution units cooperate through one [`LatestSlot`] of capacity 1,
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
//! 5. **report task** (`tokio::spawn`): every `report_interval` sends
//!    [`ControlMessage::ReceiverReport`] followed by
//!    [`ControlMessage::StreamReport`] — the receiver's cumulative account
//!    (completed bytes, late frames holed and starved, the latest decoded
//!    keyframe) — and refreshes the snapshot (p50 of the most recent traces,
//!    fps of the trailing second). It is also the one place that sends
//!    [`ControlMessage::KeyframeRequest`]: woken when the break point
//!    advances (the break paths bump a `watch` epoch), it asks for the newest
//!    recorded break point — no two requests closer than
//!    [`KEYFRAME_REQUEST_FLOOR`], and no closer than the backoff interval,
//!    which starts at [`KEYFRAME_RETRY`], doubles with every request nobody
//!    answers (capped at [`KEYFRAME_RETRY_MAX`]), is not shortened by a new
//!    break point, and returns to its start when a keyframe decodes. It also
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

use iroh::endpoint::{ReadError, RecvStream};
use tokio::sync::watch;
use tracing::{debug, warn};

use crate::clock::monotonic_ns;
use crate::media::assembly::assembly_task;
use crate::media::fec::FecCodec;
use crate::media::freeze::{FreezeMeter, FreezeReport};
use crate::media::slot::LatestSlot;
use crate::platform::{CodedFrame, Decoder, Presenter};
use crate::protocol::{
    Codec, ControlMessage, MAX_VIDEO_FRAME_BYTES, ReceiverReport, StreamReport,
    VIDEO_PAYLOAD_STREAM_INIT_CAP,
};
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

/// 下限：任意两条关键帧请求之间至少隔这么久。解码线程卡死时（2 秒
/// 重试：还在等同一个断点的关键帧时，隔这么久再要一次——被等的那个关键帧
/// 本身也可能在途中被挤掉，请求发出后可能石沉大海。
const KEYFRAME_RETRY: Duration = Duration::from_millis(200);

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
const MAX_REORDER_FRAMES: usize = 32;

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

/// State shared by the six execution units.
pub(crate) struct Pipeline {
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
    /// Complete frames waiting for the decoder; capacity 1, newest wins. Its
    /// eviction counter IS the `dropped_stale` statistic.
    pub(crate) complete: Arc<LatestSlot<CompleteFrame>>,
    pub(crate) received: AtomicU64,
    decoded: AtomicU64,
    /// Out-of-order stale frames dropped by the decode thread (folded with
    /// [`LatestSlot::evicted`] into `ReceiverReport::dropped_stale`).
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
    accepted_seq: Mutex<Option<u64>>,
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
    /// 断点推进的唤醒通道：[`Pipeline::break_sync`] 在断点前进时 +1，report
    /// 任务在它的 select 臂上等变化——它是唯一发 `KeyframeRequest` 的地方。
    /// `send_modify` 同步执行，不依赖异步上下文。
    request_epoch_tx: watch::Sender<u64>,
    /// Submission timestamps of presented frames, pruned by the report task.
    submitted_times: Mutex<Vec<u64>>,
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
    /// Traces of rendered frames, oldest first, capped at
    /// [`TRACE_RING_CAPACITY`]; drained by `ReceiverHandle::drain_traces`.
    traces: Mutex<VecDeque<FrameTrace>>,
    /// Presented frames still waiting for their render confirmation.
    pending: Mutex<Vec<FrameTrace>>,
    /// Read tasks of the in-flight streams; joined by `ReceiverHandle::join`.
    reads: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    /// Why a unit gave up, surfaced by [`ReceiverHandle::join`].
    fatal: Mutex<Option<String>>,
}

impl Pipeline {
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
        let mut guard = lock_shared(&self.accepted_seq);
        match *guard {
            Some(prev) if seq > prev.saturating_add(1) => {
                self.break_sync(prev);
            }
            None if !is_keyframe => {
                self.break_sync(seq.saturating_sub(1));
            }
            _ => {}
        }
        *guard = Some(guard.map_or(seq, |p| p.max(seq)));
        self.last_seq.store(guard.unwrap_or(seq), Ordering::Relaxed);
    }

    /// Marks the stream out of sync from `after_seq + 1` on. Returns whether
    /// the break point advanced in this call (including the first break ever)
    /// — when it did, the request path is woken so the report task asks for a
    /// keyframe; it never sends anything itself.
    pub(crate) fn break_sync(&self, after_seq: u64) -> bool {
        // 断点钳到两个哨兵之下：对端送来的 after_seq 不得伪装成“无断点”，
        // 也不能与已同步态相撞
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
                        self.request_epoch_tx
                            .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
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
                _ => return,
            }
            match self.sync_state.compare_exchange(
                current,
                SYNCED,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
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

/// Locks a mutex, recovering from poisoning the way [`LatestSlot`] does.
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
    if tokio::runtime::Handle::try_current().is_err() {
        return Err(NoRuntime);
    }
    let (stop_tx, stop_rx) = watch::channel(false);
    let running = AtomicBool::new(true);
    let (snapshot_tx, snapshot_rx) = watch::channel(ReceiverSnapshot::default());
    let (first_frame_tx, first_frame_rx) = watch::channel(None);
    let (request_epoch_tx, request_epoch_rx) = watch::channel(0u64);
    let pipeline = Arc::new(Pipeline {
        stop_tx,
        running,
        snapshot_tx,
        first_frame_tx,
        complete: Arc::new(LatestSlot::new(1)),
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
        accepted_seq: Mutex::new(None),
        last_decoded_seq: AtomicU64::new(0),
        last_decoded_keyframe_seq: AtomicU64::new(0),
        // 起步就在等关键帧（NO_BREAK 态）：解码器要过几百毫秒才建好，起步
        // 积压里的 P 帧没有它引用的帧，解出来也只是垃圾
        sync_state: AtomicU64::new(NO_BREAK),
        request_epoch_tx,
        submitted_times: Mutex::new(Vec::new()),
        freeze_meter: Mutex::new(FreezeMeter::new(Duration::from_nanos(1_000_000_000 / 60))),
        freeze_totals: Mutex::new(FreezeReport::default()),
        presented: AtomicU64::new(0),
        keyframe_requests: AtomicU64::new(0),
        traces: Mutex::new(VecDeque::new()),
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
        request_epoch_rx,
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
    stream: FrameStream,
    header_ns: u64,
    frame_deadline: Duration,
    keyframe_deadline: Duration,
) {
    // 按值拆开：头部留给后面的分支，流交给读取循环（FrameHeader 不带 Copy）
    let FrameStream { header, mut recv } = stream;
    if let Err(reason) = header.validate_video_bounds() {
        warn!(
            seq = header.seq,
            width = header.width,
            height = header.height,
            payload_len = header.payload_len,
            reason,
            "rejecting video frame before payload allocation"
        );
        let _ = recv.stop(0u32.into());
        return;
    }
    // 关键帧不因大而作废：它之后的帧没有它都解不了，再要一条也一样大。
    // 等它的代价只是时间，有自己的上界
    let budget = if header.is_keyframe() {
        keyframe_deadline
    } else {
        frame_deadline
    };
    let deadline = Instant::now() + budget;
    let payload_len = header.payload_len;
    match read_payload_counting(recv, payload_len, deadline).await {
        Ok(data) => {
            let recv_done_ns = monotonic_ns();
            pipeline
                .completed_bytes
                .fetch_add(u64::from(payload_len), Ordering::Relaxed);
            // 槽满时挤掉旧帧：LatestSlot 的挤掉计数就是 dropped_stale。被挤掉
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

/// 逐段读一帧的载荷，到 `deadline` 为止。分支与
/// [`FrameStream::read_payload`] 逐条相同（那边不动，别的调用者还在用）；
/// 多出来的只有一样：放弃时手里还攥着已读的字节数，截止弃帧按它分成洞与
/// 饥饿。流随函数结束落下——叫停过的流发 STOP(0)，并让出一个流名额。
async fn read_payload_counting(
    mut recv: RecvStream,
    payload_len: u32,
    deadline: Instant,
) -> Result<Vec<u8>, (FrameReadError, usize)> {
    // 第二道防线：强制上限 MAX_VIDEO_FRAME_BYTES (16 MiB)，并以最多 64 KiB
    // 初始容量流式按块增长，绝不因 27 字节未校验/恶意大帧头一次性预分配大内存。
    if payload_len > MAX_VIDEO_FRAME_BYTES {
        let _ = recv.stop(0u32.into());
        return Err((
            FrameReadError::Read(format!(
                "payload_len {payload_len} exceeds MAX_VIDEO_FRAME_BYTES ({MAX_VIDEO_FRAME_BYTES})"
            )),
            0,
        ));
    }
    let target_len = payload_len as usize;
    let mut payload = Vec::with_capacity(target_len.min(VIDEO_PAYLOAD_STREAM_INIT_CAP));
    let mut chunk = [0u8; VIDEO_PAYLOAD_STREAM_INIT_CAP];
    while payload.len() < target_len {
        let want = (target_len - payload.len()).min(chunk.len());
        match tokio::time::timeout_at(deadline.into(), recv.read(&mut chunk[..want])).await {
            // 流提前结束：头部声称的载荷没有来齐
            Ok(Ok(None)) => return Err((FrameReadError::Closed, payload.len())),
            Ok(Ok(Some(n))) => payload.extend_from_slice(&chunk[..n]),
            Ok(Err(ReadError::Reset(_))) => return Err((FrameReadError::Stopped, payload.len())),
            Ok(Err(ReadError::ConnectionLost(_))) => {
                return Err((FrameReadError::Closed, payload.len()));
            }
            Ok(Err(e)) => return Err((FrameReadError::Read(e.to_string()), payload.len())),
            Err(_) => {
                let _ = recv.stop(0u32.into());
                return Err((FrameReadError::Late, payload.len()));
            }
        }
    }
    Ok(payload)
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
            let elapsed = arrived_at.elapsed();

            let action = if last_decoded.is_some_and(|last| seq <= last) {
                FrontAction::Drop { count_stale: true }
            } else if is_keyframe {
                FrontAction::Decode
            } else if sync_now == SYNCED {
                if last_decoded == Some(seq.saturating_sub(1)) {
                    FrontAction::Decode
                } else if elapsed >= gap_patience {
                    if let Some(last) = last_decoded {
                        pipeline.break_sync(last);
                    }
                    FrontAction::Drop { count_stale: false }
                } else {
                    FrontAction::Wait(
                        POLL.min(gap_patience.saturating_sub(elapsed))
                            .max(Duration::from_millis(1)),
                    )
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
                            lock_shared(&pipeline.submitted_times).push(submitted_ns);
                            // 解码成功的关键帧让管线重新同步：resync 与 break_sync
                            // 在同一个原子上做 compare-exchange——比断点旧的关键帧
                            //（K 对 K+2 的断点）清不掉，刚落下的断点也不会被在途
                            // 的清除吞掉。解码成功的序号同时记下：StreamReport 报
                            // 它，请求的退避见它回头
                            if frame.coded.header.is_keyframe() {
                                pipeline
                                    .last_decoded_keyframe_seq
                                    .store(frame.coded.header.seq, Ordering::Relaxed);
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
        if traces.len() >= TRACE_RING_CAPACITY {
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
    let mut closed = false;
    let mut stopping = false;
    // 请求步骤的退避状态：距上一条请求的时刻（从没请求过 = “很久以前”）、当前
    // 的退避间隔、上一条请求发出时最新解码成功的关键帧序号
    let mut last_request_ns: Option<Instant> = None;
    let mut retry_interval = KEYFRAME_RETRY;
    let mut keyframe_at_request: Option<u64> = None;
    // 接收码率的上一轮读数：decoded_bytes 与那一轮的时刻。第一轮没有上一轮，
    // 码率是 0；之后每轮按两轮的差值与经过的时间折算成每秒。
    let mut last_decoded: Option<(u64, Instant)> = None;
    let mut control_rx = session.subscribe_control();
    let mut control_open = true;
    while !closed && !stopping {
        tokio::select! {
            _ = ticker.tick() => {
                // 统计断流即作废静止判据，避免死链被误判成静态画面。
                let last_stats = pipeline.last_stats_ns.load(Ordering::Relaxed);
                if last_stats != 0 && monotonic_ns().saturating_sub(last_stats) > STATS_STALE_NS {
                    *lock_shared(&pipeline.sender_silent_since) = None;
                }
                // 每次报告前都跑一遍请求步骤：被下限压住的点在下一个 tick 再问
                request_keyframes(
                    &session,
                    &pipeline,
                    &mut last_request_ns,
                    &mut retry_interval,
                    &mut keyframe_at_request,
                )
                .await;
            }
            msg = control_rx.recv(), if control_open => {
                match msg {
                    Ok(ControlMessage::SenderStats(stats)) => {
                        let now_ns = monotonic_ns();
                        pipeline.last_stats_ns.store(now_ns, Ordering::Relaxed);
                        let mut silent = lock_shared(&pipeline.sender_silent_since);
                        if stats.sent_fps == 0.0 {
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
                request_keyframes(
                    &session,
                    &pipeline,
                    &mut last_request_ns,
                    &mut retry_interval,
                    &mut keyframe_at_request,
                )
                .await;
                continue;
            }
        }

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
        let (glass_to_glass_p50_ns, capture_to_recv_p50_ns, decode_p50_ns, render_p50_ns, fps) = {
            // p50 用 crate 里现成的 Samples（线性插值百分位）；负数估计
            // （时钟抖动）照旧按 0 计。窗口里没有样本就是 None，单位纳秒。
            // 三个分环中位数与玻璃到玻璃用同一个窗口（最近
            // SNAPSHOT_TRACE_WINDOW 条迹），各用一个 Samples。
            let (g2g, capture_to_recv, decode, render) = {
                // 采集到收到是跨时钟差：时钟偏差还没估出来时整轮都是 None
                let offset = session.clock().offset_ns;
                let traces = lock_shared(&pipeline.traces);
                let mut g2g = Samples::new();
                let mut capture_to_recv = Samples::new();
                let mut decode = Samples::new();
                let mut render = Samples::new();
                for trace in traces.iter().rev().take(SNAPSHOT_TRACE_WINDOW) {
                    if let Some(glass) = trace.glass_to_glass_ns {
                        g2g.push(glass.max(0) as f64);
                    }
                    if let Some(offset) = offset {
                        // 负数按 0 计，i128 防极端/伪造时间戳减法溢出
                        let stage = i128::from(trace.recv_done_ns) - i128::from(trace.capture_ns)
                            + i128::from(offset);
                        capture_to_recv.push(stage.max(0) as f64);
                    }
                    // 解码完成减负载收齐：同一时钟上的两个戳
                    decode.push(trace.decode_done_ns.saturating_sub(trace.recv_done_ns) as f64);
                    // 渲染环节只统计有渲染确认的帧
                    if let Some(render_done_ns) = trace.render_done_ns {
                        render.push(render_done_ns.saturating_sub(trace.submitted_ns) as f64);
                    }
                }
                (g2g, capture_to_recv, decode, render)
            };
            let p50 = |samples: Samples| samples.percentile(50.0).map(|p| p as u64);
            let now_ns = monotonic_ns();
            let fps = {
                let mut times = lock_shared(&pipeline.submitted_times);
                times.retain(|t| now_ns.saturating_sub(*t) <= WINDOW_NS);
                times.len() as f32
            };
            (
                p50(g2g),
                p50(capture_to_recv),
                p50(decode),
                p50(render),
                fps,
            )
        };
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
            last_keyframe_seq: pipeline.last_decoded_keyframe_seq.load(Ordering::Relaxed),
            fec_recovered: pipeline.fec_recovered.load(Ordering::Relaxed),
            parity_bytes: pipeline.parity_bytes.load(Ordering::Relaxed),
        };
        if let Err(err) = session
            .send_control(ControlMessage::StreamReport(stream_report))
            .await
        {
            debug!(error = %err, "sending StreamReport failed");
        }
        // The freeze threshold follows the trailing second's presentation
        // rate (1 / fps; 16.7 ms of 60 fps before any rate exists). The
        // interval report is read-and-reset and folded into the session
        // totals the snapshot carries.
        let interval = if fps > 0.0 {
            Duration::from_nanos((1_000_000_000.0 / f64::from(fps)) as u64)
        } else {
            Duration::from_nanos(1_000_000_000 / 60)
        };
        let (longest_gap_ns, interval_report) = {
            let mut meter = lock_shared(&pipeline.freeze_meter);
            meter.set_interval(interval);
            let interval_report = meter.take();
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
            glass_to_glass_p50_ns,
            capture_to_recv_p50_ns,
            decode_p50_ns,
            render_p50_ns,
            decoded_bytes_per_sec,
            fps,
            awaiting_keyframe: pipeline.awaiting(),
            last_seq: pipeline.last_seq.load(Ordering::Relaxed),
            freeze: *lock_shared(&pipeline.freeze_totals),
            longest_gap_ns,
            keyframe_requests: pipeline.keyframe_requests.load(Ordering::Relaxed),
            presented: pipeline.presented.load(Ordering::Relaxed),
            fec_frames: pipeline.fec_frames.load(Ordering::Relaxed),
            fec_recovered: pipeline.fec_recovered.load(Ordering::Relaxed),
            parity_bytes: pipeline.parity_bytes.load(Ordering::Relaxed),
            late_holed: pipeline.late_holed.load(Ordering::Relaxed),
            late_starved: pipeline.late_starved.load(Ordering::Relaxed),
        });
    }
}

/// 请求步骤（R35b）：唯一发出 [`ControlMessage::KeyframeRequest`] 的地方。
/// 等待关键帧时向最新断点要一条；任意两条请求之间至少隔
/// [`KEYFRAME_REQUEST_FLOOR`]，也至少隔当前的退避间隔 `retry_interval`——它
/// 从 [`KEYFRAME_RETRY`] 起，每发出一条没人回答的请求就翻倍，封顶
/// [`KEYFRAME_RETRY_MAX`]；断点前进不缩短它（那条间隔是上一场失败教出来
/// 的），关键帧一解码就回到起点。被压住的点不算丢：下一个报告 tick 会带着
/// 同一（或更新的）断点重新评估。
async fn request_keyframes(
    session: &ControllerSession,
    pipeline: &Pipeline,
    last_request_ns: &mut Option<Instant>,
    retry_interval: &mut Duration,
    keyframe_at_request: &mut Option<u64>,
) {
    // 一次读取同时回答“在等吗”和“等的是哪一点”：SYNCED 无事可做，NO_BREAK
    // 还没有具体断点可指（发送端本就以关键帧开流），其余值就是最新断点
    let state = pipeline.sync_state.load(Ordering::Relaxed);
    // 上一条请求之后又解码成功过一条关键帧（或此刻已同步）：上一场等待结束
    // 了，退避从头开始。按解码出来的序号判断而不只看 SYNCED——解码与紧随其
    // 后的新断点落在同一拍里时，SYNCED 那一瞬没人看见，回头路也不能丢
    let decoded_keyframe = pipeline.last_decoded_keyframe_seq.load(Ordering::Relaxed);
    if state == SYNCED || *keyframe_at_request != Some(decoded_keyframe) {
        *retry_interval = KEYFRAME_RETRY;
    }
    if state == SYNCED || state == NO_BREAK {
        return;
    }
    let wanted = state;
    // 从没请求过算“很久以前”：下限和退避都拦不住第一次
    let since = last_request_ns.map(|at| at.elapsed());
    // 退避对任意两条请求都生效，断点换新也不缩短（retry_interval >= 200 ms）
    if since.is_some_and(|since| since < *retry_interval) {
        return;
    }
    *last_request_ns = Some(Instant::now());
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
        *keyframe_at_request = Some(decoded_keyframe);
        *retry_interval = (*retry_interval * 2).min(KEYFRAME_RETRY_MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{FLAG_KEYFRAME, FrameHeader, MAX_VIDEO_FRAME_DIM};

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
