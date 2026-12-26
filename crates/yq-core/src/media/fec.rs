//! The Reed-Solomon codec shell and the redundancy-ratio controller.
//!
//! The codec's instances are cached per `(k, m)`; both calls are blocking,
//! so the caller puts them on a blocking thread. The controller is pure
//! logic: it climbs one rung only on holes with a low backlog, and ten
//! quiet seconds (no hole, no recovery credited to parity) bring it one
//! rung down — at ratio zero the wire is what it is without the codec.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use reed_solomon_erasure::galois_8::ReedSolomon;

/// A redundancy ratio: the numerator over the common denominator 32. The
/// ladder is 0, 1, 2, 4, 8 — that is 0, 1/32, 1/16, 1/8, 1/4 of `k`.
///
/// Coverage: the 1/4 rung covers a single hole anywhere for `k ≤ 64` and
/// `n = 8` (`m ≥ ⌈k/7⌉`); 1/8 covers the usual mid-stream single holes
/// (`⌈k/14⌉`); 1/32 and 1/16 only cover holes near the stream's tail — the
/// controller climbs to 1/4 under sustained loss.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct FecRatio(pub u8);

impl FecRatio {
    pub const ZERO: Self = Self(0);
    pub const LADDER: [u8; 5] = [0, 1, 2, 4, 8];

    /// The rung above; 8/32 is the ceiling. An off-ladder value above the
    /// top rung — constructible only through `FecMode::Fixed` — returns
    /// the ceiling.
    pub fn up(self) -> Self {
        Self(
            Self::LADDER
                .iter()
                .find(|&&r| r > self.0)
                .copied()
                .unwrap_or(self.0)
                .min(Self::LADDER[Self::LADDER.len() - 1]),
        )
    }

    /// The rung below; 0 is the floor.
    pub fn down(self) -> Self {
        Self(
            Self::LADDER
                .iter()
                .rev()
                .find(|&&r| r < self.0)
                .copied()
                .unwrap_or(self.0),
        )
    }
}

/// Whether the sender stripes at all, and at what ratio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FecMode {
    /// Never stripe: every frame rides a single stream.
    Off,
    /// The controller owns the ratio, which starts at 0.
    Auto,
    /// A fixed ratio, whatever the link does.
    Fixed(FecRatio),
}

/// The sender's redundancy configuration. The default is `Auto` at ratio 0 —
/// a clean link pays nothing, the wire is what it is today.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FecConfig {
    pub mode: FecMode,
    pub stripes: u8,
}

impl Default for FecConfig {
    fn default() -> Self {
        Self {
            mode: FecMode::Auto,
            stripes: 8,
        }
    }
}

/// One step of the ratio controller's input, assembled from a
/// `StreamReport` and the controller's own counts.
#[derive(Clone, Copy, Debug)]
pub struct FecReport {
    pub now_ns: u64,
    /// Frames holed (lost past their deadline) since the last step.
    pub late_holed_delta: u64,
    /// Frames whose assembly succeeded because of parity since the last step.
    pub fec_recovered_delta: u64,
    /// Frames queued in the sender's controller view; without a controller
    /// (adapt off) the saturated `written − received` difference.
    pub backlog_frames: u64,
    /// A `StreamReport` arrived for this step (always false for an old peer).
    pub report_seen: bool,
}

/// Pure logic: one rung up on holes with a low backlog; one rung down after
/// ten quiet seconds — no hole and no parity-credited recovery; anything
/// else leaves the ratio where it is. A hole or a recovery restarts the
/// quiet clock; after a rung down the clock restarts, so each rung costs
/// another ten quiet seconds.
pub struct RatioController {
    ratio: FecRatio,
    quiet_since_ns: Option<u64>,
    last_climb_ns: Option<u64>,
}

/// One rung of quiet time costs this many nanoseconds.
const QUIET_NS: u64 = 10_000_000_000;
/// Wait between upward steps on upper rungs so a brief hole burst cannot slam straight to 1/4.
const CLIMB_COOLDOWN_NS: u64 = 2_000_000_000;
/// Accelerated cooldown from the first rung (`1/32` → `1/16`) during a multi-frame burst loss.
const FIRST_BURST_COOLDOWN_NS: u64 = 250_000_000;
/// Minimum holed frames in one report step classified as a sudden burst loss.
const BURST_HOLE_FRAMES: u64 = 3;
/// A hole only climbs the ladder while the backlog is this low or lower.
const LOW_BACKLOG_FRAMES: u64 = 2;

