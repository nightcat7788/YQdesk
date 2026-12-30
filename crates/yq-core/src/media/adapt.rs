//! Bitrate-first adaptation controller v2 (plan 3A Task 4).
//!
//! Pure logic with no threads, sockets or devices: the sender feeds one
//! [`Report`] per receiver-report tick and applies the returned [`Decision`].
//!
//! Control law:
//! - Capacity is the EWMA of `completed_bytes` per second (from the receiver's
//!   `StreamReport`), published only after [`FIRST_PUBLISH_REPORTS`] reports.
//! - Target bitrate is `CAPACITY_MARGIN * (capacity - parity_bytes_per_sec)`
//!   on cuts; climbs step up through [`TIERS`] (starting at `(8000, 30)` or
//!   `(constructed, 30)` when constructed below 8000) after holding clean for
//!   [`TIER_HOLD_NS`]. A failed climb retreats one tier and doubles its wait
//!   up to [`CLIMB_FAIL_WAIT_MAX_NS`].
//! - Overload is either the v1 backlog spell (`queue >= 4` for 2 steps over
//!   [`MIN_SPELL_NS`]) or `late_starved` growing by at least
//!   [`STARVED_GROWTH`] in one step. The first cut of a spell keeps at least
//!   half the current target; every target is floored at [`MIN_TARGET_KBPS`].
//!   Without `StreamReport`s (an older receiver), cuts fall back to halving.
//! - `fps_cap` drops to [`LOW_FPS_CAP`] only when target < [`FPS_CAP_BELOW_KBPS`].
//! - Resolution scaling reads the *pre-floor* target so a ~400 kbps link
//!   still reaches [`ScaleTier::S50`] while the bitrate target floors at 500.
//!   Disabled when [`AdaptConfig::scaled_rebuild`] is false.
//! - Rebuilds fire on bitrate-tier changes, scale-tier changes, or when a
//!   non-honouring encoder is built more than [`REBUILD_ABOVE_RATIO`] above
//!   the target. Rate-only climbs (`fps_cap` 30 -> 0 at the same bitrate) do
//!   not pay a rebuild. Rebuilds obey 2 s spacing, at most 4 in 10 s, and a
//!   5 s cooldown after any encoder answer (accepted or refused).

use std::collections::VecDeque;

use crate::platform::ScaleTier;

const CAPACITY_MARGIN: f32 = 0.9;
const CAPACITY_EWMA_ALPHA: f32 = 0.2;
const FIRST_PUBLISH_REPORTS: u32 = 3;
const REBUILD_ABOVE_RATIO: f32 = 1.25;
const REBUILD_SPACING_NS: u64 = 2_000_000_000;
const REBUILD_WINDOW_NS: u64 = 10_000_000_000;
const REBUILD_WINDOW_MAX: usize = 4;
const ANSWER_COOLDOWN_NS: u64 = 5_000_000_000;
const TIER_HOLD_NS: u64 = 2_000_000_000;
const CLIMB_FAIL_WAIT_NS: u64 = 2_000_000_000;
const CLIMB_FAIL_WAIT_MAX_NS: u64 = 8_000_000_000;
const TIERS: [(u32, u32); 4] = [(8000, 30), (16000, 60), (32000, 60), (64000, 60)];
const QUEUE_HI_FRAMES: f32 = 4.0;
const CONFIRM_STEPS: u32 = 2;
const MIN_SPELL_NS: u64 = 200_000_000;
const MIN_STEP_NS: u64 = 50_000_000;
const MIN_RTT_NS: u64 = 20_000_000;
const STARVED_GROWTH: u64 = 2;
const FIRST_CUT_KEEP: f32 = 0.5;
const DRAIN_TIME_S: f32 = 0.5;
const DRAIN_MAX_FRAMES: f32 = 6.0;
const FPS_CAP_BELOW_KBPS: u32 = 2000;
const LOW_FPS_CAP: u32 = 30;
const MIN_TARGET_KBPS: u32 = 500;
const SCALE_STEPS: [(u32, ScaleTier); 3] = [
    (1200, ScaleTier::S85),
    (800, ScaleTier::S66),
    (500, ScaleTier::S50),
];
/// Hysteresis margin above a scale cut point before scaling back up so a
/// link hovering right across 1200 / 800 / 500 kbps does not sawtooth.
const SCALE_UP_HYSTERESIS_KBPS: u32 = 120;
/// Hold sustained low capacity in the clean branch before triggering a scaled rebuild.
const CLEAN_SCALE_HOLD_NS: u64 = 1_000_000_000;
/// Cooldown between fallback halving cuts when the peer sends no `StreamReport`.
const FALLBACK_CUT_COOLDOWN_NS: u64 = 1_000_000_000;
/// Treat the link as application-limited when delivered bytes keep up with offered bytes.
const APP_LIMITED_RATIO: f32 = 0.9;

