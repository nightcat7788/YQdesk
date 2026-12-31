//! The Reed-Solomon codec shell and the redundancy-ratio controller.
//!
//! The codec's instances are cached per `(k, m)`; both calls are blocking,
//! so the caller puts them on a blocking thread. The controller is pure
//! logic: it climbs one rung only on holes with a low backlog, and ten
//! quiet seconds (no hole, no recovery credited to parity) bring it one
//! rung down — at ratio zero the wire is what it is without the codec.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reed_solomon_erasure::galois_8::ReedSolomon;

use crate::protocol::{FramePlan, MAX_DATA_SHARDS, MAX_TOTAL_SHARDS};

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
    recent_holes: u64,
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
            recent_holes: 0,
        }
    }

    pub fn step(&mut self, r: &FecReport) -> FecRatio {
        if !r.report_seen {
            // Without reports we know nothing about the link: hold the ratio
            // and the quiet clock exactly where they are.
            return self.ratio;
        }
        // Several isolated holes in successive 100 ms reports cost as
        // many reference pictures as a single burst. Count them only on
        // the lowest rung and while there is room to send parity.
        if self.ratio != FecRatio(1)
            || r.backlog_frames > LOW_BACKLOG_FRAMES
            || self
                .last_climb_ns
                .is_none_or(|last| r.now_ns.saturating_sub(last) > 1_000_000_000)
        {
            self.recent_holes = 0;
        } else {
            self.recent_holes = self.recent_holes.saturating_add(r.late_holed_delta);
        }
        if r.late_holed_delta > 0 {
            self.quiet_since_ns = Some(r.now_ns);
            // Climbing out of `ZERO` never waits for cooldown; from the first
            // rung (`1/32`), a multi-frame burst (`>= BURST_HOLE_FRAMES`) uses
            // a short 250 ms cooldown to reach `1/16` quickly, while upper
            // rungs keep the 2 s anti-oscillation guard.
            let required_cooldown = if self.ratio == FecRatio::ZERO {
                0
            } else if self.ratio == FecRatio(1)
                && r.late_holed_delta.max(self.recent_holes) >= BURST_HOLE_FRAMES
            {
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

/// Bound both layout metadata and the sum of generator matrix cells.
/// All 48..=64 layouts at the top auto ratio fit together. Larger repair
/// matrices make large cold layouts more expensive to retain under churn.
const MAX_CACHED_LAYOUTS: usize = MAX_DATA_SHARDS;
const MAX_MATRIX_CELLS: usize = 72 * 1024;

fn matrix_cells(&(k, m): &(usize, usize)) -> usize {
    k * (k + m)
}

struct CachedLayout {
    codec: Arc<ReedSolomon>,
    last_use: u64,
}

/// A thin shell over reed-solomon-erasure 6.0.0. Both calls block, so the
/// caller puts them on a blocking thread.
pub struct FecCodec {
    // galois_8::ReedSolomon is the alias `crate::ReedSolomon<Field>`: the
    // GF(2^8) codec, no generic of its own.
    instances: Mutex<HashMap<(usize, usize), CachedLayout>>,
    use_counter: AtomicU64,
}

impl FecCodec {
    pub fn new() -> Self {
        Self {
            instances: Mutex::new(HashMap::new()),
            use_counter: AtomicU64::new(0),
        }
    }

    /// The codec for `(k, m)`. Evict only on a miss, never on the hot path.
    fn instance(&self, k: usize, m: usize) -> Result<Arc<ReedSolomon>, FecError> {
        let mut cache = self.instances.lock().unwrap_or_else(|e| e.into_inner());
        let last_use = self.use_counter.fetch_add(1, Ordering::Relaxed);
        if let Some(hit) = cache.get_mut(&(k, m)) {
            hit.last_use = last_use;
            return Ok(Arc::clone(&hit.codec));
        }
        // Building a large matrix must not block a concurrent hot repair.
        drop(cache);
        let codec = Arc::new(ReedSolomon::new(k, m).map_err(|_| FecError::Shards)?);
        let mut cache = self.instances.lock().unwrap_or_else(|e| e.into_inner());
        let last_use = self.use_counter.fetch_add(1, Ordering::Relaxed);
        if let Some(hit) = cache.get_mut(&(k, m)) {
            hit.last_use = last_use;
            return Ok(Arc::clone(&hit.codec));
        }
        let mut cells = cache.keys().map(matrix_cells).sum::<usize>() + matrix_cells(&(k, m));
        let mut retired = Vec::new();
        while cache.len() >= MAX_CACHED_LAYOUTS || cells > MAX_MATRIX_CELLS {
            let (&oldest, _) = cache
                .iter()
                .min_by_key(|(_, entry)| entry.last_use)
                .expect("any valid GF(256) layout fits the matrix budget");
            cells -= matrix_cells(&oldest);
            retired.push(cache.remove(&oldest).unwrap());
        }
        cache.insert(
            (k, m),
            CachedLayout {
                codec: Arc::clone(&codec),
                last_use,
            },
        );
        drop(cache);
        // Free potentially large decode matrices outside the shared lock.
        // Active repairs hold their own Arc and can finish normally.
        drop(retired);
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

    /// Borrow the encoder's payload in place. Only a partial last shard needs
    /// padding. Keep that scratch space after the parity so it can't leak
    /// onto the wire, even when the next frame uses a different layout.
    pub(super) fn encode_parity(
        &self,
        plan: FramePlan,
        payload: &[u8],
        scratch: &mut Vec<u8>,
    ) -> Result<(), FecError> {
        let k = usize::from(plan.k);
        let m = usize::from(plan.m);
        let size = usize::from(plan.shard_bytes);
        if size == 0
            || !(1..=MAX_DATA_SHARDS).contains(&k)
            || m == 0
            || k + m > MAX_TOTAL_SHARDS
            || payload.len().div_ceil(size) != k
        {
            return Err(FecError::Shards);
        }

        let parity_len = size * m;
        let padded = !payload.len().is_multiple_of(size);
        scratch.resize(parity_len + if padded { size } else { 0 }, 0);
        let (parity, tail) = scratch.split_at_mut(parity_len);
        let mut data: [&[u8]; MAX_DATA_SHARDS] = [&[]; MAX_DATA_SHARDS];
        for (slot, chunk) in data.iter_mut().zip(payload.chunks(size)) {
            *slot = chunk;
        }
        if padded {
            let last = data[k - 1];
            tail[..last.len()].copy_from_slice(last);
            tail[last.len()..].fill(0);
            data[k - 1] = tail;
        }
        let mut outputs: [&mut [u8]; MAX_TOTAL_SHARDS] = std::array::from_fn(|_| &mut [][..]);
        for (slot, chunk) in outputs.iter_mut().zip(parity.chunks_exact_mut(size)) {
            *slot = chunk;
        }
        self.instance(k, m)?
            .encode_sep(&data[..k], &mut outputs[..m])
            .map_err(|e| FecError::Codec(e.to_string()))?;
        scratch.truncate(parity_len);
        Ok(())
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
        if k <= MAX_DATA_SHARDS
            && m <= MAX_DATA_SHARDS
            && shards.len() == k + m
            && repair_single_data_shard(&codec, k, shards)
        {
            return Ok(());
        }
        codec
            .reconstruct_data(shards)
            .map_err(|e| FecError::Codec(e.to_string()))
    }
}

/// One missing data shard needs only a single available parity row. Avoid
/// inverting and caching a full k-by-k decode matrix for each lost index.
/// Ask the same codec to encode unit vectors so this stays independent of
/// its choice of generator matrix. Malformed and multi-loss inputs retain
/// the library's normal validation and reconstruction.
fn repair_single_data_shard(codec: &ReedSolomon, k: usize, shards: &mut [Option<Vec<u8>>]) -> bool {
    use reed_solomon_erasure::galois_8::{div, mul, mul_slice, mul_slice_xor};
    let (data, parity) = shards.split_at_mut(k);
    let mut holes = data.iter().enumerate().filter(|(_, s)| s.is_none());
    let Some((lost, _)) = holes.next() else {
        return false;
    };
    if holes.next().is_some() {
        return false;
    }
    let Some((row, check)) = parity
        .iter()
        .enumerate()
        .find_map(|(i, v)| Some((i, v.as_ref()?)))
    else {
        return false;
    };
    let size = check.len();
    if size == 0
        || data
            .iter()
            .chain(parity.iter())
            .flatten()
            .any(|s| s.len() != size)
    {
        return false;
    }

    let mut basis = [[0_u8; MAX_DATA_SHARDS]; MAX_DATA_SHARDS];
    for (i, unit) in basis[..k].iter_mut().enumerate() {
        unit[i] = 1;
    }
    let mut rows = [[0_u8; MAX_DATA_SHARDS]; MAX_DATA_SHARDS];
    if codec
        .encode_sep(&basis[..k], &mut rows[..parity.len()])
        .is_err()
    {
        return false;
    }
    let weights = &rows[row];
    if weights[lost] == 0 {
        return false;
    }
    let inverse = div(1, weights[lost]);
    let mut repaired = vec![0; size];
    mul_slice(inverse, check, &mut repaired);
    for (&weight, shard) in weights.iter().zip(data.iter()) {
        if let Some(bytes) = shard {
            mul_slice_xor(mul(weight, inverse), bytes, &mut repaired);
        }
    }
    data[lost] = Some(repaired);
    true
}

/// Sample the existing LRU counter on the session's maintenance tick.
/// An entry must sit out an entire observation period to become cold.
/// No extra timer, timestamp or allocation on the encode/repair path.
pub(super) struct LayoutSweep {
    next: Instant,
    cutoff: u64,
}

impl LayoutSweep {
    const PERIOD: Duration = Duration::from_secs(10);

    pub(super) fn new(now: Instant) -> Self {
        Self {
            next: now + Self::PERIOD,
            cutoff: 0,
        }
    }

    pub(super) fn tick(&mut self, codec: &FecCodec, now: Instant) {
        if now < self.next {
            return;
        }
        self.next = now + Self::PERIOD;
        let current = codec.use_counter.load(Ordering::Relaxed);
        let cutoff = std::mem::replace(&mut self.cutoff, current);
        if cutoff == 0 {
            return;
        }
        let mut cache = codec.instances.lock().unwrap_or_else(|e| e.into_inner());
        // Recheck under the lock: never release a hit or insertion that
        // raced the sampling tick. Active jobs keep independent Arcs.
        if current == cutoff && codec.use_counter.load(Ordering::Relaxed) == current {
            let retired = std::mem::take(&mut *cache);
            drop(cache);
            drop(retired);
            self.cutoff = 0;
        } else {
            let retired: Vec<_> = cache
                .extract_if(|_, entry| entry.last_use < cutoff)
                .collect();
            drop(cache);
            drop(retired);
        }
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
    fn a_single_missing_data_shard_uses_any_surviving_parity_row() {
        for (k, m) in [(1, 1), (4, 2), (13, 4), (64, 16)] {
            let codec = ReedSolomon::new(k, m).unwrap();
            let mut shards: Vec<Vec<u8>> = (0..k + m)
                .map(|i| (0..259).map(|j| (i * 79 + j * 31) as u8).collect())
                .collect();
            codec.encode(&mut shards).unwrap();
            for (lost, row) in [(0, m - 1), (k / 2, 0), (k - 1, m / 2)] {
                let mut input: Vec<_> = shards
                    .iter()
                    .enumerate()
                    .map(|(i, s)| ((i < k && i != lost) || i == k + row).then(|| s.clone()))
                    .collect();
                assert!(repair_single_data_shard(&codec, k, &mut input));
                for (i, shard) in input.iter().enumerate() {
                    assert_eq!(
                        shard.as_ref(),
                        (i < k || i == k + row).then_some(&shards[i])
                    );
                }
            }
        }
    }

    #[test]
    fn single_loss_does_not_bypass_inconsistent_parity_validation() {
        let codec = FecCodec::new();
        let mut input = vec![None, Some(vec![1; 3]), Some(vec![2; 3]), Some(vec![3; 2])];
        assert!(codec.reconstruct_data(2, 2, &mut input).is_err());
        assert!(input[0].is_none());
    }

    #[test]
    fn borrowed_data_produces_the_original_parity_across_size_changes() {
        let codec = FecCodec::new();
        let mut scratch = vec![0xa5; 32 * 1024];
        let storage = scratch.as_ptr();
        for (len, ratio) in [
            (65_536, 8),
            (3501, 2),
            (1025, 8),
            (1, 255),
            (75_321, 4),
            (4096, 1),
        ] {
            let plan = FramePlan::for_payload(len, ratio, 8).unwrap();
            let k = usize::from(plan.k);
            let m = usize::from(plan.m);
            let size = usize::from(plan.shard_bytes);
            let payload: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let mut original = vec![vec![0; size]; k + m];
            for (slot, part) in original.iter_mut().zip(payload.chunks(size)) {
                slot[..part.len()].copy_from_slice(part);
            }
            codec.encode(k, m, &mut original).unwrap();
            codec.encode_parity(plan, &payload, &mut scratch).unwrap();
            assert_eq!(scratch.as_ptr(), storage);
            assert_eq!(scratch, original[k..].concat());
        }
    }

    #[test]
    fn aligned_64k_frame_needs_only_the_parity_buffer() {
        let codec = FecCodec::new();
        let plan = FramePlan::for_payload(65_536, 8, 8).unwrap();
        let payload = vec![0x42; 65_536];
        let mut parity = Vec::new();
        codec.encode_parity(plan, &payload, &mut parity).unwrap();
        assert_eq!(parity.len(), 16_384);
        assert_eq!(parity.capacity(), parity.len());
        let storage = parity.as_ptr();
        codec.encode_parity(plan, &payload, &mut parity).unwrap();
        assert_eq!(parity.as_ptr(), storage);
    }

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
    fn spread_out_holes_only_accelerate_the_first_rung_without_pressure() {
        for (middle_backlog, expected) in [(0, 2), (3, 1)] {
            let mut c = RatioController::new();
            for (ms, backlog) in [(0, 0), (100, 0), (200, middle_backlog)] {
                assert_eq!(
                    c.step(&report(ms * 1_000_000, 1, 0, backlog, true)),
                    FecRatio(1)
                );
            }
            assert_eq!(
                c.step(&report(300_000_000, 1, 0, 0, true)),
                FecRatio(expected)
            );
        }
        let mut c = RatioController::new();
        for ms in [0, 500, 900, 1200] {
            assert_eq!(c.step(&report(ms * 1_000_000, 1, 0, 0, true)), FecRatio(1));
        }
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
    fn changing_layouts_releases_cold_matrices_without_interrupting_a_repair() {
        let codec = FecCodec::new();
        let reused = codec.instance(4, 1).unwrap();
        let active = codec.instance(2, 1).unwrap();
        let cold = Arc::downgrade(&active);
        for m in 1..=MAX_CACHED_LAYOUTS {
            assert!(Arc::ptr_eq(&codec.instance(4, 1).unwrap(), &reused));
            codec.instance(1, m).unwrap();
        }
        assert_eq!(codec.instances.lock().unwrap().len(), MAX_CACHED_LAYOUTS);
        assert!(Arc::ptr_eq(&codec.instance(4, 1).unwrap(), &reused));
        let mut shards = vec![vec![1; 8], vec![2; 8], vec![0; 8]];
        active.encode(&mut shards).unwrap();
        let mut shards: Vec<_> = shards.into_iter().map(Some).collect();
        shards[0] = None;
        active.reconstruct_data(&mut shards).unwrap();
        assert_eq!(shards[0].as_deref(), Some(&[1; 8][..]));
        drop(active);
        assert!(cold.upgrade().is_none());
    }

    #[test]
    fn large_repair_layouts_share_a_cell_budget_and_keep_the_hot_layout() {
        let codec = FecCodec::new();
        let hot = codec.instance(4, 1).unwrap();
        let cold = Arc::downgrade(&codec.instance(64, 1).unwrap());
        for m in 2..=16 {
            assert!(Arc::ptr_eq(&hot, &codec.instance(4, 1).unwrap()));
            codec.instance(64, m).unwrap();
            let cache = codec.instances.lock().unwrap();
            assert!(cache.keys().map(matrix_cells).sum::<usize>() <= MAX_MATRIX_CELLS);
            assert!(cache.contains_key(&(64, m)));
        }
        assert!(cold.upgrade().is_none());
    }

    #[test]
    fn upper_quarter_of_frame_sizes_stays_hot_at_max_auto_parity() {
        let codec = FecCodec::new();
        let layouts: Vec<_> = (48usize..=64)
            .map(|k| (k, codec.instance(k, k.div_ceil(4)).unwrap()))
            .collect();
        for (k, first) in layouts {
            let next = codec.instance(k, k.div_ceil(4)).unwrap();
            assert!(Arc::ptr_eq(&first, &next));
        }
    }

    #[test]
    fn idle_sweep_releases_only_cold_layouts_and_allows_late_repairs() {
        let codec = FecCodec::new();
        let now = Instant::now();
        let mut sweep = LayoutSweep::new(now);
        let active = codec.instance(4, 1).unwrap();
        let cold = Arc::downgrade(&codec.instance(32, 8).unwrap());
        sweep.tick(&codec, now + LayoutSweep::PERIOD);
        assert!(Arc::ptr_eq(&active, &codec.instance(4, 1).unwrap()));
        sweep.tick(
            &codec,
            now + 2 * LayoutSweep::PERIOD - Duration::from_nanos(1),
        );
        assert!(cold.upgrade().is_some());
        sweep.tick(&codec, now + 2 * LayoutSweep::PERIOD);
        assert!(cold.upgrade().is_none());
        assert_eq!(codec.instances.lock().unwrap().len(), 1);
        sweep.tick(&codec, now + 3 * LayoutSweep::PERIOD);
        assert_eq!(codec.instances.lock().unwrap().capacity(), 0);
        let mut shards = vec![vec![0x9d; 128]; 5];
        active.encode(&mut shards).unwrap();
        let mut input: Vec<_> = shards.into_iter().map(Some).collect();
        input[0] = None;
        codec.reconstruct_data(4, 1, &mut input).unwrap();
        assert_eq!(input[0].as_ref().unwrap(), &[0x9d; 128]);
        assert!(!Arc::ptr_eq(&active, &codec.instance(4, 1).unwrap()));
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
