//! Frame pacing for the capture thread: hold the newest frame until the
//! interval has elapsed, then hand it over. The pacer never queues — the
//! caller owns the frame and the one-slot handoff; the pacer only decides
//! when the handover happens. All instants are `u64` nanoseconds on the
//! `yq_core::clock::monotonic_ns` timeline; `now_ns` is injected per call,
//! which makes every behavior below deterministically testable.
//!
//! Rules (the caps are the design's 120/60/30 fps levels):
//! - Zero interval means no cap: every frame releases at once.
//! - The first frame releases at once and anchors the release grid at
//!   `now + interval`.
//! - A frame whose slot is missed by at most one interval releases late
//!   and the grid stays put (`next += interval`), so steady cadence never
//!   drifts.
//! - A slot missed by more than one interval means more than two intervals
//!   have passed since the previous release: a stall. It resynchronises —
//!   exactly one catch-up release now, the grid re-anchored at
//!   `now + interval` — so a stall never turns into a burst of handovers.

use std::time::Duration;

/// What the capture thread should do with the freshly captured frame it
/// holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PacerDecision {
    /// Hand the frame to the captured slot now.
    Release,
    /// Hold the frame (newest wins) and hand it over after this long.
    Wait(Duration),
}

/// Paces frame handovers to at most one per `interval`.
#[derive(Debug)]
pub struct FramePacer {
    interval_ns: u64,
    /// Next scheduled release instant; `None` before the first frame.
    next_release_ns: Option<u64>,
    last_release_ns: Option<u64>,
}

impl FramePacer {
    /// A pacer releasing at most one frame per `interval`; `Duration::ZERO`
    /// removes the cap entirely.
    pub fn new(interval: Duration) -> Self {
        Self {
            interval_ns: interval.as_nanos() as u64,
            next_release_ns: None,
            last_release_ns: None,
        }
    }

    /// Changes the cap mid-stream (the adaptation controller steps between
    /// 120, 60 and 30 fps). Takes effect at the next decision; the slot
    /// already scheduled is kept, so a cap change never causes a burst.
    pub fn set_interval(&mut self, interval: Duration) {
        self.interval_ns = interval.as_nanos() as u64;
    }

    /// Bring only a requested recovery slot forward. A temporary loss cap
    /// may have already scheduled the next raw handoff 33–50 ms away.
    /// Respect the configured/adaptive cap from the last actual handoff.
    pub(super) fn expedite_refresh(&mut self, now_ns: u64, cap_ns: u64) {
        if let (Some(last), Some(next)) = (self.last_release_ns, &mut self.next_release_ns) {
            *next = (*next).min(last.saturating_add(cap_ns).max(now_ns));
        }
    }

    /// May a held frame be handed over now? Carries the release grid:
    /// without a cap yes; the first frame anchors the grid at
    /// `now + interval`; before the next slot no; a slot missed by more
    /// than one interval re-anchors at `now + interval` (one catch-up
    /// release, never a burst); otherwise the grid advances by one
    /// interval. The grid moves exactly when this answers `true`, so the
    /// caller must only ask while it actually holds a frame.
    pub fn due(&mut self, now_ns: u64) -> bool {
        if self.interval_ns == 0 {
            self.last_release_ns = Some(now_ns);
            self.next_release_ns = None;
            return true;
        }
        let Some(next) = self.next_release_ns else {
            // First frame: release at once and anchor the grid.
            self.last_release_ns = Some(now_ns);
            self.next_release_ns = Some(now_ns.saturating_add(self.interval_ns));
            return true;
        };
        if now_ns < next {
            return false;
        }
        self.last_release_ns = Some(now_ns);
        if now_ns - next > self.interval_ns {
            // More than two intervals since the previous release: a stall.
            // One catch-up release now, then re-anchor at now.
            self.next_release_ns = Some(now_ns.saturating_add(self.interval_ns));
        } else {
            // At most one interval late: keep the grid cadence.
            self.next_release_ns = Some(next.saturating_add(self.interval_ns));
        }
        true
    }

    /// How long until the next slot for a frame held back; `None` without
    /// a cap or before the first frame.
    pub fn wait_from(&self, now_ns: u64) -> Option<Duration> {
        let next = self.next_release_ns?;
        Some(Duration::from_nanos(next.saturating_sub(now_ns)))
    }

