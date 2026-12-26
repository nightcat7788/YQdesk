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

use tokio::sync::watch;
use tracing::{debug, warn};

use crate::clock::monotonic_ns;
use crate::media::fec::FecCodec;
use crate::media::recv::{CompleteFrame, Pipeline, codec_matches};
use crate::protocol::{Codec, FrameHeader, MAX_TOTAL_SHARDS, ShardHeader};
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

/// Per-sequence shard assembly ledger.
pub struct FrameSet {
    frame_deadline: Duration,
    keyframe_deadline: Duration,
    finished_up_to: Option<u64>,
    last_accepted_seq: Option<u64>,
    frames: HashMap<u64, FrameState>,
    pending_closed: HashMap<u64, (watch::Sender<bool>, watch::Receiver<bool>)>,
}

impl FrameSet {
    pub fn new(frame_deadline: Duration, keyframe_deadline: Duration) -> Self {
        Self {
            frame_deadline,
            keyframe_deadline,
            finished_up_to: None,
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

    pub fn deposit_at(
        &mut self,
        frame: FrameHeader,
        shard: ShardHeader,
        index: usize,
        bytes: Vec<u8>,
        now: Instant,
    ) -> Deposit {
        if !shard.is_valid()
            || !shard.matches_frame(&frame)
            || frame.validate_video_bounds().is_err()
            || u64::from(frame.payload_len) > MAX_PAYLOAD_LEN as u64
            || shard.total_shards() > MAX_TOTAL_SHARDS
            || index >= shard.total_shards()
            || bytes.len() != shard.shard_len(index)
        {
            return Deposit::Refused;
        }
        let seq = frame.seq;
        if self.finished_up_to.is_some_and(|done| seq <= done) {
            return Deposit::Finished;
        }
        if let Some(existing) = self.frames.get(&seq) {
            if existing.state != FrameOutcome::InProgress {
                return Deposit::Finished;
            }
            if existing.shard.k != shard.k
                || existing.shard.m != shard.m
                || existing.shard.shard_bytes != shard.shard_bytes
                || existing.shard.last_bytes != shard.last_bytes
                || existing.frame.payload_len != frame.payload_len
            {
                return Deposit::Refused;
            }
        }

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
            let budget = if frame.is_keyframe() {
                self.keyframe_deadline
            } else {
                self.frame_deadline
            };
            let (closed_tx, closed) = pre_closed.unwrap_or_else(|| watch::channel(false));
            FrameState {
                frame: frame.clone(),
                shard: shard.clone(),
                slots: vec![None; shard.total_shards()],
                present: 0,
                parity_bytes: 0,
                deadline: now + budget,
                closed_tx,
                closed,
                state: FrameOutcome::InProgress,
            }
        });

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

        let mut result = if entry.present >= k {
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
                evicted_break: None,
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
                evicted_break: None,
                closed: entry.closed.clone(),
            }
        };
        let evicted = self.evict_overflow();
        match &mut result {
            Deposit::Ready { evicted_break, .. } | Deposit::Pending { evicted_break, .. } => {
                *evicted_break = evicted;
            }
            Deposit::Finished | Deposit::Refused => {}
        }
        result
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
        if self.finished_up_to.is_some_and(|done| seq <= done) {
            return None;
        }
        if let Some(state) = self.frames.get(&seq) {
            if state.state != FrameOutcome::InProgress {
                return None;
            }
            return Some(state.closed.clone());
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
        // Never jump `finished_up_to` past an older still-in-progress frame
        // (e.g. a small P-frame finishing ahead of a large keyframe).
        let has_older_in_progress = self
            .frames
            .iter()
            .any(|(&k, s)| k < seq && s.state == FrameOutcome::InProgress);
        if has_older_in_progress {
            return;
        }
        self.finished_up_to = Some(self.finished_up_to.map_or(seq, |prev| prev.max(seq)));
        let stale: Vec<u64> = self
            .pending_closed
            .keys()
            .copied()
            .filter(|&pending| pending <= seq)
            .collect();
        for pending in stale {
            if let Some((tx, _)) = self.pending_closed.remove(&pending) {
                let _ = tx.send(true);
            }
        }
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
    if expected != frame.payload_len as usize {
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
    let mut ticker = tokio::time::interval(SWEEP_INTERVAL);
    loop {
        let item = tokio::select! {
            res = session.next_shard_stream() => res,
            _ = ticker.tick() => {
                sweep_overdue(&set, &pipeline);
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
        if stream.frame.validate_video_bounds().is_err() {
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
        let seq = stream.frame.seq;
        // Register the frame state synchronously on the first stripe so a
        // wholly-lost earlier frame triggers a gap break promptly and late
        // stripes for finished frames stop immediately.
        let closed_opt = {
            let mut guard = set.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.closed_signal(seq)
        };
        let Some(existing_closed) = closed_opt else {
            let _ = stream.recv.stop(0u32.into());
            continue;
        };
        let set_cloned = Arc::clone(&set);
        let pipeline_cloned = Arc::clone(&pipeline);
        let codec_cloned = Arc::clone(&codec);
        let mut stop_cloned = stop_rx.clone();
        tokio::spawn(async move {
            let indices = crate::protocol::shards_on_stripe(
                stream.shard.total_shards(),
                stream.shard.stripes,
                stream.shard.stripe,
            );
            let mut closed_rx = existing_closed;
            for index in indices {
                if *closed_rx.borrow() || *stop_cloned.borrow() {
                    let _ = stream.recv.stop(0u32.into());
                    return;
                }
                let len = stream.shard.shard_len(index);
                let mut buf = vec![0u8; len];
                let read = tokio::select! {
                    r = stream.recv.read_exact(&mut buf) => r,
                    _ = closed_rx.changed() => {
                        let _ = stream.recv.stop(0u32.into());
                        return;
                    }
                    _ = stop_cloned.changed() => {
                        let _ = stream.recv.stop(0u32.into());
                        return;
                    }
                };
                if read.is_err() {
                    let _ = stream.recv.stop(0u32.into());
                    return;
                }
                let deposit = {
                    let mut guard = set_cloned
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    guard.deposit(stream.frame.clone(), stream.shard.clone(), index, buf)
                };
                match deposit {
                    Deposit::Pending {
                        first,
                        gap_break: _,
                        evicted_break,
                        closed,
                    } => {
                        if first {
                            note_first_shard(&pipeline_cloned, seq, stream.frame.is_keyframe());
                        }
                        if let Some(evicted_seq) = evicted_break {
                            pipeline_cloned.break_sync(evicted_seq);
                        }
                        closed_rx = closed;
                    }
                    Deposit::Ready {
                        seq,
                        first,
                        gap_break: _,
                        evicted_break,
                        mut shards,
                        header,
                        frame,
                        parity_bytes,
                        used_parity,
                    } => {
                        if first {
                            note_first_shard(&pipeline_cloned, seq, frame.is_keyframe());
                        }
                        if let Some(evicted_seq) = evicted_break {
                            pipeline_cloned.break_sync(evicted_seq);
                        }
                        let _ = stream.recv.stop(0u32.into());
                        let k = header.k as usize;
                        let m = header.m as usize;
                        let codec_job = Arc::clone(&codec_cloned);
                        let reconstructed = tokio::task::spawn_blocking(move || {
                            if used_parity {
                                codec_job.reconstruct_data(k, m, &mut shards)?;
                            }
                            Ok::<_, crate::media::fec::FecError>(shards)
                        })
                        .await;
                        let Ok(Ok(shards)) = reconstructed else {
                            warn!(seq, "fec reconstruction failed");
                            pipeline_cloned.late.fetch_add(1, Ordering::Relaxed);
                            pipeline_cloned.late_holed.fetch_add(1, Ordering::Relaxed);
                            pipeline_cloned.break_sync(seq.saturating_sub(1));
                            return;
                        };
                        let Some(payload) = assemble_payload(&header, &frame, &shards) else {
                            warn!(seq, "fec payload failed length verification");
                            pipeline_cloned.late.fetch_add(1, Ordering::Relaxed);
                            pipeline_cloned.late_holed.fetch_add(1, Ordering::Relaxed);
                            pipeline_cloned.break_sync(seq.saturating_sub(1));
                            return;
                        };
                        let payload_len = payload.len() as u64;
                        {
                            let mut guard = set_cloned
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            guard.complete(seq, used_parity);
                        }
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
                        let recv_done_ns = monotonic_ns();
                        let evicted = pipeline_cloned.complete.put(CompleteFrame {
                            coded: crate::platform::CodedFrame {
                                header: frame,
                                data: payload,
                            },
                            header_ns: recv_done_ns,
                            recv_done_ns,
                        });
                        if evicted.is_some() {
                            pipeline_cloned.break_sync(seq.saturating_sub(1));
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

fn note_first_shard(pipeline: &Pipeline, seq: u64, is_keyframe: bool) {
    pipeline.received.fetch_add(1, Ordering::Relaxed);
    pipeline.record_accepted_seq(seq, is_keyframe);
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