impl RatioController {
    pub fn new() -> Self {
        Self {
            ratio: FecRatio::ZERO,
            quiet_since_ns: None,
            last_climb_ns: None,
        }
    }

    pub fn step(&mut self, r: &FecReport) -> FecRatio {
        if !r.report_seen {
            // Without reports we know nothing about the link: hold the ratio
            // and the quiet clock exactly where they are.
            return self.ratio;
        }
        if r.late_holed_delta > 0 {
            self.quiet_since_ns = Some(r.now_ns);
            // Climbing out of `ZERO` never waits for cooldown; from the first
            // rung (`1/32`), a multi-frame burst (`>= BURST_HOLE_FRAMES`) uses
            // a short 250 ms cooldown to reach `1/16` quickly, while upper
            // rungs keep the 2 s anti-oscillation guard.
            let required_cooldown = if self.ratio == FecRatio::ZERO {
                0
            } else if self.ratio == FecRatio(1) && r.late_holed_delta >= BURST_HOLE_FRAMES {
                FIRST_BURST_COOLDOWN_NS
            } else {
                CLIMB_COOLDOWN_NS
            };
            let cooled = required_cooldown == 0
                || self
                    .last_climb_ns
                    .is_none_or(|t| r.now_ns.saturating_sub(t) >= required_cooldown);
            if r.backlog_frames <= LOW_BACKLOG_FRAMES && cooled {
                let next = self.ratio.up();
                if next != self.ratio {
                    self.ratio = next;
                    self.last_climb_ns = Some(r.now_ns);
                }
            }
        } else if r.fec_recovered_delta > 0 {
            self.quiet_since_ns = Some(r.now_ns);
        } else if let Some(quiet_since) = self.quiet_since_ns
            && r.now_ns.saturating_sub(quiet_since) >= QUIET_NS
        {
            self.ratio = self.ratio.down();
            if self.ratio == FecRatio::ZERO {
                self.last_climb_ns = None;
            }
            // One rung per ten quiet seconds.
            self.quiet_since_ns = Some(r.now_ns);
        }
        self.ratio
    }

    pub fn ratio(&self) -> FecRatio {
        self.ratio
    }
}

impl Default for RatioController {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FecError {
    #[error("the codec rejected the shard count")]
    Shards,
    #[error("the codec rejected the operation: {0}")]
    Codec(String),
}

/// A thin shell over reed-solomon-erasure 6.0.0; the codec instance for a
/// `(k, m)` pair is built once and cached. Both calls block, so the caller
/// puts them on a blocking thread.
pub struct FecCodec {
    // galois_8::ReedSolomon is the alias `crate::ReedSolomon<Field>`: the
    // GF(2^8) codec, no generic of its own.
    instances: Mutex<HashMap<(usize, usize), Arc<ReedSolomon>>>,
}

impl FecCodec {
    pub fn new() -> Self {
        Self {
            instances: Mutex::new(HashMap::new()),
        }
    }

    /// The codec for `(k, m)`, built on first use.
    fn instance(&self, k: usize, m: usize) -> Result<Arc<ReedSolomon>, FecError> {
        let mut cache = self.instances.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.get(&(k, m)) {
            return Ok(hit.clone());
        }
        let codec = ReedSolomon::new(k, m).map_err(|_| FecError::Shards)?;
        let codec = Arc::new(codec);
        cache.insert((k, m), codec.clone());
        Ok(codec)
    }

    /// Computes the parity shards over the first `k` shards, overwriting the
    /// last `m` slots of `shards` (`shards.len() == k + m`). The caller pads
    /// the last data shard with zeros to `shard_bytes` first — the codec
    /// needs every shard the same length.
    pub fn encode(&self, k: usize, m: usize, shards: &mut [Vec<u8>]) -> Result<(), FecError> {
        assert_eq!(
            shards.len(),
            k + m,
            "encode needs exactly k + m shard slots"
        );
        assert!(
            shards.first().is_some_and(|s| !s.is_empty()),
            "the first shard must carry bytes: the library answers EmptyShard"
        );
        let codec = self.instance(k, m)?;
        codec
            .encode(&mut *shards)
            .map_err(|e| FecError::Codec(e.to_string()))
    }