/// What the sender knows over one reporting interval.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub now_ns: u64,
    pub written: u64,
    pub written_bytes: u64,
    pub received: u64,
    pub completed_bytes: u64,
    pub late_starved: u64,
    pub parity_bytes: u64,
    pub keyframe_requests: u64,
    pub rtt_ns: u64,
    pub source_fps: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AdaptConfig {
    /// Constructed bitrate: base for the tier ladder and soft ceiling.
    pub bitrate_kbps: u32,
    /// Whether the encoder supports scaled rebuilds (`capabilities().scaled_rebuild`).
    pub scaled_rebuild: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    /// Target bitrate for this step (kbps).
    pub bitrate_kbps: u32,
    /// Frame-rate cap; `0` means uncapped.
    pub fps_cap: u32,
    /// Whether the encoder should be rebuilt at `(bitrate_kbps, scale)`.
    pub rebuild: bool,
    /// Output scaling tier.
    pub scale: ScaleTier,
}

/// Snapshot view exposed to `SenderSnapshot` and benchmarks.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AdaptView {
    pub tier: u32,
    pub bitrate_kbps: u32,
    pub fps_cap: u32,
    pub scale: ScaleTier,
    pub capacity_kbps: u32,
    pub queue_frames: f32,
    pub cuts: u32,
    pub climbs: u32,
    /// Rebuild requests, including the one-off recovery cut.
    pub rebuilds: u32,
    pub episodes: u32,
}

#[derive(Debug)]
pub struct AdaptController {
    constructed_kbps: u32,
    scaled_rebuild: bool,
    tiers: Vec<(u32, u32)>,
    tier: usize,
    bitrate_kbps: u32,
    /// Unfloored target used solely for scale-tier selection.
    raw_target_kbps: u32,
    fps_cap: u32,
    scale: ScaleTier,
    /// Latest bitrate the encoder is actually built at.
    built_kbps: u32,
    /// Latest scale the encoder is actually built at.
    built_scale: ScaleTier,
    /// Previous step's cumulative counters.
    prev: Option<Report>,
    stream_report_seen: bool,
    capacity_reports: u32,
    capacity_ewma_kbps: Option<f32>,
    offered_ewma_kbps: Option<f32>,
    parity_ewma_kbps: f32,
    /// Backlog spell detection.
    high_steps: u32,
    spell_start_ns: Option<u64>,
    in_overload: bool,
    queue_frames: f32,
    /// Hold / climb-failure state.
    tier_entered_ns: Option<u64>,
    climb_wait_ns: u64,
    last_climb_from: Option<(usize, u64)>,
    /// Rebuild budgeting and answer cooldown.
    rebuild_times: VecDeque<u64>,
    answer_cooldown_until_ns: u64,
    /// Sustained clean-branch scale change and fallback halving cooldown.
    clean_scale_since_ns: Option<u64>,
    last_cut_ns: Option<u64>,
    /// Counters for [`AdaptView`].
    cuts: u32,
    climbs: u32,
    rebuilds: u32,
    episodes: u32,
}

