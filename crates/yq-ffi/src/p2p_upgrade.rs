//! Non-blocking background relay-to-P2P direct path upgrade scheduler.
//!
//! When an active session is carried over a relay (`PathKind::Relay`),
//! [`RelayP2pUpgrader`] periodically nudges `iroh::Endpoint::network_change`
//! along an `8 s -> 15 s -> 30 s` backoff schedule (up to 12 attempts per relay
//! episode) so the endpoint re-probes STUN/local interfaces and seamlessly
//! promotes the live session to a direct UDP path without tearing down media.
//! As soon as the path becomes direct, the episode counter resets so any future
//! fallback back to relay starts fresh at `8 s`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use iroh::Endpoint;

/// Maximum background P2P upgrade probes per uninterrupted relay episode.
pub const MAX_P2P_UPGRADE_ATTEMPTS: u32 = 12;

/// Pure backoff schedule (`8 s -> 15 s -> 30 s` capped).
pub const fn next_p2p_probe_delay(attempt: u32) -> Duration {
    match attempt {
        0 => Duration::from_secs(8),
        1 => Duration::from_secs(15),
        _ => Duration::from_secs(30),
    }
}

/// Stateful non-blocking scheduler driven by the controller session stats tick.
pub struct RelayP2pUpgrader {
    relay_since_ns: Option<u64>,
    last_probe_ns: u64,
    attempts: u32,
    in_flight: Arc<AtomicBool>,
}

impl Default for RelayP2pUpgrader {
    fn default() -> Self {
        Self::new()
    }
}

impl RelayP2pUpgrader {
    pub fn new() -> Self {
        Self {
            relay_since_ns: None,
            last_probe_ns: 0,
            attempts: 0,
            in_flight: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Pure decision helper returning `true` when a background P2P upgrade
    /// probe should be fired at `now_ns`.
    pub fn poll_should_probe(&mut self, is_relay: bool, now_ns: u64) -> bool {
        if !is_relay {
            self.relay_since_ns = None;
            self.last_probe_ns = 0;
            self.attempts = 0;
            return false;
        }
        if self.attempts >= MAX_P2P_UPGRADE_ATTEMPTS {
            return false;
        }
        let anchor = match self.relay_since_ns {
            Some(_) if self.attempts > 0 => self.last_probe_ns,
            Some(since) => since,
            None => {
                self.relay_since_ns = Some(now_ns);
                return false;
            }
        };
        let delay_ns = next_p2p_probe_delay(self.attempts).as_nanos() as u64;
        if now_ns.saturating_sub(anchor) < delay_ns {
            return false;
        }
        self.attempts += 1;
        self.last_probe_ns = now_ns;
        true
    }

    /// Feeds the latest path sample (`is_relay`) from the controller stats tick
    /// and spawns a non-blocking `endpoint.network_change()` probe when due.
    pub fn on_path_sample(&mut self, endpoint: &Endpoint, is_relay: bool, now_ns: u64) {
        if !self.poll_should_probe(is_relay, now_ns) {
            return;
        }
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let ep = endpoint.clone();
        let in_flight = Arc::clone(&self.in_flight);
        let attempt = self.attempts;
        tokio::spawn(async move {
            tracing::debug!(
                attempt,
                "中继会话后台触发 P2P 直连路径重探 (endpoint.network_change)"
            );
            ep.network_change().await;
            in_flight.store(false, Ordering::Release);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEC: u64 = 1_000_000_000;

    #[test]
    fn schedules_8s_15s_30s_backoff_caps_at_max_and_resets_on_direct() {
        let mut up = RelayP2pUpgrader::new();

        // Direct path: never probes.
        assert!(!up.poll_should_probe(false, 0));
        assert!(!up.poll_should_probe(false, 100 * SEC));

        // Relay starts at t=10s.
        assert!(!up.poll_should_probe(true, 10 * SEC));
        assert!(!up.poll_should_probe(true, 17 * SEC));
        // Attempt 1 fires at +8s (t=18s).
        assert!(up.poll_should_probe(true, 18 * SEC));
        // Attempt 2 waits +15s (t=33s).
        assert!(!up.poll_should_probe(true, 32 * SEC));
        assert!(up.poll_should_probe(true, 33 * SEC));
        // Attempt 3 waits +30s (t=63s).
        assert!(!up.poll_should_probe(true, 62 * SEC));
        assert!(up.poll_should_probe(true, 63 * SEC));

        // Exhaust remaining attempts up to MAX_P2P_UPGRADE_ATTEMPTS.
        let mut t = 63 * SEC;
        let mut fired = 3;
        for _ in 0..20 {
            t += 30 * SEC;
            if up.poll_should_probe(true, t) {
                fired += 1;
            }
        }
        assert_eq!(fired, MAX_P2P_UPGRADE_ATTEMPTS);

        // Switching to Direct resets the episode so a later relay starts at 8s again.
        assert!(!up.poll_should_probe(false, t + SEC));
        assert!(!up.poll_should_probe(true, t + 2 * SEC));
        assert!(up.poll_should_probe(true, t + 10 * SEC));
    }
}
