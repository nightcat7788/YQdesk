//! Controlled-side display & system sleep prevention via
//! `SetThreadExecutionState`.
//!
//! `SetThreadExecutionState` applies per OS thread: calling it on a tokio
//! worker thread and later clearing it on a different worker thread would
//! leave the first worker holding `ES_CONTINUOUS | ES_DISPLAY_REQUIRED |
//! ES_SYSTEM_REQUIRED` until process exit. [`SleepInhibitor`] therefore owns
//! a dedicated lightweight worker thread while active so `acquire()` and
//! `release()`/`Drop` always pair on the exact same OS thread.

use std::sync::Mutex;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};

use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
};
use yq_core::platform::PlatformError;

struct ActiveGuard {
    release_tx: mpsc::SyncSender<()>,
    join: JoinHandle<()>,
}

/// Prevents Windows from turning off the display or entering sleep while a
/// controlled remote session is active.
///
/// Both [`acquire`](Self::acquire) and [`release`](Self::release) are
/// idempotent and thread-safe (`Send + Sync`). Dropping the inhibitor always
/// restores `ES_CONTINUOUS` and joins the helper thread.
#[derive(Default)]
pub struct SleepInhibitor {
    active: Mutex<Option<ActiveGuard>>,
}

impl std::fmt::Debug for SleepInhibitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SleepInhibitor")
            .field("active", &self.is_active())
            .finish()
    }
}

impl SleepInhibitor {
    /// Creates an inactive sleep inhibitor.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` if sleep prevention is currently held.
    pub fn is_active(&self) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    /// Acquires `ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED`.
    ///
    /// Idempotent: calling `acquire` while already active returns `Ok(())`.
    pub fn acquire(&self) -> Result<(), PlatformError> {
        let mut slot = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return Ok(());
        }

        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), PlatformError>>(1);
        let (release_tx, release_rx) = mpsc::sync_channel::<()>(1);

        let join = thread::Builder::new()
            .name("yq-sleep-inhibitor".into())
            .spawn(move || {
                // SAFETY: `SetThreadExecutionState` is safe to call on any thread
                // with valid `EXECUTION_STATE` flags.
                let prev = unsafe {
                    SetThreadExecutionState(
                        ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED,
                    )
                };
                if prev.0 == 0 {
                    let _ = ready_tx.send(Err(PlatformError::Other(
                        "SetThreadExecutionState(acquire) 失败".into(),
                    )));
                    return;
                }
                let _ = ready_tx.send(Ok(()));

                // Wait until `release()` signals or drops `release_tx`.
                let _ = release_rx.recv();

                // SAFETY: restores normal idle/sleep behavior on this same thread.
                let _ = unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
            })
            .map_err(|e| PlatformError::Other(format!("启动防息屏线程失败：{e}")))?;

        match ready_rx.recv() {
            Ok(Ok(())) => {
                *slot = Some(ActiveGuard { release_tx, join });
                Ok(())
            }
            Ok(Err(err)) => {
                drop(release_tx);
                let _ = join.join();
                Err(err)
            }
            Err(_) => {
                drop(release_tx);
                let _ = join.join();
                Err(PlatformError::Other("防息屏线程提前退出".into()))
            }
        }
    }

    /// Restores normal display/system sleep behavior and joins the helper
    /// thread. Idempotent: safe to call when already released.
    pub fn release(&self) {
        let guard = {
            let mut slot = self.active.lock().unwrap_or_else(|e| e.into_inner());
            slot.take()
        };
        if let Some(guard) = guard {
            let _ = guard.release_tx.try_send(());
            drop(guard.release_tx);
            if thread::current().id() != guard.join.thread().id() {
                let _ = guard.join.join();
            }
        }
    }
}

impl Drop for SleepInhibitor {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn acquire_and_release_are_idempotent() {
        let inhibitor = SleepInhibitor::new();
        assert!(!inhibitor.is_active());

        // Release while inactive is a no-op.
        inhibitor.release();
        assert!(!inhibitor.is_active());

        // First acquire activates.
        inhibitor.acquire().expect("first acquire");
        assert!(inhibitor.is_active());

        // Second acquire is a no-op.
        inhibitor.acquire().expect("second acquire");
        assert!(inhibitor.is_active());

        // Release deactivates cleanly.
        inhibitor.release();
        assert!(!inhibitor.is_active());

        // Second release is a no-op.
        inhibitor.release();
        assert!(!inhibitor.is_active());
    }

    #[test]
    fn drop_releases_active_inhibitor() {
        let inhibitor = SleepInhibitor::new();
        inhibitor.acquire().expect("acquire before drop");
        assert!(inhibitor.is_active());
        drop(inhibitor);
    }

    #[test]
    fn acquire_and_release_across_threads() {
        let inhibitor = Arc::new(SleepInhibitor::new());
        let cloned = Arc::clone(&inhibitor);
        thread::spawn(move || {
            cloned.acquire().expect("acquire from worker");
        })
        .join()
        .expect("worker thread join");

        assert!(inhibitor.is_active());
        inhibitor.release();
        assert!(!inhibitor.is_active());
    }
}
