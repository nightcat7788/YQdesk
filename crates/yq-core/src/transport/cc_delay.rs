//! The delay-based congestion controller's pure half: a delay-trend
//! estimator and GCC's rate control driven by it.
//!
//! The controller has two layers. This module is the pure one: no noq type
//! is imported here, every input is a plain value, and the tests drive it
//! on synthetic sequences with no clock and no network. The trait layer
//! (plan 3C's Task 2, `DelayController`) adapts noq-proto's `Controller`
//! hooks onto these types and owns the bookkeeping this file only states:
//! when the clock is read, when an ACK batch ends, how the loss fraction
//! is gathered.
//!
//! Why a sample's y is a round-trip offset: noq's `on_ack` reports round
//! trip times (`now - sent`), not one-way delays. On a symmetric path a
//! round trip crosses the bottleneck queue in both directions, so its
//! variation is twice a one-way delay variation; a sample's y is "this
//! round trip above the smallest round trip seen so far". The decisions
//! below read only the slope's sign against a threshold, so the factor
//! two scales the reading, not the rule: no constant here is tuned to the
//! exact factor.
//!
//! Loss accounting (executed by the trait layer, stated here because the
//! rate rule's fractions are defined by it): one ACK batch's loss fraction
//! is `lost_bytes / (lost_bytes + acked bytes)`, where `lost_bytes`
//! accumulates ONLY from `on_congestion_event`'s `lost_bytes` - never
//! from `on_packet_lost`, which noq calls for the same lost batch, so
//! counting both would read 2 % as 4 %. CUBIC sets the precedent:
//! `noq_proto::congestion::cubic` implements no `on_packet_lost` logic.
//! The fraction settles and its counters clear at `on_end_acks`, which is
//! the hook `RateControl::step` is driven from.

use std::{collections::VecDeque, time::Duration};

/// Samples the trendline's sliding window holds. (My choice, unmeasured.)
pub(crate) const TREND_WINDOW_SAMPLES: usize = 20;

/// How much time the window may span: "the last few hundred milliseconds"
/// of the step-3 brief's §3.6.1, taken as 400 ms.
pub(crate) const TREND_WINDOW_SPAN: Duration = Duration::from_millis(400);

/// The span samples must cover before the slope is usable at all.
/// (My choice, unmeasured.)
pub(crate) const TREND_MIN_SPAN: Duration = Duration::from_millis(50);

/// A slope above this many ms per second counts as a sustained rise.
/// (My choice, unmeasured.)
pub(crate) const OVERUSE_THRESHOLD_MS_PER_S: f64 = 5.0;

/// GCC's multiplicative decrease on a rising trend: brief §3.6.1.
pub(crate) const RATE_DOWN_FACTOR: f64 = 0.88;

/// GCC's gentle climb on a flat trend: brief §3.6.1.
pub(crate) const RATE_UP_FACTOR: f64 = 1.05;

/// Loss below this line is ignored: brief §3.6.1.
pub(crate) const LOSS_IGNORE_BELOW: f64 = 0.02;

/// Loss up to this line holds the rate: brief §3.6.1. At or above it the
/// rate halves ([`RATE_LOSS_FACTOR`]), whatever the trend says.
pub(crate) const LOSS_HOLD_BELOW: f64 = 0.10;

/// Loss at or above [`LOSS_HOLD_BELOW`] halves the rate: brief §3.6.1.
pub(crate) const RATE_LOSS_FACTOR: f64 = 0.5;

/// The rate a fresh controller starts at. The brief's value is 1_250_000
/// with the note "starts at 10 Mbit/s" (my choice, unmeasured): the note
/// reads the unit as bytes per second, which is also what makes
/// [`RateControl::window_bytes`]' `rate * srtt` come out in bytes.
pub(crate) const RATE_START_BPS: f64 = 1_250_000.0;

/// The rate's floor; the brief's note reads it as about 1 Mbit/s.
/// (My choice, unmeasured.)
pub(crate) const RATE_MIN_BPS: f64 = 120_000.0;

/// The congestion window never drops below this many packets: brief
/// §3.6.1. It also keeps noq's pacer safe, which debug-asserts a non-zero
/// congestion window (facts-external.md §1).
pub(crate) const WINDOW_FLOOR_PACKETS: u64 = 4;

