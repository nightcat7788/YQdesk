//! The adaptation controller, v1. Pure logic: stepped once per receiver
//! report, it decides the frame-rate cap and the bitrate target.
//!
//! The one signal is the backlog — frames the writer has handed to the
//! transport, minus the frames the receiver has reported as received, minus
//! the frames that are normally on the wire. A backlog that stays means the
//! link carries less than the sender produces. Frames lost or jittered
//! arrive late without any backlog, and v1 does not guess at those: the late
//! and dropped counters stay out of the control law. The link's delivered
//! rate is read off the whole spell of a backlog the controller acts on
//! ([`CREEP_FRAMES`] up, [`MIN_SPELL_NS`] at the least), never off one
//! report: the receiver counts a frame when it takes its header, and under
//! load it takes them in batches. One standing frame is the writer's own
//! leftovers, not a backlog, and while the cap holds the sender under the
//! link it lingers for whole reports. And the estimate falls only on a spell
//! that delivered fewer frames than it was offered: the link falling behind
//! by a frame is the only evidence that it, not the sender, set the pace.
//!
//! Rules:
//! - Two kinds of overuse. *Fast*: a backlog of [`QUEUE_HI_FRAMES`] frames
//!   for [`CONFIRM_STEPS`] steps — one step alone can be a keyframe going
//!   out — or one such step with a keyframe request on top, meaning the
//!   chain broke while frames were piling up. *Creep*: a backlog of
//!   [`CREEP_FRAMES`] frames for [`CREEP_STEPS`] steps — the cap is only a
//!   little above what the link carries, and a keyframe would have drained
//!   long before.
//! - A cut lowers the cap to what empties the backlog within
//!   [`DRAIN_TIME_S`], judged from the link's delivered rate while frames
//!   were piling up, and the bitrate target with it. Two guards: the first
//!   cut of an episode halves at most (a short hiccup costs one halving, not
//!   the floor), and the cut that ends a probe only falls back to where the
//!   probe started.
//! - Once the backlog is gone, a cap that was cut below nine tenths of the
//!   measured capacity goes back up to it at once: draining is a moment,
//!   not a frame rate.
//! - With no cut for the probe interval, the cap probes up. Each probe that
//!   held until the next one halves the interval again (down to
//!   [`PROBE_AFTER_NS`]) and lets the next probe climb twice as many rungs
//!   (up to [`MAX_CLIMB`]), so a link that recovers is back at full rate in
//!   a few probes. A cut before the next probe means the probe failed: the
//!   interval doubles (at most to [`PROBE_MAX_NS`]) and the climb starts
//!   over at one rung. Reaching no cap at all resets the interval. A probe
//!   is answered early: while one is out, [`CREEP_FRAMES`] frames of backlog
//!   for [`CONFIRM_STEPS`] steps fail it — the cap goes back to where the
//!   probe started, with no queue to drain.
//! - The bitrate target follows the cuts and climbs back with every probe;
//!   uncapped means the configured maximum again.
//! - When the encoder ignores `set_bitrate_kbps` (which is what
//!   [`Controller::set_bitrate_honoured`] records) but pads plain frames up
//!   to its construction bitrate, a target that stays below [`REBUILD_BELOW`]
//!   of that bitrate for [`REBUILD_AFTER_NS`] asks for one rebuild, at most
//!   once per [`REBUILD_SPACING_NS`].

/// Backlog, beyond the frames on the wire, that means the link is behind.
const QUEUE_HI_FRAMES: f32 = 4.0;
/// Steps a high backlog must last before a cut.
const CONFIRM_STEPS: u32 = 2;
/// A smaller backlog, for longer, means the cap is just over the mark.
/// Public on purpose: the simulation suite pins its law at this very
/// number (`a_cap_under_the_link_must_not_become_the_capacity_read`),
/// so a silent drift here cannot weaken that regression.
pub const CREEP_FRAMES: f32 = 2.0;
const CREEP_STEPS: u32 = 6;
/// A cut aims at a cap that empties the backlog within this time.
const DRAIN_TIME_S: f32 = 0.5;
/// The probe interval: this long after a cut or a probe, doubling per
/// failed probe up to PROBE_MAX_NS.
const PROBE_AFTER_NS: u64 = 2_000_000_000;
const PROBE_MAX_NS: u64 = 8_000_000_000;
/// How many rungs a probe may climb at the most.
const MAX_CLIMB: u32 = 8;
/// Reports closer together than this are one step.
const MIN_STEP_NS: u64 = 50_000_000;
/// The round-trip estimate is never taken as shorter than this.
const MIN_RTT_NS: u64 = 20_000_000;
/// A backlog shorter than this is one report, not a measurement.
const MIN_SPELL_NS: u64 = 200_000_000;
/// Caps and targets keep this share of what the link was seen to carry.
const CAPACITY_MARGIN: f32 = 0.9;
/// The first cut of an episode leaves at least this share of the cap and
/// of the bitrate target.
const FIRST_CUT_KEEP: f32 = 0.5;
/// Each rung of the frame-rate ladder is this share of the rung above.
const RUNG_RATIO: f32 = 0.9;
const REBUILD_BELOW: f32 = 0.6;
const REBUILD_AFTER_NS: u64 = 5_000_000_000;
const REBUILD_SPACING_NS: u64 = 10_000_000_000;
const NS_PER_S: f32 = 1e9;

