//! The delay-based congestion controller's pure half: a delay-trend
//! estimator and GCC's rate control driven by it.
//!
//! The controller has two layers. The pure one is everything down to the
//! end of `RateControl`: no noq type crosses it, every input is a plain
//! value, and its tests drive it on synthetic sequences with no clock and
//! no network. The trait layer beneath (`DelayController`, plan 3C's
//! Task 2) adapts noq-proto's `Controller` hooks onto these types and owns
//! the bookkeeping the pure layer only states: when the clock is read,
//! when an ACK batch ends, how the loss fraction is gathered.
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

use std::any::Any;
use std::sync::Arc;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use noq_proto::RttEstimator;
use noq_proto::congestion::{Controller, ControllerFactory, ControllerMetrics};

/// Bins the trendline's sliding window holds (at 10 ms min spacing = 400 ms).
pub(crate) const TREND_WINDOW_SAMPLES: usize = 40;

/// Minimum time spacing between committed trendline samples so high-rate
/// streams (>3.6 Mbit/s, ~1,000+ ACKs/s) still span >= 50 ms inside the window.
const TREND_BIN_MS: f64 = 10.0;

/// How long a `min_rtt` estimate lives before refreshing, preventing a
/// Direct -> Relay path jump from sticking at the old 1 ms floor forever.
const MIN_RTT_WINDOW: Duration = Duration::from_secs(10);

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

/// The rate a fresh controller starts at, in **bytes per second**: the
/// value below is 10 Mbit/s (ruling R-3C-3 - the first spelling's "BPS"
/// read as bits, but the arithmetic only closes in bytes, and noq's
/// `pacing_rate` is bytes per second too, so the value passes unscaled).
/// (My choice, unmeasured.)
pub(crate) const RATE_START_BYTES_PER_S: f64 = 1_250_000.0;

/// The rate's floor, in **bytes per second**: the value below is about
/// 1 Mbit/s (ruling R-3C-3). (My choice, unmeasured.)
pub(crate) const RATE_MIN_BYTES_PER_S: f64 = 120_000.0;

/// The rate's ceiling, in **bytes per second**: 125 000 000 B/s, one
/// Gbit/s (ruling R-3C-4). Applied in the climb ([`RateAction::Up`])
/// branch, so the five-percent steps stop exactly here. Why a ceiling at
/// all: a pure half that multiplies by [`RATE_UP_FACTOR`] every quiet,
/// loss-free batch climbs without bound - it reaches a float infinity
/// after about fourteen thousand such batches, and `window_bytes` then
/// saturates at `u64::MAX`: one bug away from a nonsensical window. On a
/// real path the trend turns positive long before that, and an
/// app-limited batch does not climb; the ceiling keeps a bug elsewhere
/// from ever producing that window. (My choice, unmeasured.)
pub(crate) const RATE_MAX_BYTES_PER_S: f64 = 125_000_000.0;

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
    /// Elapsed time accumulated since the last committed bin sample.
    pending_delta_ms: f64,
}

impl TrendEstimator {
    /// An empty estimator.
    pub fn new() -> Self {
        Self {
            samples: VecDeque::new(),
            pending_delta_ms: 0.0,
        }
    }