/// The delay-trend estimator: the least-squares slope over the last
/// [`TREND_WINDOW_SAMPLES`] samples, spanning at most [`TREND_WINDOW_SPAN`].
///
/// A sample's y is "this round trip above the smallest round trip seen so
/// far" - see the module's derivation for why that is a round-trip
/// quantity. `Clone` and `Debug` are hard requirements of the trait layer
/// (noq's `Controller` is `Send + Sync + Debug`, and its `clone_box` needs
/// `Clone`, which Task 2's `DelayController` derives).
#[derive(Clone, Debug, Default)]
pub struct TrendEstimator {
    /// The sliding window as `(arrival_delta_ms, offset_ms)`, oldest
    /// first. A sample's delta is the time since the previous sample; the
    /// window's oldest sample ignores its own delta (nothing it still
    /// holds precedes it), and `slope_ms_per_s` positions every sample
    /// from that basis. Keeping per-sample deltas instead of one running
    /// absolute time keeps the least squares working near zero over a
    /// connection that runs for hours.
    samples: VecDeque<(f64, f64)>,
}

impl TrendEstimator {
    /// An empty estimator.
    pub fn new() -> Self {
        Self {
            samples: VecDeque::new(),
        }
    }

    /// One ACK's timing sample. `arrival_delta` is this ACK's time since
    /// the previous one (the trait layer saturates that subtraction);
    /// `offset` is `(now - sent)` above the smallest `(now - sent)` seen
    /// so far. Samples beyond [`TREND_WINDOW_SAMPLES`] or older than
    /// [`TREND_WINDOW_SPAN`] leave the window's front.
    pub fn push(&mut self, arrival_delta: Duration, offset: Duration) {
        self.samples.push_back((
            arrival_delta.as_secs_f64() * 1000.0,
            offset.as_secs_f64() * 1000.0,
        ));
        // The window holds at most TREND_WINDOW_SAMPLES samples and at
        // most TREND_WINDOW_SPAN of time; both bounds drop the oldest.
        while self.samples.len() > TREND_WINDOW_SAMPLES
            || (self.samples.len() > 1 && self.span_ms() > TREND_WINDOW_SPAN.as_secs_f64() * 1000.0)
        {
            self.samples.pop_front();
        }
    }

    /// The slope in ms per second; `None` while fewer than two samples are
    /// held or they span less than [`TREND_MIN_SPAN`].
    pub fn slope_ms_per_s(&self) -> Option<f64> {
        let n = self.samples.len();
        if n < 2 {
            return None;
        }
        // Ordinary least squares over (x, y), x positioned from the oldest
        // sample: slope = (n*sum(xy) - sum(x)*sum(y))
        //                / (n*sum(x^2) - sum(x)^2), in ms per ms.
        let mut x_sum = 0.0;
        let mut y_sum = 0.0;
        let mut xy_sum = 0.0;
        let mut x2_sum = 0.0;
        let mut x = 0.0;
        for (index, &(delta, y)) in self.samples.iter().enumerate() {
            if index > 0 {
                x += delta;
            }
            x_sum += x;
            y_sum += y;
            xy_sum += x * y;
            x2_sum += x * x;
        }
        // The loop leaves x at the last sample's position: the span.
        if x < TREND_MIN_SPAN.as_secs_f64() * 1000.0 {
            return None;
        }
        // All x equal (zero deltas) must not divide by zero; a negative
        // or non-finite denominator (NaN among the sums) is refused too.
        let denom = n as f64 * x2_sum - x_sum * x_sum;
        if !denom.is_finite() || denom <= 0.0 {
            return None;
        }
        Some((n as f64 * xy_sum - x_sum * y_sum) / denom * 1000.0)
    }

    /// Time from the window's oldest sample to its newest, in ms: the sum
    /// of the deltas of every sample but the oldest (the oldest sample's
    /// delta is the gap to a sample that has already left the window).
    fn span_ms(&self) -> f64 {
        self.samples.iter().skip(1).map(|sample| sample.0).sum()
    }
}

/// What one ACK batch's step decided. GCC's rate control: `Down`
/// (times [`RATE_DOWN_FACTOR`]) on a sustained rising trend; hold one
/// round after any down-step; `Up` (times [`RATE_UP_FACTOR`]) while the
/// trend is flat and loss is under 2 %; hold on 2-10 % loss; loss at or
/// above 10 % halves the rate ([`RATE_LOSS_FACTOR`]), ahead of the trend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateAction {
    /// The rate was cut this batch.
    Down,
    /// The rate stayed where it was.
    Hold,
    /// The rate climbed this batch.
    Up,
}

