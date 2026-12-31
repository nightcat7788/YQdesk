//! GPU synchronization: flush the immediate context and block until the
//! driver has actually finished all queued work. Ported from the phase 0
//! `media-loop` spike (`gpu_wait.rs`), with errors mapped onto
//! [`PlatformError`].

use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{Mutex, TryLockError};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_ASYNC_GETDATA_DONOTFLUSH, D3D11_FENCE_FLAG_NONE, D3D11_QUERY_DESC, D3D11_QUERY_EVENT,
    ID3D11Device, ID3D11Device5, ID3D11DeviceContext, ID3D11DeviceContext4, ID3D11Fence,
    ID3D11Query,
};
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_WAS_STILL_DRAWING};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{BOOL, Interface};

use yq_core::platform::PlatformError;

use crate::gpu::map_gpu_error;

/// Upper bound on waiting for a D3D11 event query before diagnosing GPU TDR /
/// device removal so capture/encode/decode threads never hang permanently.
const GPU_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

/// Some drivers expose the newer context but do not support native fences.
/// Probe once per stage and keep the legacy event query for those drivers.
struct CompletionFence {
    immediate: ID3D11DeviceContext,
    context: ID3D11DeviceContext4,
    fence: ID3D11Fence,
    event: OwnedHandle,
    target: u64,
}

impl CompletionFence {
    fn new(device: &ID3D11Device) -> Option<Self> {
        let device = device.cast::<ID3D11Device5>().ok()?;
        let immediate = unsafe { device.GetImmediateContext() }.ok()?;
        let context = immediate.cast().ok()?;
        let mut fence = None;
        unsafe { device.CreateFence(0, D3D11_FENCE_FLAG_NONE, &mut fence) }.ok()?;
        let fence = fence?;
        let raw = unsafe { CreateEventW(None, false, false, None) }.ok()?;
        // SAFETY: the new unnamed auto-reset event is owned by this fence.
        let event = unsafe { OwnedHandle::from_raw_handle(raw.0) };
        Some(Self {
            immediate,
            context,
            fence,
            event,
            target: 0,
        })
    }

    /// The signal follows every previously queued operation on the same
    /// immediate context. An event only wakes the CPU; the fence value is
    /// authoritative, even if an earlier wait timed out on this handle.
    fn wait(&mut self, started: Instant, submitted: impl FnOnce()) -> windows::core::Result<bool> {
        self.target += 1;
        unsafe {
            self.context.Signal(&self.fence, self.target)?;
            self.context.Flush();
            submitted();
            let event = HANDLE(self.event.as_raw_handle());
            let mut armed = false;
            loop {
                if fence_reached(self.fence.GetCompletedValue(), self.target)? {
                    return Ok(true);
                }
                if !armed {
                    self.fence.SetEventOnCompletion(self.target, event)?;
                    armed = true;
                }
                let remaining = GPU_WAIT_TIMEOUT.saturating_sub(started.elapsed());
                if remaining.is_zero() {
                    return Ok(false);
                }
                match WaitForSingleObject(event, remaining.as_millis() as u32) {
                    WAIT_OBJECT_0 | WAIT_TIMEOUT => {}
                    _ => return Err(windows::core::Error::from_thread()),
                }
            }
        }
    }
}

fn fence_reached(completed: u64, target: u64) -> windows::core::Result<bool> {
    if completed == u64::MAX {
        // Device removal is not a valid completion, even for a small target.
        return Err(DXGI_ERROR_DEVICE_REMOVED.into());
    }
    Ok(completed >= target)
}

/// One reusable synchronization point per capture/encode/decode/present stage.
pub struct GpuSync {
    device: ID3D11Device,
    query: ID3D11Query,
    // Serialize reuse of this stage's query, fence and event.
    fence: Mutex<Option<CompletionFence>>,
}

impl GpuSync {
    pub fn new(device: &ID3D11Device) -> Result<Self, PlatformError> {
        Ok(Self {
            device: device.clone(),
            query: Self::create_query(device)?,
            fence: Mutex::new(CompletionFence::new(device)),
        })
    }

    fn create_query(device: &ID3D11Device) -> Result<ID3D11Query, PlatformError> {
        let desc = D3D11_QUERY_DESC {
            Query: D3D11_QUERY_EVENT,
            MiscFlags: 0,
        };
        let mut query = None;
        unsafe {
            device
                .CreateQuery(&desc, Some(&mut query))
                .map_err(|e| map_gpu_error("CreateQuery", e))?;
        }
        query.ok_or_else(|| PlatformError::Other("CreateQuery returned no query (E_FAIL)".into()))
    }

    pub fn flush_and_wait(&self, context: &ID3D11DeviceContext) -> Result<(), PlatformError> {
        self.flush_and_wait_with(context, || ())
    }

