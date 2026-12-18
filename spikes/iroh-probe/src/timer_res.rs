//! Timer-resolution guard.
//!
//! On Windows, tokio's timers (`interval`, `sleep`) are quantized by the
//! system timer, which ticks at ~15.6 ms by default. The probe's cadences
//! (10 ms switch messages, 10 ms latency messages, 5 ms frames, 2 ms
//! datagram pings) would all be stretched to ~64 Hz, wrecking the planned
//! message rates. While this guard is alive the resolution is raised to
//! 1 ms (`timeBeginPeriod(1)`); dropping it restores the previous value.
//!
//! Non-Windows platforms have fine-grained timers already, so the guard is
//! a no-op there; this keeps the crate buildable on Linux (the Task 14
//! WSL2 host build). The `windows` dependency is gated the same way in
//! `Cargo.toml`.

#[cfg(windows)]
mod imp {
    use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};

    /// Whether this process currently runs at 1 ms resolution (for report
    /// notes).
    static RAISED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// Raised timer resolution for the lifetime of the process.
    #[derive(Debug)]
    pub struct TimerGuard {
        /// Whether `timeBeginPeriod(1)` actually succeeded; only then do we
        /// call `timeEndPeriod(1)` on drop.
        raised: bool,
    }

    /// Result of [`TimerGuard::acquire`]: the guard plus whether the
    /// resolution was really raised (the caller should note it in the report
    /// when it was not, since tickers then run at the system's coarse
    /// resolution).
    pub fn raise_timer_resolution() -> (TimerGuard, bool) {
        match TimerGuard::acquire() {
            Ok(guard) => (guard, true),
            Err(guard) => (guard, false),
        }
    }

    /// Report-note helper: did the probe raise the system timer resolution?
    pub fn resolution_raised() -> bool {
        RAISED.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Platform-correct report-note text for the timer policy: on Windows
    /// the coarse ~15.6 ms default is the thing the guard works around.
    pub fn policy_note() -> &'static str {
        "Windows: timeBeginPeriod(1); when false, tickers quantize to ~15.6ms"
    }

    impl TimerGuard {
        /// Raises the system timer resolution to 1 ms. Never fatal: on
        /// failure the guard is inert and the probe continues at the default
        /// resolution.
        pub fn acquire() -> Result<Self, Self> {
            // TIMERR_NOERROR == 0.
            let raised = unsafe { timeBeginPeriod(1) } == 0;
            RAISED.store(raised, std::sync::atomic::Ordering::Relaxed);
            if raised {
                Ok(TimerGuard { raised })
            } else {
                eprintln!(
                    "iroh-probe: timeBeginPeriod(1) failed; tickers run at the default \
                     (coarse) system timer resolution"
                );
                Err(TimerGuard { raised: false })
            }
        }
    }

    impl Drop for TimerGuard {
        fn drop(&mut self) {
            if self.raised {
                unsafe { timeEndPeriod(1) };
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn guard_acquires_and_restores() {
            // On this machine the call must succeed; acquire twice in a row
            // to make sure nesting does not break the restore path.
            let (g1, raised1) = raise_timer_resolution();
            assert!(raised1, "timeBeginPeriod(1) failed");
            let (g2, raised2) = raise_timer_resolution();
            assert!(raised2);
            drop(g2);
            drop(g1);
            // And again after everything was restored.
            let (g3, raised3) = raise_timer_resolution();
            assert!(raised3);
            drop(g3);
        }

        #[test]
        fn note_names_the_windows_mechanism() {
            assert!(policy_note().contains("timeBeginPeriod"));
            assert!(policy_note().contains("15.6"));
        }
    }
}

#[cfg(not(windows))]
mod imp {
    /// No-op timer guard for non-Windows hosts (system timers are already
    /// fine-grained there; nothing to raise).
    #[derive(Debug)]
    pub struct TimerGuard;

    /// Always reports false off-Windows: no resolution was raised, which is
    /// the report-note meaning ("tickers are NOT quantized to ~15.6 ms only
    /// on Windows; off-Windows this flag is irrelevant").
    pub fn resolution_raised() -> bool {
        false
    }

    impl TimerGuard {
        /// Never fails off-Windows: the guard is a no-op.
        pub fn acquire() -> Result<Self, Self> {
            Ok(TimerGuard)
        }
    }

    /// Platform-correct report-note text for the timer policy: off-Windows
    /// there is no coarse-timer quantisation and nothing to raise, so the
    /// note must not claim the ~15.6 ms Windows behaviour applies.
    pub fn policy_note() -> &'static str {
        "non-Windows: no ~15.6ms coarse-timer quantisation exists, nothing to raise"
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn noop_guard_acquires() {
            let guard = TimerGuard::acquire();
            assert!(guard.is_ok());
            assert!(!resolution_raised());
        }

        #[test]
        fn note_does_not_claim_windows_quantisation() {
            assert!(!policy_note().contains("quantize"));
            assert!(policy_note().contains("non-Windows"));
        }
    }
}

pub use imp::{TimerGuard, policy_note, raise_timer_resolution, resolution_raised};
