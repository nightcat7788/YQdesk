//! Freeze accounting from presentation timestamps: how long the picture
//! stood still, measured where frames are presented. The meter is fed once
//! per presented frame and read-and-reset once per reporting interval (the
//! receiver reports every 100 ms). All instants are `u64` nanoseconds on
//! the `yq_core::clock::monotonic_ns` timeline, injected per call.

use std::time::Duration;

/// A gap shorter than this is never a freeze, whatever the stream rate:
/// three intervals at 120 fps are only 25 ms, and encoder or decode
/// hiccups of a few tens of ms are routine. Humans start reading a still
/// picture as frozen at roughly 50-100 ms, so 50 ms keeps single-frame
/// hiccups out at every rate while catching real stalls.
const DEFAULT_FLOOR: Duration = Duration::from_millis(50);

/// One reporting interval's freeze statistics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FreezeReport {
    /// Completed freezes since the last read.
    pub freeze_count: u64,
    /// Total frozen time over those freezes, in ms (whole gaps, truncated).
    pub frozen_ms: u64,
    /// The longest single freeze, in ms (truncated).
    pub longest_freeze_ms: u64,
}

/// Counts frozen time from presentation timestamps.
///
/// A freeze is a gap between consecutive presentations longer than three
/// frame intervals of the current stream rate, but never shorter than the
/// floor (see [`DEFAULT_FLOOR`]). The frozen time of a freeze is the whole
/// gap: frames were due every interval throughout it, so the viewer saw a
/// still picture for all of it. Counting starts when the session goes live
/// and stops at a close — nothing before the first presentation or after
/// the close counts.
#[derive(Debug)]
pub struct FreezeMeter {
    threshold_ns: u64,
    floor_ns: u64,
    live: bool,
    last_present_ns: Option<u64>,
    cadence_observed: bool,
    freeze_count: u64,
    frozen_ns: u64,
    longest_freeze_ns: u64,
    /// Longest interval between consecutive in-order presentations since
    /// going live, whether or not it counts as a freeze; never reset by
    /// [`FreezeMeter::take`].
    longest_gap_ns: u64,
}

impl FreezeMeter {
    /// A meter for a stream whose frames are `interval` apart, with the
    /// default floor. The session starts not live.
    pub fn new(interval: Duration) -> Self {
        Self::with_floor(interval, DEFAULT_FLOOR)
    }

    /// The same, with an explicit floor: a gap below the floor is never a
    /// freeze, whatever the rate.
    pub fn with_floor(interval: Duration, floor: Duration) -> Self {
        let floor_ns = floor.as_nanos() as u64;
        Self {
            threshold_ns: threshold_ns(floor_ns, interval),
            floor_ns,
            live: false,
            last_present_ns: None,
            cadence_observed: false,
            freeze_count: 0,
            frozen_ns: 0,
            longest_freeze_ns: 0,
            longest_gap_ns: 0,
        }
    }

    /// Updates the stream rate (the controller steps between 120, 60 and
    /// 30 fps); the threshold follows at the next [`FreezeMeter::feed`].
    pub fn set_interval(&mut self, interval: Duration) {
        self.threshold_ns = threshold_ns(self.floor_ns, interval);
    }

    /// Marks the session live or closed. Going live arms the meter: the
    /// next presentation baselines it. Closing discards the open baseline,
    /// so a gap that the close explains is never counted as frozen.
    pub fn set_live(&mut self, live: bool) {
        self.live = live;
        if !live {
            self.last_present_ns = None;
            self.cadence_observed = false;
        }
    }

    /// Records one presentation at `presentation_ns`. While the session is
    /// not live the presentation is ignored; timestamps behind the previous
    /// one are ignored too, so no gap can go negative.
    pub fn feed(&mut self, presentation_ns: u64) {
        if !self.live {
            return;
        }
        let Some(last) = self.last_present_ns else {
            // First presentation since going live: baseline only.
            self.last_present_ns = Some(presentation_ns);
            return;
        };
        let Some(gap_ns) = presentation_ns.checked_sub(last) else {
            return;
        };
        self.last_present_ns = Some(presentation_ns);
        self.longest_gap_ns = self.longest_gap_ns.max(gap_ns);
        if gap_ns > self.threshold_ns {
            // This frame ends a freeze and starts a new baseline. Even a
            // sample from earlier in this report predates the interruption.
            self.cadence_observed = false;
            self.freeze_count += 1;
            self.frozen_ns += gap_ns;
            self.longest_freeze_ns = self.longest_freeze_ns.max(gap_ns);
        } else if gap_ns > 0 {
            self.cadence_observed = true;
        }
    }

