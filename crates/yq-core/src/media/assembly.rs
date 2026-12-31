//! Reed-Solomon shard assembly on the receiver (plan 3B Task 4).
//!
//! Pure state machine (`FrameSet`) plus the async `assembly_task` unit that
//! drains `ControllerSession::next_shard_stream`, reconstructs frames as soon
//! as any `k` shards arrive, stops every remaining stripe, classifies overdue
//! frames as `holed` or `starved`, and feeds the same `received`/`last_seq`/
//! `late`/`completed_bytes` accounting as single-stream video frames.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::watch;
use tracing::{debug, warn};

use crate::clock::{monotonic_ns, monotonic_ns_at};
use crate::media::fec::{FecCodec, LayoutSweep};
use crate::media::recv::{CompleteFrame, MAX_REORDER_FRAMES, Pipeline, codec_matches};
use crate::media::slot::DecoderSlot;
use crate::platform::CodedFrame;
use crate::protocol::{Codec, FrameHeader, MAX_TOTAL_SHARDS, SHARD_TARGET_BYTES, ShardHeader};
use crate::transport::controller::{ControllerSession, MAX_PAYLOAD_LEN};

/// Maximum number of concurrent in-flight frames retained in [`FrameSet`].
const MAX_TRACKED_FRAMES: usize = 128;

/// How often `assembly_task` wakes to sweep overdue frames during silence.
const SWEEP_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameOutcome {
    InProgress,
    Completed,
    Abandoned,
}

/// Per-frame assembly state protected by the [`FrameSet`] lock.
pub struct FrameState {
    pub frame: FrameHeader,
    pub shard: ShardHeader,
    pub slots: Vec<Option<Vec<u8>>>,
    pub present: usize,
    pub parity_bytes: u64,
    pub deadline: Instant,
    pub closed_tx: watch::Sender<bool>,
    pub closed: watch::Receiver<bool>,
    pub state: FrameOutcome,
}

/// Result of depositing one shard into [`FrameSet`].
pub enum Deposit {
    /// More shards needed; the caller should also note `closed` and `first`.
    Pending {
        first: bool,
        gap_break: Option<u64>,
        evicted_break: Option<u64>,
        closed: watch::Receiver<bool>,
    },
    /// Exactly one caller wins completion when `present` reaches `k`.
    Ready {
        seq: u64,
        first: bool,
        gap_break: Option<u64>,
        evicted_break: Option<u64>,
        shards: Vec<Option<Vec<u8>>>,
        header: ShardHeader,
        frame: FrameHeader,
        parity_bytes: u64,
        used_parity: bool,
    },
    /// This seq already completed or was abandoned; stop the stream at once.
    Finished,
    /// Invalid or inconsistent shard header; stop the stream and warn.
    Refused,
}

/// The first stripe fixes both the frame's deadline and its trace timestamp.
/// All readers for the same frame observe the same cancellation signal.
struct Registration {
    first: bool,
    gap_break: Option<u64>,
    evicted_break: Option<u64>,
    header_ns: u64,
    closed: watch::Receiver<bool>,
}

#[derive(Debug)]
enum HeaderError {
    Finished,
    Refused,
}

/// A later frame can finish before the first stripe of its predecessor even
/// arrives. Keep one bit per sequence in the decoder's reorder window so a
/// missing header can still heal, without keeping finished frames alive.
#[derive(Default)]
struct FinishedFrames {
    highest: Option<u64>,
    // Bit zero is `highest`. Bit i marks `highest - i` complete or abandoned.
    bits: u64,
}

impl FinishedFrames {
    fn rejects_new_header(&self, seq: u64) -> bool {
        let Some(age) = self.highest.and_then(|high| high.checked_sub(seq)) else {
            return false;
        };
        age > MAX_REORDER_FRAMES as u64 || self.bits & (1 << age) != 0
    }

    fn record(&mut self, seq: u64) {
        const { assert!(MAX_REORDER_FRAMES < u64::BITS as usize) };
        let high = self.highest.unwrap_or(seq);
        if seq > high {
            let step = seq - high;
            self.bits = if step > MAX_REORDER_FRAMES as u64 {
                0
            } else {
                self.bits << step
            };
        }
        let high = high.max(seq);
        self.highest = Some(high);
        if high - seq <= MAX_REORDER_FRAMES as u64 {
            self.bits |= 1 << (high - seq);
        }
    }
}

/// Per-sequence shard assembly ledger.
pub struct FrameSet {
    frame_deadline: Duration,
    keyframe_deadline: Duration,
    finished: FinishedFrames,
    last_accepted_seq: Option<u64>,
    frames: HashMap<u64, FrameState>,
    pending_closed: HashMap<u64, (watch::Sender<bool>, watch::Receiver<bool>)>,
}

impl FrameSet {
    pub fn new(frame_deadline: Duration, keyframe_deadline: Duration) -> Self {
        Self {
            frame_deadline,
            keyframe_deadline,
            finished: FinishedFrames::default(),
            last_accepted_seq: None,
            frames: HashMap::new(),
            pending_closed: HashMap::new(),
        }
    }

    pub fn deposit(
        &mut self,
        frame: FrameHeader,
        shard: ShardHeader,
        index: usize,
        bytes: Vec<u8>,
    ) -> Deposit {
        self.deposit_at(frame, shard, index, bytes, Instant::now())
    }