    /// Fills every `None` slot from any `k` `Some` slots. Only data shards
    /// come back; parity left `None` is fine — the payload is the data
    /// shards. Reed-Solomon does not detect corruption: the caller checks
    /// the reconstructed length against the frame header.
    pub fn reconstruct_data(
        &self,
        k: usize,
        m: usize,
        shards: &mut [Option<Vec<u8>>],
    ) -> Result<(), FecError> {
        let codec = self.instance(k, m)?;
        codec
            .reconstruct_data(shards)
            .map_err(|e| FecError::Codec(e.to_string()))
    }
}

impl Default for FecCodec {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ladder_steps_and_clamps() {
        assert_eq!(FecRatio(0).up(), FecRatio(1));
        assert_eq!(FecRatio(8).up(), FecRatio(8), "8/32 is the ceiling");
        assert_eq!(FecRatio(4).down(), FecRatio(2));
        assert_eq!(FecRatio(0).down(), FecRatio(0), "0 is the floor");
        assert_eq!(FecRatio::ZERO, FecRatio(0));
        assert_eq!(FecRatio::LADDER, [0, 1, 2, 4, 8]);
    }

    #[test]
    fn an_off_ladder_ratio_above_the_top_rung_clamps_to_the_ceiling() {
        // `FecMode::Fixed` can hold any u8; a value above the ladder's top
        // rung must step to the ceiling 8, not stay itself.
        assert_eq!(
            FecRatio(9).up(),
            FecRatio(8),
            "9 is above the ceiling: up returns 8"
        );
        assert_eq!(
            FecRatio(255).up(),
            FecRatio(8),
            "u8::MAX clamps to the ceiling"
        );
        // On the ladder, `up` is unchanged.
        assert_eq!(FecRatio(4).up(), FecRatio(8));
        // The other direction is already total: an off-ladder value above
        // 8 is below `down`'s answer on the ladder.
        assert_eq!(FecRatio(9).down(), FecRatio(8));
    }

    fn report(now_ns: u64, holed: u64, recovered: u64, backlog: u64, seen: bool) -> FecReport {
        FecReport {
            now_ns,
            late_holed_delta: holed,
            fec_recovered_delta: recovered,
            backlog_frames: backlog,
            report_seen: seen,
        }
    }

    #[test]
    fn the_ratio_climbs_only_on_holes_with_low_backlog() {
        let mut c = RatioController::new();
        // A hole with a two-frame backlog climbs one rung.
        assert_eq!(c.step(&report(1_000, 1, 0, 2, true)), FecRatio(1));
        // The same hole with a three-frame backlog does not climb: the link
        // is overloaded, parity would make it worse.
        assert_eq!(c.step(&report(2_000, 1, 0, 3, true)), FecRatio(1));
    }

    #[test]
    fn the_ratio_waits_for_cooldown_before_climbing_again() {
        let mut c = RatioController::new();
        let t0 = 1_000_000_000_000;
        assert_eq!(c.step(&report(t0, 1, 0, 0, true)), FecRatio(1));
        assert_eq!(
            c.step(&report(t0 + 1_999_000_000, 1, 0, 0, true)),
            FecRatio(1)
        );
        assert_eq!(
            c.step(&report(t0 + 2_000_000_000, 1, 0, 0, true)),
            FecRatio(2)
        );
    }