/// One receiver report, with what the sender knows about itself at the
/// moment the report arrived. Every counter is cumulative since the stream
/// started, so a report that never arrives costs nothing but time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// `monotonic_ns` when the report arrived.
    pub now_ns: u64,
    /// Frames the writer has handed to the transport.
    pub written: u64,
    /// Payload bytes in those frames.
    pub written_bytes: u64,
    /// Frames whose header the receiver had taken when it made the report.
    pub received: u64,
    /// Keyframe requests received from the controller.
    pub keyframe_requests: u64,
    /// The transport's round-trip estimate; zero until it has one.
    pub rtt_ns: u64,
    /// Frames the capture delivered in the trailing second.
    pub source_fps: u32,
}

/// What the controller needs to know about the encoder and the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControlConfig {
    /// The bitrate the encoder was built at, and the ceiling of the target.
    pub bitrate_kbps: u32,
    /// Whether this encoder follows `set_bitrate_kbps`.
    pub bitrate_honoured: bool,
    /// Whether a rebuild at a lower bitrate makes plain frames smaller (a
    /// padding rate control); only then is a rebuild worth its keyframe.
    pub rebuild_shrinks_frames: bool,
}

/// What the controller decided on its latest step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    /// The bitrate to ask of the encoder, kbit/s.
    pub bitrate_kbps: u32,
    /// The frame-rate cap; zero means none.
    pub fps_cap: u32,
    /// Rebuild the encoder at `bitrate_kbps` with this step.
    pub rebuild: bool,
}

/// The controller's view of the link, for the snapshot and the bench. The
/// default is what a sender reports while the controller is switched off.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ControlView {
    pub fps_cap: u32,
    pub bitrate_kbps: u32,
    /// The link's delivered rate while it was the limit, frames a second;
    /// zero until the link has been seen to lag.
    pub capacity_fps: f32,
    /// Frames written and not yet received, beyond those on the wire.
    pub queue_frames: f32,
    /// The current probe interval.
    pub probe_interval_ms: u32,
    /// How many rungs the next probe climbs.
    pub climb: u32,
    /// A probe is out and has not been settled by a cut or a later probe.
    pub probing: bool,
    pub cuts: u32,
    pub probes: u32,
    pub rebuilds: u32,
}

/// The frame-rate ladder for a source of `source_fps` frames a second: from
/// [`RUNG_RATIO`] of the source rate down to 1, each rung at most
/// [`RUNG_RATIO`] of the one above and always at least one lower. The top
/// rung sits under the source rate on purpose: a cap equal to the source
/// rate only adds the grid's own jitter, and no cap at all is the rung
/// above the top.
fn rungs(source_fps: u32) -> impl Iterator<Item = u32> {
    let top = ((source_fps as f32 * RUNG_RATIO) as u32).max(1);
    std::iter::successors(Some(top), |&rung| {
        (rung > 1).then(|| ((rung as f32 * RUNG_RATIO) as u32).max(1).min(rung - 1))
    })
}

/// The highest rung at or under `target_fps`.
fn rung_under(source_fps: u32, target_fps: f32) -> u32 {
    rungs(source_fps)
        .find(|&rung| rung as f32 <= target_fps)
        .unwrap_or(1)
}

/// The `count`-th rung above `cap`, or 0 — no cap — when fewer than
/// `count` rungs lie above it. `count` of 0 would index past the ladder;
/// the callers always climb at least one rung.
fn rungs_above(source_fps: u32, cap: u32, count: u32) -> u32 {
    debug_assert!(count >= 1, "rungs_above climbs at least one rung");
    let above: Vec<u32> = rungs(source_fps).filter(|rung| *rung > cap).collect();
    match above.len().checked_sub(count as usize) {
        Some(at) => above[at],
        None => 0,
    }
}

/// The difference between two cumulative readings; a counter that went
/// backwards reads as no change.
fn delta(now: u64, before: u64) -> u64 {
    now.saturating_sub(before)
}