    /// Overlap CPU-only setup with submitted GPU work. Setup must not read
    /// the surface. Even a failed setup result is held until GPU completion.
    pub(crate) fn flush_and_wait_with<T>(
        &self,
        context: &ID3D11DeviceContext,
        prepare: impl FnOnce() -> T,
    ) -> Result<T, PlatformError> {
        prepare_during_wait(prepare, |submitted| self.wait_inner(context, submitted))
    }

    fn wait_inner(
        &self,
        context: &ID3D11DeviceContext,
        submitted: &mut dyn FnMut(),
    ) -> Result<(), PlatformError> {
        let started = Instant::now();
        let mut fence = match self.fence.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            // A concurrent caller must neither reuse this request's event
            // nor spend its timeout waiting behind the first submission.
            Err(TryLockError::WouldBlock) => {
                return self.query_wait(
                    context,
                    &Self::create_query(&self.device)?,
                    started,
                    submitted,
                );
            }
        };
        if let Some(native) = fence.as_mut()
            && &native.immediate == context
        {
            match native.wait(started, &mut *submitted) {
                Ok(true) => return Ok(()),
                Ok(false) => {
                    let removed = unsafe { self.device.GetDeviceRemovedReason() }.err();
                    return Err(classify_gpu_wait_failure(None, removed, true));
                }
                Err(e) => {
                    let removed = unsafe { self.device.GetDeviceRemovedReason() }.err();
                    if removed.is_some() || e.code() == DXGI_ERROR_DEVICE_REMOVED {
                        return Err(classify_gpu_wait_failure(Some(e), removed, false));
                    }
                    // A driver can reject Signal or event registration even
                    // after successful creation. Disable this path and fence
                    // the same work with the original, bounded query below.
                    tracing::debug!(%e, "D3D11 fence unavailable; using event query");
                    *fence = None;
                }
            }
        }
        self.query_wait(context, &self.query, started, submitted)
    }

    fn query_wait(
        &self,
        context: &ID3D11DeviceContext,
        query: &ID3D11Query,
        started: Instant,
        submitted: impl FnOnce(),
    ) -> Result<(), PlatformError> {
        // End the event query BEFORE Flush so one single flush submits both
        // prior GPU work and the fence marker.
        unsafe {
            context.End(query);
            context.Flush();
        }
        submitted();
        let mut misses = 0u32;
        unsafe {
            loop {
                // `ID3D11DeviceContext::GetData` returns `S_FALSE` (`HRESULT(1)`)
                // while the GPU is still busy; `windows` maps any non-negative
                // `HRESULT` (including `S_FALSE`) to `Ok(())`. Passing a 4-byte
                // `BOOL` lets us distinguish true completion (`S_OK` writes
                // `BOOL(1)`) from `S_FALSE` (leaves `BOOL(0)` untouched).
                let mut done = BOOL(0);
                match context.GetData(
                    query,
                    Some((&mut done as *mut BOOL).cast()),
                    size_of::<BOOL>() as u32,
                    // End and Flush above already submitted this query.
                    D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32,
                ) {
                    Ok(()) if done.as_bool() => return Ok(()),
                    Ok(()) => {}
                    Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => {}
                    Err(e) => {
                        let removed = self.device.GetDeviceRemovedReason().err();
                        return Err(classify_gpu_wait_failure(Some(e), removed, false));
                    }
                }
                if started.elapsed() >= GPU_WAIT_TIMEOUT {
                    let removed = self.device.GetDeviceRemovedReason().err();
                    return Err(classify_gpu_wait_failure(None, removed, true));
                }
                misses = misses.saturating_add(1);
                if misses < 4096 {
                    std::hint::spin_loop();
                } else if misses < 8192 {
                    std::thread::yield_now();
                } else {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }
}

fn prepare_during_wait<T>(
    prepare: impl FnOnce() -> T,
    wait: impl FnOnce(&mut dyn FnMut()) -> Result<(), PlatformError>,
) -> Result<T, PlatformError> {
    // If event registration fails after Signal, the fallback query issues a
    // second Flush. Both submissions must share one preparation.
    let mut prepare = Some(prepare);
    let mut prepared = None;
    wait(&mut || {
        if let Some(create) = prepare.take() {
            prepared = Some(create());
        }
    })?;
    Ok(prepared.expect("successful GPU wait must submit work"))
}

fn classify_gpu_wait_failure(
    get_data_err: Option<windows::core::Error>,
    removed_reason: Option<windows::core::Error>,
    timed_out: bool,
) -> PlatformError {
    if let Some(reason) = removed_reason {
        return PlatformError::DeviceLost(format!(
            "D3D11 device removed/reset during GPU sync: {reason}"
        ));
    }
    if timed_out {
        return PlatformError::SessionUnavailable(format!(
            "D3D11 GPU event query timed out after {}ms",
            GPU_WAIT_TIMEOUT.as_millis()
        ));
    }
    match get_data_err {
        Some(err) => map_gpu_error("GetData", err),
        None => PlatformError::Other("D3D11 GPU sync failed".into()),
    }
}

/// One-shot GPU synchronization for setup/test callers; hot loops should hold
/// a [`GpuSync`] instead.
pub fn gpu_flush_and_wait(context: &ID3D11DeviceContext) -> Result<(), PlatformError> {
    let device = unsafe { context.GetDevice() }.map_err(|e| map_gpu_error("GetDevice", e))?;
    GpuSync::new(&device)?.flush_and_wait(context)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_RESET;

    #[test]
    fn query_fallback_reuses_setup_and_waits_even_on_setup_error() {
        let calls = std::cell::Cell::new(0);
        let result = prepare_during_wait(
            || {
                calls.set(calls.get() + 1);
                Err::<(), _>("sample failed")
            },
            |submitted| {
                assert_eq!(calls.get(), 0);
                submitted();
                assert_eq!(calls.get(), 1);
                submitted();
                assert_eq!(calls.get(), 1);
                Err(PlatformError::DeviceLost("removed".into()))
            },
        );
        assert!(matches!(result, Err(PlatformError::DeviceLost(_))));
    }

    #[test]
    fn setup_is_held_until_gpu_completion() {
        let calls = std::cell::Cell::new(0);
        let sample = prepare_during_wait(
            || {
                calls.set(calls.get() + 1);
                42
            },
            |submitted| {
                submitted();
                assert_eq!(calls.get(), 1);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!((sample, calls.get()), (42, 1));
    }

    #[test]
    fn a_stale_event_or_removed_device_cannot_release_a_new_gpu_frame() {
        assert!(!fence_reached(0, 1).unwrap());
        assert!(!fence_reached(41, 42).unwrap());
        assert!(fence_reached(42, 42).unwrap());
        assert!(fence_reached(43, 42).unwrap());
        assert_eq!(
            fence_reached(u64::MAX, 42).unwrap_err().code(),
            DXGI_ERROR_DEVICE_REMOVED
        );
    }

    #[test]
    fn timeout_without_device_loss_is_recoverable() {
        let timeout_err = classify_gpu_wait_failure(None, None, true);
        assert!(matches!(timeout_err, PlatformError::SessionUnavailable(_)));
    }

    #[test]
    fn device_removal_is_fatal_even_if_the_query_also_timed_out() {
        for timed_out in [true, false] {
            let reset = windows::core::Error::from(DXGI_ERROR_DEVICE_RESET);
            let err = classify_gpu_wait_failure(None, Some(reset), timed_out);
            assert!(matches!(err, PlatformError::DeviceLost(_)));
        }
        let reset = windows::core::Error::from(DXGI_ERROR_DEVICE_RESET);
        let err = classify_gpu_wait_failure(Some(reset), None, false);
        assert!(matches!(err, PlatformError::DeviceLost(_)));
    }

    #[tokio::test]
    async fn capture_loop_retries_a_timeout_then_stops_on_confirmed_reset() {
        use yq_core::media::send::{SenderConfig, run_sender};
        use yq_core::platform::{Capture, CapturedFrame};
        use yq_core::protocol::DisplayInfo;
        use yq_core::testutil::{FakeEncoder, connected_pair};

        struct ResetCapture(u8);
        impl Capture for ResetCapture {
            fn display(&self) -> DisplayInfo {
                DisplayInfo {
                    display_id: 0,
                    width: 640,
                    height: 480,
                }
            }

            fn next_frame(&mut self, _: Duration) -> Result<Option<CapturedFrame>, PlatformError> {
                self.0 += 1;
                let reason = match self.0 {
                    1 => None,
                    2 => Some(DXGI_ERROR_DEVICE_RESET.into()),
                    _ => panic!("capture retried on a removed device"),
                };
                Err(classify_gpu_wait_failure(None, reason, true))
            }
        }

        let (remote, _controller) = connected_pair().await;
        let encoder = FakeEncoder {
            delay: Duration::ZERO,
            frame_bytes: 64,
        };
        let sender = run_sender(remote, ResetCapture(0), encoder, SenderConfig::default()).unwrap();
        let reason = tokio::time::timeout(Duration::from_secs(5), sender.join())
            .await
            .expect("capture did not stop")
            .expect_err("reset should stop the sender");
        assert!(reason.contains("D3D11 device removed/reset"), "{reason}");
    }
}