/// GCC's rate control over the trend. `Clone` and `Debug` like
/// [`TrendEstimator`]: the trait layer's `DelayController` and noq's
/// `clone_box` require them.
#[derive(Clone, Debug)]
pub struct RateControl {
    /// The sending rate the controller maintains. The value is bytes per
    /// second - see [`RATE_START_BPS`] on the unit.
    rate_bps: f64,
    /// Rounds of hold still owed after a down-step: the ACK batch right
    /// after any cut cannot cut again.
    hold_rounds: u32,
}

impl Default for RateControl {
    fn default() -> Self {
        Self::new()
    }
}

impl RateControl {
    /// A fresh controller at [`RATE_START_BPS`].
    pub fn new() -> Self {
        Self {
            rate_bps: RATE_START_BPS,
            hold_rounds: 0,
        }
    }

    /// One step, driven at the end of each ACK batch (`on_end_acks`).
    ///
    /// `trend` is [`TrendEstimator::slope_ms_per_s`]'s reading; `None`
    /// means not enough samples yet. `loss_fraction` is the batch's loss
    /// (the module's accounting note defines it). When `app_limited` the
    /// whole step is skipped - with nothing of ours on the wire the
    /// network cannot be read - so the action is [`RateAction::Hold`] and
    /// no state moves.
    pub fn step(
        &mut self,
        trend: Option<f64>,
        loss_fraction: f64,
        app_limited: bool,
    ) -> RateAction {
        if app_limited {
            return RateAction::Hold;
        }
        // A down-step holds the next round: the ACK batch right after any
        // cut cannot cut again. The owed round is spent on whichever batch
        // follows the cut; if that batch wants to cut, it is held instead.
        if self.hold_rounds > 0 {
            self.hold_rounds -= 1;
            if self.would_cut(trend, loss_fraction) {
                return RateAction::Hold;
            }
        }
        // The loss bands come first: they win over the trend.
        if loss_fraction >= LOSS_HOLD_BELOW {
            self.rate_bps = (self.rate_bps * RATE_LOSS_FACTOR).max(RATE_MIN_BPS);
            self.hold_rounds = 1;
            return RateAction::Down;
        }
        if loss_fraction >= LOSS_IGNORE_BELOW {
            return RateAction::Hold;
        }
        match trend {
            Some(slope) if slope > OVERUSE_THRESHOLD_MS_PER_S => {
                self.rate_bps = (self.rate_bps * RATE_DOWN_FACTOR).max(RATE_MIN_BPS);
                self.hold_rounds = 1;
                RateAction::Down
            }
            // Flat or falling: climb gently. A falling trend means the
            // bottleneck's queue is draining, which is room to climb.
            Some(_) => {
                self.rate_bps *= RATE_UP_FACTOR;
                RateAction::Up
            }
            // Not enough samples yet: hold until the estimator is usable.
            None => RateAction::Hold,
        }
    }

    /// Whether the current inputs would produce a cut - the loss rule or a
    /// rising trend - without applying it.
    fn would_cut(&self, trend: Option<f64>, loss_fraction: f64) -> bool {
        loss_fraction >= LOSS_HOLD_BELOW
            || (loss_fraction < LOSS_IGNORE_BELOW
                && matches!(trend, Some(slope) if slope > OVERUSE_THRESHOLD_MS_PER_S))
    }

    /// The rate the controller maintains, in bytes per second (see
    /// [`RATE_START_BPS`] on the unit).
    pub fn rate_bps(&self) -> f64 {
        self.rate_bps
    }

