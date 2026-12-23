//! GPU synchronization: flush the immediate context and block until the
//! driver has actually finished all queued work. Ported from the phase 0
//! `media-loop` spike (`gpu_wait.rs`), with errors mapped onto
//! [`PlatformError`].

use windows::Win32::Graphics::Direct3D11::{
    D3D11_QUERY_DESC, D3D11_QUERY_EVENT, ID3D11DeviceContext,
};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;

use yq_core::platform::PlatformError;

/// Flushes the context, then polls a `D3D11_QUERY_EVENT` until `GetData`
/// reports the GPU has completed everything issued so far.
pub fn gpu_flush_and_wait(context: &ID3D11DeviceContext) -> Result<(), PlatformError> {
    let query = unsafe {
        context.Flush();
        let desc = D3D11_QUERY_DESC {
            Query: D3D11_QUERY_EVENT,
            MiscFlags: 0,
        };
        let device = context.GetDevice().map_err(|e| other("GetDevice", e))?;
        let mut query = None;
        device
            .CreateQuery(&desc, Some(&mut query))
            .map_err(|e| other("CreateQuery", e))?;
        let query = query
            .ok_or_else(|| PlatformError::Other("CreateQuery returned no query (E_FAIL)".into()))?;
        context.End(&query);
        query
    };
    // Poll until the event query is signaled. Spin only: `thread::sleep`
    // rounds up to the Windows scheduler tick (~1-2 ms even for a 50 us
    // request), which would oversleep every wait. Waits here are
    // milliseconds at most, so burning the core for their duration is the
    // right trade; `yield_now` every 4096 misses keeps other runnable
    // threads moving.
    let mut misses = 0u32;
    unsafe {
        loop {
            match context.GetData(&query, None, 0, 0) {
                Ok(()) => return Ok(()),
                Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => {
                    misses += 1;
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

fn other(context: &str, e: windows::core::Error) -> PlatformError {
    PlatformError::Other(format!("{context}: {e}"))
}
