//! GPU synchronization: flush the immediate context and block until the
//! driver has actually finished all queued work. Ported from the phase 0
//! `media-loop` spike (`gpu_wait.rs`), with errors mapped onto
//! [`PlatformError`].

use std::mem::size_of;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D11::{
    D3D11_QUERY_DESC, D3D11_QUERY_EVENT, ID3D11Device, ID3D11DeviceContext, ID3D11Query,
};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;
use windows::core::BOOL;

use yq_core::platform::PlatformError;

use crate::gpu::map_gpu_error;

/// Upper bound on waiting for a D3D11 event query before diagnosing GPU TDR /
/// device removal so capture/encode/decode threads never hang permanently.
const GPU_WAIT_TIMEOUT: Duration = Duration::from_secs(2);

/// Reusable D3D11 event-query fence that avoids per-frame `CreateQuery` COM
/// allocations on capture, encode, decode, and present hot paths.
pub struct GpuSync {
    device: ID3D11Device,
    query: ID3D11Query,
}

impl GpuSync {
    pub fn new(device: &ID3D11Device) -> Result<Self, PlatformError> {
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
        let query = query
            .ok_or_else(|| PlatformError::Other("CreateQuery returned no query (E_FAIL)".into()))?;
        Ok(Self {
            device: device.clone(),
            query,
        })
    }

    pub fn flush_and_wait(&self, context: &ID3D11DeviceContext) -> Result<(), PlatformError> {
        // End the event query BEFORE Flush so one single flush submits both
        // prior GPU work and the fence marker.
        unsafe {
            context.End(&self.query);
            context.Flush();
        }
        let started = Instant::now();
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
                    &self.query,
                    Some((&mut done as *mut BOOL).cast()),
                    size_of::<BOOL>() as u32,
                    0,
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