    fn register_header(
        &mut self,
        frame: &FrameHeader,
        shard: &ShardHeader,
        now: Instant,
    ) -> Result<Registration, HeaderError> {
        if !shard.is_valid()
            || !shard.matches_frame(frame)
            || frame.validate_video_bounds().is_err()
            || u64::from(frame.payload_len) > MAX_PAYLOAD_LEN as u64
            || shard.total_shards() > MAX_TOTAL_SHARDS
            || usize::from(shard.stripe) >= shard.total_shards()
        {
            return Err(HeaderError::Refused);
        }
        let seq = frame.seq;
        // A registered keyframe keeps its own deadline even after the
        // reorder window moves past it.
        if let Some(existing) = self.frames.get(&seq) {
            if existing.state != FrameOutcome::InProgress {
                return Err(HeaderError::Finished);
            }
            if existing.frame != *frame
                || existing.shard.stripes != shard.stripes
                || existing.shard.k != shard.k
                || existing.shard.m != shard.m
                || existing.shard.shard_bytes != shard.shard_bytes
                || existing.shard.last_bytes != shard.last_bytes
            {
                return Err(HeaderError::Refused);
            }
        } else if self.finished.rejects_new_header(seq) {
            return Err(HeaderError::Finished);
        }

        let budget = if frame.is_keyframe() {
            self.keyframe_deadline
        } else {
            self.frame_deadline
        };
        let mut first = false;
        let mut gap_break = None;
        let pre_closed = self.pending_closed.remove(&seq);
        let entry = self.frames.entry(seq).or_insert_with(|| {
            first = true;
            match self.last_accepted_seq {
                Some(prev) if seq > prev.saturating_add(1) => {
                    gap_break = Some(prev);
                }
                None if !frame.is_keyframe() => {
                    gap_break = Some(seq.saturating_sub(1));
                }
                _ => {}
            }
            self.last_accepted_seq = Some(self.last_accepted_seq.map_or(seq, |p| p.max(seq)));
            let (closed_tx, closed) = pre_closed.unwrap_or_else(|| watch::channel(false));
            FrameState {
                frame: frame.clone(),
                shard: shard.clone(),
                // A peer can open stripes without ever sending a payload.
                // Allocate the table only after the first whole shard arrives.
                slots: Vec::new(),
                present: 0,
                parity_bytes: 0,
                deadline: now + budget,
                closed_tx,
                closed,
                state: FrameOutcome::InProgress,
            }
        });
        let closed = entry.closed.clone();
        // The budget is fixed per frame. Recover the original header instant
        // even when a different stripe eventually completes the frame.
        let header_ns = monotonic_ns_at(entry.deadline - budget);
        let evicted_break = self.evict_overflow();
        Ok(Registration {
            first,
            gap_break,
            evicted_break,
            header_ns,
            closed,
        })
    }

    pub fn deposit_at(
        &mut self,
        frame: FrameHeader,
        shard: ShardHeader,
        index: usize,
        bytes: Vec<u8>,
        now: Instant,
    ) -> Deposit {
        if index >= shard.total_shards() || bytes.len() != shard.shard_len(index) {
            return Deposit::Refused;
        }
        let registration = match self.register_header(&frame, &shard, now) {
            Ok(registration) => registration,
            Err(HeaderError::Finished) => return Deposit::Finished,
            Err(HeaderError::Refused) => return Deposit::Refused,
        };
        self.deposit_registered(frame.seq, index, bytes, Some(registration))
    }

    fn deposit_registered(
        &mut self,
        seq: u64,
        index: usize,
        bytes: Vec<u8>,
        registration: Option<Registration>,
    ) -> Deposit {
        let Some(entry) = self.frames.get_mut(&seq) else {
            // Direct deposit can evict its own late header at the size cap.
            if let Some(r) = registration {
                return Deposit::Pending {
                    first: r.first,
                    gap_break: r.gap_break,
                    evicted_break: r.evicted_break,
                    closed: r.closed,
                };
            }
            return Deposit::Finished;
        };
        if entry.state != FrameOutcome::InProgress {
            return Deposit::Finished;
        }
        if index >= entry.shard.total_shards() || bytes.len() != entry.shard.shard_len(index) {
            return Deposit::Refused;
        }
        // Stream readers already reported these events at header acceptance.
        let (first, gap_break, evicted_break) =
            registration.as_ref().map_or((false, None, None), |r| {
                (r.first, r.gap_break, r.evicted_break)
            });
        if entry.slots.is_empty() {
            entry.slots.resize_with(entry.shard.total_shards(), || None);
        }
        let k = entry.shard.k as usize;
        let shard_bytes = entry.shard.shard_bytes as usize;
        if entry.slots[index].is_none() {
            let mut buf = bytes;
            if buf.len() < shard_bytes {
                buf.resize(shard_bytes, 0);
            }
            if index >= k {
                entry.parity_bytes += buf.len() as u64;
            }
            entry.slots[index] = Some(buf);
            entry.present += 1;
        }

        if entry.present >= k {
            entry.state = FrameOutcome::Completed;
            let _ = entry.closed_tx.send(true);
            let data_present = entry.slots[..k].iter().filter(|s| s.is_some()).count();
            let used_parity = data_present < k;
            let parity_bytes = entry.parity_bytes;
            // Move shard buffers out instead of deep-cloning, freeing VRAM/RAM
            // held inside `self.frames` immediately upon frame completion.
            let shards = std::mem::take(&mut entry.slots);
            let header = entry.shard.clone();
            let frame_out = entry.frame.clone();
            self.advance_finished(seq);
            Deposit::Ready {
                seq,
                first,
                gap_break,
                evicted_break,
                shards,
                header,
                frame: frame_out,
                parity_bytes,
                used_parity,
            }
        } else {
            Deposit::Pending {
                first,
                gap_break,
                evicted_break,
                closed: registration.map_or_else(|| entry.closed.clone(), |r| r.closed),
            }
        }
    }

