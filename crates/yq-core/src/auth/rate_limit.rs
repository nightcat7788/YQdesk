//! Rate limiting of failed password attempts, keyed by the remote node's
//! identity string (its JSON form — the same string the pin file and the
//! settings stores keep). Nothing here touches a clock: every method takes
//! `now_unix_ms`, so callers inject time and persistence (plan Task 3's
//! `auth_state.json`) can carry a lockout across a restart — reconnecting
//! does not reset the count.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Hard ceiling on in-memory failure entries so a flood of distinct node IDs
/// cannot exhaust memory; eviction prefers unlocked entries over active lockouts.
pub const MAX_RATE_LIMIT_ENTRIES: usize = 1_024;

/// How many failures in which window trigger what kind of lockout.
#[derive(Clone, Copy, Debug)]
pub struct RateLimitConfig {
    pub max_attempts: u32,
    pub window: Duration,
    pub base_lockout: Duration,
    pub max_lockout: Duration,
}

impl Default for RateLimitConfig {
    /// Five failures within 10 minutes lock the source out for 30 s; every
    /// further consecutive trigger doubles the lockout, capped at 15 minutes.
    fn default() -> Self {
        Self {
            max_attempts: 5,
            window: Duration::from_secs(10 * 60),
            base_lockout: Duration::from_secs(30),
            max_lockout: Duration::from_secs(15 * 60),
        }
    }
}

/// One remote's failure state. `first_unix_ms` anchors the window `count`
/// belongs to; `locked_until_unix_ms` is 0 while no lockout is in force.
/// The serde shape is owned by plan Task 3's `AuthStateFile`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct FailureEntry {
    pub count: u32,
    pub first_unix_ms: u64,
    pub locked_until_unix_ms: u64,
}

/// The failure table plus its config. Deterministic order (`BTreeMap`) so a
/// snapshot round-trips byte-stably through JSON.
#[derive(Default)]
pub struct RateLimiterState {
    entries: BTreeMap<String, FailureEntry>,
    config: RateLimitConfig,
}

impl RateLimiterState {
    pub fn new(config: RateLimitConfig) -> Self {
        Self {
            entries: BTreeMap::new(),
            config,
        }
    }

    /// The configuration this limiter counts under. Persistence hands it to
    /// the store's save (ruling R-2A-13: the pruner must not assume the
    /// default window — a custom, longer window's open failure window is
    /// exactly what must survive the round trip).
    pub fn config(&self) -> RateLimitConfig {
        self.config
    }

    /// `Err(remaining lockout milliseconds)` = refused; `Ok` = an attempt may
    /// be made. This is the whole gate: while `locked_until` is in the future
    /// the remote is rejected, whoever many times they reconnect.
    pub fn check(&self, remote: &str, now_unix_ms: u64) -> Result<(), u64> {
        match self.entries.get(remote) {
            Some(entry) if now_unix_ms < entry.locked_until_unix_ms => {
                Err(entry.locked_until_unix_ms - now_unix_ms)
            }
            _ => Ok(()),
        }
    }