/// The bitrate that leaves [`CAPACITY_MARGIN`] of a link's headroom, from
/// its delivered frames a second and the bytes in an average frame.
fn capacity_kbps(capacity_fps: f32, bytes_per_frame: Option<f32>) -> u32 {
    let Some(bytes) = bytes_per_frame else {
        return 0;
    };
    (CAPACITY_MARGIN * capacity_fps * bytes * 8.0 / 1000.0) as u32
}

/// Decides the frame-rate cap and the bitrate target from receiver reports.
#[derive(Debug)]
pub struct Controller {
    cfg: ControlConfig,
    /// The report the last step was taken on.
    last: Option<Report>,
    fps_cap: u32,
    bitrate_kbps: u32,
    /// The bitrate the encoder was built at, as far as the controller knows.
    built_kbps: u32,
    /// The source rate as last seen, forgetting 2 frames a second a step.
    source_fps: u32,
    /// The link's delivered rate while frames were piling up, frames a
    /// second.
    capacity_fps: Option<f32>,
    /// Frames delivered, and time passed, since the backlog began; the
    /// capacity is their running average.
    spell_received: u64,
    spell_ns: u64,
    /// Frames the writer handed over during the same steps; a read may
    /// only lower the estimate from a spell that delivered less than it
    /// was offered — the link demonstrably fell behind.
    spell_written: u64,
    bytes_per_frame: Option<f32>,
    queue_frames: f32,
    /// Steps the backlog has been high, and cuts made in that episode.
    high_steps: u32,
    episode_cuts: u32,
    /// Steps a smaller backlog has lasted.
    creep_steps: u32,
    since_cut_ns: u64,
    since_rebuild_ns: u64,
    /// Time the target has been low enough for a rebuild.
    low_target_ns: u64,
    probe_interval_ns: u64,
    /// A probe went out and no cut or later probe has settled it.
    probing: bool,
    /// The cap before that probe, to fall back to if it fails.
    before_probe: u32,
    /// The bitrate target before it, for the same fallback.
    before_bitrate: u32,
    /// How many rungs the next probe climbs.
    climb: u32,
    /// The last cut went below the measured capacity to drain the backlog.
    draining: bool,
    /// `now_ns` of the report the last step was taken on.
    now_ns: u64,
    cuts: u32,
    probes: u32,
    rebuilds: u32,
    rebuild_now: bool,
}

impl Controller {
    pub fn new(cfg: ControlConfig) -> Self {
        Self {
            cfg,
            last: None,
            fps_cap: 0,
            bitrate_kbps: cfg.bitrate_kbps,
            built_kbps: cfg.bitrate_kbps,
            source_fps: 0,
            capacity_fps: None,
            spell_received: 0,
            spell_ns: 0,
            spell_written: 0,
            bytes_per_frame: None,
            queue_frames: 0.0,
            high_steps: 0,
            episode_cuts: 0,
            creep_steps: 0,
            since_cut_ns: 0,
            since_rebuild_ns: REBUILD_SPACING_NS,
            low_target_ns: 0,
            probe_interval_ns: PROBE_AFTER_NS,
            probing: false,
            before_probe: 0,
            before_bitrate: 0,
            climb: 1,
            draining: false,
            now_ns: 0,
            cuts: 0,
            probes: 0,
            rebuilds: 0,
            rebuild_now: false,
        }
    }

