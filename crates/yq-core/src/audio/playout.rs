//! The audio playout buffer and the A/V sync policy — spec M10 in one file.
//!
//! Sound is never ahead of the picture and at most `late_grace_ms` (40 ms)
//! behind it, whatever the picture's latency is. Every method takes `now_ns`
//! on the controller's timeline: the module is pure logic — no threads, no
//! network, no codec. The receiver task converts wire payloads into decoded
//! [`AudioFrame`]s (the codec sits between the wire and this buffer) and
//! feeds them here; a frame's playout point is its converted capture time
//! plus the target delay
//!
//! ```text
//! D = max(clamp(glass_to_glass + margin, target_min, target_max),
//!         glass_to_glass + margin)
//! ```
//!
//! The upper bound only squeezes the margin part: D never drops below
//! glass-to-glass + margin, so a slow link makes the buffer grow with the
//! video latency instead of letting sound lead the picture, and "late on
//! arrival" drops plus the ring's occupancy cap keep that growth bounded.
//! An underflow deepens D by `underflow_step_ms` (one raise per 5 s
//! cooldown); after five quiet seconds the boost decays a step per second.
//! Sustained output lag can withdraw a step sooner. Only whole steps
//! fitting inside `late_grace_ms − margin_ms` are
//! taken. Leave the remainder for dispatch latency.
//!
//! Each frame's schedule is frozen when it is offered: the slot keeps the
//! target it was offered with, and its play point and expiry are computed
//! from that, never from the current target. A beat that lowers the video
//! latency therefore applies only to frames offered after it — the buffer
//! drains at the old, safe schedule while fresh frames take the new,
//! tighter one. This is what keeps M10 true against the *physical* picture
//! when the estimate steps down fast: frames captured in the transition
//! band have pictures whose actual glass-to-glass is still between the old
//! and the new value, and no estimate fed after the fact may pull their
//! sound ahead of those pictures (the `ahead_frames` tripwire and the
//! bench are both computed from the fed estimate and cannot see it). A
//! rising beat can consume the entire margin of a queued frame. Wait for
//! its picture in that case, keeping its original expiry and adding no
//! second margin. During recovery, if the frontier frame itself is
//! lost after such a step, the concealment window releases no later than
//! the first resident's play point, so the stream re-joins the fresh
//! schedule instead of pacing at the stale one forever.
//!
//! The consumer contract: the receiver calls [`AudioPlayout::due`] on a
//! steady cadence (2 ms in the product). The buffer's bounds assume that
//! cadence — frames already past their deadline are dropped at the next
//! `due`, so the ring holds only frames from the last deadline window plus
//! whatever arrived since.

use std::collections::VecDeque;

use crate::audio::AudioFrame;
use crate::protocol::AudioFormat;

/// The underflow cooldown — five seconds, the plan's window inside which
/// consecutive underflows raise D at most one step. The same five seconds is
/// the quiet period the boost's decay waits for.
const UNDERFLOW_COOLDOWN_NS: u64 = 5_000_000_000;

/// The baseline target before the first video-latency beat arrives: 60 ms,
/// the plan's startup value that keeps the first second of audio from
/// running ahead of a picture whose latency is not known yet. It holds any
/// glass-to-glass up to 60 ms outright; between 45 ms (60 minus the 15 ms
/// margin) and 60 ms the audio sits closer to the picture than the margin
/// wants — lagging by less than the margin, never leading — and above
/// 60 ms a link already that slow leads its picture, with `g2g_ns` still
/// `None` so the `ahead_frames` tripwire cannot see it. The receiver
/// therefore must feed the video-latency watch's *current* value once
/// before the first offer and on every change thereafter — the watch's
/// "on change" notification alone does not cover the value the link
/// already has when the session starts.
const STARTUP_TARGET_NS: u64 = 60_000_000;

/// Absolute ring occupancy bound in frames. Honest traffic holds about
/// (D + grace) / frame + a few slots; a stalled consumer or a peer sending
/// stamps far in the future cannot grow the buffer past this — the oldest
/// audio gives way first, which is the plan's "catch up by dropping
/// frames". A span-based depth bound cannot be applied at offer time: the
/// plan's own tests batch offers before draining, so occupancy (not span)
/// is what this module bounds.
const RING_FRAME_CAP: usize = 256;

/// How many played frames keep a `behind_ms_p50` history: bounded memory —
/// the p50 is computed over the most recent window only.
const BEHIND_SAMPLE_CAP: usize = 128;

/// PLC (`Missing`) emissions per `due()` call before the play frontier jumps
/// to what the buffer actually holds: bounds one call's output when the
/// clock jumps or a long starvation is caught up in a single step.
///
/// The wait that precedes each emission: a missing slot turns to `Missing`
/// only after its full deadline (`capture + target + late_grace`) — or,
/// when the ring already holds a resident, no later than that resident's
/// own play point, whichever comes first. The wait lets a late datagram or
/// the redundancy copy rescue the slot first; the resident bound keeps a
/// stale-high frontier target (a fast down-step with the frontier frame
/// itself lost) from holding the stream past its residents' own schedule.
/// The cost: on a true double loss the concealed frame plays up to
/// `margin + boost + late_grace` (≈ 55–80 ms with the default config)
/// behind its picture, and `behind_ms_p50` never sees that lag — it
/// samples played frames only. This is the plan's deliberate trade (the
/// plan does not pin the wait), but the concealment lag is unaudited;
/// whether a shorter wait (`play + frame_ms`, enough for the redundancy
/// copy) beats the full-grace wait is decided by the formal-measurement
/// runs on a real link, not retuned here.
const MISSING_RESYNC_CAP: u32 = 250;

const NS_PER_MS: u64 = 1_000_000;

const NS_PER_S: u64 = 1_000_000_000;

/// The playout policy's tunables. The defaults are the plan's numbers.
pub struct PlayoutConfig {
    /// Floor of the target delay D (two frames of jitter margin).
    pub target_min_ms: u32,
    /// Ceiling for the margin part: only the part of D above
    /// glass-to-glass + margin is squeezed toward this; D itself is never
    /// pressed below glass-to-glass + margin (never ahead at any buffer
    /// ceiling).
    pub target_max_ms: u32,
    /// How far behind the picture the sound should sit (<= 40).
    pub margin_ms: u32,
    /// M10's "no more than 40 ms behind" enforcement point: a frame whose
    /// deadline (`capture + D + late_grace`) has passed is dropped on
    /// arrival, never queued.
    pub late_grace_ms: u32,
    /// How much one underflow deepens D.
    pub underflow_step_ms: u32,
}

impl Default for PlayoutConfig {
    fn default() -> Self {
        Self {
            target_min_ms: 40,
            target_max_ms: 120,
            margin_ms: 15,
            late_grace_ms: 40,
            underflow_step_ms: 20,
        }
    }
}

/// Counters the bench and the receiver's stats handle read.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AudioStats {
    pub played: u64,
    pub concealed_dup: u64,
    pub concealed_plc: u64,
    /// Slots the wire side's own PLC filled: the receiver decodes a gap the
    /// redundancy cannot cover with empty-payload decodes and offers the
    /// output through the backfill path (Task 6's review SF-2) — counted
    /// here, where it is filled, not folded into `concealed_dup`.
    pub concealed_wire_plc: u64,
    pub dropped_late: u64,
    /// Disjoint parts of dropped_late, including the original overflow count.
    pub late_on_arrival: u64,
    pub expired_in_queue: u64,
    pub ring_overflow: u64,
    /// Frames dropped at a full offer channel between the receiver's two
    /// tasks (Task 6's review N-1): the designed catch-up-by-dropping, made
    /// visible so `frames_sent − played − dropped_late` has no unexplained
    /// hole.
    pub channel_full_drops: u64,
    pub underflows: u64,
    /// Play point − picture presentation point (estimate), median over the
    /// recent window.
    pub behind_ms_p50: Option<u64>,
    /// Structurally always 0 (a frame is emitted only at or after its
    /// presentation point); this counts as a tripwire in case that ever
    /// breaks.
    pub ahead_frames: u64,
}