    /// Records one failure and returns the lockout in milliseconds this
    /// failure newly triggered (0 = no lockout triggered). Failures older
    /// than `window` since the window's first failure drop out of the count;
    /// the window's `max_attempts`-th failure locks for the base duration,
    /// and each consecutive trigger beyond that doubles it, capped.
    pub fn record_failure(&mut self, remote: &str, now_unix_ms: u64) -> u64 {
        let config = self.config;
        let window_ms = config.window.as_millis() as u64;
        // Ruling R-2A-12: an entry whose lockout expired and whose failure
        // window closed gates nothing any more — a fresh failure would start
        // a fresh count anyway. Drop such entries on every insert, so a
        // flood of fresh keys cannot grow the table without bound.
        self.entries.retain(|_, entry| {
            now_unix_ms < entry.locked_until_unix_ms
                || now_unix_ms.saturating_sub(entry.first_unix_ms) < window_ms
        });
        if !self.entries.contains_key(remote) {
            while self.entries.len() >= MAX_RATE_LIMIT_ENTRIES {
                let victim = self
                    .entries
                    .iter()
                    .filter(|(_, e)| e.locked_until_unix_ms <= now_unix_ms)
                    .min_by_key(|(_, e)| e.first_unix_ms)
                    .or_else(|| self.entries.iter().min_by_key(|(_, e)| e.first_unix_ms))
                    .map(|(k, _)| k.clone());
                let Some(victim) = victim else {
                    break;
                };
                self.entries.remove(&victim);
            }
        }
        let entry = self
            .entries
            .entry(remote.to_string())
            .or_insert(FailureEntry {
                count: 0,
                first_unix_ms: now_unix_ms,
                locked_until_unix_ms: 0,
            });
        if entry.count > 0 && now_unix_ms.saturating_sub(entry.first_unix_ms) >= window_ms {
            // The window closed: count this failure alone from now.
            entry.count = 0;
            entry.first_unix_ms = now_unix_ms;
        }
        entry.count += 1;
        if entry.count >= config.max_attempts {
            let triggers = entry.count - config.max_attempts + 1;
            let lockout_ms = lockout_ms(&config, triggers);
            entry.locked_until_unix_ms = now_unix_ms.saturating_add(lockout_ms);
            lockout_ms
        } else {
            0
        }
    }

    /// A success clears the remote's count and any lockout escalation in
    /// progress: the next failures start from zero.
    pub fn record_success(&mut self, remote: &str, _now_unix_ms: u64) {
        self.entries.remove(remote);
    }

    /// The failure table for persistence (plan Task 3 writes it to
    /// `auth_state.json`).
    pub fn snapshot(&self) -> BTreeMap<String, FailureEntry> {
        self.entries.clone()
    }

    /// Rebuilds state from a persisted snapshot with this process's config —
    /// a restart keeps counting where the previous one stopped.
    pub fn restore(mut entries: BTreeMap<String, FailureEntry>, config: RateLimitConfig) -> Self {
        while entries.len() > MAX_RATE_LIMIT_ENTRIES {
            let victim = entries
                .iter()
                .filter(|(_, e)| e.locked_until_unix_ms == 0)
                .min_by_key(|(_, e)| e.first_unix_ms)
                .or_else(|| entries.iter().min_by_key(|(_, e)| e.first_unix_ms))
                .map(|(k, _)| k.clone());
            let Some(victim) = victim else {
                break;
            };
            entries.remove(&victim);
        }
        Self { entries, config }
    }
}