    #[test]
    fn burst_loss_climbs_fast_from_zero_and_first_rung_while_upper_rungs_keep_cooldown() {
        let mut c = RatioController::new();
        let t0 = 1_000_000_000_000;
        // First climb out of ZERO is immediate.
        assert_eq!(c.step(&report(t0, 4, 0, 1, true)), FecRatio(1));
        // Still inside 250 ms burst cooldown on rung 1: holds at 1.
        assert_eq!(
            c.step(&report(t0 + 200_000_000, 4, 0, 1, true)),
            FecRatio(1)
        );
        // At 250 ms, sustained burst (>= 3 holed frames) steps 1 -> 2 without
        // waiting for the full 2 s cooldown.
        assert_eq!(
            c.step(&report(t0 + 250_000_000, 4, 0, 1, true)),
            FecRatio(2)
        );
        // On rung 2 and above, even a heavy burst must wait the full 2 s
        // anti-oscillation cooldown before climbing to 4.
        assert_eq!(
            c.step(&report(t0 + 1_000_000_000, 5, 0, 0, true)),
            FecRatio(2)
        );
        assert_eq!(
            c.step(&report(t0 + 2_250_000_000, 5, 0, 0, true)),
            FecRatio(4)
        );

        // After descending all the way back to ZERO, climbing from ZERO never
        // suffers a stale cooldown even if timestamps reset.
        let mut c2 = RatioController::new();
        assert_eq!(c2.step(&report(t0, 1, 0, 0, true)), FecRatio(1));
        assert_eq!(
            c2.step(&report(t0 + 10_001_000_000, 0, 0, 0, true)),
            FecRatio(0)
        );
        assert_eq!(c2.step(&report(500, 1, 0, 0, true)), FecRatio(1));
    }

    #[test]
    fn starvation_never_raises_the_ratio() {
        let mut c = RatioController::new();
        // A link that cannot carry the frames (starved) shows no holes; no
        // backlog, however high, may climb the ladder without one.
        assert_eq!(c.step(&report(1_000, 0, 0, 999, true)), FecRatio(0));
        // Even a parity-credited recovery is not a hole.
        assert_eq!(c.step(&report(2_000, 0, 3, 999, true)), FecRatio(0));
        assert_eq!(c.ratio(), FecRatio(0));
    }

    #[test]
    fn the_ratio_descends_after_ten_quiet_seconds() {
        let mut c = RatioController::new();
        let t0 = 1_000_000_000_000;
        // One hole climbs 0 → 1 and starts the quiet clock.
        assert_eq!(c.step(&report(t0, 1, 0, 2, true)), FecRatio(1));
        // Quiet for 9 999 ms: not yet.
        assert_eq!(
            c.step(&report(t0 + 9_999_000_000, 0, 0, 0, true)),
            FecRatio(1)
        );
        // Quiet past ten seconds: one rung down.
        assert_eq!(
            c.step(&report(t0 + 10_001_000_000, 0, 0, 0, true)),
            FecRatio(0)
        );
        // Ten more quiet seconds: still the floor — 0 is the bottom.
        assert_eq!(
            c.step(&report(t0 + 20_002_000_000, 0, 0, 0, true)),
            FecRatio(0)
        );
        assert_eq!(c.ratio(), FecRatio(0));
    }

    #[test]
    fn without_reports_the_ratio_holds() {
        let mut c = RatioController::new();
        // From 0: holes the old peer never reported cannot climb it.
        for step in 0..10 {
            assert_eq!(
                c.step(&report(1_000 + step, 5, 0, 0, false)),
                FecRatio(0),
                "step {step}"
            );
        }
        // And from 1: without reports it neither climbs nor quietly sinks.
        let mut c = RatioController::new();
        assert_eq!(c.step(&report(1_000, 1, 0, 2, true)), FecRatio(1));
        for step in 0..10 {
            assert_eq!(
                c.step(&report(10_000_000_000 + step, 5, 0, 0, false)),
                FecRatio(1),
                "step {step}"
            );
        }
    }