    /// One ACK's timing sample. Sub-10 ms burst ACKs accumulate elapsed time
    /// into the next committed bin so high-rate streams never evict their own
    /// 50 ms span out of the window.
    pub fn push(&mut self, arrival_delta: Duration, offset: Duration) {
        let dt_ms = arrival_delta.as_secs_f64() * 1000.0;
        let y_ms = offset.as_secs_f64() * 1000.0;
        if self.samples.is_empty() {
            self.samples.push_back((dt_ms, y_ms));
            self.pending_delta_ms = 0.0;
            return;
        }
        self.pending_delta_ms += dt_ms;
        if self.pending_delta_ms < TREND_BIN_MS {
            return;
        }
        let committed_dt = std::mem::take(&mut self.pending_delta_ms);
        self.samples.push_back((committed_dt, y_ms));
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
    /// The sending rate the controller maintains, in bytes per second -
    /// see [`RATE_START_BYTES_PER_S`].
    rate_bytes_per_s: f64,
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
    /// A fresh controller at [`RATE_START_BYTES_PER_S`].
    pub fn new() -> Self {
        Self {
            rate_bytes_per_s: RATE_START_BYTES_PER_S,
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
            self.rate_bytes_per_s =
                (self.rate_bytes_per_s * RATE_LOSS_FACTOR).max(RATE_MIN_BYTES_PER_S);
            self.hold_rounds = 1;
            return RateAction::Down;
        }
        if loss_fraction >= LOSS_IGNORE_BELOW {
            return RateAction::Hold;
        }
        match trend {
            Some(slope) if slope > OVERUSE_THRESHOLD_MS_PER_S => {
                self.rate_bytes_per_s =
                    (self.rate_bytes_per_s * RATE_DOWN_FACTOR).max(RATE_MIN_BYTES_PER_S);
                self.hold_rounds = 1;
                RateAction::Down
            }
            // Flat or falling: climb gently, up to RATE_MAX_BYTES_PER_S
            // (ruling R-3C-4 - the climb must stop somewhere). A falling
            // trend means the bottleneck's queue is draining, which is
            // room to climb.
            Some(_) => {
                self.rate_bytes_per_s =
                    (self.rate_bytes_per_s * RATE_UP_FACTOR).min(RATE_MAX_BYTES_PER_S);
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

    /// The rate the controller maintains, in **bytes per second** (see
    /// [`RATE_START_BYTES_PER_S`]); at the start value that is 10 Mbit/s
    /// (ruling R-3C-3).
    pub fn rate_bytes_per_s(&self) -> f64 {
        self.rate_bytes_per_s
    }

    /// The congestion window this rate implies: `rate * srtt`, floored at
    /// [`WINDOW_FLOOR_PACKETS`] packets. Computed in f64 and converted
    /// with `as u64`, whose float-to-int cast saturates; a zero `srtt`
    /// returns the floor outright. The window is never 0 and never panics
    /// - noq's pacer debug-asserts a non-zero congestion window.
    pub fn window_bytes(&self, srtt: Duration, mtu: u16) -> u64 {
        let floor = u64::from(mtu) * WINDOW_FLOOR_PACKETS;
        if srtt.is_zero() {
            return floor.max(1); // defensive: mtu 0 floors at 0, and noq's pacer debug-asserts a non-zero window
        }
        let bytes = self.rate_bytes_per_s * srtt.as_secs_f64();
        (bytes as u64).max(floor).max(1) // the same defensive floor as the zero-srtt arm above
    }
}

/// Configuration for the delay-based controller. Same shape as
/// `CubicConfig`: the only knob is the initial window, with CUBIC's
/// default (14720 clamped into 2..=10 datagrams; noq-proto's
/// `cubic.rs:302`).
#[derive(Debug, Clone)]
pub struct DelayConfig {
    initial_window: u64,
}

impl DelayConfig {
    /// Sets the initial congestion window, in bytes.
    pub fn initial_window(&mut self, value: u64) -> &mut Self {
        self.initial_window = value;
        self
    }
}

impl Default for DelayConfig {
    fn default() -> Self {
        Self {
            initial_window: 14720.clamp(2 * 1200, 10 * 1200),
        }
    }
}

impl ControllerFactory for DelayConfig {
    fn build(self: Arc<Self>, now: Instant, current_mtu: u16) -> Box<dyn Controller> {
        Box::new(DelayController::new(self, now, current_mtu))
    }
}

/// The delay-based controller noq drives: each ACK feeds [`TrendEstimator`]
/// a round-trip offset sample, each batch's end drives [`RateControl`]'s
/// step, and the rate comes back out as a pacing rate (bytes per second -
/// the unit noq's pacer documents and consumes, so no scaling happens
/// here). Loss is counted ONLY from `on_congestion_event`, per the
/// module's accounting note; the same batch's other hook, `on_packet_lost`,
/// is deliberately left at the trait's empty default, and so are the hooks
/// this controller reads nothing from (`on_sent`, `on_packet_sent`,
/// `on_cwnd_limited`, `on_spurious_congestion_event`,
/// `on_ack_frequency_update`).
#[derive(Clone, Debug)]
pub struct DelayController {
    /// The previous ACK batch's last `on_ack` instant: each sample's
    /// arrival delta is the gap to it. It starts at the instant the
    /// controller was built, so the first sample's delta is measured from
    /// there.
    last_ack: Instant,
    /// The delay-trend window over round-trip offsets.
    trend: TrendEstimator,
    /// The rate the controller maintains.
    rate: RateControl,
    /// The smallest round trip seen in the current `MIN_RTT_WINDOW` and when
    /// it was recorded, `None` until the first ACK.
    min_rtt: Option<(Duration, Instant)>,
    /// Latest smoothed RTT from noq's `RttEstimator` for BDP window sizing.
    srtt: Option<Duration>,
    /// Bytes acked in the current ACK batch.
    acked_bytes: u64,
    /// Bytes reported lost in the current batch, from `on_congestion_event`
    /// only.
    lost_bytes: u64,
    /// The path's current MTU, in bytes.
    mtu: u64,
    /// The construction config; `initial_window` reads it, as CUBIC's does.
    config: Arc<DelayConfig>,
}

impl DelayController {
    fn new(config: Arc<DelayConfig>, now: Instant, current_mtu: u16) -> Self {
        Self {
            config,
            last_ack: now,
            trend: TrendEstimator::new(),
            rate: RateControl::new(),
            min_rtt: None,
            srtt: None,
            acked_bytes: 0,
            lost_bytes: 0,
            mtu: u64::from(current_mtu),
        }
    }
}

impl Controller for DelayController {
    fn on_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        _pn: u64,
        _app_limited: bool,
        rtt: &RttEstimator,
    ) {
        self.acked_bytes += bytes;
        self.srtt = Some(rtt.get());
        // The round trip this ACK measured. Saturated: a send timestamp
        // after `now` must not become a negative duration anywhere.
        let rtt_sample = now.saturating_duration_since(sent);
        let min_rtt = match self.min_rtt {
            Some((smallest, at))
                if rtt_sample >= smallest && now.saturating_duration_since(at) < MIN_RTT_WINDOW =>
            {
                smallest
            }
            _ => {
                self.min_rtt = Some((rtt_sample, now));
                rtt_sample
            }
        };
        let offset = rtt_sample.saturating_sub(min_rtt);
        let arrival_delta = now.saturating_duration_since(self.last_ack);
        self.trend.push(arrival_delta, offset);
        self.last_ack = now;
    }

    fn on_end_acks(
        &mut self,
        _now: Instant,
        _in_flight: u64,
        app_limited: bool,
        _largest_packet_num_acked: Option<u64>,
    ) {
        // One batch's loss fraction, per the module's accounting note: an
        // empty batch reads 0.0, never a division by zero.
        let total = self.lost_bytes + self.acked_bytes;
        let loss_fraction = if total == 0 {
            0.0
        } else {
            self.lost_bytes as f64 / total as f64
        };
        self.rate
            .step(self.trend.slope_ms_per_s(), loss_fraction, app_limited);
        self.acked_bytes = 0;
        self.lost_bytes = 0;
    }

    fn on_congestion_event(
        &mut self,
        _now: Instant,
        _sent: Instant,
        _is_persistent_congestion: bool,
        _is_ecn: bool,
        lost_bytes: u64,
        _largest_lost_pn: u64,
    ) {
        // The batch loss's ONLY source. `on_packet_lost` reports the same
        // lost batch again and stays uncounted, so a 2 % batch never
        // reads as 4 %.
        self.lost_bytes += lost_bytes;
    }

    fn on_mtu_update(&mut self, new_mtu: u16) {
        self.mtu = u64::from(new_mtu);
    }

    fn window(&self) -> u64 {
        // Use smoothed RTT so a Direct -> Relay jump sizes BDP to the real
        // path instead of collapsing on an old 1 ms `min_rtt`.
        let srtt = self
            .srtt
            .or_else(|| self.min_rtt.map(|(d, _)| d))
            .unwrap_or(Duration::from_millis(100));
        self.rate.window_bytes(srtt, self.mtu as u16)
    }

    fn metrics(&self) -> ControllerMetrics {
        // `ControllerMetrics` is `#[non_exhaustive]` without a public
        // constructor: no literal compiles (E0639), so fields are assigned
        // onto `default()`. The rate is bytes per second, exactly the unit
        // the pacer documents for `pacing_rate` (`pacing.rs:89`), so it
        // passes unscaled; `bandwidth_estimate` is documented in bits/s.
        let rate = self.rate.rate_bytes_per_s();
        let mut metrics = ControllerMetrics::default();
        metrics.congestion_window = self.window();
        metrics.pacing_rate = Some(rate as u64);
        metrics.bandwidth_estimate = Some((rate * 8.0) as u64);
        metrics
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(self.clone())
    }

    fn initial_window(&self) -> u64 {
        self.config.initial_window
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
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
        let before = rc.rate_bytes_per_s();
        assert_eq!(rc.step(Some(slope), 0.0, false), RateAction::Down);
        assert!(
            (rc.rate_bytes_per_s() - before * RATE_DOWN_FACTOR).abs() < 1e-6,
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
        let before = rc.rate_bytes_per_s();
        assert_eq!(rc.step(Some(slope), 0.0, false), RateAction::Up);
        assert!(
            (rc.rate_bytes_per_s() - before * RATE_UP_FACTOR).abs() < 1e-6,
            "a flat trend climbs by RATE_UP_FACTOR"
        );
    }

    #[test]
    fn two_percent_loss_with_a_flat_trend_changes_nothing() {
        let mut rc = RateControl::new();
        let before = rc.rate_bytes_per_s();
        // Exactly 2 % sits in the hold band, not below the ignore line.
        assert_eq!(rc.step(Some(0.0), 0.02, false), RateAction::Hold);
        assert_eq!(
            rc.rate_bytes_per_s(),
            before,
            "a held batch never moves the rate"
        );
    }

    #[test]
    fn loss_bands_discriminate_inside_the_step() {
        let mut rc = RateControl::new();
        // 6 % sits inside the 2-10 % band: hold, trend or not.
        assert_eq!(rc.step(None, 0.06, false), RateAction::Hold);
        let after_hold = rc.rate_bytes_per_s();
        // 12 % is at or above 10 %: halve.
        assert_eq!(rc.step(None, 0.12, false), RateAction::Down);
        assert!(
            (rc.rate_bytes_per_s() - after_hold * RATE_LOSS_FACTOR).abs() < 1e-6,
            "loss at or above 10 % halves the rate"
        );
    }

    /// N-1-1: the band rule is inclusive - "loss >= 10 % halves" (the doc
    /// of [`LOSS_HOLD_BELOW`] and of [`RateAction`]) - so a batch at
    /// exactly 0.10 must cut, not sit in the hold band. The exact-2 % edge
    /// is pinned by `two_percent_loss_with_a_flat_trend_changes_nothing`;
    /// this pins the other edge.
    #[test]
    fn exactly_ten_percent_loss_halves_the_rate() {
        let mut rc = RateControl::new();
        let before = rc.rate_bytes_per_s();
        assert_eq!(
            rc.step(Some(0.0), 0.10, false),
            RateAction::Down,
            "exactly 10 % loss is at or above LOSS_HOLD_BELOW and must halve"
        );
        assert!(
            (rc.rate_bytes_per_s() - before * RATE_LOSS_FACTOR).abs() < 1e-6,
            "exactly 10 % loss halves the rate"
        );
    }

    #[test]
    fn fifteen_percent_loss_halves_the_rate() {
        let mut rc = RateControl::new();
        let before = rc.rate_bytes_per_s();
        assert_eq!(rc.step(Some(0.0), 0.15, false), RateAction::Down);
        assert!(
            (rc.rate_bytes_per_s() - before * RATE_LOSS_FACTOR).abs() < 1e-6,
            "15 % loss halves the rate"
        );
    }

    #[test]
    fn a_rising_trend_does_not_beat_a_high_loss() {
        let mut rc = RateControl::new();
        let before = rc.rate_bytes_per_s();
        assert_eq!(rc.step(Some(80.0), 0.15, false), RateAction::Down);
        assert!(
            (rc.rate_bytes_per_s() - before * RATE_LOSS_FACTOR).abs() < 1e-6,
            "the loss rule, not the trend rule, must set the new rate"
        );
    }

    #[test]
    fn one_delay_spike_costs_at_most_one_cut_and_the_rate_recovers() {
        let mut est = TrendEstimator::new();
        let mut rc = RateControl::new();
        let baseline = rc.rate_bytes_per_s();

        // One ACK batch whose samples carry a +100 ms spike.
        est.push(Duration::from_millis(60), Duration::from_millis(0));
        est.push(Duration::from_millis(60), Duration::from_millis(0));
        est.push(Duration::from_millis(100), Duration::from_millis(100));
        let spike = est.slope_ms_per_s().expect("the spike batch spans 220 ms");
        assert_eq!(rc.step(Some(spike), 0.0, false), RateAction::Down);
        assert!((rc.rate_bytes_per_s() - baseline * RATE_DOWN_FACTOR).abs() < 1e-6);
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
            rc.rate_bytes_per_s() >= baseline,
            "three climbs must recover the spike's cut, got {} vs {baseline}",
            rc.rate_bytes_per_s()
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
        assert!(rc.rate_bytes_per_s().is_finite());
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
        // N-1-2: an srtt huge enough that `rate * srtt` leaves u64's range
        // outright (1 250 000 B/s x 1.8e19 s is about 2.3e25) - the
        // float-to-int `as` cast must SATURATE at u64::MAX, never wrap and
        // never panic, exactly what the `window_bytes` doc promises.
        let saturated = rc.window_bytes(Duration::from_secs(u64::MAX), MTU);
        assert_eq!(
            saturated,
            u64::MAX,
            "a product past u64's range saturates at u64::MAX"
        );
        assert!(
            saturated >= WINDOW_FLOOR_PACKETS * u64::from(MTU),
            "the floor holds under saturation too"
        );
    }

    #[test]
    fn app_limited_skips_the_step() {
        let mut rc = RateControl::new();
        let before = rc.rate_bytes_per_s();
        // Neither a rising trend nor heavy loss may move the rate when the
        // application gave the network nothing to measure on.
        assert_eq!(rc.step(Some(80.0), 0.0, true), RateAction::Hold);
        assert_eq!(rc.step(None, 0.15, true), RateAction::Hold);
        assert_eq!(rc.rate_bytes_per_s(), before);
    }

    #[test]
    fn the_rate_never_sinks_below_its_floor() {
        let mut rc = RateControl::new();
        for _ in 0..30 {
            let action = rc.step(Some(0.0), 0.15, false);
            assert_ne!(action, RateAction::Up, "15 % loss never climbs");
        }
        assert_eq!(
            rc.rate_bytes_per_s(),
            RATE_MIN_BYTES_PER_S,
            "30 heavy-loss steps sit at the floor"
        );
    }

    /// N-2-3: the corner `mtu 0` + `srtt 0` - unreachable through a
    /// connection (noq builds paths from its config and MTUD, never mtu
    /// 0) - must still not hand back a zero window, because noq's pacer
    /// debug-asserts a non-zero congestion window. With mtu 0 the floor
    /// is 0, so the zero-srtt return would be 0 without the defensive
    /// guard.
    #[test]
    fn the_zero_mtu_and_zero_srtt_corner_returns_a_nonzero_window() {
        let rc = RateControl::new();
        assert_eq!(
            rc.window_bytes(Duration::ZERO, 0),
            1,
            "even the unreachable mtu-0 corner must not return a zero window"
        );
    }

    /// The trait layer, driven only through the hooks a unit test can
    /// call: `on_ack` takes a `RttEstimator` whose constructor is
    /// `pub(crate)` in noq-proto (`paths.rs:787`), so no test outside
    /// noq-proto can build one and the ACK path (`min_rtt`, the trend's
    /// samples) is exercised by the loopback integration test
    /// `frames_flow_over_a_clean_pair_with_the_delay_controller`, where a
    /// real connection supplies the real estimator.
    #[test]
    fn the_trait_impl_reports_a_rate_and_a_window_floor() {
        let mut controller = Arc::new(DelayConfig::default()).build(Instant::now(), MTU);
        controller.on_packet_sent(Instant::now(), MTU, 0);
        controller.on_congestion_event(Instant::now(), Instant::now(), false, false, 200, 0);
        controller.on_end_acks(Instant::now(), 0, false, None);
        let metrics = controller.metrics();
        assert!(
            metrics.pacing_rate.is_some(),
            "the rate controller must report a pacing rate"
        );
        // S-2-1: the congestion event's 200 lost bytes against 0 acked
        // bytes read a loss of 1.0 and must have cut the rate to half the
        // start (625 000 B/s). Delete `self.lost_bytes += lost_bytes;` in
        // `on_congestion_event` and the batch reads 0.0, the rate stays at
        // the start value, and this assert fails - the pin that keeps the
        // loss counter's positive half from being refactored away.
        assert_eq!(
            metrics.pacing_rate,
            Some((RATE_START_BYTES_PER_S * RATE_LOSS_FACTOR) as u64),
            "the congestion event's lost bytes must halve the reported rate"
        );
        assert!(
            metrics.congestion_window >= WINDOW_FLOOR_PACKETS * u64::from(MTU),
            "the reported window {} is under the {}-byte floor",
            metrics.congestion_window,
            WINDOW_FLOOR_PACKETS * u64::from(MTU)
        );
        assert!(
            controller.window() >= WINDOW_FLOOR_PACKETS * u64::from(MTU),
            "the window is under the floor"
        );
    }

    /// The double-counting pin. noq reports one lost batch through
    /// `on_congestion_event` AND through `on_packet_lost`; the module's
    /// accounting counts only `on_congestion_event`. Here only
    /// `on_packet_lost` fires, with no acked bytes: counting it would read
    /// a loss of 1.0 and cut the rate, while correct accounting leaves the
    /// batch empty (loss 0.0) and holds - so the rate must not move.
    #[test]
    fn only_the_congestion_event_counts_lost_bytes() {
        let mut controller = Arc::new(DelayConfig::default()).build(Instant::now(), MTU);
        let before = controller.metrics().pacing_rate;
        controller.on_packet_lost(200, 0, Instant::now());
        controller.on_end_acks(Instant::now(), 0, false, None);
        assert_eq!(
            controller.metrics().pacing_rate,
            before,
            "on_packet_lost must not count into a batch's loss"
        );
    }

    /// R-3C-4: the climb has a ceiling. Enough quiet, loss-free batches
    /// would carry an uncapped climb far past it (1 250 000 x 1.05^120 is
    /// about 4.4e8 bytes per second, over three times the ceiling), so 120
    /// of them must stop exactly at [`RATE_MAX_BYTES_PER_S`] - a finite
    /// rate implying a finite, unsaturated window.
    #[test]
    fn a_long_quiet_run_stops_at_the_rate_ceiling() {
        let mut rc = RateControl::new();
        for _ in 0..120 {
            assert_eq!(rc.step(Some(0.0), 0.0, false), RateAction::Up);
        }
        assert_eq!(
            rc.rate_bytes_per_s(),
            RATE_MAX_BYTES_PER_S,
            "the climb must stop exactly at the ceiling"
        );
        assert!(
            rc.rate_bytes_per_s().is_finite(),
            "the capped rate is a finite float, never an infinity"
        );
        // The window the capped rate implies over a full hour: 125 000 000
        // B/s x 3600 s = 450 000 000 000 bytes - exact, far from u64's
        // saturation, never 0.
        let window = rc.window_bytes(Duration::from_secs(3600), MTU);
        assert_eq!(
            window,
            (RATE_MAX_BYTES_PER_S * 3600.0) as u64,
            "the capped rate's window is the exact bandwidth-delay product"
        );
        assert!(
            window < u64::MAX,
            "the window under the ceiling is not saturated"
        );
    }

    /// R-3C-4 seen from the trait layer: the reported fields must follow
    /// the capped rate exactly - `pacing_rate` in bytes per second 1:1,
    /// `bandwidth_estimate` in bits per second (bytes x 8) - so at the
    /// ceiling they would read [`RATE_MAX_BYTES_PER_S`] and its x8, and no
    /// mapping bug can overshoot them. The rate cannot be driven UP to the
    /// ceiling through the hooks a unit test can call (`on_ack` needs
    /// noq's `RttEstimator`, whose constructor is `pub(crate)`,
    /// `paths.rs:787`), so this pins the mapping at the start rate; the
    /// cap itself is pinned on the pure half by
    /// `a_long_quiet_run_stops_at_the_rate_ceiling` above.
    #[test]
    fn the_trait_metrics_map_the_rate_1_to_1_and_times_eight() {
        let controller = Arc::new(DelayConfig::default()).build(Instant::now(), MTU);
        let metrics = controller.metrics();
        assert_eq!(
            metrics.pacing_rate,
            Some(RATE_START_BYTES_PER_S as u64),
            "pacing_rate is the rate itself, unscaled, in bytes per second"
        );
        assert_eq!(
            metrics.bandwidth_estimate,
            Some((RATE_START_BYTES_PER_S * 8.0) as u64),
            "bandwidth_estimate is the rate in bits per second (bytes x 8)"
        );
    }

    #[test]
    fn high_rate_acks_still_produce_a_rising_delay_slope() {
        let mut est = TrendEstimator::new();
        for i in 0..120u32 {
            est.push(
                Duration::from_millis(1),
                Duration::from_secs_f64(0.00008 * f64::from(i)),
            );
        }
        let slope = est
            .slope_ms_per_s()
            .expect("high-rate ACKs over 120 ms must yield a slope");
        assert!(
            slope > OVERUSE_THRESHOLD_MS_PER_S,
            "expected rising slope > {OVERUSE_THRESHOLD_MS_PER_S}, got {slope}"
        );
    }
}