    /// Sample the trailing rate only after a normal presentation interval.
    /// During a stall older frames expire from the FPS window. A lone recovery
    /// frame can therefore report 1 fps even on an active 60 fps stream.
    pub(super) fn take_at_rate(&mut self, fps: f32, sent_fps: Option<f32>) -> FreezeReport {
        if fps > 0.0 {
            let interval = Duration::from_nanos((1e9 / f64::from(fps)) as u64);
            // A genuinely slower stream may have no on-time intervals at
            // its old rate. Require agreement between both one-second counts
            // and a gap consistent with that rate before accepting a step down.
            let confirmed_slow_rate = self.freeze_count > 0
                && fps > 1.0
                && sent_fps == Some(fps)
                && self.longest_freeze_ns <= threshold_ns(self.floor_ns, interval);
            if self.cadence_observed || confirmed_slow_rate {
                self.set_interval(interval);
            }
        }
        self.take()
    }

    /// Reads the statistics for this reporting interval and resets them;
    /// the next read covers only what happens after this call. The
    /// longest presentation gap is session-wide and survives the read.
    pub fn take(&mut self) -> FreezeReport {
        let report = FreezeReport {
            freeze_count: self.freeze_count,
            frozen_ms: self.frozen_ns / 1_000_000,
            longest_freeze_ms: self.longest_freeze_ns / 1_000_000,
        };
        self.freeze_count = 0;
        self.cadence_observed = false;
        self.frozen_ns = 0;
        self.longest_freeze_ns = 0;
        report
    }

    /// The longest interval between consecutive in-order presentations of
    /// the whole live span; the cross-frame blocking bound is checked
    /// against this number.
    pub fn longest_gap_ns(&self) -> u64 {
        self.longest_gap_ns
    }
}

