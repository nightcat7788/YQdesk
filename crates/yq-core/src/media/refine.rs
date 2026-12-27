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
            start_delay_ns: REFINE_START_DELAY_NS,
            min_step_ns: REFINE_MIN_STEP_NS,
            max_passes: REFINE_MAX_PASSES,
            done_bytes: REFINE_DONE_BYTES,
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
        if !self.is_enabled() || self.remaining == 0 {
            return None;
        }
        let cached = self.cached.as_ref()?;
        if now_ns.saturating_sub(self.last_motion_ns) < self.cfg.start_delay_ns {
            return None;
        }
        if now_ns.saturating_sub(self.last_sent_ns) < self.cfg.min_step_ns {
            return None;
        }
        let mut frame = cached.clone();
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
        if !self.is_enabled() || self.remaining == 0 || self.cached.is_none() {
            return fallback;
        }
        let target_ns = self
            .last_motion_ns
            .saturating_add(self.cfg.start_delay_ns)
            .max(self.last_sent_ns.saturating_add(self.cfg.min_step_ns));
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
    fn disabled_refiner_never_retains_or_emits_frames() {
        let marker = Arc::new(1u8);
        let mut refiner = StaticRefiner::new(StaticRefineConfig::disabled());
        refiner.on_motion(sample_frame(Arc::clone(&marker)), 0);
        assert!(!refiner.has_cached_frame());
        assert_eq!(Arc::strong_count(&marker), 1);
        assert!(refiner.poll_refine(10_000_000_000).is_none());
    }
}