    /// Takes one step on a report that just arrived. The first report only
    /// records a baseline; a report that follows the last step too closely
    /// is left for the next one to complete.
    pub fn step(&mut self, report: &Report) -> Decision {
        self.rebuild_now = false;
        let Some(last) = self.last else {
            self.last = Some(*report);
            self.source_fps = report.source_fps;
            return self.decision();
        };
        let dt_ns = report.now_ns.saturating_sub(last.now_ns);
        if dt_ns < MIN_STEP_NS {
            return self.decision();
        }
        self.last = Some(*report);
        self.now_ns = report.now_ns;
        let dt = dt_ns as f32 / NS_PER_S;

        let written = delta(report.written, last.written);
        let received = delta(report.received, last.received);
        let requests = delta(report.keyframe_requests, last.keyframe_requests);
        let written_fps = written as f32 / dt;
        if written > 0 {
            let per_frame = delta(report.written_bytes, last.written_bytes) as f32 / written as f32;
            self.bytes_per_frame = Some(match self.bytes_per_frame {
                None => per_frame,
                Some(old) => old + (per_frame - old) * 0.5,
            });
        }
        self.source_fps = report
            .source_fps
            .max(written_fps as u32)
            .max(self.source_fps.saturating_sub(2));

        // The backlog beyond the frames on the wire, one way.
        let backlog = delta(report.written, report.received) as f32;
        let on_wire = written_fps * report.rtt_ns.max(MIN_RTT_NS) as f32 / NS_PER_S / 2.0;
        self.queue_frames = (backlog - on_wire).max(0.0);
        // While frames pile up the link is the limit, and what it delivered
        // is what it can carry — read off the whole spell of backlog so far,
        // not step by step. One step can bunch frames: a drained backlog
        // leaves in a burst, and the receiver takes headers in batches under
        // load — measured on the real pipeline, 60 frames a second in one
        // step on a link that carries 30, and the cap went right back up
        // into the overload it had just cut out of. A spell cannot: what one
        // report counted late, the next one counts early.
        //
        // A step counts toward the spell only while the queue is one the
        // controller acts on (CREEP_FRAMES up): one standing frame is the
        // writer's own leftovers, and while the cap holds the sender under
        // the link it lingers for whole reports — counting it reads the
        // sender's own rate as the link's. And the estimate falls only on a
        // spell that delivered fewer frames than it was offered: a spell the
        // link kept pace with read the sender's pace, and may only raise it.
        if self.queue_frames >= CREEP_FRAMES {
            self.spell_received += received;
            self.spell_written += written;
            self.spell_ns += dt_ns;
            let delivered = self.spell_received as f32 * NS_PER_S / self.spell_ns as f32;
            // A backlog shorter than MIN_SPELL_NS is one report, bunched or
            // not; the running average becomes the measurement from the
            // second step on.
            let fell_behind = self.spell_written > self.spell_received;
            if self.spell_ns >= MIN_SPELL_NS
                && (fell_behind || self.capacity_fps.is_none_or(|old| delivered >= old))
            {
                self.capacity_fps = Some(delivered);
            }
        } else {
            self.spell_received = 0;
            self.spell_written = 0;
            self.spell_ns = 0;
        }

        if self.queue_frames >= QUEUE_HI_FRAMES {
            self.high_steps += 1;
            self.creep_steps += 1;
        } else {
            self.high_steps = 0;
            if self.queue_frames >= CREEP_FRAMES {
                self.creep_steps += 1;
            } else {
                self.creep_steps = 0;
                self.episode_cuts = 0;
            }
        }
        let creep = self.creep_steps >= CREEP_STEPS;
        let fast = self.high_steps >= CONFIRM_STEPS || (requests > 0 && self.high_steps >= 1);
        // A probe asks whether the link carries more; two steps of any
        // backlog answer no. Measured on the real pipeline, waiting for the
        // ordinary rules let a probe overshoot by half and cost ten frames;
        // cut here and it costs two, with no queue to drain.
        let failed_probe = self.probing && self.creep_steps >= CONFIRM_STEPS;
        if fast || creep || failed_probe {
            self.cut(creep && !fast);
        } else if self.creep_steps == 0 {
            self.since_cut_ns = self.since_cut_ns.saturating_add(dt_ns);
            if self.draining {
                self.restore();
            }
            if self.fps_cap != 0 && self.since_cut_ns >= self.probe_interval_ns {
                self.probe();
            }
        }

        self.since_rebuild_ns = self.since_rebuild_ns.saturating_add(dt_ns);
        let low = self.cfg.rebuild_shrinks_frames
            && !self.cfg.bitrate_honoured
            && (self.bitrate_kbps as f32) < self.built_kbps as f32 * REBUILD_BELOW;
        self.low_target_ns = if low {
            self.low_target_ns.saturating_add(dt_ns)
        } else {
            0
        };
        if low
            && self.low_target_ns >= REBUILD_AFTER_NS
            && self.since_rebuild_ns >= REBUILD_SPACING_NS
        {
            self.built_kbps = self.bitrate_kbps;
            self.since_rebuild_ns = 0;
            self.low_target_ns = 0;
            self.rebuilds += 1;
            self.rebuild_now = true;
        }
        self.decision()
    }

    /// Records what the encoder answered the latest bitrate request
    /// (`Encoder::set_bitrate_kbps`): one that follows the target never
    /// needs a rebuild, one that only pads may. Read at the next step.
    pub fn set_bitrate_honoured(&mut self, honoured: bool) {
        self.cfg.bitrate_honoured = honoured;
    }