/// A gap longer than this many ns between presentations is a freeze: three
/// frame intervals of the stream, but never below the floor.
fn threshold_ns(floor_ns: u64, interval: Duration) -> u64 {
    (interval.as_nanos() as u64).saturating_mul(3).max(floor_ns)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// 1/60 s stream interval in ns.
    const RATE_60_NS: u64 = 1_000_000_000 / 60;
    /// 1/120 s stream interval in ns.
    const RATE_120_NS: u64 = 1_000_000_000 / 120;
    /// 1/20 s stream interval in ns.
    const RATE_20_NS: u64 = 1_000_000_000 / 20;

    /// Feeds `count` presentations spaced one 60 fps interval apart,
    /// starting at `start_ns`; returns the instant of the LAST one, so a
    /// gap injected after it is measured from a real presentation.
    fn feed_steady_60(meter: &mut FreezeMeter, start_ns: u64, count: u64) -> u64 {
        let mut now = start_ns;
        for _ in 0..count {
            meter.feed(now);
            now += RATE_60_NS;
        }
        now - RATE_60_NS
    }

    #[test]
    fn steady_60fps_is_never_frozen() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        feed_steady_60(&mut meter, 0, 600);
        assert_eq!(meter.take(), FreezeReport::default());
    }

    #[test]
    fn single_250ms_gap_is_one_freeze_of_the_whole_gap() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        let after_1s = feed_steady_60(&mut meter, 0, 60);
        // The picture resumes 250 ms later: one freeze, and the frozen time
        // is the WHOLE gap — frames were due every 16.7 ms throughout, so
        // the viewer saw a still picture for all 250 ms.
        feed_steady_60(&mut meter, after_1s + 250_000_000, 10);
        assert_eq!(
            meter.take(),
            FreezeReport {
                freeze_count: 1,
                frozen_ms: 250,
                longest_freeze_ms: 250,
            }
        );
    }

    #[test]
    fn keyframe_wait_of_400ms_then_recovery_is_one_freeze() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        let after_1s = feed_steady_60(&mut meter, 0, 60);
        // Decoder stalls on a keyframe wait: 400 ms with no presentation,
        // then the stream recovers and stays steady for another second.
        let after_gap = feed_steady_60(&mut meter, after_1s + 400_000_000, 60);
        assert_eq!(
            meter.take(),
            FreezeReport {
                freeze_count: 1,
                frozen_ms: 400,
                longest_freeze_ms: 400,
            },
            "the wait is one freeze; the recovery itself adds nothing"
        );
        feed_steady_60(&mut meter, after_gap + RATE_60_NS, 60);
        assert_eq!(meter.take(), FreezeReport::default(), "recovered: steady");
    }

    #[test]
    fn slow_20fps_stream_is_not_frozen() {
        // 50 ms spacing is the stream's own rate: threshold rises to
        // max(3 x 50 ms, floor) = 150 ms, so nothing freezes.
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_20_NS));
        meter.set_live(true);
        let mut now = 0u64;
        for _ in 0..200 {
            meter.feed(now);
            now += RATE_20_NS;
        }
        assert_eq!(meter.take(), FreezeReport::default());
    }

    #[test]
    fn floor_keeps_high_rate_hiccups_out() {
        // A 120 fps stream: 3 x interval is only 25 ms — without the 50 ms
        // floor every encoder hiccup would count as a freeze.
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_120_NS));
        meter.set_live(true);
        let mut now = 0u64;
        for _ in 0..100 {
            meter.feed(now);
            now += RATE_120_NS;
        }
        let last = now - RATE_120_NS; // the instant of the last presentation
        meter.feed(last + 40_000_000); // 40 ms hiccup: below the floor
        now = last + 40_000_000;
        for _ in 0..50 {
            meter.feed(now);
            now += RATE_120_NS;
        }
        let last = now - RATE_120_NS;
        meter.feed(last + 60_000_000); // 60 ms stall: a real freeze
        assert_eq!(
            meter.take(),
            FreezeReport {
                freeze_count: 1,
                frozen_ms: 60,
                longest_freeze_ms: 60,
            }
        );
    }

    #[test]
    fn lowering_the_rate_raises_the_threshold() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        meter.feed(0);
        meter.feed(RATE_60_NS);
        meter.feed(RATE_60_NS + 60_000_000); // 60 ms gap: freezes at 60 fps
        assert_eq!(meter.take().freeze_count, 1);
        // The controller steps the stream down to 20 fps: 100 ms gaps are
        // normal spacing now, not freezes.
        meter.set_interval(Duration::from_nanos(RATE_20_NS));
        let mut now = RATE_60_NS + 60_000_000;
        for _ in 0..20 {
            meter.feed(now);
            now += RATE_20_NS;
        }
        meter.feed(now + 100_000_000); // 100 ms gap: below the new threshold
        assert_eq!(meter.take(), FreezeReport::default());
    }

    #[test]
    fn an_open_gap_cannot_lower_its_own_reference_rate() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        let last = feed_steady_60(&mut meter, 0, 60);
        assert_eq!(meter.take_at_rate(60.0, None), FreezeReport::default());
        for rate in [54.0, 48.0, 30.0, 12.0, 3.0, 1.0] {
            assert_eq!(meter.take_at_rate(rate, None), FreezeReport::default());
        }
        meter.feed(last + 917_000_000);
        let report = meter.take_at_rate(1.0, None);
        assert_eq!(report.freeze_count, 1);
        assert_eq!(report.frozen_ms, 917);
        assert_eq!(report.longest_freeze_ms, 917);
    }

    #[test]
    fn isolated_recovery_frames_do_not_hide_following_stalls() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        let mut now = feed_steady_60(&mut meter, 0, 60);
        assert_eq!(meter.take_at_rate(60.0, None), FreezeReport::default());

        // Each stall ends with a single frame. The rolling count can include
        // only that frame or a few older ones as the window slides.
        for (gap_ms, fps) in [(1_200, 1.0), (350, 2.0), (250, 3.0)] {
            now += gap_ms * 1_000_000;
            meter.feed(now);
            assert_eq!(
                meter.take_at_rate(fps, None),
                FreezeReport {
                    freeze_count: 1,
                    frozen_ms: gap_ms,
                    longest_freeze_ms: gap_ms,
                }
            );
            assert_eq!(meter.take_at_rate(fps, None), FreezeReport::default());
        }
        assert_eq!(meter.longest_gap_ns(), 1_200_000_000);
    }

    #[test]
    fn a_stall_invalidates_earlier_cadence_samples_in_the_same_report() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        let last = feed_steady_60(&mut meter, 0, 60);
        meter.feed(last + 1_100_000_000);
        assert_eq!(meter.take_at_rate(1.0, None).freeze_count, 1);
        meter.feed(last + 1_300_000_000);
        assert_eq!(meter.take_at_rate(2.0, None).frozen_ms, 200);
    }

    #[test]
    fn normal_spacing_after_a_stall_allows_rate_changes_again() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        meter.feed(0);
        meter.feed(1_200_000_000);
        assert_eq!(meter.take_at_rate(1.0, None).freeze_count, 1);
        for i in 1..=20 {
            meter.feed(1_200_000_000 + i * RATE_20_NS);
        }
        assert_eq!(meter.take_at_rate(20.0, None), FreezeReport::default());
        // Three 20 fps intervals are allowed. One nanosecond more freezes.
        meter.feed(2_350_000_000);
        assert_eq!(meter.take(), FreezeReport::default());
        meter.feed(2_500_000_001);
        assert_eq!(meter.take().freeze_count, 1);
    }

    #[test]
    fn matching_slow_sender_and_receiver_can_establish_a_new_cadence() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        let last = feed_steady_60(&mut meter, 0, 60);
        meter.take_at_rate(60.0, Some(60.0));
        for i in 1..=10 {
            meter.feed(last + i * 100_000_000);
        }
        meter.take_at_rate(10.0, Some(10.0));
        for i in 11..=20 {
            meter.feed(last + i * 100_000_000);
        }
        assert_eq!(
            meter.take_at_rate(10.0, Some(10.0)),
            FreezeReport::default()
        );
        meter.feed(last + 2_300_000_001);
        assert_eq!(meter.take().freeze_count, 1);
    }

    #[test]
    fn take_resets_the_counters() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        meter.feed(0);
        meter.feed(RATE_60_NS);
        meter.feed(RATE_60_NS + 250_000_000);
        let report = meter.take();
        assert_eq!(report.freeze_count, 1);
        assert_eq!(meter.take(), FreezeReport::default(), "read-and-reset");
    }

    #[test]
    fn time_before_the_first_frame_does_not_count() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        // The first presentation after going live baselines the meter, no
        // matter how far into the monotonic timeline it lands.
        meter.feed(5_000_000_000);
        meter.feed(5_000_000_000 + RATE_60_NS);
        assert_eq!(meter.take(), FreezeReport::default());
    }

    #[test]
    fn nothing_counts_after_a_close() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        meter.feed(0);
        meter.feed(RATE_60_NS);
        meter.feed(RATE_60_NS + 250_000_000); // one freeze before the close
        meter.set_live(false); // the session closes
        meter.feed(RATE_60_NS + 266_666_666); // a straggler must not count
        assert_eq!(
            meter.take(),
            FreezeReport {
                freeze_count: 1,
                frozen_ms: 250,
                longest_freeze_ms: 250,
            },
            "only the pre-close freeze is reported"
        );
        assert_eq!(meter.take(), FreezeReport::default());
        // A fresh session on the same meter starts counting from scratch.
        meter.set_live(true);
        meter.feed(1_000_000_000_000);
        meter.feed(1_000_000_000_000 + RATE_60_NS);
        assert_eq!(meter.take(), FreezeReport::default());
    }

    #[test]
    fn pending_gap_is_discarded_by_a_close() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        meter.feed(0);
        // The session closes while a gap is open: there is no presentation
        // to end it, so the gap never becomes a freeze — and the stale
        // baseline must not leak into the next session.
        meter.set_live(false);
        meter.set_live(true);
        meter.feed(0);
        meter.feed(RATE_60_NS);
        assert_eq!(meter.take(), FreezeReport::default());
    }

    #[test]
    fn out_of_order_presentation_is_ignored() {
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        meter.feed(1_000_000);
        meter.feed(900_000); // behind the baseline: ignored, no negative gap
        meter.feed(1_000_000 + RATE_60_NS); // measured from the baseline
        meter.feed(1_000_000 + RATE_60_NS + 250_000_000);
        assert_eq!(
            meter.take(),
            FreezeReport {
                freeze_count: 1,
                frozen_ms: 250,
                longest_freeze_ms: 250,
            }
        );
    }

    #[test]
    fn longest_gap_tracks_sub_threshold_gaps_too() {
        // The longest gap is session-wide and counts gaps the freeze
        // threshold never calls frozen; take() must not clear it.
        let mut meter = FreezeMeter::new(Duration::from_nanos(RATE_60_NS));
        meter.set_live(true);
        meter.feed(0);
        meter.feed(40_000_000); // 40 ms gap: below the floor
        assert_eq!(meter.take(), FreezeReport::default());
        assert_eq!(meter.longest_gap_ns(), 40_000_000);
        meter.feed(40_000_000 + RATE_60_NS); // a steady 16.7 ms gap
        meter.take();
        assert_eq!(meter.longest_gap_ns(), 40_000_000, "take must not reset it");
    }
}