impl AdaptController {
    pub fn new(cfg: AdaptConfig) -> Self {
        let tiers = build_tiers(cfg.bitrate_kbps);
        let (start_bps, start_fps) = tiers[0];
        let bitrate_kbps = start_bps.min(cfg.bitrate_kbps);
        Self {
            constructed_kbps: cfg.bitrate_kbps,
            scaled_rebuild: cfg.scaled_rebuild,
            tiers,
            tier: 0,
            bitrate_kbps,
            raw_target_kbps: bitrate_kbps,
            fps_cap: start_fps,
            scale: ScaleTier::Full,
            built_kbps: cfg.bitrate_kbps,
            built_scale: ScaleTier::Full,
            prev: None,
            stream_report_seen: false,
            capacity_reports: 0,
            capacity_ewma_kbps: None,
            offered_ewma_kbps: None,
            parity_ewma_kbps: 0.0,
            high_steps: 0,
            spell_start_ns: None,
            in_overload: false,
            queue_frames: 0.0,
            tier_entered_ns: None,
            climb_wait_ns: TIER_HOLD_NS,
            last_climb_from: None,
            rebuild_times: VecDeque::new(),
            answer_cooldown_until_ns: 0,
            clean_scale_since_ns: None,
            last_cut_ns: None,
            cuts: 0,
            climbs: 0,
            rebuilds: 0,
            episodes: 0,
        }
    }

    /// Records the encoder's answer (accepted or refused) to the most recent
    /// rebuild request and suppresses further rebuild requests for 5 seconds.
    pub fn on_encoder_answer(&mut self, now_ns: u64, done: bool) {
        self.answer_cooldown_until_ns = now_ns.saturating_add(ANSWER_COOLDOWN_NS);
        if done {
            self.built_kbps = self.bitrate_kbps;
            self.built_scale = self.scale;
        }
    }

    /// Applies an immediate half-target recovery cut, bypassing rebuild budget
    /// and tier hold waits.
    pub fn recovery_cut(&mut self, now_ns: u64, target_kbps: u32) {
        let floored = target_kbps.max(MIN_TARGET_KBPS).min(self.constructed_kbps);
        self.raw_target_kbps = target_kbps.min(self.constructed_kbps);
        self.bitrate_kbps = floored;
        self.built_kbps = floored;
        self.scale = self.pick_scale(self.raw_target_kbps, self.scale);
        self.built_scale = self.scale;
        self.fps_cap = if self.bitrate_kbps < FPS_CAP_BELOW_KBPS {
            LOW_FPS_CAP
        } else {
            0
        };
        self.sync_tier_to_bitrate();
        self.tier_entered_ns = Some(now_ns);
        self.episodes = self.episodes.saturating_add(1);
        // The sender also issues an encoder rebuild on this path. Include
        // that request in telemetry, but keep recovery outside the normal
        // rate-limit window (record_rebuild also debits that budget).
        self.rebuilds = self.rebuilds.saturating_add(1);
    }

    pub fn decision_now(&self) -> Decision {
        Decision {
            bitrate_kbps: self.bitrate_kbps,
            fps_cap: self.fps_cap,
            rebuild: false,
            scale: self.scale,
        }
    }

    pub fn view(&self) -> AdaptView {
        AdaptView {
            tier: self.tier as u32,
            bitrate_kbps: self.bitrate_kbps,
            fps_cap: self.fps_cap,
            scale: self.scale,
            capacity_kbps: self
                .capacity_ewma_kbps
                .map_or(0, |cap| cap.max(0.0).round() as u32),
            queue_frames: self.queue_frames,
            cuts: self.cuts,
            climbs: self.climbs,
            rebuilds: self.rebuilds,
            episodes: self.episodes,
        }
    }