    /// Marks the earliest overdue in-progress frame as abandoned and returns
    /// `Some((seq, holed))`, where `holed` is true when at least half of
    /// `k + m` shards arrived before the deadline.
    pub fn abandon_if_due(&mut self, now: Instant) -> Option<(u64, bool)> {
        let victim = self
            .frames
            .iter()
            .filter(|(_, s)| s.state == FrameOutcome::InProgress && now >= s.deadline)
            .map(|(&seq, _)| seq)
            .min()?;
        let state = self.frames.get_mut(&victim)?;
        state.state = FrameOutcome::Abandoned;
        state.slots.clear();
        let _ = state.closed_tx.send(true);
        let total = state.shard.total_shards();
        let holed = state.present * 2 >= total;
        self.advance_finished(victim);
        Some((victim, holed))
    }

    /// Records completion after reconstruction passes length verification.
    pub fn complete(&mut self, seq: u64, _used_parity: bool) {
        if let Some(state) = self.frames.get_mut(&seq) {
            state.state = FrameOutcome::Completed;
            state.slots.clear();
            let _ = state.closed_tx.send(true);
        }
        self.advance_finished(seq);
    }

    /// Returns (or pre-registers) a watch receiver notified when `seq`
    /// completes or is abandoned, so even the first stripe waiting on its
    /// initial shard is stopped as soon as other stripes finish the frame.
    pub fn closed_signal(&mut self, seq: u64) -> Option<watch::Receiver<bool>> {
        if let Some(state) = self.frames.get(&seq) {
            if state.state != FrameOutcome::InProgress {
                return None;
            }
            return Some(state.closed.clone());
        }
        if self.finished.rejects_new_header(seq) {
            return None;
        }
        while self.pending_closed.len() >= MAX_TRACKED_FRAMES {
            let Some(&oldest) = self.pending_closed.keys().min() else {
                break;
            };
            if let Some((tx, _)) = self.pending_closed.remove(&oldest) {
                let _ = tx.send(true);
            }
        }
        let (_, rx) = self
            .pending_closed
            .entry(seq)
            .or_insert_with(|| watch::channel(false));
        Some(rx.clone())
    }

    fn advance_finished(&mut self, seq: u64) {
        // Only live assemblies count towards the in-flight cap. A stalled
        // keyframe must not pin later watches or get evicted by their count.
        self.frames.remove(&seq);
        self.finished.record(seq);
        self.pending_closed.retain(|&pending, (tx, _)| {
            if pending <= seq {
                let _ = tx.send(true);
            }
            pending > seq
        });
    }

    fn evict_overflow(&mut self) -> Option<u64> {
        let mut evicted_in_progress = None;
        while self.frames.len() > MAX_TRACKED_FRAMES {
            let Some(&oldest) = self.frames.keys().min() else {
                break;
            };
            if let Some(state) = self.frames.remove(&oldest) {
                if state.state == FrameOutcome::InProgress {
                    evicted_in_progress =
                        Some(evicted_in_progress.map_or(oldest, |prev: u64| prev.max(oldest)));
                }
                let _ = state.closed_tx.send(true);
                self.advance_finished(oldest);
            }
        }
        evicted_in_progress
    }
}

/// Assembles reconstructed payload bytes from the first `k` data shards and
/// checks the exact length against `frame.payload_len`.
pub fn assemble_payload(
    header: &ShardHeader,
    frame: &FrameHeader,
    shards: &[Option<Vec<u8>>],
) -> Option<Vec<u8>> {
    if !header.is_valid() || !header.matches_frame(frame) {
        return None;
    }
    let k = header.k as usize;
    let shard_bytes = header.shard_bytes as usize;
    let last_bytes = header.last_bytes as usize;
    let expected = (k - 1).checked_mul(shard_bytes)?.checked_add(last_bytes)?;
    if expected != frame.payload_len as usize || shards.len() < k {
        return None;
    }
    let mut out = Vec::with_capacity(expected);
    for (i, slot) in shards.iter().take(k).enumerate() {
        let data = slot.as_ref()?;
        let take = if i + 1 == k { last_bytes } else { shard_bytes };
        if data.len() < take {
            return None;
        }
        out.extend_from_slice(&data[..take]);
    }
    Some(out)
}

/// Once a frame has all its data shards, let it pass immediately even if
/// earlier repairs are occupying every blocking worker. Only a frame with
/// actual holes needs the Reed-Solomon worker and a second scheduling turn.
async fn finish_payload(
    codec: &Arc<FecCodec>,
    header: ShardHeader,
    frame: &FrameHeader,
    mut shards: Vec<Option<Vec<u8>>>,
    used_parity: bool,
) -> Result<Vec<u8>, &'static str> {
    const INVALID: &str = "fec payload failed length verification";
    if !used_parity {
        // Small screen updates often fit in one shard. Its allocation is
        // already the entire payload, apart from possible codec padding.
        if header.k == 1 && header.is_valid() && header.matches_frame(frame) {
            let mut data = shards.first_mut().and_then(Option::take).ok_or(INVALID)?;
            let len = frame.payload_len as usize;
            if data.len() < len {
                return Err(INVALID);
            }
            data.truncate(len);
            return Ok(data);
        }
        return assemble_payload(&header, frame, &shards).ok_or(INVALID);
    }
    let codec = Arc::clone(codec);
    let frame = frame.clone();
    tokio::task::spawn_blocking(move || {
        codec
            .reconstruct_data(header.k as usize, header.m as usize, &mut shards)
            .map_err(|_| "fec reconstruction failed")?;
        assemble_payload(&header, &frame, &shards).ok_or(INVALID)
    })
    .await
    .map_err(|_| "fec worker stopped")?
}