/// What `due()` hands out in play order. `Missing` asks the caller to run
/// the codec's PLC (or a silent frame) for that one slot.
pub enum PlayoutItem {
    Frame(AudioFrame),
    Missing { seq: u32, t_ns: u64 },
}

/// One ring slot: the decoded frame, its converted capture time (the
/// controller-timeline value every deadline is computed from), and the
/// target delay frozen when the frame was offered.
struct Slot {
    frame: AudioFrame,
    t_ns: u64,
    /// The offer-time target fixes the earliest permitted play point and
    /// the expiry. A newer picture estimate may delay playback within that
    /// window, but cannot pull this frame earlier.
    target_ns: u64,
}

/// The jitter buffer and the sync policy. All state is private; every
/// decision is a pure function of the state and the `now_ns` argument, so
/// tests advance a fake clock by hand.
pub struct AudioPlayout {
    // The config, pre-converted to ns once so no arithmetic below can
    // overflow a u32.
    min_ns: u64,
    max_ns: u64,
    margin_ns: u64,
    grace_ns: u64,
    step_ns: u64,
    frame_ns: u64,
    frame_samples: usize,
    // Inputs fed by the receiver: the ClockSync view and the video's
    // glass-to-glass p50.
    offset_ns: i64,
    g2g_ns: Option<u64>,
    // The target delay: `base_ns` is recomputed from g2g on every beat,
    // `extra_ns` is the underflow boost on top (recomputing never clears it).
    base_ns: u64,
    extra_ns: u64,
    cooldown_until_ns: u64,
    decay_anchor_ns: Option<u64>,
    // Predicted end of successfully submitted PCM, including burst writes.
    sink_until_ns: Option<u64>,
    // Silence already written while the frontier was waiting for RED.
    // Keep the deadline and concealment counters independent of device I/O.
    silence_through: Option<u32>,
    // The buffer: slots ordered by seq; `next_seq`/`next_t_ns` is the play
    // frontier (the slot due next and its predicted capture time).
    // `frontier_target_ns` is the target the frontier's own schedule uses
    // while its slot is absent — the offer-time target of whatever last
    // advanced the frontier — so a step cannot pull a Missing prediction
    // earlier than the stream around it either. A stale-high value (a
    // down-step with the frontier frame itself lost) is bounded in `due` by
    // the first resident's play point, so "later" cannot wedge the stream.
    ring: VecDeque<Slot>,
    next_seq: u32,
    next_t_ns: u64,
    frontier_target_ns: u64,
    anchored: bool,
    last_offered_seq: Option<u32>,
    // Stats.
    played: u64,
    concealed_dup: u64,
    concealed_plc: u64,
    concealed_wire_plc: u64,
    dropped_late: u64,
    late_on_arrival: u64,
    ring_overflow: u64,
    underflows: u64,
    ahead_frames: u64,
    behind_samples: VecDeque<u64>,
}

impl AudioPlayout {
    pub fn new(cfg: PlayoutConfig, format: AudioFormat) -> Self {
        Self {
            min_ns: u64::from(cfg.target_min_ms) * NS_PER_MS,
            max_ns: u64::from(cfg.target_max_ms) * NS_PER_MS,
            margin_ns: u64::from(cfg.margin_ms) * NS_PER_MS,
            grace_ns: u64::from(cfg.late_grace_ms) * NS_PER_MS,
            step_ns: u64::from(cfg.underflow_step_ms) * NS_PER_MS,
            frame_ns: u64::from(format.frame_ms) * NS_PER_MS,
            frame_samples: format
                .samples_per_frame()
                .saturating_mul(usize::from(format.channels)),
            offset_ns: 0,
            g2g_ns: None,
            base_ns: STARTUP_TARGET_NS,
            extra_ns: 0,
            cooldown_until_ns: 0,
            decay_anchor_ns: None,
            sink_until_ns: None,
            silence_through: None,
            ring: VecDeque::new(),
            next_seq: 0,
            next_t_ns: 0,
            frontier_target_ns: STARTUP_TARGET_NS,
            anchored: false,
            last_offered_seq: None,
            played: 0,
            concealed_dup: 0,
            concealed_plc: 0,
            concealed_wire_plc: 0,
            dropped_late: 0,
            late_on_arrival: 0,
            ring_overflow: 0,
            underflows: 0,
            ahead_frames: 0,
            behind_samples: VecDeque::new(),
        }
    }

    /// Feeds the session clock's latest view. `offset_ns` is the controlled
    /// clock minus the controller clock: a frame's capture time on this
    /// timeline is `frame.t_ns − offset`. Before the first estimate the
    /// offset counts as 0; the `rtt_ns` view is carried for the receiver's
    /// diagnostics.
    pub fn set_offset_ns(&mut self, offset_ns: Option<i64>, _rtt_ns: Option<u64>) {
        self.offset_ns = offset_ns.unwrap_or(0);
    }

    /// Feeds one video glass-to-glass beat (ns). Recomputes the baseline
    /// target from the plan's formula; the underflow boost is untouched —
    /// recomputing only changes the baseline, never clears the boost. The
    /// new baseline applies to frames offered after this call: frames
    /// already in the buffer keep the target they were frozen with (see
    /// [`Slot::target_ns`]).
    pub fn set_video_latency_ns(&mut self, glass_to_glass_ns: u64) {
        self.g2g_ns = Some(glass_to_glass_ns);
        self.recompute_base();
    }

    pub fn offer(&mut self, frame: AudioFrame, now_ns: u64) {
        self.offer_kind(frame, now_ns, false);
    }

    /// Offers one wire-side PLC reconstruction: the receiver decodes a gap
    /// slot the redundancy could not cover with an empty-payload decode and
    /// hands the samples over as a frame (Task 6's review SF-2). The
    /// mechanics are [`Self::offer`]'s; a backfill counts in
    /// [`AudioStats::concealed_wire_plc`] instead of `concealed_dup`, so a
    /// concealed gap is counted where it is filled and the two
    /// concealment kinds stay distinguishable. Offer these **after** the
    /// main frame and the prev reconstruction, in descending sequence
    /// order — ascending would land the first reconstruction on the
    /// frontier, where the backfill branch (and with it the count) never
    /// fires.
    pub fn offer_plc(&mut self, frame: AudioFrame, now_ns: u64) {
        self.offer_kind(frame, now_ns, true);
    }