    pub fn step(&mut self, report: &Report) -> Decision {
        if self.tier_entered_ns.is_none() {
            self.tier_entered_ns = Some(report.now_ns);
        }
        let Some(prev) = self.prev else {
            self.prev = Some(*report);
            if report.completed_bytes > 0 || report.late_starved > 0 || report.parity_bytes > 0 {
                self.stream_report_seen = true;
            }
            return self.decision_now();
        };
        let dt_ns = report.now_ns.saturating_sub(prev.now_ns);
        if dt_ns < MIN_STEP_NS {
            return self.decision_now();
        }
        let dt_s = dt_ns as f32 / 1_000_000_000.0;
        self.prev = Some(*report);

        if report.completed_bytes > 0 || report.late_starved > 0 || report.parity_bytes > 0 {
            self.stream_report_seen = true;
        }
        // Update capacity & parity EWMAs when a StreamReport has been observed.
        let mut inst_app_limited = false;
        let mut inst_delivering_all = false;
        if self.stream_report_seen {
            let d_bytes = report.completed_bytes.saturating_sub(prev.completed_bytes);
            let d_written = report.written_bytes.saturating_sub(prev.written_bytes);
            let d_parity = report.parity_bytes.saturating_sub(prev.parity_bytes);
            let sample_kbps = (d_bytes as f32 * 8.0) / (dt_s * 1000.0);
            let offered_kbps = (d_written as f32 * 8.0) / (dt_s * 1000.0);
            let parity_kbps = (d_parity as f32 * 8.0) / (dt_s * 1000.0);
            inst_delivering_all =
                offered_kbps == 0.0 || sample_kbps >= offered_kbps * APP_LIMITED_RATIO;
            inst_app_limited =
                offered_kbps < (self.bitrate_kbps as f32) * 0.75 && inst_delivering_all;
            self.capacity_reports = self.capacity_reports.saturating_add(1);
            let cap = match self.capacity_ewma_kbps {
                None => sample_kbps,
                Some(old) => old * (1.0 - CAPACITY_EWMA_ALPHA) + sample_kbps * CAPACITY_EWMA_ALPHA,
            };
            let offered = match self.offered_ewma_kbps {
                None => offered_kbps,
                Some(old) => old * (1.0 - CAPACITY_EWMA_ALPHA) + offered_kbps * CAPACITY_EWMA_ALPHA,
            };
            self.capacity_ewma_kbps = Some(cap);
            self.offered_ewma_kbps = Some(offered);
            self.parity_ewma_kbps = self.parity_ewma_kbps * (1.0 - CAPACITY_EWMA_ALPHA)
                + parity_kbps * CAPACITY_EWMA_ALPHA;
        }

        // Queue estimate discounting frames expected to be in flight over one RTT.
        let rtt_s = report.rtt_ns.max(MIN_RTT_NS) as f32 / 1_000_000_000.0;
        let fps = report.source_fps.max(1) as f32;
        let in_flight = fps * rtt_s;
        let outstanding = report.written.saturating_sub(report.received) as f32;
        self.queue_frames = (outstanding - in_flight).max(0.0);

        let backlog_overload = if self.queue_frames >= QUEUE_HI_FRAMES {
            self.high_steps = self.high_steps.saturating_add(1);
            let start = *self.spell_start_ns.get_or_insert(report.now_ns);
            self.high_steps >= CONFIRM_STEPS && report.now_ns.saturating_sub(start) >= MIN_SPELL_NS
        } else {
            self.high_steps = 0;
            self.spell_start_ns = None;
            false
        };
        let d_starved = report.late_starved.saturating_sub(prev.late_starved);
        let starved_overload = self.stream_report_seen && d_starved >= STARVED_GROWTH;
        let overload = backlog_overload || starved_overload;

        let mut want_rebuild = false;
        if overload {
            let first_cut = !self.in_overload;
            self.in_overload = true;
            self.clean_scale_since_ns = None;

            // If we just climbed, retreat one tier and double the wait.
            let mut retreated_to = None;
            if let Some((from_tier, climbed_at)) = self.last_climb_from.take()
                && report.now_ns.saturating_sub(climbed_at) <= CLIMB_FAIL_WAIT_MAX_NS
            {
                retreated_to = Some(from_tier);
                self.tier = from_tier;
                self.climb_wait_ns =
                    (self.climb_wait_ns * 2).clamp(CLIMB_FAIL_WAIT_NS, CLIMB_FAIL_WAIT_MAX_NS);
            }

            let can_fallback_cut = first_cut
                || self
                    .last_cut_ns
                    .is_none_or(|t| report.now_ns.saturating_sub(t) >= FALLBACK_CUT_COOLDOWN_NS);
            let raw_target = if self.capacity_reports >= FIRST_PUBLISH_REPORTS {
                let cap_kbps = self.capacity_ewma_kbps.unwrap_or(0.0);
                let net_kbps = (cap_kbps - self.parity_ewma_kbps).max(0.0);
                let drain_s = DRAIN_TIME_S.max(DRAIN_MAX_FRAMES / fps);
                let backlog_kbps = if drain_s > 0.0 && report.written > 0 {
                    let avg_frame_bits =
                        (report.written_bytes as f32 * 8.0) / (report.written as f32);
                    (self.queue_frames.min(DRAIN_MAX_FRAMES) * avg_frame_bits) / (drain_s * 1000.0)
                } else {
                    0.0
                };
                self.cuts = self.cuts.saturating_add(1);
                self.last_cut_ns = Some(report.now_ns);
                (CAPACITY_MARGIN * net_kbps - backlog_kbps).max(0.0) as u32
            } else if can_fallback_cut {
                // No published capacity yet (startup or older receiver): halve at most once per cooldown.
                self.cuts = self.cuts.saturating_add(1);
                self.last_cut_ns = Some(report.now_ns);
                (self.bitrate_kbps as f32 * FIRST_CUT_KEEP) as u32
            } else {
                self.raw_target_kbps
            };

            let raw_target = if first_cut {
                raw_target.max((self.bitrate_kbps as f32 * FIRST_CUT_KEEP) as u32)
            } else {
                raw_target
            };
            self.raw_target_kbps = raw_target.min(self.constructed_kbps);
            self.bitrate_kbps = self.raw_target_kbps.max(MIN_TARGET_KBPS);
            self.sync_tier_to_bitrate();
            if let Some(from_tier) = retreated_to {
                self.tier = self.tier.min(from_tier);
            }
            self.tier_entered_ns = Some(report.now_ns);
            self.fps_cap = if self.bitrate_kbps < FPS_CAP_BELOW_KBPS {
                LOW_FPS_CAP
            } else {
                0
            };
            let new_scale = self.pick_scale(self.raw_target_kbps, self.scale);
            if new_scale != self.scale {
                self.scale = new_scale;
                want_rebuild = true;
            }
            if (self.built_kbps as f32) > (self.bitrate_kbps as f32 * REBUILD_ABOVE_RATIO) {
                want_rebuild = true;
            }
        } else {
            self.in_overload = false;
            // Track capacity-driven scale adjustment only after sustained low/high capacity.
            if self.capacity_reports >= FIRST_PUBLISH_REPORTS
                && let Some(cap_kbps) = self.capacity_ewma_kbps
            {
                let net_kbps = (cap_kbps - self.parity_ewma_kbps).max(0.0);
                let desired = (CAPACITY_MARGIN * net_kbps) as u32;
                let desired_clamped = desired.min(self.constructed_kbps);
                let new_scale = self.pick_scale(desired_clamped, self.scale);
                let shortfall =
                    (self.bitrate_kbps as f32) > (desired_clamped as f32 * REBUILD_ABOVE_RATIO);
                let ewma_app_limited = self
                    .offered_ewma_kbps
                    .is_some_and(|off| cap_kbps >= off * APP_LIMITED_RATIO);
                let app_limited = (scale_rank(new_scale) > scale_rank(self.scale) || shortfall)
                    && (ewma_app_limited || inst_app_limited || inst_delivering_all);
                if (new_scale != self.scale || shortfall) && !app_limited {
                    let since = *self.clean_scale_since_ns.get_or_insert(report.now_ns);
                    if report.now_ns.saturating_sub(since) >= CLEAN_SCALE_HOLD_NS {
                        self.clean_scale_since_ns = None;
                        self.raw_target_kbps = desired_clamped;
                        self.bitrate_kbps = desired_clamped.max(MIN_TARGET_KBPS);
                        self.sync_tier_to_bitrate();
                        self.scale = new_scale;
                        self.fps_cap = if self.bitrate_kbps < FPS_CAP_BELOW_KBPS {
                            LOW_FPS_CAP
                        } else {
                            0
                        };
                        if new_scale != self.built_scale
                            || (self.built_kbps as f32)
                                > (self.bitrate_kbps as f32 * REBUILD_ABOVE_RATIO)
                        {
                            want_rebuild = true;
                        }
                        self.tier_entered_ns = Some(report.now_ns);
                    }
                } else {
                    self.clean_scale_since_ns = None;
                }
            }

            // Climb one step or tier after holding clean for the current wait duration.
            let entered = self.tier_entered_ns.unwrap_or(report.now_ns);
            let wait = if self.last_climb_from.is_none() && self.climb_wait_ns > TIER_HOLD_NS {
                self.climb_wait_ns
            } else {
                TIER_HOLD_NS
            };
            let link_has_headroom = if self.capacity_reports >= FIRST_PUBLISH_REPORTS
                && let Some(cap_kbps) = self.capacity_ewma_kbps
            {
                let net_kbps = (cap_kbps - self.parity_ewma_kbps).max(0.0);
                let desired = (CAPACITY_MARGIN * net_kbps) as u32;
                let delivering_offered = inst_delivering_all
                    || self
                        .offered_ewma_kbps
                        .is_none_or(|off| cap_kbps >= off * APP_LIMITED_RATIO);
                delivering_offered || desired > self.bitrate_kbps.saturating_mul(5) / 4
            } else {
                true
            };
            if report.now_ns.saturating_sub(entered) >= wait && link_has_headroom {
                if self.scale != ScaleTier::Full {
                    let next_kbps = self.next_scale_probe_kbps();
                    let next_scale = self.pick_scale(next_kbps, self.scale);
                    if next_kbps > self.bitrate_kbps || next_scale != self.scale {
                        self.raw_target_kbps = next_kbps;
                        self.bitrate_kbps = next_kbps.max(MIN_TARGET_KBPS);
                        self.scale = next_scale;
                        self.fps_cap = if self.bitrate_kbps < FPS_CAP_BELOW_KBPS {
                            LOW_FPS_CAP
                        } else {
                            0
                        };
                        self.climbs = self.climbs.saturating_add(1);
                        self.tier_entered_ns = Some(report.now_ns);
                        self.last_climb_from = Some((self.tier, report.now_ns));
                        want_rebuild = true;
                    }
                } else if self.bitrate_kbps.saturating_mul(2) < self.tiers[self.tier].0 {
                    let next_kbps = self
                        .bitrate_kbps
                        .saturating_mul(2)
                        .min(self.tiers[self.tier].0)
                        .min(self.constructed_kbps);
                    self.raw_target_kbps = next_kbps;
                    self.bitrate_kbps = next_kbps.max(MIN_TARGET_KBPS);
                    self.fps_cap = if self.bitrate_kbps < FPS_CAP_BELOW_KBPS {
                        LOW_FPS_CAP
                    } else {
                        0
                    };
                    self.climbs = self.climbs.saturating_add(1);
                    self.tier_entered_ns = Some(report.now_ns);
                    self.last_climb_from = Some((self.tier, report.now_ns));
                    want_rebuild = true;
                } else if self.tier + 1 < self.tiers.len() && self.can_climb_to_next() {
                    let prev_tier = self.tier;
                    let prev_bitrate_kbps = self.bitrate_kbps;
                    self.tier += 1;
                    let (new_kbps, new_fps) = self.tiers[self.tier];
                    let new_kbps = new_kbps.min(self.constructed_kbps);
                    self.bitrate_kbps = new_kbps;
                    self.raw_target_kbps = new_kbps;
                    self.fps_cap = new_fps;
                    self.scale = self.pick_scale(self.raw_target_kbps, self.scale);
                    self.climbs = self.climbs.saturating_add(1);
                    self.tier_entered_ns = Some(report.now_ns);
                    if new_kbps != prev_bitrate_kbps {
                        self.last_climb_from = Some((prev_tier, report.now_ns));
                        want_rebuild = true;
                    }
                } else if self.bitrate_kbps < self.constructed_kbps {
                    let next_kbps = self
                        .bitrate_kbps
                        .saturating_mul(2)
                        .min(self.constructed_kbps);
                    self.raw_target_kbps = next_kbps;
                    self.bitrate_kbps = next_kbps.max(MIN_TARGET_KBPS);
                    self.fps_cap = if self.bitrate_kbps < FPS_CAP_BELOW_KBPS {
                        LOW_FPS_CAP
                    } else {
                        0
                    };
                    self.climbs = self.climbs.saturating_add(1);
                    self.tier_entered_ns = Some(report.now_ns);
                    self.last_climb_from = Some((self.tier, report.now_ns));
                    want_rebuild = true;
                }
            }
        }

        // Rebuild when scale differs, or after a cut/downscale when the encoder
        // is still built more than REBUILD_ABOVE_RATIO away from the target.
        if (self.scale != self.built_scale)
            || ((self.cuts > 0 || self.scale != ScaleTier::Full)
                && (self.built_kbps as f32) > (self.bitrate_kbps as f32 * REBUILD_ABOVE_RATIO))
            || ((self.bitrate_kbps as f32) > (self.built_kbps as f32 * REBUILD_ABOVE_RATIO))
        {
            want_rebuild = true;
        }

        let rebuild = if want_rebuild && self.allow_rebuild(report.now_ns) {
            self.record_rebuild(report.now_ns);
            true
        } else {
            false
        };
        Decision {
            bitrate_kbps: self.bitrate_kbps,
            fps_cap: self.fps_cap,
            rebuild,
            scale: self.scale,
        }
    }