    /// Overuse is confirmed: lower the cap to what drains the backlog, and
    /// the bitrate with it. The first cut of an episode halves at most —
    /// unless only a creep was seen, where the link's rate is well measured.
    /// The cut that ends a probe only falls back to where the probe started.
    fn cut(&mut self, creep_only: bool) {
        let failed_probe = self.probing;
        if failed_probe {
            self.probe_interval_ns = (self.probe_interval_ns * 2).min(PROBE_MAX_NS);
            self.climb = 1;
            self.probing = false;
        }
        let capacity = self.capacity_fps.unwrap_or(0.0);
        let settled = capacity * CAPACITY_MARGIN;
        let drained = settled - self.queue_frames / DRAIN_TIME_S;
        let mut rung = rung_under(self.source_fps, drained);
        let mut kbps = capacity_kbps(capacity, self.bytes_per_frame);
        if failed_probe {
            rung = rung.max(self.before_probe);
            // A probe only ever raised the target, so a failed one only
            // lowers it back — not to whatever two steps of backlog read
            // into the capacity, which is too little to measure by.
            kbps = 0;
            self.bitrate_kbps = self.before_bitrate;
        } else if self.episode_cuts == 0 && !creep_only {
            let current = match self.fps_cap {
                0 => (self.source_fps as f32 * RUNG_RATIO) as u32,
                cap => cap,
            };
            rung = rung.max((current as f32 * FIRST_CUT_KEEP) as u32).max(1);
            kbps = kbps.max((self.bitrate_kbps as f32 * FIRST_CUT_KEEP) as u32);
        }
        if self.fps_cap == 0 || rung < self.fps_cap {
            // Count the episode's cut only when the cap actually moves: a
            // first cut whose computed rung is not below the cap (an
            // over-read capacity) must keep the first-cut halving for the
            // cut that does lower something.
            self.episode_cuts += 1;
            self.draining = rung < rung_under(self.source_fps, settled);
            self.fps_cap = rung;
            self.cuts += 1;
            self.since_cut_ns = 0;
        }
        if kbps > 0 {
            self.bitrate_kbps = self.bitrate_kbps.min(kbps);
        }
    }

    /// The backlog is gone: a cap cut below nine tenths of the measured
    /// capacity goes back up to it.
    fn restore(&mut self) {
        self.draining = false;
        let Some(capacity) = self.capacity_fps else {
            return;
        };
        let settled = rung_under(self.source_fps, capacity * CAPACITY_MARGIN);
        if settled > self.fps_cap {
            self.fps_cap = settled;
        }
    }

    /// The backlog is low and no cut came for a probe interval: raise the
    /// cap. A probe that held until now shortens the wait for the next one
    /// and lets it climb further.
    fn probe(&mut self) {
        if self.probing {
            self.probe_interval_ns = (self.probe_interval_ns / 2).max(PROBE_AFTER_NS);
            self.climb = (self.climb * 2).min(MAX_CLIMB);
        }
        let target = rungs_above(self.source_fps, self.fps_cap, self.climb);
        if target == self.fps_cap || (target != 0 && target < self.fps_cap) {
            return;
        }
        self.before_probe = self.fps_cap;
        self.before_bitrate = self.bitrate_kbps;
        self.probing = true;
        self.since_cut_ns = 0;
        self.probes += 1;
        if target == 0 {
            // Above the top rung there is no cap at all, and nothing left
            // to measure.
            self.fps_cap = 0;
            self.bitrate_kbps = self.cfg.bitrate_kbps;
            self.capacity_fps = None;
            self.probe_interval_ns = PROBE_AFTER_NS;
        } else {
            self.fps_cap = target;
            self.bitrate_kbps =
                ((self.bitrate_kbps as f32 / RUNG_RATIO) as u32).min(self.cfg.bitrate_kbps);
        }
    }

    fn decision(&self) -> Decision {
        Decision {
            bitrate_kbps: self.bitrate_kbps,
            fps_cap: self.fps_cap,
            rebuild: self.rebuild_now,
        }
    }

    /// The cap and target in force; zero `fps_cap` means none.
    pub fn decision_now(&self) -> Decision {
        self.decision()
    }

