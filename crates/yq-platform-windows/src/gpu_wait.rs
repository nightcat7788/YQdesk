//! GPU synchronization: flush the immediate context and block until the
//! driver has actually finished all queued work. Ported from the phase 0
//! `media-loop` spike (`gpu_wait.rs`), with errors mapped onto
//! [`PlatformError`].

use std::mem::size_of;

use windows::Win32::Graphics::Direct3D11::{
    D3D11_QUERY_DESC, D3D11_QUERY_EVENT, ID3D11Device, ID3D11DeviceContext, ID3D11Query,
};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;
use windows::core::BOOL;

use yq_core::platform::PlatformError;

/// Reusable D3D11 event-query fence that avoids per-frame `CreateQuery` COM
/// allocations on capture, encode, decode, and present hot paths.
pub struct GpuSync {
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
                .map_err(|e| other("CreateQuery", e))?;
        }
        let query = query
            .ok_or_else(|| PlatformError::Other("CreateQuery returned no query (E_FAIL)".into()))?;
        Ok(Self { query })
    }

    pub fn flush_and_wait(&self, context: &ID3D11DeviceContext) -> Result<(), PlatformError> {
        // End the event query BEFORE Flush so one single flush submits both
        // prior GPU work and the fence marker.
        unsafe {
            context.End(&self.query);
            context.Flush();
        }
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
                    Ok(()) => {
                        misses = misses.wrapping_add(1);
                        if misses.is_multiple_of(4096) {
                            std::thread::yield_now();
                        } else {
                            std::hint::spin_loop();
                        }
                    }
                    Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => {
                        misses = misses.wrapping_add(1);
                        if misses.is_multiple_of(4096) {
                            std::thread::yield_now();
                        } else {
                            std::hint::spin_loop();
                        }
                    }
                    Err(e) => return Err(other("GetData", e)),
                }
            }
        }
    }
}

/// One-shot GPU synchronization for setup/test callers; hot loops should hold
/// a [`GpuSync`] instead.
pub fn gpu_flush_and_wait(context: &ID3D11DeviceContext) -> Result<(), PlatformError> {
    let device = unsafe { context.GetDevice() }.map_err(|e| other("GetDevice", e))?;
    GpuSync::new(&device)?.flush_and_wait(context)
}

fn other(context: &str, e: windows::core::Error) -> PlatformError {
    PlatformError::Other(format!("{context}: {e}"))
}