/// Limit a silent stripe to the ordinary shard size. After bytes arrive,
/// reserve space for any tail padding before taking the frame-set lock.
async fn read_shard(
    recv: &mut (impl AsyncRead + Unpin),
    header: &ShardHeader,
    index: usize,
) -> std::io::Result<Vec<u8>> {
    let len = header.shard_len(index);
    let prefix = len.min(SHARD_TARGET_BYTES);
    let mut buf = vec![0; prefix];
    recv.read_exact(&mut buf).await?;
    buf.reserve_exact(usize::from(header.shard_bytes) - prefix);
    if prefix < len {
        buf.resize(len, 0);
        recv.read_exact(&mut buf[prefix..]).await?;
    }
    Ok(buf)
}

/// Completion order can differ from reference order. Report the exact frame
/// that lost its slot, even when it is newer than the completed repair.
fn queue_payload(
    slot: &DecoderSlot<CompleteFrame>,
    header: FrameHeader,
    data: Vec<u8>,
    header_ns: u64,
) -> Option<u64> {
    slot.put(CompleteFrame {
        coded: CodedFrame { header, data },
        header_ns,
        recv_done_ns: monotonic_ns(),
    })
    .map(|evicted| evicted.coded.header.seq)
}

/// Receiver unit 6: drains shard streams, reads shards in parallel, wakes
/// leftover stripes to stop on completion/abandonment, and deposits completed
/// frames into [`Pipeline::complete`].
pub(crate) async fn assembly_task(
    session: Arc<ControllerSession>,
    pipeline: Arc<Pipeline>,
    codec: Arc<FecCodec>,
    mut stop_rx: watch::Receiver<bool>,
    frame_deadline: Duration,
    keyframe_deadline: Duration,
    expected_codec: Option<Codec>,
) {
    let set = Arc::new(Mutex::new(FrameSet::new(frame_deadline, keyframe_deadline)));
    let mut layouts = LayoutSweep::new(Instant::now());
    let mut ticker = tokio::time::interval(SWEEP_INTERVAL);
    loop {
        let item = tokio::select! {
            res = session.next_shard_stream() => res,
            _ = ticker.tick() => {
                sweep_overdue(&set, &pipeline);
                layouts.tick(&codec, Instant::now());
                continue;
            }
            changed = stop_rx.changed() => {
                if changed.is_err() || *stop_rx.borrow() {
                    return;
                }
                continue;
            }
        };
        let mut stream = match item {
            Ok(Some(stream)) => stream,
            Ok(None) | Err(_) => return,
        };
        if pipeline
            .expected_display_id
            .is_some_and(|id| stream.frame.display_id != id)
        {
            let _ = stream.recv.stop(0u32.into());
            continue;
        }
        if !codec_matches(expected_codec, stream.frame.codec) {
            debug!(
                seq = stream.frame.seq,
                got = stream.frame.codec,
                ?expected_codec,
                "stopping stale shard stream with mismatched codec at ingress"
            );
            let _ = stream.recv.stop(0u32.into());
            continue;
        }
        if !pipeline.accepts_generation(&stream.frame) {
            let _ = stream.recv.stop(0u32.into());
            continue;
        }
        let seq = stream.frame.seq;
        // Log a valid header before awaiting any payload. A later plain frame
        // can otherwise overtake this one in the shared sequence tracker.
        let now = Instant::now();
        let registration = {
            let mut guard = set.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.register_header(&stream.frame, &stream.shard, now)
        };
        let Ok(registration) = registration else {
            let _ = stream.recv.stop(0u32.into());
            continue;
        };
        if registration.first {
            pipeline.received.fetch_add(1, Ordering::Relaxed);
            pipeline.record_accepted_seq(seq, stream.frame.is_keyframe());
        }
        if let Some(evicted_seq) = registration.evicted_break {
            pipeline.break_sync(evicted_seq);
        }
        let header_ns = registration.header_ns;
        let mut closed_rx = registration.closed;
        let set_cloned = Arc::clone(&set);
        let pipeline_cloned = Arc::clone(&pipeline);
        let codec_cloned = Arc::clone(&codec);
        let mut stop_cloned = stop_rx.clone();
        tokio::spawn(async move {
            let indices = (usize::from(stream.shard.stripe)..stream.shard.total_shards())
                .step_by(usize::from(stream.shard.stripes));
            for index in indices {
                if *closed_rx.borrow() || *stop_cloned.borrow() {
                    let _ = stream.recv.stop(0u32.into());
                    return;
                }
                let read = tokio::select! {
                    r = read_shard(&mut stream.recv, &stream.shard, index) => r,
                    _ = closed_rx.changed() => {
                        let _ = stream.recv.stop(0u32.into());
                        return;
                    }
                    _ = stop_cloned.changed() => {
                        let _ = stream.recv.stop(0u32.into());
                        return;
                    }
                };
                let Ok(buf) = read else {
                    let _ = stream.recv.stop(0u32.into());
                    return;
                };
                let deposit = {
                    let mut guard = set_cloned
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.deposit_registered(seq, index, buf, None)
                };
                match deposit {
                    Deposit::Pending { .. } => {}
                    Deposit::Ready {
                        seq,
                        shards,
                        header,
                        frame,
                        parity_bytes,
                        used_parity,
                        ..
                    } => {
                        let _ = stream.recv.stop(0u32.into());
                        let payload = match finish_payload(
                            &codec_cloned,
                            header,
                            &frame,
                            shards,
                            used_parity,
                        )
                        .await
                        {
                            Ok(payload) => payload,
                            Err(reason) => {
                                warn!(seq, "{reason}");
                                pipeline_cloned.late.fetch_add(1, Ordering::Relaxed);
                                pipeline_cloned.late_holed.fetch_add(1, Ordering::Relaxed);
                                pipeline_cloned.break_sync(seq.saturating_sub(1));
                                return;
                            }
                        };
                        let payload_len = payload.len() as u64;
                        pipeline_cloned
                            .completed_bytes
                            .fetch_add(payload_len, Ordering::Relaxed);
                        pipeline_cloned.fec_frames.fetch_add(1, Ordering::Relaxed);
                        pipeline_cloned
                            .parity_bytes
                            .fetch_add(parity_bytes, Ordering::Relaxed);
                        if used_parity {
                            pipeline_cloned
                                .fec_recovered
                                .fetch_add(1, Ordering::Relaxed);
                        }
                        if pipeline_cloned.discard_presented(seq) {
                            return;
                        }
                        if let Some(evicted_seq) =
                            queue_payload(&pipeline_cloned.complete, frame, payload, header_ns)
                        {
                            pipeline_cloned.break_sync(evicted_seq);
                        }
                        return;
                    }
                    Deposit::Finished => {
                        let _ = stream.recv.stop(0u32.into());
                        return;
                    }
                    Deposit::Refused => {
                        warn!(seq, "refused inconsistent video shard");
                        let _ = stream.recv.stop(0u32.into());
                        return;
                    }
                }
            }
            let _ = stream.recv.stop(0u32.into());
        });
    }
}

