//! Post-motion static-frame multi-pass residual refinement state machine.
//!
//! When a desktop stops moving (e.g. scrolling code or reading documents),
//! DXGI desktop duplication stops delivering new frames (`Ok(None)`), leaving
//! the last motion P-frame's higher QP blur on crisp text. After the screen
//! stays still for [`REFINE_START_DELAY_NS`] (`160 ms`), [`StaticRefiner`]
//! re-submits the cached frame as a non-keyframe refinement pass up to
//! [`REFINE_MAX_PASSES`] (`6`) times, stopping early as soon as the encoded
//! residual drops below [`REFINE_DONE_BYTES`] (`512 B`) and immediately
//! releasing the cached GPU texture handle back to the capture pool.

use crate::platform::CapturedFrame;

/// Stillness delay after the last motion frame before starting text refinement (`160 ms`).
pub const REFINE_START_DELAY_NS: u64 = 160_000_000;
/// Minimum spacing between two consecutive refinement passes (`45 ms`).
pub const REFINE_MIN_STEP_NS: u64 = 45_000_000;
/// Maximum residual refinement passes after motion stops.
pub const REFINE_MAX_PASSES: u8 = 6;
/// Early-stop threshold: once a refinement pass encodes under `512 B`, the
/// residual has converged and idle re-encoding stops completely.
pub const REFINE_DONE_BYTES: usize = 512;

/// Tuning parameters for post-motion static text refinement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaticRefineConfig {
    pub enabled: bool,
    /// Let waiting motion and congested writes preempt an idle pass.
    pub prioritize_motion: bool,
    /// Allow an explicit keyframe request to advance the first idle pass.
    /// Only used with motion priority and an existing refinement cache.
    pub repair_on_request: bool,
    /// Spread plain video bursts when input and video share a busy link.
    pub pace_video: bool,
    /// Tune the pass budget to the last encoded size and applied fixed rate.
    pub adaptive_text: bool,
    pub start_delay_ns: u64,
    pub min_step_ns: u64,
    pub max_passes: u8,
    pub done_bytes: usize,
}

impl Default for StaticRefineConfig {
    fn default() -> Self {
        Self::disabled()
    }
}

impl StaticRefineConfig {
    /// Disabled configuration (preserves legacy zero-extra-frame test pipelines).
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            prioritize_motion: false,
            repair_on_request: false,
            pace_video: false,
            adaptive_text: false,
            start_delay_ns: REFINE_START_DELAY_NS,
            min_step_ns: REFINE_MIN_STEP_NS,
            max_passes: 0,
            done_bytes: REFINE_DONE_BYTES,
        }
    }

    /// Standard live desktop streaming profile: starts `160 ms` after motion
    /// stops, runs up to `6` passes spaced `>= 45 ms`, stops early at `< 512 B`.
    pub const fn desktop_default() -> Self {
        Self {
            enabled: true,
            prioritize_motion: false,
            repair_on_request: false,
            pace_video: false,
            adaptive_text: false,
            start_delay_ns: REFINE_START_DELAY_NS,
            min_step_ns: REFINE_MIN_STEP_NS,
            max_passes: REFINE_MAX_PASSES,
            done_bytes: REFINE_DONE_BYTES,
        }
    }

    /// Give the first residual an earlier slot, then space out subsequent
    /// passes on large desktops with a low encoder budget per pixel.
    /// This is the encoder's applied rate, not a bandwidth estimate.
    pub fn for_text(self, width: u32, height: u32, kbps: u32) -> Self {
        if !self.enabled || width == 0 || height == 0 || kbps == 0 {
            return self;
        }
        let pixels = u128::from(width) * u128::from(height);
        let bps = u128::from(kbps) * 1000;
        // 4K at 4 Mbps, 4K at 8 Mbps / 1080p at 4 Mbps, then 1080p at 8 Mbps.
        let (passes, step_ms) = if bps < pixels * 3 / 4 {
            (2, 80)
        } else if bps < pixels * 2 {
            (3, 65)
        } else {
            (4, 50)
        };
        Self {
            start_delay_ns: self.start_delay_ns.min(120_000_000),
            min_step_ns: self.min_step_ns.max(step_ms * 1_000_000),
            max_passes: self.max_passes.min(passes),
            ..self
        }
    }
}