    fn offer_kind(&mut self, frame: AudioFrame, now_ns: u64, wire_plc: bool) {
        self.apply_decay(now_ns);
        let t_ns = self.convert(frame.t_ns);
        // The frame freezes the current target: the arrival deadline below
        // and the slot's later play point in `due` are the same schedule.
        let target_ns = self.target_ns();
        // Past its play deadline on arrival (`capture + D + late_grace`
        // already behind us): dropped, never queued — whatever its sequence
        // position, this counts as a late drop.
        let deadline = t_ns.saturating_add(target_ns).saturating_add(self.grace_ns);
        if now_ns > deadline {
            self.late_on_arrival += 1;
            self.dropped_late += 1;
            return;
        }
        // A frame from before the play frontier was already played or
        // already skipped as lost: a late frame is dropped, never played out
        // of order. Exception: when the ring is empty and this frame's
        // capture time is at or after `next_t_ns`, the sender suppressed
        // silence while `due()` kept advancing `next_seq` — re-anchor
        // instead of dropping the resumed audio forever.
        if self.anchored && seq_before(frame.seq, self.next_seq) {
            if self.ring.is_empty()
                && (t_ns >= self.next_t_ns
                    || self
                        .last_offered_seq
                        .is_some_and(|last| seq_after(frame.seq, last)))
            {
                self.anchored = false;
            } else {
                return;
            }
        }
        // An exact duplicate of a buffered frame: keep one. The ring holds
        // at most [`RING_FRAME_CAP`] slots, so this scan is bounded.
        if self.ring.iter().any(|s| s.frame.seq == frame.seq) {
            return;
        }
        // A long starvation or a clock jump can leave the frontier far
        // behind everything the peer now sends; re-anchor instead of
        // PLC-filling thousands of slots.
        if self.anchored
            && self.ring.is_empty()
            && frame.seq.wrapping_sub(self.next_seq) > MISSING_RESYNC_CAP
        {
            self.anchored = false;
        }
        // An arrival below the ring's newest seq is out of order. Under the
        // redundancy rule (every datagram repeats the previous frame) the
        // only such frames are the prev copies that fill a would-be loss:
        // count the concealment and slot it in sequence order. Pure
        // datagram reordering (n+1 arriving before n, nothing lost) is
        // indistinguishable from a prev-copy reconstruction here and is
        // counted as concealment too, so `concealed_dup` reads slightly
        // high on a reordering link — never low.
        let backfill = self.anchored
            && self
                .ring
                .back()
                .is_some_and(|b| seq_before(frame.seq, b.frame.seq));
        if !self.anchored {
            // The first frame ever (or a resync) anchors the play frontier.
            self.silence_through = None;
            self.next_seq = frame.seq;
            self.next_t_ns = t_ns;
            self.frontier_target_ns = target_ns;
            self.anchored = true;
            self.last_offered_seq = Some(frame.seq);
        } else if self
            .last_offered_seq
            .is_none_or(|prev| seq_after(frame.seq, prev))
        {
            self.last_offered_seq = Some(frame.seq);
        }
        if backfill {
            if wire_plc {
                self.concealed_wire_plc += 1;
            } else {
                self.concealed_dup += 1;
            }
            // The ring is ordered, so the walk stops at the first smaller
            // seq: `idx <= len` holds by construction and `idx − 1` stays in
            // range wherever `idx > 0`.
            let mut idx = self.ring.len();
            while idx > 0 && seq_before(frame.seq, self.ring[idx - 1].frame.seq) {
                idx -= 1;
            }
            self.ring.insert(
                idx,
                Slot {
                    frame,
                    t_ns,
                    target_ns,
                },
            );
        } else {
            if frame.seq == self.next_seq {
                // The frontier's own frame arrived: its stamp is
                // authoritative over the predicted one.
                self.next_t_ns = t_ns;
            }
            self.ring.push_back(Slot {
                frame,
                t_ns,
                target_ns,
            });
        }
        // Occupancy bound: one insert per offer, so one pop restores the cap.
        if self.ring.len() > RING_FRAME_CAP {
            self.ring_overflow += 1;
            self.pop_front_late();
        }
    }

    // A newer video estimate can exhaust the margin frozen at offer time.
    // Preserve the original floor on a down-step and never extend expiry.
    fn earliest_play_ns(&self, slot: &Slot) -> u64 {
        slot.t_ns
            .saturating_add(slot.target_ns.max(self.g2g_ns.unwrap_or(0)))
    }

    pub fn due(&mut self, now_ns: u64) -> Vec<PlayoutItem> {
        self.apply_decay(now_ns);
        if self
            .silence_through
            .is_some_and(|seq| seq_before(seq, self.next_seq))
        {
            self.silence_through = None;
        }
        let mut items = Vec::new();
        if !self.anchored {
            return items; // nothing is due before the first frame ever
        }
        let mut missing = 0u32;
        loop {
            // A resident past its deadline is dropped, never played late: a
            // stall between offer and due must not turn into a lag spike.
            // The deadline uses the slot's own frozen target.
            let expired = self.ring.front().is_some_and(|f| {
                now_ns
                    > f.t_ns
                        .saturating_add(f.target_ns)
                        .saturating_add(self.grace_ns)
            });
            if expired {
                // Never queue expired PCM or a backlog of silence before
                // ready audio. Only the last expired slot can fill a gap,
                // and only if a known resident leaves a whole period free.
                if items.is_empty()
                    && self.sink_empty(now_ns)
                    && let Some(slot) = self.ring.front()
                    && slot.frame.seq == self.next_seq
                    && self.ring.get(1).is_some_and(|next| {
                        self.earliest_play_ns(next) >= now_ns.saturating_add(self.frame_ns)
                    })
                    && self.missing_needs_write(slot.frame.seq)
                {
                    items.push(PlayoutItem::Missing {
                        seq: slot.frame.seq,
                        t_ns: slot.t_ns,
                    });
                    self.concealed_plc += 1;
                }
                self.pop_front_late();
                continue;
            }
            // The frontier's own frame, when buffered.
            if let Some(front) = self.ring.front()
                && front.frame.seq == self.next_seq
            {
                let play_ns = self.earliest_play_ns(front);
                let t_ns = front.t_ns;
                if now_ns < play_ns {
                    break; // nothing due yet, and nothing behind it either
                }
                if let Some(slot) = self.ring.pop_front() {
                    // Structural tripwire: emission happens at or after
                    // the presentation point, so this stays 0 by
                    // construction.
                    if now_ns < t_ns.saturating_add(self.g2g_ns.unwrap_or(0)) {
                        self.ahead_frames += 1;
                    }
                    self.record_behind(now_ns, t_ns);
                    self.played += 1;
                    self.next_seq = slot.frame.seq.wrapping_add(1);
                    self.next_t_ns = t_ns.saturating_add(self.frame_ns);
                    self.frontier_target_ns = slot.target_ns;
                    items.push(PlayoutItem::Frame(slot.frame));
                }
                continue;
            }
            // The frontier slot is absent (lost, or not arrived yet): it
            // turns into a PLC request only once its full deadline
            // (`capture + D + late_grace`) has passed. Until then a late
            // datagram or the redundancy copy may still fill the slot, so
            // the buffer waits out the whole late window before concealing.
            // The window is predicted with the frontier's frozen target, so
            // a falling beat cannot pull the concealment earlier than the
            // stream around it either — and it is capped by the first
            // resident's own play point: after a down-step with the
            // frontier frame itself lost, a stale-high frontier target must
            // not hold the stream past its residents. They expire on their
            // own frozen schedule behind the gap, and PLCs pace at the
            // stream's own rate — an unbounded stale window would conceal
            // the stream forever against pictures that have long moved on.
            // When the residents are of the frontier's own epoch (frozen at
            // or above the frontier target), the cap never fires before
            // them: the window releases no earlier than the first
            // resident's play point, so the no-early-concealment guarantee
            // stands exactly where it matters.
            let mut play_ns = self
                .next_t_ns
                .saturating_add(self.frontier_target_ns)
                .saturating_add(self.grace_ns);
            if let Some(front) = self.ring.front() {
                play_ns = play_ns.min(front.t_ns.saturating_add(front.target_ns));
            }
            if now_ns <= play_ns {
                break;
            }
            if missing >= MISSING_RESYNC_CAP {
                // An unplayably long gap: jump the frontier to what the
                // buffer actually holds instead of emitting thousands of
                // Missing items in one call.
                if let Some(front) = self.ring.front() {
                    self.next_seq = front.frame.seq;
                    self.next_t_ns = front.t_ns;
                    self.frontier_target_ns = front.target_ns;
                }
                break;
            }
            items.push(PlayoutItem::Missing {
                seq: self.next_seq,
                t_ns: self.next_t_ns,
            });
            self.concealed_plc += 1;
            missing += 1;
            self.next_seq = self.next_seq.wrapping_add(1);
            self.next_t_ns = self.next_t_ns.saturating_add(self.frame_ns);
        }
        items
    }

    /// Account for one successful frame write. A catch-up tick can submit
    /// several frames, each covering another device period.
    pub fn note_sink_write(&mut self, now_ns: u64) {
        let start = self.sink_until_ns.unwrap_or(now_ns).max(now_ns);
        self.sink_until_ns = Some(start.saturating_add(self.frame_ns));
    }

    /// Record a successful underflow fill. The next real frame is still
    /// eligible for recovery up to the original deadline.
    pub fn note_silence_write(&mut self, now_ns: u64) {
        self.note_sink_write(now_ns);
        let seq = self
            .silence_through
            .map_or(self.next_seq, |last| last.wrapping_add(1));
        if self
            .ring
            .front()
            .is_none_or(|slot| seq_before(seq, slot.frame.seq))
        {
            self.silence_through = Some(seq);
        }
    }

