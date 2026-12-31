//! Scoped scheduling for short, time-sensitive work on blocking threads.
//! No process-wide policy changes and no realtime priority.
use std::marker::PhantomData;
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, GetThreadPriority, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
};

// The pseudo-handle denotes the calling thread, so a guard must never
// migrate. In particular, Tokio reuses its blocking threads after capture.
#[must_use]
pub struct PriorityGuard(i32, PhantomData<*mut ()>);

impl PriorityGuard {
    /// Scope to a single blocking video operation. An already elevated
    /// caller keeps its priority and nested waits leave the outer guard in charge.
    pub fn video() -> Option<Self> {
        Self::raise(THREAD_PRIORITY_ABOVE_NORMAL)
    }

    pub(crate) fn audio() -> Option<Self> {
        // Short capture polls and playout deadlines must outrank CPU-heavy
        // video work. This is a scoped, non-realtime thread priority.
        Self::raise(windows_sys::Win32::System::Threading::THREAD_PRIORITY_HIGHEST)
    }

    #[cfg(feature = "testutil")]
    pub(crate) fn link_clock() -> Option<Self> {
        Self::raise(windows_sys::Win32::System::Threading::THREAD_PRIORITY_HIGHEST)
    }

    fn raise(target: i32) -> Option<Self> {
        // SAFETY: this pseudo-handle is valid for this thread and never
        // retained or closed. GetThreadPriority returns i32::MAX on error.
        let prior = unsafe { GetThreadPriority(GetCurrentThread()) };
        if prior >= target {
            return None;
        }
        if set_priority(target) {
            Some(Self(prior, PhantomData))
        } else {
            None
        }
    }
}

fn set_priority(priority: i32) -> bool {
    // SAFETY: caller passes a Win32 priority constant or a value obtained
    // from this very thread. Only the calling thread is affected.
    if unsafe { SetThreadPriority(GetCurrentThread(), priority) } == 0 {
        tracing::warn!(error = %std::io::Error::last_os_error(), "thread priority unchanged");
        return false;
    }
    true
}

impl Drop for PriorityGuard {
    fn drop(&mut self) {
        set_priority(self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_encode_restores_worker_priority_after_a_nested_gpu_wait() {
        let current = || unsafe { GetThreadPriority(GetCurrentThread()) };
        let before = current();
        assert_ne!(before, i32::MAX);
        let encode = || -> Result<(), &'static str> {
            let _encode = PriorityGuard::video();
            let during = current();
            assert_eq!(during, before.max(THREAD_PRIORITY_ABOVE_NORMAL));
            assert!(PriorityGuard::video().is_none());
            assert_eq!(current(), during);
            Err("display lost")
        };
        assert_eq!(encode(), Err("display lost"));
        assert_eq!(current(), before);
    }

    #[test]
    fn capture_restores_the_priority_of_a_reusable_worker() {
        // SAFETY: both calls operate on the current thread only.
        let current = || unsafe { GetThreadPriority(GetCurrentThread()) };
        let before = current();
        assert_ne!(before, i32::MAX);
        {
            let _guard = PriorityGuard::audio();
            let raised = current();
            assert_eq!(
                raised,
                before.max(windows_sys::Win32::System::Threading::THREAD_PRIORITY_HIGHEST)
            );
            assert!(PriorityGuard::video().is_none());
            assert!(PriorityGuard::audio().is_none());
            assert_eq!(current(), raised);
        }
        assert_eq!(current(), before);
    }
}