    /// Called once per freshly captured frame, with the frame still in the
    /// caller's hands and `now_ns` from `monotonic_ns()`. On
    /// [`PacerDecision::Release`] the caller puts the frame it holds into
    /// the captured slot (newest wins); on [`PacerDecision::Wait`] it sleeps
    /// that long first — nothing is queued, so a stalled encoder cannot
    /// build a backlog here either.
    pub fn on_frame(&mut self, now_ns: u64) -> PacerDecision {
        if self.due(now_ns) {
            PacerDecision::Release
        } else {
            PacerDecision::Wait(self.wait_from(now_ns).unwrap_or_default())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// 1/30 s cap interval in ns (integer division, like every timestamp
    /// math in this crate).
    const CAP_30_NS: u64 = 1_000_000_000 / 30;
    /// 1/60 s cap interval in ns.
    const CAP_60_NS: u64 = 1_000_000_000 / 60;
    /// 1/120 s cap interval in ns.
    const CAP_120_NS: u64 = 1_000_000_000 / 120;
    /// 1/144 s cap interval in ns.
    const CAP_144_NS: u64 = 1_000_000_000 / 144;
    /// One frame of a 144 fps source, in ns.
    const STEP_144_NS: u64 = 1_000_000_000 / 144;
    /// One frame of a 60 fps source, in ns.
    const STEP_60_NS: u64 = 1_000_000_000 / 60;

    /// Drives the pacer with a synthetic source at `source_hz` for
    /// `seconds` and returns the instants (ns) at which it said Release.
    fn release_times(source_hz: u64, cap: Duration, seconds: u64) -> Vec<u64> {
        let step_ns = 1_000_000_000 / source_hz;
        let total_ns = seconds * 1_000_000_000;
        let mut pacer = FramePacer::new(cap);
        let mut times = Vec::new();
        let mut now = 0u64;
        while now < total_ns {
            if pacer.on_frame(now) == PacerDecision::Release {
                times.push(now);
            }
            now += step_ns;
        }
        times
    }

    #[test]
    fn first_frame_releases_immediately() {
        let mut pacer = FramePacer::new(Duration::from_millis(33));
        // The clock origin is arbitrary: the first frame is never delayed.
        assert_eq!(pacer.on_frame(5_000_000), PacerDecision::Release);
        assert_eq!(
            pacer.on_frame(6_000_000),
            PacerDecision::Wait(Duration::from_nanos(32_000_000))
        );
    }

    #[test]
    fn source_144hz_capped_at_30_releases_300_in_10s() {
        let times = release_times(144, Duration::from_nanos(CAP_30_NS), 10);
        assert!(
            (299..=301).contains(&times.len()),
            "144 fps source capped at 30 must release 300 ±1 frames in 10 s, got {}",
            times.len()
        );
    }

    #[test]
    fn source_144hz_capped_at_60_releases_600_in_10s() {
        let times = release_times(144, Duration::from_nanos(CAP_60_NS), 10);
        assert!(
            (599..=601).contains(&times.len()),
            "144 fps source capped at 60 must release 600 ±1 frames in 10 s, got {}",
            times.len()
        );
    }

    #[test]
    fn source_144hz_capped_at_120_releases_1200_in_10s() {
        let times = release_times(144, Duration::from_nanos(CAP_120_NS), 10);
        assert!(
            (1199..=1201).contains(&times.len()),
            "144 fps source capped at 120 must release 1200 ±1 frames in 10 s, got {}",
            times.len()
        );
    }

    #[test]
    fn source_240hz_capped_at_144_releases_1440_in_10s() {
        let times = release_times(240, Duration::from_nanos(CAP_144_NS), 10);
        assert!(
            (1439..=1441).contains(&times.len()),
            "240 fps source capped at 144 must release 1440 ±1 frames in 10 s, got {}",
            times.len()
        );
    }

    #[test]
    fn zero_interval_means_no_cap() {
        let times = release_times(144, Duration::ZERO, 10);
        // 1441 admits land before the 10 s mark (t=0 through t=9.99999 s);
        // with no cap every single one of them releases at once.
        assert_eq!(
            times.len(),
            1441,
            "with no cap every captured frame must release at once"
        );
    }

    #[test]
    fn grid_never_discharges_a_backlog() {
        // Latest-frame-wins observable: consecutive releases sit one cap
        // interval apart (± one source step of admit jitter). A queue that
        // discharged a backlog would show releases at the source cadence
        // (6.9 ms apart) instead.
        let times = release_times(144, Duration::from_nanos(CAP_30_NS), 3);
        assert_eq!(times.len(), 90, "3 s at a 30 fps cap");
        for pair in times.windows(2) {
            let delta = pair[1] - pair[0];
            assert!(
                (CAP_30_NS - STEP_144_NS..=CAP_30_NS + STEP_144_NS).contains(&delta),
                "releases {} ns apart: neither a burst nor a drift is allowed",
                delta
            );
        }
    }

    #[test]
    fn miss_by_one_frame_stays_on_the_grid() {
        // A source one admit late misses its slot by 10 ms ≤ one interval:
        // the release happens now, but the next slot stays where the grid
        // put it (33.3 ms after the missed slot), not a full interval after
        // now — otherwise every late frame would push the cadence forward.
        let mut pacer = FramePacer::new(Duration::from_nanos(CAP_30_NS));
        assert_eq!(pacer.on_frame(0), PacerDecision::Release);
        assert_eq!(pacer.on_frame(43_333_333), PacerDecision::Release);
        assert_eq!(
            pacer.on_frame(50_277_777),
            PacerDecision::Wait(Duration::from_nanos(66_666_666 - 50_277_777))
        );
    }

    #[test]
    fn stall_beyond_two_intervals_releases_one_frame_and_reanchors() {
        // Stall release-to-release: the previous release was at ~0, the
        // slot at 33_333_333 is missed by 49_999_999 ns, so 83.3 ms have
        // passed since the last release — more than two intervals. Exactly
        // one catch-up release, then the cadence restarts from now.
        let mut pacer = FramePacer::new(Duration::from_nanos(CAP_30_NS));
        assert_eq!(pacer.on_frame(0), PacerDecision::Release);
        assert_eq!(pacer.on_frame(83_333_332), PacerDecision::Release);
        assert_eq!(
            pacer.on_frame(90_277_776),
            PacerDecision::Wait(Duration::from_nanos(116_666_665 - 90_277_776)),
            "the next slot must be a full interval after the catch-up, not on the stale grid"
        );
    }

    #[test]
    fn no_burst_after_500ms_stall() {
        let mut pacer = FramePacer::new(Duration::from_nanos(CAP_30_NS));
        let mut now = 0u64;
        let mut last_release = 0u64;
        while now < 1_000_000_000 {
            if pacer.on_frame(now) == PacerDecision::Release {
                last_release = now;
            }
            now += STEP_60_NS;
        }
        // 500 ms with no frames at all.
        now += 500_000_000;
        // The first frame after the stall releases at once (latency first),
        // never as part of a burst.
        assert_eq!(
            pacer.on_frame(now),
            PacerDecision::Release,
            "the first frame after a 500 ms stall must release immediately"
        );
        let catch_up = now;
        // No discharge follows: the next release is a full interval away.
        let mut second_release = None;
        for _ in 0..10 {
            now += STEP_60_NS;
            match pacer.on_frame(now) {
                PacerDecision::Wait(_) if second_release.is_none() => {}
                PacerDecision::Release if second_release.is_none() => {
                    second_release = Some(now);
                }
                _ => {}
            }
        }
        let second_release = second_release.expect("the cadence must resume after the catch-up");
        assert!(
            second_release - catch_up >= 2 * STEP_60_NS,
            "the release after the catch-up came {} ns later: a burst",
            second_release - catch_up
        );
        assert!(
            last_release > 0,
            "sanity: the pre-stall run released frames"
        );
    }

    #[test]
    fn interval_change_mid_stream_halves_the_rate() {
        // 10 s at 144 fps: capped at 60 for the first 5 s, at 30 after.
        let step_ns = STEP_144_NS;
        let mut pacer = FramePacer::new(Duration::from_nanos(CAP_60_NS));
        let mut first_half = 0u64;
        let mut second_half = 0u64;
        let mut now = 0u64;
        while now < 10_000_000_000 {
            if now >= 5_000_000_000 {
                pacer.set_interval(Duration::from_nanos(CAP_30_NS));
            }
            match pacer.on_frame(now) {
                PacerDecision::Release if now < 5_000_000_000 => first_half += 1,
                PacerDecision::Release => second_half += 1,
                PacerDecision::Wait(_) => {}
            }
            now += step_ns;
        }
        assert!(
            (298..=302).contains(&first_half),
            "first half at 60 fps cap: 300 ±2, got {first_half}"
        );
        assert!(
            (148..=152).contains(&second_half),
            "second half at 30 fps cap: 150 ±2, got {second_half}"
        );
    }

    #[test]
    fn a_requested_refresh_can_advance_the_loss_slot_but_not_the_user_cap() {
        let mut pacer = FramePacer::new(Duration::from_millis(50));
        assert!(pacer.due(0));
        assert!(pacer.due(51_000_000));
        pacer.expedite_refresh(52_000_000, CAP_60_NS);
        assert!(!pacer.due(51_000_000 + CAP_60_NS - 1));
        assert!(pacer.due(51_000_000 + CAP_60_NS));
        assert_eq!(
            pacer.wait_from(51_000_000 + CAP_60_NS),
            Some(Duration::from_millis(50))
        );
        pacer.expedite_refresh(70_000_000, 0);
        assert!(pacer.due(70_000_000));
        assert_eq!(pacer.wait_from(70_000_000), Some(Duration::from_millis(50)));
        pacer.set_interval(Duration::ZERO);
        assert!(pacer.due(71_000_000));
        assert_eq!(pacer.wait_from(71_000_000), None);
    }

    #[test]
    fn due_and_wait_from_match_on_frame() {
        // The capture thread decides with due()/wait_from(); they must
        // answer exactly what on_frame() answers for the same instant.
        let step_ns = STEP_144_NS;
        let mut pacer = FramePacer::new(Duration::from_nanos(CAP_30_NS));
        let mut mirror = FramePacer::new(Duration::from_nanos(CAP_30_NS));
        let mut now = 0u64;
        while now < 3_000_000_000 {
            let decision = mirror.on_frame(now);
            if pacer.due(now) {
                assert_eq!(decision, PacerDecision::Release);
            } else {
                let PacerDecision::Wait(wait) = decision else {
                    panic!("on_frame said Release where due() said no, at {now}");
                };
                assert_eq!(Some(wait), pacer.wait_from(now), "at {now}");
            }
            now += step_ns;
        }
    }
}