    /// Check each Missing item in the current due batch, before calling
    /// due again. Never replace a recovered Frame with silence.
    pub fn missing_needs_write(&self, seq: u32) -> bool {
        self.silence_through.is_none_or(|last| seq_after(seq, last))
    }

    fn sink_empty(&self, now_ns: u64) -> bool {
        self.sink_until_ns.is_some_and(|end| now_ns >= end)
    }

    /// A Missing item has already exhausted its recovery window. Count
    /// starvation only for the first uncovered period of an empty sink.
    /// Do not mark the new frontier as filled: due has already advanced it.
    pub fn prepare_missing(&mut self, seq: u32, now_ns: u64) -> bool {
        if !self.missing_needs_write(seq) {
            return false;
        }
        if self.sink_empty(now_ns) {
            self.on_underflow(now_ns);
        }
        true
    }

    /// Only prefill a gap of known length. An empty queue does not prove
    /// a loss: a delayed packet can still arrive up to the frozen deadline.
    /// Without a resident, let due produce Missing at that deadline instead.
    pub fn needs_silence(&self, now_ns: u64) -> bool {
        self.sink_empty(now_ns)
            && self.ring.front().is_some_and(|slot| {
                self.earliest_play_ns(slot) >= now_ns.saturating_add(self.frame_ns)
            })
    }

    pub fn on_underflow(&mut self, now_ns: u64) -> (usize, bool) {
        self.apply_decay(now_ns);
        self.underflows += 1;
        // Any underflow restarts the five-second quiet clock the decay waits
        // for — a quiet streak must be continuous to earn a step back down.
        self.decay_anchor_ns = Some(now_ns.saturating_add(UNDERFLOW_COOLDOWN_NS));
        // Startup silence (no frame ever received) is not congestion: it is
        // a real underflow for the sink, but it must not deepen the delay of
        // a stream that simply has not begun.
        if !self.anchored {
            return (self.frame_samples, false);
        }
        // One raise per cooldown. A partial final step would schedule every
        // new frame exactly at the lag limit, before the player even wakes.
        if now_ns < self.cooldown_until_ns {
            return (self.frame_samples, false);
        }
        let raised =
            self.step_ns > 0 && self.step_ns <= self.max_boost_ns().saturating_sub(self.extra_ns);
        if raised {
            self.extra_ns += self.step_ns;
            self.cooldown_until_ns = now_ns.saturating_add(UNDERFLOW_COOLDOWN_NS);
        }
        (self.frame_samples, raised)
    }

    pub fn stats(&self) -> AudioStats {
        AudioStats {
            played: self.played,
            concealed_dup: self.concealed_dup,
            concealed_plc: self.concealed_plc,
            concealed_wire_plc: self.concealed_wire_plc,
            dropped_late: self.dropped_late,
            late_on_arrival: self.late_on_arrival,
            expired_in_queue: self.dropped_late - self.late_on_arrival - self.ring_overflow,
            ring_overflow: self.ring_overflow,
            // The offer channel's drops live in the receiver task, not in
            // this buffer; `run_audio_receiver` folds the shared counter in.
            channel_full_drops: 0,
            underflows: self.underflows,
            behind_ms_p50: p50_ms(&self.behind_samples),
            ahead_frames: self.ahead_frames,
        }
    }

    pub fn target_delay_ns(&self) -> u64 {
        self.target_ns()
    }

    /// The total target delay: the g2g baseline plus the underflow boost.
    fn target_ns(&self) -> u64 {
        self.base_ns.saturating_add(self.extra_ns)
    }

    /// The underflow boost's ceiling: `late_grace − margin`, so that even a
    /// fully boosted buffer only adds that much lag on top of the target.
    fn max_boost_ns(&self) -> u64 {
        self.grace_ns.saturating_sub(self.margin_ns)
    }

    /// The plan's formula, evaluated literally:
    /// `D = max(clamp(g2g + margin, target_min, target_max), g2g + margin)`.
    /// Written with max/min rather than `u64::clamp` so a nonsensical config
    /// (min > max) degrades gracefully instead of panicking. For sane
    /// configs this reduces to `max(g2g + margin, target_min)`: the ceiling
    /// only ever squeezes the margin part, never below g2g + margin.
    fn recompute_base(&mut self) {
        self.base_ns = match self.g2g_ns {
            Some(g2g) => {
                let want = g2g.saturating_add(self.margin_ns);
                let clamped = want.max(self.min_ns).min(self.max_ns);
                clamped.max(want)
            }
            // No video beat yet: the startup value guards the first second.
            None => STARTUP_TARGET_NS,
        };
    }

    /// A capture stamp from the controlled timeline onto this one:
    /// `controlled − offset` (offset 0 until the first ClockSync estimate).
    fn convert(&self, t_ns: u64) -> u64 {
        let raw = t_ns as i128 - i128::from(self.offset_ns);
        if raw < 0 {
            0 // before this clock's epoch: ancient, the deadline check drops it
        } else {
            u64::try_from(raw).unwrap_or(u64::MAX)
        }
    }

    /// The underflow boost decays one step per second once five seconds have
    /// passed without an underflow (the plan's "20 ms per quiet second",
    /// which is `underflow_step_ms` under the default config). Called on
    /// every `&mut` entry point so the state stays a pure function of the
    /// last `now_ns` each method saw.
    fn apply_decay(&mut self, now_ns: u64) {
        let Some(anchor) = self.decay_anchor_ns else {
            return;
        };
        if now_ns < anchor {
            return;
        }
        let quiet_secs = (now_ns - anchor) / NS_PER_S;
        if quiet_secs >= 1 {
            self.extra_ns = self
                .extra_ns
                .saturating_sub(quiet_secs.saturating_mul(self.step_ns));
            self.decay_anchor_ns = Some(anchor.saturating_add(quiet_secs.saturating_mul(NS_PER_S)));
        }
    }

    /// Pops the ring's oldest slot, counting it as a late drop; the play
    /// frontier moves with it when it pointed at that slot.
    fn pop_front_late(&mut self) {
        if let Some(slot) = self.ring.pop_front() {
            self.dropped_late += 1;
            if slot.frame.seq == self.next_seq {
                self.next_seq = slot.frame.seq.wrapping_add(1);
                self.next_t_ns = slot.t_ns.saturating_add(self.frame_ns);
                self.frontier_target_ns = slot.target_ns;
            }
        }
    }

    /// Records how far behind the picture this frame played, keeping only
    /// the recent window (bounded memory).
    fn record_behind(&mut self, now_ns: u64, t_ns: u64) {
        let presentation = t_ns.saturating_add(self.g2g_ns.unwrap_or(0));
        let behind_ms = now_ns.saturating_sub(presentation) / NS_PER_MS;
        if self.behind_samples.len() >= BEHIND_SAMPLE_CAP {
            self.behind_samples.pop_front();
        }
        self.behind_samples.push_back(behind_ms);
        // A deeper buffer can absorb network jitter, but cannot fix a late
        // wakeup. If most of the last five releases already missed the A/V
        // budget, withdraw one boost for future offers. Keep the cooldown,
        // every measured sample and all resident deadlines intact.
        if self.extra_ns > 0 && self.g2g_ns.is_some() && self.behind_samples.len() >= 5 {
            let over = self
                .behind_samples
                .iter()
                .rev()
                .take(5)
                .filter(|&&ms| ms > self.grace_ns / NS_PER_MS)
                .count();
            if over >= 3 {
                self.extra_ns = self.extra_ns.saturating_sub(self.step_ns);
            }
        }
    }
}