    pub fn view(&self) -> ControlView {
        ControlView {
            fps_cap: self.fps_cap,
            bitrate_kbps: self.bitrate_kbps,
            capacity_fps: self.capacity_fps.unwrap_or(0.0),
            queue_frames: self.queue_frames,
            probe_interval_ms: (self.probe_interval_ns / 1_000_000) as u32,
            climb: self.climb,
            probing: self.probing,
            cuts: self.cuts,
            probes: self.probes,
            rebuilds: self.rebuilds,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;
    const RTT: u64 = 30 * MS;

    fn cfg() -> ControlConfig {
        ControlConfig {
            bitrate_kbps: 8000,
            bitrate_honoured: false,
            rebuild_shrinks_frames: false,
        }
    }

    /// A report at `now_ms` with cumulative readings; 60 frames a second
    /// were written, of 16 700 bytes each, and `received` of them were
    /// received.
    fn report(now_ms: u64, written: u64, received: u64) -> Report {
        Report {
            now_ns: now_ms * MS,
            written,
            written_bytes: written * 16_700,
            received,
            keyframe_requests: 0,
            rtt_ns: RTT,
            source_fps: 60,
        }
    }

    /// Sixty frames a second for `steps` reports 100 ms apart, all
    /// received, from a controller that has already seen `first`.
    fn clean(controller: &mut Controller, first: Report, steps: u32) -> Decision {
        let mut decision = controller.step(&first);
        for i in 1..=steps {
            decision = controller.step(&report(
                first.now_ns / MS + i as u64 * 100,
                first.written + i as u64 * 6,
                first.received + i as u64 * 6,
            ));
        }
        decision
    }

    #[test]
    fn the_ladder_descends_by_a_tenth() {
        assert_eq!(
            rungs(60).collect::<Vec<_>>(),
            vec![
                54, 48, 43, 38, 34, 30, 27, 24, 21, 18, 16, 14, 12, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1
            ]
        );
        assert_eq!(rungs(0).collect::<Vec<_>>(), vec![1]);
        assert_eq!(rungs(3).collect::<Vec<_>>(), vec![2, 1]);
        assert_eq!(
            rungs(120).take(4).collect::<Vec<_>>(),
            vec![108, 97, 87, 78]
        );
    }

    #[test]
    fn a_rung_is_chosen_from_below_and_raised_from_above() {
        assert_eq!(rung_under(60, 40.0), 38);
        assert_eq!(rung_under(60, 100.0), 54);
        assert_eq!(rung_under(60, 0.2), 1);
        assert_eq!(rungs_above(60, 54, 1), 0);
        assert_eq!(rungs_above(60, 12, 1), 14);
        assert_eq!(rungs_above(60, 12, 2), 16);
        assert_eq!(rungs_above(60, 12, 8), 34);
        assert_eq!(rungs_above(60, 12, 10), 43);
        assert_eq!(rungs_above(60, 12, 12), 54);
        assert_eq!(rungs_above(60, 12, 13), 0);
        assert_eq!(rungs_above(60, 1, 1), 2);
    }
    #[test]
    fn a_failed_probe_falls_back_to_where_it_started() {
        let mut controller = Controller::new(cfg());
        let (mut now, mut written) = through_a_cut(&mut controller);
        // The backlog is gone: the cap cut to 1 goes back to nine tenths of
        // the measured capacity at once.
        now += 100;
        controller.step(&report(now, written, written));
        assert_eq!(controller.decision_now().fps_cap, 18);
        // Two seconds on, the cap probes one rung up, and the target with it.
        let probes = controller.view().probes;
        let bitrate_before = controller.decision_now().bitrate_kbps;
        while controller.view().probes == probes {
            now += 100;
            written += 1;
            controller.step(&report(now, written, written));
            assert!(now < 60_000, "the controller never probed");
        }
        assert_eq!(controller.decision_now().fps_cap, 21);
        assert!(controller.decision_now().bitrate_kbps > bitrate_before);
        // The link stops delivering: one high step is not a cut, the second
        // is, and the probe has failed.
        let cuts = controller.view().cuts;
        let mut lagging = report(now, written, written);
        while controller.view().cuts == cuts {
            lagging.now_ns += 100 * MS;
            lagging.written += 2;
            controller.step(&lagging);
            assert!(lagging.now_ns < 10_000 * MS, "the backlog never confirmed");
        }
        assert_eq!(
            controller.decision_now().fps_cap,
            18,
            "back where it started"
        );
        assert_eq!(
            controller.decision_now().bitrate_kbps,
            bitrate_before,
            "the target too"
        );
        assert_eq!(controller.view().probe_interval_ms, 4_000);
        // Holding at 18, the next probe comes sooner and climbs one rung.
        let probes = controller.view().probes;
        let mut healthy = report(lagging.now_ns / MS, lagging.written, lagging.written);
        while controller.view().probes == probes {
            healthy.now_ns += 100 * MS;
            healthy.written += 1;
            healthy.received = healthy.written;
            controller.step(&healthy);
            assert!(healthy.now_ns < 10_000 * MS, "the controller never probed");
        }
        assert_eq!(controller.decision_now().fps_cap, 21);
        assert_eq!(controller.view().probe_interval_ms, 4_000);
        // That probe held: the next one comes after half the wait and
        // climbs two rungs.
        let probes = controller.view().probes;
        let deadline = healthy.now_ns + 10_000 * MS;
        while controller.view().probes == probes {
            healthy.now_ns += 100 * MS;
            healthy.written += 2;
            healthy.received = healthy.written;
            controller.step(&healthy);
            assert!(healthy.now_ns < deadline, "the controller never probed");
        }
        assert_eq!(controller.decision_now().fps_cap, 27);
        assert_eq!(controller.view().probe_interval_ms, 2_000);
    }
    #[test]
    fn the_first_report_only_records() {
        let mut controller = Controller::new(cfg());
        let decision = controller.step(&report(0, 0, 0));
        assert_eq!(decision.fps_cap, 0);
        assert_eq!(decision.bitrate_kbps, 8000);
        assert_eq!(controller.view().queue_frames, 0.0);
    }

    #[test]
    fn two_reports_within_one_step_count_once() {
        let mut controller = Controller::new(cfg());
        controller.step(&report(0, 0, 0));
        controller.step(&report(100, 6, 6));
        // 10 ms later, with a backlog that would confirm at once.
        let decision = controller.step(&report(110, 1000, 6));
        assert_eq!(decision.fps_cap, 0);
        // The next report completes a step measured from the last one taken.
        controller.step(&report(200, 12, 12));
        assert_eq!(controller.view().queue_frames, 0.0);
    }

    #[test]
    fn a_high_backlog_for_two_steps_cuts_and_the_first_cut_halves_at_most() {
        let mut controller = Controller::new(cfg());
        controller.step(&report(0, 0, 0));
        // Six frames written a step, one received: the link carries a sixth.
        let mut now = 0;
        let mut written = 0;
        let mut received = 0;
        let mut decisions = Vec::new();
        for _ in 0..3 {
            now += 100;
            written += 6;
            received += 1;
            decisions.push(controller.step(&report(now, written, received)));
        }
        assert_eq!(decisions[0].fps_cap, 0, "one step alone is not overuse");
        assert_eq!(decisions[1].fps_cap, 27);
        assert_eq!(decisions[1].bitrate_kbps, 4000);
        // Still piling up: the next cut goes by the link's delivered rate.
        assert_eq!(decisions[2].fps_cap, 1);
        assert_eq!(decisions[2].bitrate_kbps, 1202);
    }

    #[test]
    fn a_keyframe_request_on_a_high_backlog_confirms_at_once() {
        let mut controller = Controller::new(cfg());
        controller.step(&report(0, 0, 0));
        let mut now = 100;
        let mut written = 6;
        let mut received = 1;
        assert_eq!(controller.step(&report(now, written, received)).fps_cap, 0);
        now += 100;
        written += 6;
        received += 1;
        let mut report = report(now, written, received);
        report.keyframe_requests = 1;
        assert_eq!(controller.step(&report).fps_cap, 27);
    }

    /// Drives the controller through a link that carries a third of a
    /// 60 fps stream for two seconds: three cuts, the cap on the floor.
    fn through_a_cut(controller: &mut Controller) -> (u64, u64) {
        controller.step(&report(0, 0, 0));
        let mut now = 0;
        let mut written = 0;
        for _ in 0..20 {
            now += 100;
            written += 6;
            controller.step(&report(now, written, written / 3));
        }
        assert_eq!(controller.decision_now().fps_cap, 1);
        (now, written)
    }

    #[test]
    fn a_failed_probe_doubles_the_interval() {
        let mut controller = Controller::new(cfg());
        let (mut now, mut written) = through_a_cut(&mut controller);
        let mut received = written;
        for doubled in [4_000u32, 8_000, 8_000] {
            // The link carries everything again: the backlog clears and
            // the cap probes up.
            let probes = controller.view().probes;
            while controller.view().probes == probes {
                now += 100;
                written += u64::from(controller.decision_now().fps_cap) / 10;
                received = written;
                controller.step(&report(now, written, received));
                assert!(now < 400_000, "the controller never probed");
            }
            // The probe fails: the link stops delivering until the cut.
            let cuts = controller.view().cuts;
            while controller.view().cuts == cuts {
                now += 100;
                written += 1;
                controller.step(&report(now, written, received));
                assert!(now < 400_000, "the controller never cut");
            }
            assert_eq!(controller.view().probe_interval_ms, doubled);
        }
    }
    #[test]
    fn probes_come_every_two_seconds_while_they_hold() {
        let mut controller = Controller::new(cfg());
        let (mut now, mut written) = through_a_cut(&mut controller);
        let mut probes_seen = controller.view().probes;
        let mut waits = Vec::new();
        let mut last_probe_at = now;
        while waits.len() < 4 {
            now += 100;
            written += u64::from(controller.decision_now().fps_cap) / 10;
            controller.step(&report(now, written, written));
            if controller.view().probes > probes_seen {
                probes_seen = controller.view().probes;
                waits.push(now - last_probe_at);
                last_probe_at = now;
            }
            assert!(now < 60_000, "the controller never probed");
        }
        assert_eq!(waits, vec![2_000, 2_000, 2_000, 2_000]);
        assert_eq!(controller.view().probe_interval_ms, 2_000);
    }
    #[test]
    fn a_clean_link_is_never_cut_or_measured() {
        let mut controller = Controller::new(cfg());
        let decision = clean(&mut controller, report(0, 0, 0), 200);
        assert_eq!(decision.fps_cap, 0);
        assert_eq!(decision.bitrate_kbps, 8000);
        let view = controller.view();
        assert_eq!(view.cuts, 0);
        assert_eq!(view.capacity_fps, 0.0);
        assert_eq!(view.probe_interval_ms, 2000);
    }

    #[test]
    fn a_rebuild_is_asked_for_a_persistent_low_target_and_only_once() {
        let mut config = cfg();
        config.rebuild_shrinks_frames = true;
        let mut controller = Controller::new(config);
        controller.step(&report(0, 0, 0));
        let mut now = 0;
        let mut written = 0;
        let mut rebuilds = Vec::new();
        for i in 0..400 {
            now += 100;
            written += 6;
            // A link carrying a sixth of the stream, for thirty seconds.
            let received = if i < 300 { written / 6 } else { written };
            let decision = controller.step(&report(now, written, received));
            if decision.rebuild {
                rebuilds.push((now, decision.bitrate_kbps));
            }
        }
        assert_eq!(rebuilds, vec![(5_100, 1_202)]);
    }

    #[test]
    fn an_honoured_encoder_or_a_padding_free_one_is_never_rebuilt() {
        for (honoured, shrinks) in [(true, true), (false, false)] {
            let mut config = cfg();
            config.rebuild_shrinks_frames = shrinks;
            config.bitrate_honoured = honoured;
            let mut controller = Controller::new(config);
            controller.step(&report(0, 0, 0));
            let mut now = 0;
            let mut written = 0;
            for _ in 0..300 {
                now += 100;
                written += 6;
                let decision = controller.step(&report(now, written, written / 8));
                assert!(!decision.rebuild);
            }
        }
    }

    #[test]
    fn a_bunched_report_does_not_read_as_a_faster_link() {
        let mut controller = Controller::new(cfg());
        controller.step(&report(0, 0, 0));
        // Five steps of a link that carries 20 frames a second, its fourth
        // report arriving late with the fifth. Read step by step the last
        // sample is 40 frames a second and the estimate 25; over the spell
        // the link delivered what it delivered.
        let mut written = 0;
        let mut received = 0;
        for (step, delivered) in [2, 2, 2, 0, 4].iter().enumerate() {
            written += 6;
            received += *delivered;
            controller.step(&report(100 * (step as u64 + 1), written, received));
            assert!(controller.view().queue_frames >= 1.0);
        }
        assert_eq!(controller.view().capacity_fps, 20.0);
        // A spell that ends forgets its count: the next one starts afresh.
        controller.step(&report(600, 36, 36));
        assert_eq!(controller.view().queue_frames, 0.0);
        // One frame a second for one step: a single report, not yet a spell.
        controller.step(&report(700, 42, 37));
        assert_eq!(controller.view().capacity_fps, 20.0);
        controller.step(&report(800, 48, 38));
        assert_eq!(controller.view().capacity_fps, 10.0);
    }

    #[test]
    fn the_encoders_answer_is_read_at_the_next_step() {
        // A link carrying a sixth of the stream, for forty seconds.
        let run = |answer_at: Option<u32>| {
            let mut config = cfg();
            config.rebuild_shrinks_frames = true;
            let mut controller = Controller::new(config);
            controller.step(&report(0, 0, 0));
            let mut now = 0;
            let mut written = 0;
            let mut rebuilds = Vec::new();
            for step in 0..400 {
                now += 100;
                written += 6;
                if let Some(at) = answer_at
                    && at == step
                {
                    // The encoder's answer arrived with a report.
                    controller.set_bitrate_honoured(true);
                }
                let decision = controller.step(&report(now, written, written / 6));
                if decision.rebuild {
                    rebuilds.push(now);
                }
            }
            rebuilds
        };
        // The encoder follows: never a rebuild, whenever the answer comes.
        assert!(run(Some(0)).is_empty());
        assert!(run(Some(20)).is_empty());
        // An encoder that only pads: one, five seconds after the target
        // went low.
        assert_eq!(run(None), vec![5_100]);
    }

    #[test]
    fn counters_that_go_backwards_read_as_no_change() {
        let mut controller = Controller::new(cfg());
        controller.step(&report(0, 1000, 1000));
        let decision = controller.step(&report(100, 6, 2));
        assert_eq!(decision.fps_cap, 0);
        assert!(controller.view().queue_frames.is_finite());
    }

    #[test]
    fn a_static_source_keeps_its_source_rate_for_a_while() {
        let mut controller = Controller::new(cfg());
        let mut report = report(0, 0, 0);
        report.source_fps = 60;
        controller.step(&report);
        // Nothing captured, nothing written: the rate is remembered and
        // fades by two frames a second a step.
        report.source_fps = 0;
        report.now_ns += 100 * MS;
        controller.step(&report);
        assert_eq!(controller.source_fps, 58);
    }
}