/// Pure, clock-injected state machine driving post-motion residual refinement.
pub struct StaticRefiner {
    cfg: StaticRefineConfig,
    cached: Option<CapturedFrame>,
    remaining: u8,
    last_motion_ns: u64,
    last_sent_ns: u64,
}

impl StaticRefiner {
    pub fn new(cfg: StaticRefineConfig) -> Self {
        Self {
            cfg,
            cached: None,
            remaining: 0,
            last_motion_ns: 0,
            last_sent_ns: 0,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.cfg.enabled && self.cfg.max_passes > 0
    }

    /// Records a real captured frame after it was encoded, arming up to
    /// `cfg.max_passes` post-motion refinement passes.
    pub fn on_motion(&mut self, frame: CapturedFrame, now_ns: u64) {
        if !self.is_enabled() {
            return;
        }
        self.cached = Some(frame);
        self.remaining = self.cfg.max_passes;
        self.last_motion_ns = now_ns;
        self.last_sent_ns = now_ns;
    }

    /// Returns a cloned frame stamped with `now_ns` when a refinement pass is
    /// due during capture stillness, or `None` otherwise.
    pub fn poll_refine(&self, now_ns: u64) -> Option<CapturedFrame> {
        self.poll_due(now_ns, None)
    }

    fn due_ns(&self, repair_cap_ns: Option<u64>) -> Option<u64> {
        if !self.is_enabled() || self.remaining == 0 {
            return None;
        }
        self.cached.as_ref()?;
        // Borrow only the first pass. Subsequent text passes keep the
        // original quiet period even after an early repair.
        let delay = repair_cap_ns
            .filter(|_| self.remaining == self.cfg.max_passes)
            .unwrap_or(self.cfg.start_delay_ns);
        Some(
            self.last_motion_ns
                .saturating_add(delay)
                .max(self.last_sent_ns.saturating_add(self.cfg.min_step_ns)),
        )
    }

    pub(super) fn poll_due(
        &self,
        now_ns: u64,
        repair_cap_ns: Option<u64>,
    ) -> Option<CapturedFrame> {
        if now_ns < self.due_ns(repair_cap_ns)? {
            return None;
        }
        let mut frame = self.cached.as_ref()?.clone();
        frame.capture_ns = now_ns;
        Some(frame)
    }

    /// Returns how long the encode loop should wait for the next captured frame
    /// before waking up to emit a due refinement pass. Returns `fallback` when
    /// idle or disabled so idle CPU wakeups are unchanged.
    pub fn next_poll_timeout(
        &self,
        now_ns: u64,
        fallback: std::time::Duration,
    ) -> std::time::Duration {
        self.wait_for_pass(now_ns, fallback, None)
    }

    pub(super) fn wait_for_pass(
        &self,
        now_ns: u64,
        fallback: std::time::Duration,
        repair_cap_ns: Option<u64>,
    ) -> std::time::Duration {
        let Some(target_ns) = self.due_ns(repair_cap_ns) else {
            return fallback;
        };
        let wait_ns = target_ns.saturating_sub(now_ns);
        std::time::Duration::from_nanos(wait_ns).min(fallback)
    }

    /// Updates state after a refinement frame was encoded. Drops the cached
    /// frame immediately once converged (`encoded_bytes < done_bytes`) or once
    /// the pass budget is exhausted so pooled GPU textures are never held idle.
    pub fn on_refine_encoded(&mut self, encoded_bytes: usize, now_ns: u64) {
        self.last_sent_ns = now_ns;
        if encoded_bytes < self.cfg.done_bytes || self.remaining <= 1 {
            self.remaining = 0;
            self.cached = None;
        } else {
            self.remaining -= 1;
        }
    }

    /// Skip this opportunity. Leave the cache available for recovery requests,
    /// but never pin a texture indefinitely if the last write was dropped.
    /// At expiry only, request one clean reference if even the final motion
    /// frame was never written. Without it an idle peer may never see a gap.
    pub(super) fn recover_after_backlog(&mut self, now_ns: u64, unwritten: bool) -> bool {
        if now_ns.saturating_sub(self.last_motion_ns) >= 1_000_000_000 {
            let recover =
                unwritten && self.cached.is_some() && self.remaining == self.cfg.max_passes;
            self.clear();
            recover
        } else {
            self.last_sent_ns = now_ns;
            false
        }
    }

    /// Releases any cached frame and disarms pending passes (used on error).
    pub fn clear(&mut self) {
        self.remaining = 0;
        self.cached = None;
    }

    #[cfg(test)]
    pub(crate) fn has_cached_frame(&self) -> bool {
        self.cached.is_some()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::platform::VideoTexture;
    use crate::protocol::DisplayInfo;

    fn sample_frame(marker: Arc<u8>) -> CapturedFrame {
        CapturedFrame {
            texture: VideoTexture::new(marker),
            capture_ns: 1_000,
            display: DisplayInfo {
                display_id: 0,
                width: 1920,
                height: 1080,
            },
        }
    }

    #[test]
    fn early_repair_uses_one_pass_and_keeps_the_step_cap_and_quiet_period() {
        let marker = Arc::new(42u8);
        let mut refiner = StaticRefiner::new(StaticRefineConfig {
            prioritize_motion: true,
            repair_on_request: true,
            max_passes: 2,
            ..StaticRefineConfig::desktop_default()
        });
        let now = 1_000_000_000;
        refiner.on_motion(sample_frame(Arc::clone(&marker)), now);
        let uncapped = Some(0);
        let low_fps = Some(250_000_000);
        assert!(
            refiner
                .poll_due(now + REFINE_MIN_STEP_NS - 1, uncapped)
                .is_none()
        );
        assert!(
            refiner
                .poll_due(now + REFINE_START_DELAY_NS, low_fps)
                .is_none()
        );
        assert!(refiner.poll_due(now + 250_000_000, low_fps).is_some());
        let first = now + REFINE_MIN_STEP_NS;
        assert_eq!(refiner.poll_due(first, uncapped).unwrap().capture_ns, first);
        refiner.on_refine_encoded(4096, first);
        assert!(
            refiner
                .poll_due(first + REFINE_MIN_STEP_NS, uncapped)
                .is_none()
        );
        let second = now + REFINE_START_DELAY_NS;
        assert!(refiner.poll_due(second, uncapped).is_some());
        refiner.on_refine_encoded(4096, second);
        assert!(
            refiner
                .poll_due(second + REFINE_MIN_STEP_NS, uncapped)
                .is_none()
        );
        assert_eq!(Arc::strong_count(&marker), 1);
    }

    #[test]
    fn refiner_waits_160ms_steps_45ms_and_releases_texture_on_convergence() {
        let marker = Arc::new(42u8);
        let mut refiner = StaticRefiner::new(StaticRefineConfig::desktop_default());
        refiner.on_motion(sample_frame(Arc::clone(&marker)), 1_000_000_000);
        assert!(refiner.has_cached_frame());
        assert_eq!(Arc::strong_count(&marker), 2);

        // Before 160 ms stillness: nothing emitted.
        assert!(refiner.poll_refine(1_159_999_999).is_none());

        // At 160 ms: pass 1 fires with updated capture timestamp.
        let p1 = refiner.poll_refine(1_160_000_000).expect("pass 1 due");
        assert_eq!(p1.capture_ns, 1_160_000_000);
        drop(p1);
        refiner.on_refine_encoded(2400, 1_160_000_000);
        assert!(refiner.has_cached_frame());

        // Spacing guard: 44 ms later is too soon, 45 ms later fires pass 2.
        assert!(refiner.poll_refine(1_204_000_000).is_none());
        let p2 = refiner.poll_refine(1_205_000_000).expect("pass 2 due");
        drop(p2);

        // Residual drops below 512 B: refiner stops early and drops texture ref.
        refiner.on_refine_encoded(380, 1_205_000_000);
        assert!(!refiner.has_cached_frame());
        assert_eq!(Arc::strong_count(&marker), 1);
        assert!(refiner.poll_refine(2_000_000_000).is_none());
    }

    #[test]
    fn refiner_caps_at_max_passes_and_drops_cached_frame() {
        let mut refiner = StaticRefiner::new(StaticRefineConfig::desktop_default());
        refiner.on_motion(sample_frame(Arc::new(7)), 0);

        let mut t = REFINE_START_DELAY_NS;
        let mut fired = 0;
        for _ in 0..10 {
            if let Some(_frame) = refiner.poll_refine(t) {
                fired += 1;
                refiner.on_refine_encoded(4096, t);
            }
            t += REFINE_MIN_STEP_NS;
        }
        assert_eq!(fired, REFINE_MAX_PASSES);
        assert!(!refiner.has_cached_frame());
    }

    #[test]
    fn text_budget_tracks_applied_rate_and_size_without_overriding_early_stop() {
        let base = StaticRefineConfig::desktop_default();
        assert_eq!(base.for_text(0, 2160, 4000), base);
        assert_eq!(base.for_text(3840, 2160, 0), base);
        assert!(
            !StaticRefineConfig::disabled()
                .for_text(1920, 1080, 8000)
                .enabled
        );
        for (width, height, kbps, passes, step_ms) in [
            (3840, 2160, 4000, 2, 80),
            (3840, 2160, 8000, 3, 65),
            (1920, 1080, 4000, 3, 65),
            (1920, 1080, 8000, 4, 50),
        ] {
            let profile = base.for_text(width, height, kbps);
            assert_eq!(profile.max_passes, passes);
            assert_eq!(profile.min_step_ns, step_ms * 1_000_000);
            let mut refiner = StaticRefiner::new(profile);
            refiner.on_motion(sample_frame(Arc::new(7)), 0);
            assert!(refiner.poll_refine(119_999_999).is_none());
            assert!(refiner.poll_refine(120_000_000).is_some());
            refiner.on_refine_encoded(511, 120_000_000);
            assert!(!refiner.has_cached_frame());
        }
    }

    #[test]
    fn a_blocked_writer_yields_without_spinning_and_expires_the_cache() {
        let mut refiner = StaticRefiner::new(StaticRefineConfig::desktop_default());
        refiner.on_motion(sample_frame(Arc::new(7)), 0);
        assert!(!refiner.recover_after_backlog(REFINE_START_DELAY_NS, true));
        assert_eq!(
            refiner.next_poll_timeout(REFINE_START_DELAY_NS, std::time::Duration::from_secs(1)),
            std::time::Duration::from_nanos(REFINE_MIN_STEP_NS)
        );
        assert!(refiner.poll_refine(REFINE_START_DELAY_NS).is_none());
        assert!(
            refiner
                .poll_refine(REFINE_START_DELAY_NS + REFINE_MIN_STEP_NS)
                .is_some()
        );
        assert!(refiner.recover_after_backlog(1_000_000_000, true));
        assert!(!refiner.has_cached_frame());
        assert!(!refiner.recover_after_backlog(1_100_000_000, true));
        // Persistent pressure alone, or a missing optional residual, does
        // not justify an expensive recovery keyframe.
        refiner.on_motion(sample_frame(Arc::new(8)), 0);
        assert!(!refiner.recover_after_backlog(1_000_000_000, false));
        refiner.on_motion(sample_frame(Arc::new(9)), 0);
        refiner.on_refine_encoded(4096, REFINE_START_DELAY_NS);
        assert!(!refiner.recover_after_backlog(1_000_000_000, true));
    }

    #[test]
    fn disabled_refiner_never_retains_or_emits_frames() {
        let marker = Arc::new(1u8);
        let mut refiner = StaticRefiner::new(StaticRefineConfig::disabled());
        refiner.on_motion(sample_frame(Arc::clone(&marker)), 0);
        assert!(!refiner.has_cached_frame());
        assert_eq!(Arc::strong_count(&marker), 1);
        assert!(refiner.poll_refine(10_000_000_000).is_none());
    }
}