/// Sequence order over a wrapping u32: is `a` strictly before `b`?
fn seq_before(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

/// Sequence order over a wrapping u32: is `a` strictly after `b`?
fn seq_after(a: u32, b: u32) -> bool {
    seq_before(b, a)
}

/// Median of the recent behind-the-picture samples, in whole ms.
fn p50_ms(samples: &VecDeque<u64>) -> Option<u64> {
    if samples.is_empty() {
        return None;
    }
    let mut sorted: Vec<u64> = samples.iter().copied().collect();
    sorted.sort_unstable();
    Some(sorted[sorted.len() / 2])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::AUDIO_CODEC_OPUS;

    const CHANNELS: u8 = 2;

    fn format() -> AudioFormat {
        AudioFormat {
            sample_rate: 48_000,
            channels: CHANNELS,
            frame_ms: 20,
            codec: AUDIO_CODEC_OPUS,
        }
    }

    /// One silent 20 ms frame captured at `t_ms` on the controlled timeline.
    fn frame(seq: u32, t_ms: u64) -> AudioFrame {
        AudioFrame {
            seq,
            t_ns: ms(t_ms),
            pcm: vec![0; 1920],
        }
    }

    fn ms(v: u64) -> u64 {
        v * 1_000_000
    }

    /// Drives `due` in 5 ms steps over `(from_ms, to_ms]` and returns every
    /// emitted frame as `(emitted_at_ms, seq, t_ms)`.
    fn drain(p: &mut AudioPlayout, from_ms: u64, to_ms: u64) -> Vec<(u64, u32, u64)> {
        let mut out = Vec::new();
        let mut now = from_ms;
        while now < to_ms {
            now += 5;
            for item in p.due(ms(now)) {
                if let PlayoutItem::Frame(f) = item {
                    out.push((now, f.seq, f.t_ns / 1_000_000));
                }
            }
        }
        out
    }

    #[test]
    fn playout_is_never_ahead_of_the_picture() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        p.set_video_latency_ns(ms(20)); // g2g 20 ms -> D = 40 ms (the floor)
        // Ten frames, each offered 5 ms after its capture.
        for k in 0..10u32 {
            p.offer(frame(k, u64::from(k) * 20), ms(u64::from(k) * 20 + 5));
        }
        let played = drain(&mut p, 0, 300);
        assert_eq!(played.len(), 10, "every frame comes out");
        for (now_ms, _seq, t_ms) in &played {
            let presentation = t_ms + 20;
            assert!(
                now_ms >= &presentation,
                "frame captured at {} ms played at {} ms, before its presentation at {} ms",
                t_ms,
                now_ms,
                presentation
            );
        }
        let s = p.stats();
        assert_eq!(s.played, 10);
        assert_eq!(s.dropped_late, 0);
        assert_eq!(s.ahead_frames, 0, "no frame may play before its picture");
    }

    #[test]
    fn playout_never_leads_even_when_the_video_is_slower_than_the_cap() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        p.set_video_latency_ns(ms(20));
        // A little normal traffic first.
        for k in 0..4u32 {
            p.offer(frame(k, u64::from(k) * 20), ms(u64::from(k) * 20 + 5));
        }
        assert_eq!(drain(&mut p, 0, 110).len(), 4);
        // The video jumps to 150 ms glass-to-glass — above target_max_ms.
        // D must follow it (165 ms = 150 + margin): the ceiling squeezes the
        // margin part only, it must never clip D below g2g + margin.
        p.set_video_latency_ns(ms(150));
        assert_eq!(p.target_delay_ns(), ms(165));
        for k in 4..14u32 {
            p.offer(frame(k, u64::from(k) * 20), ms(u64::from(k) * 20 + 5));
        }
        let played = drain(&mut p, 110, 480);
        assert_eq!(played.len(), 10, "every frame still comes out");
        for (now_ms, _seq, t_ms) in &played {
            let presentation = t_ms + 150;
            assert!(
                now_ms >= &presentation,
                "g2g 150 ms: frame captured at {} ms played at {} ms, before its presentation at {} ms",
                t_ms,
                now_ms,
                presentation
            );
        }
        assert_eq!(p.stats().ahead_frames, 0);
        // The video steps back down to 20 ms: D returns to the floor 40 and
        // buffered frames may play earlier than the old schedule promised —
        // but never before their own presentation point. Fresh frames keep
        // arriving (their capture stamps continue on the receiver's clock).
        p.set_video_latency_ns(ms(20));
        assert_eq!(p.target_delay_ns(), ms(40));
        for k in 14..19u32 {
            let t = 500 + (u64::from(k) - 14) * 20;
            p.offer(frame(k, t), ms(t + 5));
        }
        let played = drain(&mut p, 500, 640);
        assert_eq!(played.len(), 5, "every frame still comes out");
        for (now_ms, _seq, t_ms) in &played {
            let presentation = t_ms + 20;
            assert!(
                now_ms >= &presentation,
                "g2g back to 20 ms: frame captured at {} ms played at {} ms, before its presentation at {} ms",
                t_ms,
                now_ms,
                presentation
            );
        }
        assert_eq!(p.stats().ahead_frames, 0);
    }

    #[test]
    fn a_falling_step_does_not_reschedule_buffered_frames() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        // Glass-to-glass 150 ms: D = 165. Five frames are buffered while the
        // schedule is slow; their play points are 165..245 ms.
        p.set_video_latency_ns(ms(150));
        for k in 0..5u32 {
            p.offer(frame(k, u64::from(k) * 20), ms(u64::from(k) * 20 + 5));
        }
        assert!(p.due(ms(100)).is_empty(), "nothing is due before the step");
        // The estimate steps down fast (a cleared congestion moves the video
        // p50 in one beat). The buffered frames' *physical* pictures are
        // still up to 150 ms in flight: each must play at the schedule it
        // was buffered with, never at the new, earlier one.
        p.set_video_latency_ns(ms(20));
        assert_eq!(p.target_delay_ns(), ms(40), "the current target did fall");
        let played = drain(&mut p, 100, 400);
        for (now_ms, seq, t_ms) in &played {
            assert!(
                now_ms >= &(t_ms + 165),
                "seq {} captured at {} ms played at {} ms, earlier than the play point {} ms it was buffered with",
                seq,
                t_ms,
                now_ms,
                t_ms + 165
            );
        }
        assert_eq!(played.len(), 5, "every buffered frame still comes out");
        let s = p.stats();
        assert_eq!(s.played, 5);
        assert_eq!(s.dropped_late, 0, "no buffered frame was lost to the step");
        assert_eq!(s.ahead_frames, 0);
    }

    #[test]
    fn a_down_step_with_the_frontier_frame_lost_recovers_at_the_residents() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        // Old epoch: g2g 150 (D = 165). Five frames flow and drain; after
        // the last one plays (at 245 ms) the frontier is seq 5, predicted
        // capture 100 ms, frontier target still the stale 165.
        p.set_video_latency_ns(ms(150));
        for k in 0..5u32 {
            p.offer(frame(k, u64::from(k) * 20), ms(u64::from(k) * 20 + 5));
        }
        assert_eq!(drain(&mut p, 0, 250).len(), 5);
        // The estimate steps down (D 165 -> 40) and frame 5 — the first
        // fresh-epoch frame — is lost on the wire. Frames 6..16 arrive,
        // frozen at the new tight schedule; each one's own expiry deadline
        // is capture + 80.
        p.set_video_latency_ns(ms(20));
        for k in 6..=16u32 {
            let t = u64::from(k) * 20;
            p.offer(frame(k, t), ms(t + 5));
        }
        // The lost frontier frame must be concealed, and the stream must
        // rejoin the fresh schedule: real frames play inside their own
        // deadlines and the frontier re-freezes to the fresh epoch. Without
        // a bound on the Missing window, the stale 100 + 165 + 40 = 305 ms
        // window outlives every resident (frame 6 expires at 200) and the
        // PLCs pace at the stream's own rate forever — permanent
        // concealment, nothing ever plays.
        let mut played_after_gap = Vec::new();
        let mut missing = Vec::new();
        for step in 50..81u64 {
            let now_ms = step * 5;
            for item in p.due(ms(now_ms)) {
                match item {
                    PlayoutItem::Frame(f) => {
                        played_after_gap.push((now_ms, f.seq, f.t_ns / 1_000_000));
                    }
                    PlayoutItem::Missing { seq, .. } => missing.push((now_ms, seq)),
                }
            }
        }
        assert!(!missing.is_empty(), "the lost frontier frame is concealed");
        assert!(
            !played_after_gap.is_empty(),
            "real frames must play after the gap; the stream must not descend into permanent PLC"
        );
        assert_eq!(
            missing[0].1, 5,
            "the lost frontier frame is the first concealment"
        );
        assert!(
            missing.iter().all(|&(_, seq)| seq < 9),
            "concealment covers only the gap: {missing:?}"
        );
        for &(now_ms, seq, t_ms) in &played_after_gap {
            assert!(
                now_ms <= t_ms + 80,
                "seq {} captured at {} ms played at {} ms, past its own expiry deadline {} ms",
                seq,
                t_ms,
                now_ms,
                t_ms + 80
            );
        }
        let last = played_after_gap.last().expect("frames played");
        assert_eq!(
            last.0,
            last.2 + 40,
            "the schedule re-froze to the fresh epoch (play point t + 40)"
        );
        let s = p.stats();
        assert_eq!(s.played, 13, "the five old-epoch frames plus eight fresh");
        assert_eq!(
            s.dropped_late, 3,
            "only the residents that expired behind the stale gap are lost"
        );
        assert_eq!(s.ahead_frames, 0);
    }

    #[test]
    fn the_resident_cap_never_conceals_earlier_than_the_residents() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        // Steady state, no steps: g2g 20 (D = 40). Frames 0..3 drain; the
        // frontier is seq 4 (capture 80 ms, frontier target 40). Frame 4 is
        // lost; frames 5..7 are the old-epoch residents around the gap, all
        // frozen at the same target 40. First resident's play point:
        // 100 + 40 = 140. Lost frame's own frozen play point: 80 + 40 = 120.
        p.set_video_latency_ns(ms(20));
        for k in 0..4u32 {
            p.offer(frame(k, u64::from(k) * 20), ms(u64::from(k) * 20 + 5));
        }
        assert_eq!(drain(&mut p, 0, 100).len(), 4);
        for k in 5..8u32 {
            let t = u64::from(k) * 20;
            p.offer(frame(k, t), ms(t + 5));
        }
        // Whatever bounds the Missing window (the full deadline, the first
        // resident's play point, or anything in between), concealment must
        // never fire before the residents around it are due — and every
        // resident must still play, at or after its own frozen play point,
        // in order, behind the gap's concealment.
        let mut events = Vec::new();
        for step in 21..45u64 {
            let now_ms = step * 5;
            for item in p.due(ms(now_ms)) {
                events.push((now_ms, item));
            }
        }
        let mut seen_missing = false;
        let mut played_seqs = Vec::new();
        for (now_ms, item) in &events {
            match item {
                PlayoutItem::Missing { seq, .. } => {
                    seen_missing = true;
                    assert!(
                        *seq == 4 && now_ms >= &140,
                        "concealment for seq {} fired at {} ms, before the residents' play point 140 ms",
                        seq,
                        now_ms
                    );
                }
                PlayoutItem::Frame(f) => {
                    played_seqs.push(f.seq);
                    assert!(
                        now_ms >= &(f.t_ns / 1_000_000 + 40),
                        "seq {} played at {} ms, before its own frozen play point",
                        f.seq,
                        now_ms
                    );
                }
            }
        }
        assert!(seen_missing, "the lost frame is concealed");
        assert_eq!(
            played_seqs,
            vec![5, 6, 7],
            "every resident plays, in order, behind the concealment"
        );
        assert_eq!(p.stats().dropped_late, 0, "no resident is lost");
    }

    #[test]
    fn playout_target_follows_the_video_latency() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        // Before the first video beat: the plan's startup value.
        assert_eq!(p.target_delay_ns(), ms(60));
        p.set_video_latency_ns(ms(20));
        assert_eq!(
            p.target_delay_ns(),
            ms(40),
            "20 + 15 wants 35; the floor 40 binds"
        );
        p.set_video_latency_ns(ms(60));
        assert_eq!(
            p.target_delay_ns(),
            ms(75),
            "60 + 15 = 75 sits inside the clamp"
        );
    }

    #[test]
    fn a_rising_video_estimate_consumes_margin_without_extending_expiry() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        p.set_video_latency_ns(ms(40));
        p.offer(frame(0, 0), ms(15));
        p.offer(frame(1, 20), ms(35));
        p.set_video_latency_ns(ms(60));
        assert!(p.due(ms(55)).is_empty());
        assert_eq!(p.due(ms(60)).len(), 1);
        p.note_sink_write(ms(60));
        p.set_video_latency_ns(ms(150));
        assert!(p.due(ms(80)).is_empty());
        assert!(p.needs_silence(ms(80)));
        assert!(p.due(ms(116)).is_empty());
        let stats = p.stats();
        assert_eq!(stats.played, 1);
        assert_eq!(stats.dropped_late, 1);
        assert_eq!(stats.ahead_frames, 0);
    }

    #[test]
    fn two_expired_slots_never_push_ready_pcm_behind_two_silent_periods() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        p.set_video_latency_ns(ms(20));
        p.offer(frame(0, 0), ms(5));
        assert_eq!(p.due(ms(40)).len(), 1);
        p.note_sink_write(ms(40));
        for seq in 1..=4 {
            let t = u64::from(seq) * 20;
            p.offer(frame(seq, t), ms(t + 5));
        }
        let batch = p.due(ms(121));
        assert!(matches!(batch.as_slice(), [
            PlayoutItem::Frame(a), PlayoutItem::Frame(b),
        ] if a.seq == 3 && b.seq == 4));
        assert!(p.due(ms(122)).is_empty());
        assert_eq!(p.stats().played, 3);
        assert_eq!(p.stats().dropped_late, 2);
        assert_eq!(p.stats().expired_in_queue, 2);
        assert_eq!(p.stats().concealed_plc, 0);
        p.offer(frame(5, 100), ms(123));
        let stale = p.due(ms(250));
        assert!(
            !stale
                .iter()
                .any(|item| matches!(item, PlayoutItem::Missing { seq: 5, .. }))
        );
        assert_eq!(p.stats().dropped_late, 3);
    }

    #[test]
    fn only_fill_an_expired_gap_with_room_before_the_next_resident() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        p.set_video_latency_ns(ms(20));
        p.offer(frame(0, 0), ms(5));
        assert_eq!(p.due(ms(40)).len(), 1);
        p.note_sink_write(ms(40));
        p.offer(frame(1, 20), ms(45));
        p.offer(frame(2, 100), ms(100));
        assert!(matches!(
            p.due(ms(101)).as_slice(),
            [PlayoutItem::Missing { seq: 1, .. }]
        ));
        p.note_sink_write(ms(101));
        assert!(!p.needs_silence(ms(121)));
        assert_eq!(p.due(ms(140)).len(), 1);
        assert_eq!(p.stats().expired_in_queue, 1);
        assert_eq!(p.stats().concealed_plc, 1);
    }

    #[test]
    fn silence_while_waiting_for_redundancy_is_not_written_twice() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        p.set_video_latency_ns(ms(60));
        p.offer(frame(0, 0), ms(15));
        p.offer(frame(2, 40), ms(55));
        assert_eq!(p.due(ms(75)).len(), 1);
        p.note_sink_write(ms(75));
        assert!(p.due(ms(95)).is_empty());
        assert!(p.needs_silence(ms(95)));
        p.on_underflow(ms(95));
        p.note_silence_write(ms(95));
        assert!(p.due(ms(115)).is_empty());
        assert!(!p.needs_silence(ms(115)));
        let items = p.due(ms(117));
        assert!(
            matches!(items.as_slice(), [PlayoutItem::Missing { seq: 1, .. }, PlayoutItem::Frame(f)] if f.seq == 2)
        );
        assert!(!p.missing_needs_write(1));
        assert!(p.missing_needs_write(2));
        assert_eq!(p.stats().concealed_plc, 1);
        assert_eq!(p.stats().underflows, 1);
    }

    #[test]
    fn a_waiting_frame_does_not_create_a_silent_period_or_raise_latency() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        p.set_video_latency_ns(ms(60));
        p.offer(frame(0, 0), ms(15));
        p.offer(frame(1, 21), ms(36));
        assert_eq!(p.due(ms(75)).len(), 1);
        p.note_sink_write(ms(75));
        // The first frame ran out at 95, the next one is due at 96.
        assert!(p.due(ms(95)).is_empty());
        assert!(!p.needs_silence(ms(95)));
        assert_eq!(p.due(ms(96)).len(), 1);
        p.note_sink_write(ms(96));
        assert_eq!(p.stats().underflows, 0);
        assert_eq!(p.target_delay_ns(), ms(75));
        assert!(!p.needs_silence(ms(115)));
        assert!(!p.needs_silence(ms(116)));
        assert!(p.due(ms(156)).is_empty(), "deadline is inclusive");
        assert!(!p.needs_silence(ms(156)));
        assert!(matches!(
            p.due(ms(157)).as_slice(),
            [PlayoutItem::Missing { seq: 2, .. }]
        ));
        assert!(p.prepare_missing(2, ms(157)));
        p.note_sink_write(ms(157));
        assert_eq!(p.stats().underflows, 1);
        assert_eq!(p.target_delay_ns(), ms(95));
    }

    #[test]
    fn an_empty_queue_during_dispatch_jitter_does_not_raise_the_stream_delay() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        p.set_video_latency_ns(ms(20));
        p.offer(frame(0, 0), ms(5));
        assert_eq!(p.due(ms(40)).len(), 1);
        p.note_sink_write(ms(40));
        for tick in 60..=99 {
            assert!(p.due(ms(tick)).is_empty());
            assert!(!p.needs_silence(ms(tick)));
        }
        p.offer(frame(1, 20), ms(100));
        assert!(matches!(p.due(ms(100)).as_slice(), [PlayoutItem::Frame(f)] if f.seq == 1));
        assert_eq!(p.target_delay_ns(), ms(40));
        assert_eq!(p.stats().underflows, 0);
        assert_eq!(p.stats().dropped_late, 0);
        assert_eq!(p.stats().played, 2);
    }

    #[test]
    fn a_catch_up_batch_covers_every_successful_sink_write() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        p.set_video_latency_ns(ms(60));
        assert!(!p.needs_silence(ms(20)));
        p.offer(frame(0, 0), ms(15));
        p.offer(frame(1, 20), ms(35));
        let items = p.due(ms(97));
        assert_eq!(items.len(), 2);
        for _ in items {
            p.note_sink_write(ms(97));
        }
        assert!(!p.needs_silence(ms(117)));
        assert!(!p.needs_silence(ms(136)));
        assert!(p.sink_empty(ms(137)));
        assert!(!p.needs_silence(ms(137)));
        p.offer(frame(3, 64), ms(137));
        assert!(
            !p.needs_silence(ms(137)),
            "the next resident is only 2 ms away"
        );
    }

    #[test]
    fn sustained_dispatch_lag_withdraws_the_boost_and_keeps_the_measured_lag() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        p.set_video_latency_ns(ms(60));
        p.offer(frame(0, 0), ms(5));
        assert_eq!(p.due(ms(75)).len(), 1);
        assert!(p.on_underflow(ms(95)).1);
        for seq in 1..=5 {
            let t = 100 + u64::from(seq) * 20;
            p.offer(frame(seq, t), ms(t + 5));
        }
        for seq in 1..=4 {
            let t = 100 + seq * 20;
            assert_eq!(p.due(ms(t + 108)).len(), 1);
        }
        assert_eq!(p.stats().behind_ms_p50, Some(48));
        assert_eq!(p.target_delay_ns(), ms(75));
        assert!(!p.on_underflow(ms(289)).1, "cooldown is still active");
        assert!(p.due(ms(294)).is_empty(), "queued frames keep their target");
        assert_eq!(p.due(ms(295)).len(), 1);
        p.offer(frame(6, 300), ms(305));
        assert_eq!(p.due(ms(375)).len(), 1);
        assert_eq!(p.stats().dropped_late, 0);
    }

    #[test]
    fn repeated_gaps_leave_dispatch_time_inside_the_av_budget() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        p.set_video_latency_ns(ms(60));
        p.offer(frame(0, 0), ms(15));
        assert_eq!(p.due(ms(75)).len(), 1);
        assert!(p.on_underflow(ms(95)).1);
        assert!(!p.on_underflow(ms(5_095)).1);
        assert_eq!(p.stats().underflows, 2, "both gaps are counted");
        assert_eq!(p.target_delay_ns(), ms(95));
        for i in 1..=128 {
            let t = 5_100 + u64::from(i) * 20;
            p.offer(frame(i, t), ms(t + 15));
            assert_eq!(p.due(ms(t + 100)).len(), 1);
        }
        assert_eq!(p.stats().behind_ms_p50, Some(40));
        assert_eq!(p.stats().ahead_frames, 0);
        assert_eq!(p.stats().dropped_late, 0);
    }

    #[test]
    fn silence_gaps_do_not_grow_the_target_delay() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        p.set_video_latency_ns(ms(20)); // D = 40 ms
        for k in 0..3u32 {
            p.offer(frame(k, u64::from(k) * 20), ms(u64::from(k) * 20 + 5));
        }
        assert_eq!(drain(&mut p, 0, 110).len(), 3);
        // 300 ms with no frames at all: the sink starves every 20 ms.
        let mut raised = Vec::new();
        for i in 0..15u64 {
            let (samples, r) = p.on_underflow(ms(120 + i * 20));
            assert_eq!(samples, 1920, "one interleaved silent frame's samples");
            raised.push(r);
        }
        assert!(raised[0], "the first underflow raises D one step");
        assert!(
            raised[1..].iter().all(|r| !r),
            "within the 5 s cooldown no further underflow raises D"
        );
        let s = p.stats();
        assert_eq!(s.underflows, 15, "every real underflow is counted");
        assert_eq!(
            p.target_delay_ns(),
            ms(60),
            "raised exactly one step: 40 -> 60"
        );
        // Six more quiet seconds: the boost decays away, and only then may a
        // fresh underflow raise again.
        let later = ms(120 + 300 + 6_000);
        p.due(later);
        assert_eq!(
            p.target_delay_ns(),
            ms(40),
            "the boost decayed back to the baseline"
        );
        let (_, raised_again) = p.on_underflow(later);
        assert!(raised_again);
        assert_eq!(p.target_delay_ns(), ms(60));
    }

    #[test]
    fn a_drifting_clock_is_caught_up_by_dropping() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        p.set_video_latency_ns(ms(20));
        // The controller clock runs 100 ms/s fast against the sender's
        // timeline: frame k (captured at 20k ms) is offered at 22k ms.
        const FRAMES: u64 = 300;
        let mut played = 0u64;
        let ticks = FRAMES * 22 / 2 + 2;
        for step in 0..=ticks {
            let now_ms = step * 2; // 2 ms due() cadence, like the receiver's
            if now_ms % 22 == 0 {
                let k = now_ms / 22;
                if k < FRAMES {
                    p.offer(frame(k as u32, k * 20), ms(now_ms));
                }
            }
            for item in p.due(ms(now_ms)) {
                if matches!(item, PlayoutItem::Frame(_)) {
                    played += 1;
                }
            }
        }
        let s = p.stats();
        assert_eq!(played, s.played);
        assert!(
            s.played >= 30,
            "the early frames still play, got {}",
            s.played
        );
        assert!(
            s.dropped_late >= 200,
            "the drift turns every later frame late; dropped_late = {}",
            s.dropped_late
        );
        assert_eq!(s.ahead_frames, 0);
        let behind = s.behind_ms_p50.expect("frames played, so a p50 exists");
        assert!(
            behind <= 40,
            "behind p50 {} ms must stay inside M10's 40 ms",
            behind
        );
    }

    #[test]
    fn a_frame_lost_is_reconstructed_from_the_next_datagram_prev() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        p.set_video_latency_ns(ms(20));
        // Frames 0..2 flow; frame 3 is lost on the wire.
        for k in 0..3u32 {
            p.offer(frame(k, u64::from(k) * 20), ms(u64::from(k) * 20 + 5));
        }
        assert_eq!(drain(&mut p, 0, 110).len(), 3);
        // Datagram 4 (n+1) arrives carrying frame 3 as its prev copy, ~20 ms
        // after the loss and well inside D — frame 3's slot is still pending
        // (its deadline is 60 + 40 + 40 = 140 ms). The receiver decodes the
        // main payload first, then the prev copy — this is the offer order
        // it produces.
        p.offer(frame(4, 80), ms(90));
        p.offer(frame(3, 60), ms(91)); // reconstructed from the prev
        let items = p.due(ms(130)); // play points: f3 at 100 ms, f4 at 120 ms
        assert_eq!(items.len(), 2);
        assert!(
            matches!(&items[0], PlayoutItem::Frame(f) if f.seq == 3),
            "the reconstructed frame comes out first, in sequence order"
        );
        assert!(matches!(&items[1], PlayoutItem::Frame(f) if f.seq == 4));
        let s = p.stats();
        assert_eq!(s.concealed_dup, 1);
        assert_eq!(
            s.concealed_plc, 0,
            "no PLC was needed — the copy concealed it"
        );
        assert_eq!(s.played, 5);
    }

    /// A gap slot the wire's own PLC reconstructed (the codec's
    /// empty-payload decode for a double loss) is offered through the
    /// backfill path and counted where it is filled — its own counter, not
    /// `concealed_dup` (it is no prev-copy), and never a silent `Missing`
    /// (Task 6's review SF-2).
    #[test]
    fn a_wire_plc_reconstruction_fills_the_gap_and_counts_itself() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        p.set_video_latency_ns(ms(20));
        // Frames 0 and 1 flow; datagram 2 and the duplicate that would have
        // carried it are both lost. Datagram 3 arrives; the receiver decodes
        // its PLC walk into a reconstruction of seq 2 and offers main, then
        // the reconstruction.
        for k in 0..2u32 {
            p.offer(frame(k, u64::from(k) * 20), ms(u64::from(k) * 20 + 5));
        }
        assert_eq!(drain(&mut p, 0, 90).len(), 2);
        p.offer(frame(3, 60), ms(70));
        p.offer_plc(frame(2, 40), ms(71));
        // Play points: f2 at 80 ms, f3 at 100 ms; f2's expiry deadline is
        // 40 + 40 + 40 = 120 ms, so the drain lands between them.
        let items = p.due(ms(115));
        assert_eq!(items.len(), 2);
        assert!(
            matches!(&items[0], PlayoutItem::Frame(f) if f.seq == 2),
            "the wire-side PLC reconstruction plays as audio, not as Missing silence"
        );
        assert!(matches!(&items[1], PlayoutItem::Frame(f) if f.seq == 3));
        let s = p.stats();
        assert_eq!(
            s.concealed_wire_plc, 1,
            "the wire-side PLC fill is counted where it is filled"
        );
        assert_eq!(s.concealed_dup, 0, "it was no prev-copy reconstruction");
        assert_eq!(s.concealed_plc, 0, "nothing was left unfilled");
        assert_eq!(s.played, 4);
    }

    #[test]
    fn late_frames_are_dropped_not_queued() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        p.set_video_latency_ns(ms(20));
        p.offer(frame(0, ms(0)), ms(2));
        assert_eq!(drain(&mut p, 0, 50).len(), 1);
        // Frame 1 (captured at 20 ms, deadline 20 + 40 + 40 = 100 ms) shows
        // up at 200 ms — far outside its deadline.
        p.offer(frame(1, 20), ms(200));
        assert_eq!(
            p.stats().dropped_late,
            1,
            "an out-of-deadline arrival is dropped"
        );
        assert_eq!(p.stats().late_on_arrival, 1);
        assert_eq!(p.stats().expired_in_queue, 0);
        let items = p.due(ms(200));
        assert!(
            !items
                .iter()
                .any(|i| matches!(i, PlayoutItem::Frame(f) if f.seq == 1)),
            "the late frame never comes out of the buffer"
        );
        assert!(
            items
                .iter()
                .any(|i| matches!(i, PlayoutItem::Missing { seq, .. } if *seq == 1)),
            "its slot goes to PLC instead"
        );
    }

    #[test]
    fn the_offset_maps_the_controlled_timeline() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        p.set_video_latency_ns(ms(20)); // D = 40 ms
        // The controlled clock reads 50 ms ahead: capture t 1000 ms there is
        // 950 ms here; with g2g 20 the frame must play at 990 ms, not 1040.
        p.set_offset_ns(Some(50_000_000), Some(ms(10)));
        p.offer(frame(0, 1000), ms(955));
        assert!(
            p.due(ms(988)).is_empty(),
            "988 ms is still before the play point 990 ms"
        );
        let items = p.due(ms(992));
        assert_eq!(items.len(), 1);
        assert!(matches!(&items[0], PlayoutItem::Frame(f) if f.seq == 0));
    }

    #[test]
    fn audio_resumes_cleanly_after_a_silence_gap() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        p.set_video_latency_ns(ms(20)); // D = 40 ms, grace = 60 ms
        // Play initial voiced frames 0 and 1.
        p.offer(frame(0, 1_000), ms(1_005));
        p.offer(frame(1, 1_020), ms(1_025));
        assert_eq!(p.due(ms(1_045)).len(), 1);
        assert_eq!(p.due(ms(1_065)).len(), 1);
        // 500 ms silence: sender does not send or advance seq; due() advances next_seq.
        for t in (1_080..=1_600).step_by(20) {
            let _ = p.due(ms(t));
        }
        // Voice resumes at seq = 2 with fresh capture timestamp 1_620 ms.
        p.offer(frame(2, 1_620), ms(1_625));
        p.offer(frame(3, 1_640), ms(1_645));
        let items = p.due(ms(1_665));
        assert!(
            items
                .iter()
                .any(|i| matches!(i, PlayoutItem::Frame(f) if f.seq == 2)),
            "resumed audio after silence must re-anchor and play, not drop forever"
        );
    }

    #[test]
    fn audio_resumes_after_silence_under_70ms_one_way_latency() {
        let mut p = AudioPlayout::new(PlayoutConfig::default(), format());
        // Video g2g = 20 ms -> D = 40 ms, grace = 40 ms (deadline = t + 80 ms).
        // Under 70 ms one-way latency, frames arrive at t + 70 ms (within deadline),
        // while during silence due() advances next_t_ns ahead of the resumed frame's
        // capture timestamp.
        p.set_video_latency_ns(ms(20));
        p.offer(frame(0, 1_000), ms(1_070));
        assert_eq!(p.due(ms(1_075)).len(), 1);
        p.offer(frame(1, 1_020), ms(1_090));
        assert_eq!(p.due(ms(1_095)).len(), 1);

        // 500 ms silence: due() advances next_seq and next_t_ns far ahead.
        for t in (1_100..=1_600).step_by(20) {
            let _ = p.due(ms(t));
        }

        // Sender resumes at seq = 2, captured at 1_535 ms, arriving 70 ms later at 1_605 ms
        // (deadline = 1_535 + 80 = 1_615 ms, so it is on time, yet t_ns < next_t_ns).
        p.offer(frame(2, 1_535), ms(1_605));
        let mut played = Vec::new();
        for item in p.due(ms(1_610)) {
            if let PlayoutItem::Frame(f) = item {
                played.push(f.seq);
            }
        }
        p.offer(frame(3, 1_555), ms(1_625));
        for item in p.due(ms(1_630)) {
            if let PlayoutItem::Frame(f) = item {
                played.push(f.seq);
            }
        }
        assert_eq!(
            played,
            vec![2, 3],
            "post-silence audio under 70ms latency must re-anchor via last_offered_seq"
        );
    }
}