    #[test]
    fn a_codec_round_trips_and_counts_its_instances() {
        let codec = FecCodec::new();
        let mut shards: Vec<Vec<u8>> = (0..4).map(|i| vec![i as u8 + 1; 8]).collect();
        shards.extend((0..2).map(|_| vec![0u8; 8]));
        codec
            .encode(4, 2, &mut shards)
            .expect("4 + 2 shards encode");
        assert!(shards[4..].iter().all(|s| s.iter().any(|&b| b != 0)));
        // Drop two shards, rebuild from the four that are left.
        let mut present: Vec<Option<Vec<u8>>> = shards.into_iter().map(Some).collect();
        present[1] = None;
        present[5] = None;
        codec
            .reconstruct_data(4, 2, &mut present)
            .expect("two lost, four left: reconstructs");
        assert_eq!(present[1].as_ref().expect("data came back"), &vec![2u8; 8]);
        // The name's second half, counted: the setup above — encode, then
        // reconstruct_data, both on (4, 2) — must leave exactly one cached
        // instance, keyed by the pair the calls used.
        let cache = codec.instances.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(cache.len(), 1, "one (k, m) pair used: one cached instance");
        assert!(
            cache.contains_key(&(4, 2)),
            "the cache is keyed by the (k, m) pair"
        );
        drop(cache);
        // A second lookup of the same pair is a hit on that instance, not
        // a rebuild.
        let again = codec.instance(4, 2).expect("the cached codec");
        let and_again = codec.instance(4, 2).expect("the cached codec");
        assert!(
            Arc::ptr_eq(&again, &and_again),
            "the same (k, m) resolves to the one cached instance"
        );
    }

    #[test]
    fn the_codec_refuses_bad_shard_counts() {
        let codec = FecCodec::new();
        // k + m over the field's order: the codec rejects the count.
        let mut shards = vec![vec![0u8; 8]; 400];
        assert!(matches!(
            codec.encode(200, 200, &mut shards),
            Err(FecError::Shards)
        ));
        let mut present: Vec<Option<Vec<u8>>> = Vec::new();
        assert!(matches!(
            codec.reconstruct_data(200, 200, &mut present),
            Err(FecError::Shards)
        ));
        // k = 0: the codec rejects the count too.
        let mut shards = vec![vec![7u8; 8]];
        assert!(matches!(
            codec.encode(0, 1, &mut shards),
            Err(FecError::Shards)
        ));
    }
}

/// The cost bounds are loose tripwires against an O(k³) surprise, not
/// performance claims; they hold only in release, where the machine's
/// noise is not the gate. `cfg(test)` keeps the plain release build of the
/// library itself free of the module's test-only leftovers.
#[cfg(all(test, not(debug_assertions)))]
mod cost {
    use super::FecCodec;
    use std::time::{Duration, Instant};

    fn data_shards(k: usize, shard_bytes: usize) -> Vec<Vec<u8>> {
        (0..k)
            .map(|i| vec![(i * 7 + 13) as u8; shard_bytes])
            .collect()
    }

    #[test]
    fn encoding_a_16k_frame_is_bounded() {
        // k 16, m 4, 1024 B each: a 16 KiB frame's parity in under 1 ms.
        let codec = FecCodec::new();
        let mut shards = data_shards(16, 1024);
        shards.extend((0..4).map(|_| vec![0u8; 1024]));
        let started = Instant::now();
        codec
            .encode(16, 4, &mut shards)
            .expect("16 + 4 shards encode");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(1),
            "16 KiB parity took {elapsed:?}, bound 1 ms"
        );
    }

    #[test]
    fn encoding_a_400k_frame_is_bounded() {
        // k 64, m 16, 6250 B each: a 400 KB frame's parity in under 10 ms.
        let codec = FecCodec::new();
        let mut shards = data_shards(64, 6250);
        shards.extend((0..16).map(|_| vec![0u8; 6250]));
        let started = Instant::now();
        codec
            .encode(64, 16, &mut shards)
            .expect("64 + 16 shards encode");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(10),
            "400 KB parity took {elapsed:?}, bound 10 ms"
        );
    }

    #[test]
    fn reconstructing_one_missing_shard_is_bounded() {
        // The same 400 KB shape, one data shard missing: under 2 ms.
        let codec = FecCodec::new();
        let mut shards = data_shards(64, 6250);
        shards.extend((0..16).map(|_| vec![0u8; 6250]));
        codec
            .encode(64, 16, &mut shards)
            .expect("encode before reconstruct");
        let mut present: Vec<Option<Vec<u8>>> = shards.into_iter().map(Some).collect();
        present[17] = None;
        let started = Instant::now();
        codec
            .reconstruct_data(64, 16, &mut present)
            .expect("one missing shard reconstructs");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(2),
            "one shard's reconstruction took {elapsed:?}, bound 2 ms"
        );
    }
}