fn sweep_overdue(set: &Mutex<FrameSet>, pipeline: &Pipeline) {
    let now = Instant::now();
    loop {
        let overdue = {
            let mut guard = set.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.abandon_if_due(now)
        };
        let Some((seq, holed)) = overdue else {
            break;
        };
        pipeline.late.fetch_add(1, Ordering::Relaxed);
        if holed {
            pipeline.late_holed.fetch_add(1, Ordering::Relaxed);
        } else {
            pipeline.late_starved.fetch_add(1, Ordering::Relaxed);
        }
        pipeline.break_sync(seq.saturating_sub(1));
        debug!(seq, holed, "abandoned overdue shard frame");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Codec, FLAG_KEYFRAME, FramePlan};

    fn make_frame(seq: u64, payload: &[u8]) -> (FrameHeader, FramePlan, Vec<Vec<u8>>) {
        let plan = FramePlan::for_payload(payload.len() as u32, 8, 8).unwrap();
        let frame = FrameHeader {
            seq,
            capture_ns: 0,
            codec: Codec::H264 as u8,
            flags: FLAG_KEYFRAME,
            display_id: 0,
            width: 1920,
            height: 1080,
            payload_len: payload.len() as u32,
        };
        let k = plan.k as usize;
        let m = plan.m as usize;
        let sb = plan.shard_bytes as usize;
        let mut shards = vec![vec![0u8; sb]; k + m];
        for (i, slot) in shards.iter_mut().take(k).enumerate() {
            let start = i * sb;
            let end = (start + sb).min(payload.len());
            let len = end - start;
            slot[..len].copy_from_slice(&payload[start..end]);
        }
        FecCodec::new().encode(k, m, &mut shards).unwrap();
        (frame, plan, shards)
    }

    #[test]
    fn intact_fec_frame_does_not_wait_behind_a_repair() {
        use std::task::{Context, Poll, Waker};

        // Occupy the only blocking worker. No wall-clock assertions: a
        // complete frame must be ready on the first poll while recovery
        // of a frame missing one data shard must still use that worker.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let (started, occupied) = tokio::sync::oneshot::channel();
            let (resume, gate) = std::sync::mpsc::channel();
            let worker = tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                let _ = gate.recv();
            });
            occupied.await.unwrap();
            let codec = Arc::new(FecCodec::new());
            let payload: Vec<u8> = (0..3501).map(|i| (i % 251) as u8).collect();
            let (frame, plan, bytes) = make_frame(1, &payload);
            let h = plan.header(0, 1, frame.payload_len);
            let mut intact: Vec<_> = bytes.into_iter().map(Some).collect();
            let mut damaged = intact.clone();
            damaged[0] = None;
            intact[plan.k as usize] = None;
            let mut repair =
                std::pin::pin!(finish_payload(&codec, h.clone(), &frame, damaged, true));
            let mut complete = std::pin::pin!(finish_payload(&codec, h, &frame, intact, false));
            let mut cx = Context::from_waker(Waker::noop());
            assert!(repair.as_mut().poll(&mut cx).is_pending());
            assert_eq!(
                complete.as_mut().poll(&mut cx),
                Poll::Ready(Ok(payload.clone()))
            );
            resume.send(()).unwrap();
            worker.await.unwrap();
            assert_eq!(repair.await.unwrap(), payload);
        });
    }

    #[tokio::test]
    async fn single_data_shard_moves_to_decode_without_copy_or_padding() {
        let codec = Arc::new(FecCodec::new());
        let (frame, plan, mut bytes) = make_frame(1, &[7; 500]);
        let mut header = plan.header(0, 1, frame.payload_len);
        header.shard_bytes = 512;
        let mut data = bytes.remove(0);
        data.resize(512, 0);
        let original = data.as_ptr();
        let payload = finish_payload(
            &codec,
            header.clone(),
            &frame,
            vec![Some(data), None],
            false,
        )
        .await
        .unwrap();
        assert_eq!(payload.as_ptr(), original);
        assert_eq!(payload, [7; 500]);
        assert!(
            finish_payload(
                &codec,
                header,
                &frame,
                vec![Some(vec![7; 499]), None],
                false
            )
            .await
            .is_err()
        );
    }

    #[test]
    fn a_late_repair_reports_the_evicted_sequence_and_keeps_its_header_stamp() {
        let slot = DecoderSlot::new();
        let payload = vec![9; 2048];
        let (mut frame, _, _) = make_frame(17, &payload);
        assert_eq!(
            queue_payload(&slot, frame.clone(), payload.clone(), 200),
            None
        );
        frame.seq = 12;
        assert_eq!(queue_payload(&slot, frame, payload, 100), Some(17));
        let queued = slot.try_take().unwrap();
        assert_eq!(queued.coded.header.seq, 12);
        assert_eq!(queued.header_ns, 100);
    }

    #[tokio::test]
    async fn large_shard_reads_respect_the_short_tail_and_next_shard_boundary() {
        let header = ShardHeader {
            stripe: 0,
            stripes: 1,
            k: 2,
            m: 1,
            shard_bytes: u16::MAX,
            last_bytes: 3,
        };
        let len = usize::from(header.shard_bytes);
        let mut data = vec![8; len];
        data.extend_from_slice(&[1, 2, 3, 9]);
        let mut source = data.as_slice();
        let first = read_shard(&mut source, &header, 0).await.unwrap();
        assert_eq!(first, data[..len]);
        let tail = read_shard(&mut source, &header, 1).await.unwrap();
        assert_eq!(tail, [1, 2, 3]);
        assert!(tail.capacity() >= len);
        assert_eq!(source, &[9]);
        assert!(read_shard(&mut source, &header, 2).await.is_err());
    }

    #[test]
    fn delayed_first_stripe_can_fill_a_real_gap_but_never_repeat_a_frame() {
        let mut set = FrameSet::new(Duration::from_millis(60), Duration::from_secs(1));
        let (mut frame, plan, shards) = make_frame(0, &[9; 1024]);
        let header = plan.header(0, 1, frame.payload_len);
        for seq in [8, 10, 9] {
            frame.seq = seq;
            frame.flags = if seq == 8 { FLAG_KEYFRAME } else { 0 };
            assert!(matches!(
                set.deposit(frame.clone(), header.clone(), 0, shards[0].clone()),
                Deposit::Ready { seq: done, .. } if done == seq
            ));
            assert!(set.frames.is_empty());
        }
        for seq in [9, 10, 8] {
            frame.seq = seq;
            assert!(matches!(
                set.deposit(frame.clone(), header.clone(), 1, shards[1].clone()),
                Deposit::Finished
            ));
        }
    }

    #[test]
    fn completion_history_is_bounded_even_across_large_sequence_jumps() {
        let mut finished = FinishedFrames::default();
        finished.record(0);
        finished.record(u64::MAX);
        let oldest = u64::MAX - MAX_REORDER_FRAMES as u64;
        assert!(finished.rejects_new_header(u64::MAX));
        assert!(!finished.rejects_new_header(oldest));
        assert!(finished.rejects_new_header(oldest - 1));
        finished.record(oldest);
        finished.record(0);
        assert!(finished.rejects_new_header(oldest));
        assert!(!finished.rejects_new_header(oldest + 1));
    }

    #[test]
    fn later_completions_do_not_pin_watches_or_evict_an_ongoing_keyframe() {
        let mut set = FrameSet::new(Duration::from_millis(60), Duration::from_secs(1));
        let (mut frame, plan, shards) = make_frame(0, &[3; 1024]);
        let header = plan.header(0, 1, frame.payload_len);
        let now = Instant::now();
        let waiting = set.register_header(&frame, &header, now).unwrap();
        frame.flags = 0;
        for seq in 1..=2 * MAX_TRACKED_FRAMES as u64 {
            frame.seq = seq;
            assert!(matches!(
                set.deposit_at(frame.clone(), header.clone(), 0, shards[0].clone(), now),
                Deposit::Ready {
                    evicted_break: None,
                    ..
                }
            ));
            assert_eq!(set.frames.len(), 1);
        }
        assert!(!*waiting.closed.borrow());
        frame.seq = 0;
        frame.flags = FLAG_KEYFRAME;
        assert!(matches!(
            set.deposit_at(frame, header, 0, shards[0].clone(), now),
            Deposit::Ready { seq: 0, .. }
        ));
        assert!(*waiting.closed.borrow());
        assert!(set.frames.is_empty());
        assert!(set.closed_signal(0).is_none());
    }

    #[test]
    fn a_registered_keyframe_can_finish_after_a_newer_frame_even_with_no_initial_data() {
        let mut set = FrameSet::new(Duration::from_millis(60), Duration::from_secs(1));
        let (key, plan, shards) = make_frame(1, &[7; 2048]);
        let stripe = plan.header(0, 2, key.payload_len);
        let now = Instant::now();
        let first = set.register_header(&key, &stripe, now).unwrap();
        assert!(first.first);
        assert_eq!(set.frames[&1].slots.capacity(), 0);

        let mut next = key.clone();
        next.seq = 2;
        next.flags = 0;
        let h = plan.header(0, 1, next.payload_len);
        let later = set
            .register_header(&next, &h, now + Duration::from_millis(15))
            .unwrap();
        assert_eq!(later.gap_break, None);
        assert!(matches!(
            set.deposit_registered(2, 0, shards[0].clone(), None),
            Deposit::Pending { first: false, .. }
        ));
        assert!(matches!(
            set.deposit_registered(2, 1, shards[1].clone(), None),
            Deposit::Ready { seq: 2, .. }
        ));
        assert!(*later.closed.borrow());
        assert!(!*first.closed.borrow());

        let other = plan.header(1, 2, key.payload_len);
        let second = set
            .register_header(&key, &other, now + Duration::from_millis(35))
            .unwrap();
        assert!(!second.first);
        assert_eq!(first.header_ns, monotonic_ns_at(now));
        assert_eq!(second.header_ns, first.header_ns);
        assert_eq!(set.frames[&1].deadline, now + Duration::from_secs(1));
        assert!(matches!(
            set.deposit_registered(1, 0, shards[0].clone(), None),
            Deposit::Pending { .. }
        ));
        assert!(matches!(
            set.deposit_registered(1, 1, shards[1].clone(), None),
            Deposit::Ready { seq: 1, .. }
        ));
        assert!(*first.closed.borrow() && *second.closed.borrow());
    }

    #[test]
    fn a_frame_without_payload_expires_once_at_its_first_header_deadline() {
        let normal = Duration::from_millis(60);
        let key = Duration::from_secs(1);
        let (mut frame, plan, bytes) = make_frame(7, &[7; 2048]);
        let h = plan.header(0, 1, frame.payload_len);
        let now = Instant::now();
        for (flags, deadline) in [(0, normal), (FLAG_KEYFRAME, key)] {
            let mut set = FrameSet::new(normal, key);
            frame.flags = flags;
            let first = set.register_header(&frame, &h, now).unwrap();
            let before = now + deadline - Duration::from_nanos(1);
            let duplicate = set.register_header(&frame, &h, before).unwrap();
            assert!(!duplicate.first);
            assert_eq!(set.abandon_if_due(before), None);
            assert_eq!(set.abandon_if_due(now + deadline), Some((7, false)));
            assert_eq!(set.abandon_if_due(now + deadline), None);
            assert!(*first.closed.borrow() && *duplicate.closed.borrow());
            assert!(matches!(
                set.deposit_registered(7, 0, bytes[0].clone(), None),
                Deposit::Finished
            ));
            assert!(matches!(
                set.register_header(&frame, &h, now + deadline),
                Err(HeaderError::Finished)
            ));
        }
    }

    #[test]
    fn header_only_frames_share_the_frame_cap_and_refuse_conflicting_headers() {
        let mut set = FrameSet::new(Duration::from_millis(60), Duration::from_secs(1));
        let (mut frame, plan, _) = make_frame(4, &[2; 2048]);
        let h = plan.header(0, 1, frame.payload_len);
        let now = Instant::now();
        let mut invalid = h.clone();
        invalid.last_bytes = 0;
        assert!(matches!(
            set.register_header(&frame, &invalid, now),
            Err(HeaderError::Refused)
        ));
        assert!(set.frames.is_empty());
        assert_eq!(set.last_accepted_seq, None);
        let oldest = set.register_header(&frame, &h, now).unwrap();
        frame.flags = 0;
        assert!(matches!(
            set.register_header(&frame, &h, now),
            Err(HeaderError::Refused)
        ));
        for i in 1..=MAX_TRACKED_FRAMES {
            frame.seq = 4 + i as u64 * 2;
            let r = set.register_header(&frame, &h, now).unwrap();
            assert_eq!(r.evicted_break, (i == MAX_TRACKED_FRAMES).then_some(4));
        }
        assert!(*oldest.closed.borrow());
        assert_eq!(set.frames.len(), MAX_TRACKED_FRAMES);
        assert!(set.frames.values().all(|s| s.slots.capacity() == 0));
    }

    #[test]
    fn finished_frames_release_slots_and_watchers_without_skipping_older_repairs() {
        let mut set = FrameSet::new(Duration::from_millis(60), Duration::from_secs(1));
        let (mut frame, plan, shards) = make_frame(1, &[7; 2048]);
        let header = plan.header(0, 1, frame.payload_len);
        let watch = set.closed_signal(1).unwrap();
        let pending = set.closed_signal(0).unwrap();
        set.deposit(frame.clone(), header.clone(), 0, shards[0].clone());
        frame.seq = 2;
        for (index, shard) in shards.iter().take(2).enumerate() {
            set.deposit(frame.clone(), header.clone(), index, shard.clone());
        }
        assert!(!*watch.borrow());
        assert!(set.closed_signal(2).is_none());
        frame.seq = 1;
        assert!(matches!(
            set.deposit(frame.clone(), header.clone(), 1, shards[1].clone()),
            Deposit::Ready { .. }
        ));
        assert!(*watch.borrow() && *pending.borrow());
        for seq in 3..=260 {
            frame.seq = seq;
            for (index, shard) in shards.iter().take(2).enumerate() {
                set.deposit(frame.clone(), header.clone(), index, shard.clone());
            }
            assert!(set.frames.is_empty());
            assert!(set.pending_closed.is_empty());
            assert!(set.closed_signal(seq).is_none());
        }
    }

    #[test]
    fn truncated_data_slots_cannot_assemble_a_partial_payload() {
        let (frame, plan, data) = make_frame(1, &[3; 2048]);
        let h = plan.header(0, 1, frame.payload_len);
        assert!(assemble_payload(&h, &frame, &[Some(data[0].clone())]).is_none());
    }

    #[test]
    fn k_read_shards_complete_a_frame_without_parity() {
        let payload: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
        let (frame, plan, shards) = make_frame(1, &payload);
        let mut set = FrameSet::new(Duration::from_millis(20), Duration::from_millis(20));
        let k = plan.k as usize;
        let mut ready = None;
        for (i, data) in shards.iter().enumerate().take(k) {
            let h = plan.header(0, 1, payload.len() as u32);
            let slice = data[..h.shard_len(i)].to_vec();
            if let Deposit::Ready {
                shards,
                header,
                frame,
                used_parity,
                ..
            } = set.deposit(frame.clone(), h, i, slice)
            {
                ready = Some((shards, header, frame, used_parity));
            }
        }
        let (shards, h, f, used_parity) = ready.expect("must complete on k data shards");
        assert!(!used_parity);
        assert_eq!(assemble_payload(&h, &f, &shards).unwrap(), payload);
    }

    #[test]
    fn a_lost_data_shard_is_reconstructed_from_parity() {
        let payload: Vec<u8> = (0..4096u32).map(|i| (i * 7 % 253) as u8).collect();
        let (frame, plan, shards) = make_frame(2, &payload);
        let mut set = FrameSet::new(Duration::from_millis(20), Duration::from_millis(20));
        let k = plan.k as usize;
        let mut ready = None;
        for i in 1..=k {
            let h = plan.header(0, 1, payload.len() as u32);
            let slice = shards[i][..h.shard_len(i)].to_vec();
            if let Deposit::Ready {
                shards,
                header,
                frame,
                used_parity,
                ..
            } = set.deposit(frame.clone(), h, i, slice)
            {
                ready = Some((shards, header, frame, used_parity));
            }
        }
        let (mut got, h, f, used_parity) = ready.expect("must complete using parity");
        assert!(used_parity);
        FecCodec::new()
            .reconstruct_data(h.k as usize, h.m as usize, &mut got)
            .unwrap();
        assert_eq!(assemble_payload(&h, &f, &got).unwrap(), payload);
    }

    #[test]
    fn the_reconstructed_length_is_checked_against_the_frame_header() {
        let payload = vec![1u8; 4000];
        let (frame, plan, shards) = make_frame(3, &payload);
        let mut bad_header = plan.header(0, 1, payload.len() as u32);
        bad_header.last_bytes = bad_header.last_bytes.saturating_sub(1);
        let opts: Vec<_> = shards.into_iter().map(Some).collect();
        assert!(assemble_payload(&bad_header, &frame, &opts).is_none());
    }

    #[test]
    fn a_shorter_last_shard_round_trips() {
        let payload: Vec<u8> = (0..3501u32).map(|i| (i % 199) as u8).collect();
        let (frame, plan, shards) = make_frame(4, &payload);
        let h = plan.header(0, 1, payload.len() as u32);
        assert!(h.last_bytes < u32::from(h.shard_bytes));
        let mut set = FrameSet::new(Duration::from_millis(20), Duration::from_millis(20));
        let mut got = None;
        for (i, s) in shards.iter().enumerate().take(h.k as usize) {
            if let Deposit::Ready { shards, .. } =
                set.deposit(frame.clone(), h.clone(), i, s[..h.shard_len(i)].to_vec())
            {
                got = Some(shards);
            }
        }
        assert_eq!(
            assemble_payload(&h, &frame, &got.unwrap()).unwrap(),
            payload
        );
    }

    #[test]
    fn an_abandoned_frame_does_not_wait_past_its_deadline_and_classifies_holed_vs_starved() {
        let payload = vec![2u8; 4096];
        let (f1, p1, s1) = make_frame(10, &payload);
        let h1 = p1.header(0, 1, payload.len() as u32);
        let mut set = FrameSet::new(Duration::from_millis(20), Duration::from_millis(20));
        let t0 = Instant::now();
        // k=4, m=1 (total 5). Deposit 3 -> 3*2 >= 5 -> holed.
        for (i, s) in s1.iter().enumerate().take(3) {
            set.deposit_at(f1.clone(), h1.clone(), i, s[..h1.shard_len(i)].to_vec(), t0);
        }
        assert!(set.abandon_if_due(t0 + Duration::from_millis(10)).is_none());
        assert_eq!(
            set.abandon_if_due(t0 + Duration::from_millis(25)),
            Some((10, true))
        );
        // Late stripe on abandoned frame is Finished.
        assert!(matches!(
            set.deposit_at(f1, h1.clone(), 3, s1[3][..h1.shard_len(3)].to_vec(), t0),
            Deposit::Finished
        ));

        let (f2, p2, s2) = make_frame(11, &payload);
        let h2 = p2.header(0, 1, payload.len() as u32);
        // Deposit 2 -> 2*2 < 5 -> starved.
        for (i, s) in s2.iter().enumerate().take(2) {
            set.deposit_at(f2.clone(), h2.clone(), i, s[..h2.shard_len(i)].to_vec(), t0);
        }
        assert_eq!(
            set.abandon_if_due(t0 + Duration::from_millis(25)),
            Some((11, false))
        );
    }

    #[test]
    fn a_shard_header_that_lies_about_the_frame_is_refused() {
        let payload = vec![3u8; 4096];
        let (frame, plan, shards) = make_frame(20, &payload);
        let mut bad = plan.header(0, 1, payload.len() as u32);
        bad.last_bytes += 1;
        let mut set = FrameSet::new(Duration::from_millis(20), Duration::from_millis(20));
        assert!(matches!(
            set.deposit(frame, bad, 0, shards[0].clone()),
            Deposit::Refused
        ));
    }

    #[test]
    fn evicting_an_in_progress_frame_reports_evicted_break() {
        let payload = vec![4u8; 4096];
        let mut set = FrameSet::new(Duration::from_secs(10), Duration::from_secs(10));
        let mut evicted = None;
        for seq in 1..=(MAX_TRACKED_FRAMES as u64 + 1) {
            let (frame, plan, shards) = make_frame(seq, &payload);
            let h = plan.header(0, 1, payload.len() as u32);
            match set.deposit(frame, h.clone(), 0, shards[0][..h.shard_len(0)].to_vec()) {
                Deposit::Pending { evicted_break, .. } | Deposit::Ready { evicted_break, .. } => {
                    if evicted_break.is_some() {
                        evicted = evicted_break;
                    }
                }
                _ => panic!("expected pending or ready deposit"),
            }
        }
        assert_eq!(evicted, Some(1));
    }
}