    fn sync_tier_to_bitrate(&mut self) {
        self.tier = self
            .tiers
            .iter()
            .rposition(|&(kbps, _)| kbps <= self.bitrate_kbps)
            .unwrap_or(0);
    }

    fn next_scale_probe_kbps(&self) -> u32 {
        let threshold_target = match self.scale {
            ScaleTier::S50 => 500 + SCALE_UP_HYSTERESIS_KBPS,
            ScaleTier::S66 => 800 + SCALE_UP_HYSTERESIS_KBPS,
            ScaleTier::S85 => 1200 + SCALE_UP_HYSTERESIS_KBPS,
            ScaleTier::Full => self.bitrate_kbps,
        };
        let step_up = self.bitrate_kbps.saturating_mul(5) / 4;
        threshold_target.max(step_up).min(self.constructed_kbps)
    }

    fn can_climb_to_next(&self) -> bool {
        // Never climb back to a full-size tier while scaled down for capacity;
        // otherwise climbs are gated by the hold / failure-backoff wait.
        self.tier + 1 < self.tiers.len() && self.scale == ScaleTier::Full
    }

    fn pick_scale(&self, raw_target_kbps: u32, current: ScaleTier) -> ScaleTier {
        if !self.scaled_rebuild {
            return ScaleTier::Full;
        }
        // Choose the lowest tier whose threshold raw_target_kbps falls below.
        let mut target = ScaleTier::Full;
        for (threshold, tier) in SCALE_STEPS {
            if raw_target_kbps < threshold {
                target = tier;
            }
        }
        // Hysteresis when moving back *up* toward Full.
        if scale_rank(target) < scale_rank(current) {
            for (threshold, tier) in SCALE_STEPS {
                if current == tier && raw_target_kbps < threshold + SCALE_UP_HYSTERESIS_KBPS {
                    return current;
                }
            }
        }
        target
    }