    /// The congestion window this rate implies: `rate * srtt`, floored at
    /// [`WINDOW_FLOOR_PACKETS`] packets. Computed in f64 and converted
    /// with `as u64`, whose float-to-int cast saturates; a zero `srtt`
    /// returns the floor outright. The window is never 0 and never panics
    /// - noq's pacer debug-asserts a non-zero congestion window.
    pub fn window_bytes(&self, srtt: Duration, mtu: u16) -> u64 {
        let floor = u64::from(mtu) * WINDOW_FLOOR_PACKETS;
        if srtt.is_zero() {
            return floor;
        }
        let bytes = self.rate_bps * srtt.as_secs_f64();
        (bytes as u64).max(floor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// noq's initial MTU (facts-external.md §2): the floor window is
    /// `WINDOW_FLOOR_PACKETS` of these.
    const MTU: u16 = 1200;

    /// Feeds `count` flat samples, one every 60 ms, offset always zero.
    fn flat_samples(est: &mut TrendEstimator, count: usize) {
        for _ in 0..count {
            est.push(Duration::from_millis(60), Duration::from_millis(0));
        }
    }

    #[test]
    fn too_few_samples_yield_no_slope() {
        let mut est = TrendEstimator::new();
        est.push(Duration::from_millis(60), Duration::from_millis(0));
        assert!(est.slope_ms_per_s().is_none(), "one sample is not a slope");
        // Two samples 40 ms apart: a shorter span than TREND_MIN_SPAN.
        est.push(Duration::from_millis(40), Duration::from_millis(0));
        assert!(
            est.slope_ms_per_s().is_none(),
            "a 40 ms span is shorter than TREND_MIN_SPAN"
        );
    }

    #[test]
    fn a_rising_delay_cuts_the_rate_before_any_loss() {
        // One sample every 60 ms, each offset +4.8 ms: the slope is
        // 4.8/0.060 = +80 ms/s, far above the overuse threshold.
        let mut est = TrendEstimator::new();
        for i in 1..=4 {
            est.push(
                Duration::from_millis(60),
                Duration::from_secs_f64(0.0048 * f64::from(i)),
            );
        }
        let slope = est
            .slope_ms_per_s()
            .expect("four samples over 180 ms have a slope");
        assert!(
            slope > OVERUSE_THRESHOLD_MS_PER_S,
            "slope {slope} must read as rising"
        );

        let mut rc = RateControl::new();
        let before = rc.rate_bps();
        assert_eq!(rc.step(Some(slope), 0.0, false), RateAction::Down);
        assert!(
            (rc.rate_bps() - before * RATE_DOWN_FACTOR).abs() < 1e-6,
            "a rising trend cuts by RATE_DOWN_FACTOR with no loss seen"
        );
    }

    #[test]
    fn a_flat_trend_climbs_gently() {
        let mut est = TrendEstimator::new();
        flat_samples(&mut est, 3);
        let slope = est
            .slope_ms_per_s()
            .expect("three samples over 120 ms have a slope");
        assert_eq!(slope, 0.0, "constant offsets give an exactly flat slope");

        let mut rc = RateControl::new();
        let before = rc.rate_bps();
        assert_eq!(rc.step(Some(slope), 0.0, false), RateAction::Up);
        assert!(
            (rc.rate_bps() - before * RATE_UP_FACTOR).abs() < 1e-6,
            "a flat trend climbs by RATE_UP_FACTOR"
        );
    }

    #[test]
    fn two_percent_loss_with_a_flat_trend_changes_nothing() {
        let mut rc = RateControl::new();
        let before = rc.rate_bps();
        // Exactly 2 % sits in the hold band, not below the ignore line.
        assert_eq!(rc.step(Some(0.0), 0.02, false), RateAction::Hold);
        assert_eq!(rc.rate_bps(), before, "a held batch never moves the rate");
    }

    #[test]
    fn loss_bands_discriminate_inside_the_step() {
        let mut rc = RateControl::new();
        // 6 % sits inside the 2-10 % band: hold, trend or not.
        assert_eq!(rc.step(None, 0.06, false), RateAction::Hold);
        let after_hold = rc.rate_bps();
        // 12 % is at or above 10 %: halve.
        assert_eq!(rc.step(None, 0.12, false), RateAction::Down);
        assert!(
            (rc.rate_bps() - after_hold * RATE_LOSS_FACTOR).abs() < 1e-6,
            "loss at or above 10 % halves the rate"
        );
    }

    #[test]
    fn fifteen_percent_loss_halves_the_rate() {
        let mut rc = RateControl::new();
        let before = rc.rate_bps();
        assert_eq!(rc.step(Some(0.0), 0.15, false), RateAction::Down);
        assert!(
            (rc.rate_bps() - before * RATE_LOSS_FACTOR).abs() < 1e-6,
            "15 % loss halves the rate"
        );
    }

    #[test]
    fn a_rising_trend_does_not_beat_a_high_loss() {
        let mut rc = RateControl::new();
        let before = rc.rate_bps();
        assert_eq!(rc.step(Some(80.0), 0.15, false), RateAction::Down);
        assert!(
            (rc.rate_bps() - before * RATE_LOSS_FACTOR).abs() < 1e-6,
            "the loss rule, not the trend rule, must set the new rate"
        );
    }

    #[test]
    fn one_delay_spike_costs_at_most_one_cut_and_the_rate_recovers() {
        let mut est = TrendEstimator::new();
        let mut rc = RateControl::new();
        let baseline = rc.rate_bps();

        // One ACK batch whose samples carry a +100 ms spike.
        est.push(Duration::from_millis(60), Duration::from_millis(0));
        est.push(Duration::from_millis(60), Duration::from_millis(0));
        est.push(Duration::from_millis(100), Duration::from_millis(100));
        let spike = est.slope_ms_per_s().expect("the spike batch spans 220 ms");
        assert_eq!(rc.step(Some(spike), 0.0, false), RateAction::Down);
        assert!((rc.rate_bps() - baseline * RATE_DOWN_FACTOR).abs() < 1e-6);
        let mut downs = 1;

        // Flat batches afterwards. ceil(log(1/0.88)/log(1.05)) = 3 of them
        // recover the cut; every one must climb, none may cut.
        for batch in 1..=3 {
            // A batch carries several ACKs, not one.
            for _ in 0..4 {
                est.push(Duration::from_millis(60), Duration::from_millis(0));
            }
            let slope = est
                .slope_ms_per_s()
                .expect("the flat batches keep enough samples");
            assert!(
                slope <= OVERUSE_THRESHOLD_MS_PER_S,
                "after the spike the trend must not read rising, batch {batch} got {slope}"
            );
            match rc.step(Some(slope), 0.0, false) {
                RateAction::Down => downs += 1,
                other => assert_eq!(
                    other,
                    RateAction::Up,
                    "a flat batch after the spike must climb"
                ),
            }
        }

        assert!(
            rc.rate_bps() >= baseline,
            "three climbs must recover the spike's cut, got {} vs {baseline}",
            rc.rate_bps()
        );
        assert_eq!(downs, 1, "the whole episode must cost exactly one Down");
    }

    #[test]
    fn a_zero_rtt_never_divides_and_the_window_stays_at_the_floor() {
        let mut rc = RateControl::new();
        assert_eq!(
            rc.window_bytes(Duration::ZERO, MTU),
            WINDOW_FLOOR_PACKETS * u64::from(MTU),
            "a zero srtt returns the window floor"
        );

        // A full pass over the step rules must leave a finite rate.
        let mut est = TrendEstimator::new();
        flat_samples(&mut est, 3);
        let slope = est.slope_ms_per_s().unwrap();
        let _ = rc.step(Some(slope), 0.0, false);
        let _ = rc.step(Some(slope), 0.02, false);
        let _ = rc.step(Some(slope), 0.15, false);
        let _ = rc.step(Some(slope), 0.0, true);
        assert!(rc.rate_bps().is_finite());
    }

    #[test]
    fn huge_counts_never_wrap_the_window() {
        let rc = RateControl::new();
        let window = rc.window_bytes(Duration::from_secs(3600), MTU);
        assert!(window > 0, "a saturated window must not collapse to 0");
        assert!(
            window >= WINDOW_FLOOR_PACKETS * u64::from(MTU),
            "the floor holds for any srtt"
        );
    }

    #[test]
    fn app_limited_skips_the_step() {
        let mut rc = RateControl::new();
        let before = rc.rate_bps();
        // Neither a rising trend nor heavy loss may move the rate when the
        // application gave the network nothing to measure on.
        assert_eq!(rc.step(Some(80.0), 0.0, true), RateAction::Hold);
        assert_eq!(rc.step(None, 0.15, true), RateAction::Hold);
        assert_eq!(rc.rate_bps(), before);
    }

    #[test]
    fn the_rate_never_sinks_below_its_floor() {
        let mut rc = RateControl::new();
        for _ in 0..30 {
            let action = rc.step(Some(0.0), 0.15, false);
            assert_ne!(action, RateAction::Up, "15 % loss never climbs");
        }
        assert_eq!(
            rc.rate_bps(),
            RATE_MIN_BPS,
            "30 heavy-loss steps sit at the floor"
        );
    }
}
