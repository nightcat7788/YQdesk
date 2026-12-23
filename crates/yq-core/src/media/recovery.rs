//! Keyframe-storm episode detection (plan 3A Task 7).
//!
//! Pure logic with no threads or I/O: the sender's stats task feeds the
//! cumulative `keyframe_requests` counter and `monotonic_ns` on every tick,
//! and reads episode start/end edges (`was_active != is_active`). A storm is
//! [`STORM_REQUESTS`] requests within [`STORM_WINDOW_NS`]; the episode stays
//! active until [`EPISODE_TAIL_NS`] passes after the most recent request.

use std::collections::VecDeque;

/// Sliding window for counting keyframe requests that form a storm.
pub const STORM_WINDOW_NS: u64 = 2_000_000_000;
/// Number of requests inside [`STORM_WINDOW_NS`] that opens an episode.
pub const STORM_REQUESTS: usize = 3;
/// Quiet tail after the last request before an active episode closes.
pub const EPISODE_TAIL_NS: u64 = 2_000_000_000;

/// Detects keyframe-storm episodes from a cumulative request counter.
#[derive(Debug, Default)]
pub struct Recovery {
    last_total: u64,
    recent: VecDeque<u64>,
    last_request_ns: Option<u64>,
    active: bool,
}

impl Recovery {
    pub fn new() -> Self {
        Self::default()
    }

    /// Advances the detector with the current time and cumulative keyframe
    /// request count. Returns whether an episode is currently active.
    pub fn step(&mut self, now_ns: u64, total_requests: u64) -> bool {
        let delta = total_requests.saturating_sub(self.last_total);
        if total_requests >= self.last_total {
            self.last_total = total_requests;
        }
        if delta > 0 {
            self.last_request_ns = Some(now_ns);
            // Cap push count so a counter jump cannot grow the deque unboundedly.
            for _ in 0..delta.min(STORM_REQUESTS as u64) {
                self.recent.push_back(now_ns);
            }
        }
        while let Some(&front) = self.recent.front() {
            if now_ns.saturating_sub(front) > STORM_WINDOW_NS {
                self.recent.pop_front();
            } else {
                break;
            }
        }
        if !self.active && self.recent.len() >= STORM_REQUESTS {
            self.active = true;
        } else if self.active
            && self
                .last_request_ns
                .is_some_and(|last| now_ns.saturating_sub(last) >= EPISODE_TAIL_NS)
        {
            self.active = false;
            self.recent.clear();
        }
        self.active
    }

    pub fn is_active(&self) -> bool {
        self.active
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_requests_in_two_seconds_start_an_episode() {
        let mut r = Recovery::new();
        assert!(!r.step(0, 1));
        assert!(!r.step(500_000_000, 2));
        assert!(r.step(1_000_000_000, 3));
        assert!(r.is_active());
    }

    #[test]
    fn two_requests_do_not() {
        let mut r = Recovery::new();
        assert!(!r.step(0, 1));
        assert!(!r.step(1_000_000_000, 2));
        assert!(!r.step(1_900_000_000, 2));
        assert!(!r.is_active());
    }

    #[test]
    fn the_episode_ends_two_seconds_after_the_last_request() {
        let mut r = Recovery::new();
        assert!(r.step(1_000_000_000, 3));
        // A fourth request extends the quiet tail from 3 s.
        assert!(r.step(2_000_000_000, 4));
        assert!(r.step(3_999_999_999, 4));
        assert!(!r.step(4_000_000_000, 4));
        assert!(!r.is_active());
    }

    #[test]
    fn requests_spread_over_time_do_not() {
        let mut r = Recovery::new();
        assert!(!r.step(0, 1));
        assert!(!r.step(1_500_000_000, 2));
        // At 2.5 s the first request (at 0) has aged out of the 2 s window.
        assert!(!r.step(2_500_000_000, 3));
        assert!(!r.is_active());
    }
}