    fn allow_rebuild(&mut self, now_ns: u64) -> bool {
        if now_ns < self.answer_cooldown_until_ns {
            return false;
        }
        while let Some(&front) = self.rebuild_times.front() {
            if now_ns.saturating_sub(front) >= REBUILD_WINDOW_NS {
                self.rebuild_times.pop_front();
            } else {
                break;
            }
        }
        if self.rebuild_times.len() >= REBUILD_WINDOW_MAX {
            return false;
        }
        if let Some(&last) = self.rebuild_times.back()
            && now_ns.saturating_sub(last) < REBUILD_SPACING_NS
        {
            return false;
        }
        true
    }

    fn record_rebuild(&mut self, now_ns: u64) {
        self.rebuild_times.push_back(now_ns);
        self.rebuilds = self.rebuilds.saturating_add(1);
    }
}

fn scale_rank(tier: ScaleTier) -> u8 {
    match tier {
        ScaleTier::Full => 0,
        ScaleTier::S85 => 1,
        ScaleTier::S66 => 2,
        ScaleTier::S50 => 3,
    }
}

fn build_tiers(constructed_kbps: u32) -> Vec<(u32, u32)> {
    let mut tiers = Vec::new();
    if constructed_kbps < TIERS[0].0 {
        tiers.push((constructed_kbps, LOW_FPS_CAP));
    } else {
        for &(kbps, fps) in &TIERS {
            if kbps <= constructed_kbps {
                tiers.push((kbps, fps));
            }
        }
    }
    let top = (constructed_kbps, 0);
    if tiers.last() != Some(&top) {
        tiers.push(top);
    }
    tiers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_screen_after_prior_cut_does_not_spiral_to_s50() {
        let mut ctrl = AdaptController::new(AdaptConfig {
            bitrate_kbps: 8_000,
            scaled_rebuild: true,
        });
        let mut r = Report {
            now_ns: 0,
            rtt_ns: 20_000_000,
            source_fps: 60,
            ..Default::default()
        };
        let _ = ctrl.step(&r);
        // Trigger one transient overload cut (`cuts == 1`, staying `Full` at 4000 kbps).
        r.now_ns += 100_000_000;
        r.written += 6;
        r.written_bytes += 100_000;
        r.received += 4;
        r.completed_bytes += 70_000;
        r.late_starved += 2;
        let _ = ctrl.step(&r);
        assert_eq!(ctrl.view().cuts, 1);
        assert_eq!(ctrl.view().scale, ScaleTier::Full);
        // Now the link is clean and the desktop is static under VBR (~200 kbps
        // offered and fully received): must stay Full, never spiral to S50.
        for _ in 0..30 {
            r.now_ns += 100_000_000;
            r.written += 6;
            r.written_bytes += 2_500;
            r.received = r.written;
            r.completed_bytes += 2_500;
            let d = ctrl.step(&r);
            assert_eq!(
                d.scale,
                ScaleTier::Full,
                "clean static VBR screen after a prior cut must stay Full"
            );
        }
    }

    #[test]
    fn cut_to_s50_climbs_back_to_full_and_constructed_bitrate_on_clean_link() {
        let mut ctrl = AdaptController::new(AdaptConfig {
            bitrate_kbps: 8_000,
            scaled_rebuild: true,
        });
        let mut r = Report {
            now_ns: 0,
            rtt_ns: 20_000_000,
            source_fps: 60,
            ..Default::default()
        };
        let _ = ctrl.step(&r);

        // First let clean startup reach top tier (8000, 0).
        for _ in 0..25 {
            r.now_ns += 100_000_000;
            r.written += 6;
            r.written_bytes += 100_000;
            r.received = r.written;
            r.completed_bytes += 100_000;
            let _ = ctrl.step(&r);
        }
        assert_eq!(ctrl.view().bitrate_kbps, 8_000);
        assert_eq!(ctrl.view().fps_cap, 0);

        // Severe congestion cuts down to S50 at 500 kbps.
        for _ in 0..20 {
            r.now_ns += 100_000_000;
            r.written += 6;
            r.written_bytes += 100_000;
            r.received = r.written.saturating_sub(10);
            r.completed_bytes += 4_500;
            r.late_starved += 3;
            let d = ctrl.step(&r);
            if d.rebuild {
                ctrl.on_encoder_answer(r.now_ns, true);
            }
        }
        assert_eq!(ctrl.view().scale, ScaleTier::S50);
        assert_eq!(ctrl.view().bitrate_kbps, 500);
        assert_eq!(ctrl.view().tier, 0);

        // Link recovers cleanly: encoder offers its current target bitrate and
        // the link delivers 100% of offered bytes with zero backlog/starvation.
        let mut built_kbps = ctrl.view().bitrate_kbps;
        for _ in 0..400 {
            r.now_ns += 100_000_000;
            let bytes = u64::from(built_kbps) * 1_000 / 8 / 10;
            r.written += 6;
            r.written_bytes += bytes;
            r.received = r.written;
            r.completed_bytes += bytes;
            let d = ctrl.step(&r);
            if d.rebuild {
                built_kbps = d.bitrate_kbps;
                ctrl.on_encoder_answer(r.now_ns, true);
            }
            if d.scale == ScaleTier::Full && d.bitrate_kbps == 8_000 && d.fps_cap == 0 {
                break;
            }
        }
        assert_eq!(ctrl.view().scale, ScaleTier::Full);
        assert_eq!(ctrl.view().bitrate_kbps, 8_000);
        assert_eq!(ctrl.view().fps_cap, 0);
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;

    #[test]
    fn a_recovery_rebuild_is_visible_without_spending_the_ladder_budget() {
        let mut ctrl = AdaptController::new(AdaptConfig {
            bitrate_kbps: 8000,
            scaled_rebuild: false,
        });
        ctrl.recovery_cut(1_000_000_000, 4000);
        assert_eq!(ctrl.view().episodes, 1);
        assert_eq!(ctrl.view().rebuilds, 1);
        assert!(ctrl.rebuild_times.is_empty());
        assert_eq!(ctrl.decision_now().bitrate_kbps, 4000);
    }
}