/// The lockout the `triggers`-th consecutive trigger imposes: the base
/// duration doubled per trigger, capped at `max_lockout`, in milliseconds.
fn lockout_ms(config: &RateLimitConfig, triggers: u32) -> u64 {
    let base = config.base_lockout.as_millis() as u64;
    let cap = config.max_lockout.as_millis() as u64;
    let mut ms = base;
    for _ in 1..triggers {
        ms = ms.saturating_mul(2);
        if ms >= cap {
            return cap;
        }
    }
    ms.min(cap)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Any wall-clock reading; the tests inject it, no real clock involved.
    const NOW: u64 = 100_000;

    #[test]
    fn five_failures_within_the_window_then_lockout() {
        let mut rl = RateLimiterState::new(RateLimitConfig::default());
        for i in 0..4u64 {
            assert_eq!(
                rl.record_failure("peer-a", NOW + i),
                0,
                "failure {i} must not lock"
            );
        }
        // The fifth failure triggers the base lockout of 30 s.
        assert_eq!(rl.record_failure("peer-a", NOW + 4), 30_000);
        assert_eq!(rl.check("peer-a", NOW + 5), Err(29_999));
        // Still refused, with only the remainder reported, right up to the
        // lockout's end.
        assert_eq!(rl.check("peer-a", NOW + 30_003), Err(1));
        assert_eq!(rl.check("peer-a", NOW + 30_004), Ok(()));
        // The entry is keyed on the remote's identity string: another remote
        // has its own count, and reconnecting does not reset this one.
        assert_eq!(rl.check("peer-b", NOW + 5), Ok(()));
        assert_eq!(rl.check("peer-a", NOW + 5), Err(29_999));
    }

    #[test]
    fn the_lockout_doubles_and_caps_at_fifteen_minutes() {
        let mut rl = RateLimiterState::new(RateLimitConfig::default());
        let mut triggered = Vec::new();
        for i in 0..11u64 {
            triggered.push(rl.record_failure("peer-a", NOW + i * 1_000));
        }
        assert_eq!(
            triggered,
            vec![
                0, 0, 0, 0, 30_000, 60_000, 120_000, 240_000, 480_000, 900_000, 900_000
            ]
        );
    }

    #[test]
    fn a_success_clears_the_count() {
        let mut rl = RateLimiterState::new(RateLimitConfig::default());
        for i in 0..4u64 {
            rl.record_failure("peer-a", NOW + i);
        }
        rl.record_success("peer-a", NOW + 10);
        assert!(rl.snapshot().is_empty());
        // The four old failures are gone: five fresh ones are needed again,
        // the fifth of which triggers the base lockout.
        for i in 0..4u64 {
            assert_eq!(rl.record_failure("peer-a", NOW + 20 + i), 0);
        }
        assert_eq!(rl.record_failure("peer-a", NOW + 24), 30_000);
    }

    /// Ruling R-2A-12: an entry whose lockout expired and whose window
    /// closed is dropped by the next insert (a failure from another peer),
    /// and a fresh failure for the pruned peer starts from zero.
    #[test]
    fn an_expired_entry_is_pruned_on_the_next_insert() {
        let mut rl = RateLimiterState::new(RateLimitConfig::default());
        for i in 0..5u64 {
            rl.record_failure("peer-a", NOW + i);
        }
        assert!(rl.snapshot().contains_key("peer-a"));
        // Past both the lockout (30 s) and the window (10 min): the insert
        // of a new peer's failure drops the dead entry.
        let later = NOW + 600_000 + 30_001;
        rl.record_failure("peer-b", later);
        let snapshot = rl.snapshot();
        assert!(!snapshot.contains_key("peer-a"));
        assert!(snapshot.contains_key("peer-b"));
        // And a fresh failure for the pruned peer starts a fresh count.
        assert_eq!(rl.record_failure("peer-a", later + 1), 0);
        assert_eq!(rl.snapshot()["peer-a"].count, 1);
    }

    #[test]
    fn an_old_failure_leaves_the_window() {
        let mut rl = RateLimiterState::new(RateLimitConfig::default());
        for i in 0..5u64 {
            rl.record_failure("peer-a", NOW + i);
        }
        // Inside the lockout (and the window): refused.
        assert!(rl.check("peer-a", NOW + 1_000).is_err());
        // Past the window's end (600_000 ms) neither the lockout nor the old
        // count is in force.
        assert_eq!(rl.check("peer-a", NOW + 600_001), Ok(()));
        // A failure after the window starts a fresh count: it does not
        // inherit the old count (which would lock immediately).
        assert_eq!(rl.record_failure("peer-a", NOW + 600_002), 0);
        assert_eq!(rl.record_failure("peer-a", NOW + 600_003), 0);
        assert_eq!(rl.check("peer-a", NOW + 600_004), Ok(()));
    }

    #[test]
    fn entries_capped_at_1024_preferring_unlocked_eviction() {
        let mut rl = RateLimiterState::new(RateLimitConfig::default());
        // Lock peer-locked first.
        for i in 0..5u64 {
            rl.record_failure("peer-locked", NOW + i);
        }
        assert!(rl.check("peer-locked", NOW + 10).is_err());

        // Flood 1,500 distinct unlocked peers within the same window.
        for i in 0..1_500u64 {
            rl.record_failure(&format!("decoy-{i}"), NOW + 10 + i);
            assert!(rl.snapshot().len() <= MAX_RATE_LIMIT_ENTRIES);
        }
        assert_eq!(rl.snapshot().len(), MAX_RATE_LIMIT_ENTRIES);
        assert!(
            rl.check("peer-locked", NOW + 1_600).is_err(),
            "locked peer must survive flood of unlocked peers"
        );
    }
}
