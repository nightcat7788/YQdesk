//! NTP-style clock synchronization between the controller and the controlled side.
//!
//! The two processes own independent monotonic clocks, so raw timestamps cannot
//! be subtracted across the wire. A Ping/Pong exchange (`t1..t4`) yields one
//! offset/rtt estimate; [`ClockSync`] filters the recent estimates into the
//! single offset every cross-process latency number is derived from.

use std::sync::OnceLock;
use std::time::Instant;

/// The single instant every monotonic timestamp is measured from: captured
/// once, at the first clock read of the process.
fn monotonic_origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

/// Nanoseconds elapsed on this process' monotonic clock since its first call.
///
/// The origin is captured once (see [`monotonic_origin`]), so repeated calls
/// observe a single `Instant` and the value never goes backwards.
pub fn monotonic_ns() -> u64 {
    monotonic_origin().elapsed().as_nanos() as u64
}

/// Converts an [`Instant`] onto the [`monotonic_ns`] timeline: the
/// nanoseconds between the clock's origin and `t`.
///
/// Saturates to 0 when `t` predates the origin. Windows capture stamps are
/// mapped onto an `Instant` first (via the QPC calibration pair in the
/// platform crate) and onto the `monotonic_ns` timeline here, so capture
/// timestamps and the latency math around them share one clock.
pub fn monotonic_ns_at(t: Instant) -> u64 {
    t.checked_duration_since(monotonic_origin())
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

/// One Ping/Pong estimate: how far the controlled clock runs ahead of the
/// controller clock, and the round-trip time the estimate was derived from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockSample {
    /// Controlled clock minus controller clock, in nanoseconds.
    pub offset_ns: i64,
    /// Round-trip time of the exchange, in nanoseconds.
    pub rtt_ns: u64,
}

/// The four timestamps do not describe a plausible Ping/Pong exchange.
#[derive(Debug, thiserror::Error)]
#[error("timestamps are not consistent with a clock exchange")]
pub struct ClockError;

/// Largest round-trip time still accepted as a usable estimate: one second.
const MAX_RTT_NS: i128 = 1_000_000_000;

/// Estimates the controlled clock's offset from one Ping/Pong exchange.
///
/// `t1`/`t4` are controller-clock timestamps (Ping sent, Pong received) and
/// `t2`/`t3` are controlled-clock timestamps (Ping received, Pong sent). The
/// exchange is rejected when the reply precedes the request, the round trip
/// is negative or exceeds one second, or the computed offset does not fit
/// `i64` — a fabricated sample is rejected, never wrapped.
pub fn estimate_offset(t1: u64, t2: u64, t3: u64, t4: u64) -> Result<ClockSample, ClockError> {
    // u64 differences can exceed i64 in principle, so the whole computation
    // runs in i128; the two try_from conversions below reject any sample
    // whose offset or rtt leaves i64/u64 instead of wrapping it.
    let (t1, t2, t3, t4) = (t1 as i128, t2 as i128, t3 as i128, t4 as i128);
    if t4 < t1 || t3 < t2 {
        return Err(ClockError);
    }
    let rtt = (t4 - t1) - (t3 - t2);
    if rtt > MAX_RTT_NS {
        return Err(ClockError);
    }
    let offset = ((t2 - t1) + (t3 - t4)) / 2; // i128 division truncates toward zero
    // 伪造的样本（三个拒绝规则都挡不住的那种）可以把 offset 推出 i64；
    // 溢出就拒绝这个样本，而不是悄悄回绕。
    let offset_ns = i64::try_from(offset).map_err(|_| ClockError)?;
    // 同样的坑在 rtt 上：受控端耗时反而更长（伪造样本或漂移下的坏样本）
    // 会得到负的 rtt，`as u64` 会回绕成巨大的正数——同样拒绝。
    let rtt_ns = u64::try_from(rtt).map_err(|_| ClockError)?;
    Ok(ClockSample { offset_ns, rtt_ns })
}

/// How many recent samples [`ClockSync`] retains.
const CLOCK_SYNC_CAPACITY: usize = 8;

/// Rolling filter over the most recent clock estimates.
///
/// Keeps at most [`CLOCK_SYNC_CAPACITY`] samples; the offset is their median
/// and the rtt their minimum, so a single bad exchange cannot move either
/// number.
#[derive(Debug, Default)]
pub struct ClockSync {
    samples: Vec<ClockSample>,
}

impl ClockSync {
    /// Records one sample, dropping the oldest once the window is full.
    pub fn update(&mut self, sample: ClockSample) {
        if self.samples.len() >= CLOCK_SYNC_CAPACITY {
            self.samples.remove(0);
        }
        self.samples.push(sample);
    }

    /// Median offset over the retained samples; `None` before the first
    /// [`ClockSync::update`]. With an even count, the mean of the two middle
    /// values is used, truncated toward zero.
    pub fn offset_ns(&self) -> Option<i64> {
        let mut offsets: Vec<i64> = self.samples.iter().map(|sample| sample.offset_ns).collect();
        if offsets.is_empty() {
            return None;
        }
        offsets.sort_unstable();
        let mid = offsets.len() / 2;
        Some(if offsets.len().is_multiple_of(2) {
            // Two i64 values can only sum beyond i64 together, so the mean is
            // computed in i128; it always fits back into i64.
            ((offsets[mid - 1] as i128 + offsets[mid] as i128) / 2) as i64
        } else {
            offsets[mid]
        })
    }

    /// Minimum round-trip time over the retained samples.
    pub fn rtt_ns(&self) -> Option<u64> {
        self.samples.iter().map(|sample| sample.rtt_ns).min()
    }

    /// Converts a controlled-clock timestamp into the controller clock.
    pub fn controlled_to_controller_ns(&self, controlled_ns: u64) -> Option<i64> {
        let offset = self.offset_ns()?;
        i64::try_from(controlled_ns as i128 - offset as i128).ok()
    }

    /// Glass-to-glass latency in nanoseconds: `capture_ns` is taken on the
    /// controlled clock, `render_done_ns` on the controller clock.
    pub fn glass_to_glass_ns(&self, capture_ns: u64, render_done_ns: u64) -> Option<i64> {
        let offset = self.offset_ns()?;
        i64::try_from(render_done_ns as i128 - capture_ns as i128 + offset as i128).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fabricated_pong_with_huge_controlled_stamps_is_rejected_not_wrapped() {
        // t1=0、t2=t3=u64::MAX、t4 很小：三条拒绝规则（t4>=t1、t3>=t2、rtt
        // 不超 1s）全部通过，但 offset ≈ 2^64 远超 i64。样本必须被拒绝，
        // 而不是 `as i64` 回绕成一个看似正常的值。
        let t4 = 1_000u64; // rtt = t4 - (t3 - t2) = t4，不超 1s
        let sample = estimate_offset(0, u64::MAX, u64::MAX, t4);
        assert!(
            sample.is_err(),
            "a wrapped offset sample must be rejected, got {sample:?}"
        );
    }

    #[test]
    fn negative_rtt_sample_is_rejected_not_wrapped() {
        // t4−t1 = 1000 而 t3−t2 = 5000：rtt = −4000。三条拒绝规则都挡不住
        // （rtt 只查上界），`as u64` 会把它回绕成巨大的正数。offset 在这个
        // 例子恰好是 0（挑明：拒绝来自 rtt 的 try_from），样本必须整体被拒。
        let sample = estimate_offset(2_000, 0, 5_000, 3_000);
        assert!(
            sample.is_err(),
            "a negative-rtt sample must be rejected, got {sample:?}"
        );
    }

    #[test]
    fn monotonic_ns_at_maps_onto_the_same_timeline_and_saturates() {
        // The origin is pinned first: unit tests run in parallel and the
        // audio fakes now stamp from this clock too, so a pre-origin instant
        // cannot be had by being the process's first caller — it is
        // manufactured from the origin itself instead.
        let origin_instant = monotonic_origin();
        let origin_ns = monotonic_ns();
        let before_origin = origin_instant
            .checked_sub(std::time::Duration::from_millis(1))
            .expect("the clock has run longer than 1 ms");
        let at_now = monotonic_ns_at(Instant::now());
        let diff_ms = (at_now as i64 - origin_ns as i64).abs() / 1_000_000;
        assert!(
            diff_ms < 10,
            "monotonic_ns_at(Instant::now()) 距 monotonic_ns() 差 {diff_ms}ms，不在同一时间线上"
        );
        assert_eq!(
            monotonic_ns_at(before_origin),
            0,
            "origin 之前的 Instant 应饱和为 0"
        );
    }
}
