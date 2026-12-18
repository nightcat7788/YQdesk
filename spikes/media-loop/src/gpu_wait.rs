//! GPU synchronization: flush the immediate context and block until the
//! driver has actually finished all queued work.

use windows::Win32::Graphics::Direct3D11::{
    D3D11_QUERY_DESC, D3D11_QUERY_EVENT, ID3D11DeviceContext,
};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_WAS_STILL_DRAWING;

/// Flushes the context, then polls a `D3D11_QUERY_EVENT` until `GetData`
/// reports the GPU has completed everything issued so far.
pub fn gpu_flush_and_wait(context: &ID3D11DeviceContext) -> windows::core::Result<()> {
    let query = unsafe {
        context.Flush();
        let desc = D3D11_QUERY_DESC {
            Query: D3D11_QUERY_EVENT,
            MiscFlags: 0,
        };
        let device = context.GetDevice()?;
        let mut query = None;
        device.CreateQuery(&desc, Some(&mut query))?;
        let query = query.ok_or_else(|| {
            windows::core::Error::new(
                windows::Win32::Foundation::E_FAIL,
                "CreateQuery returned no query",
            )
        })?;
        context.End(&query);
        query
    };
    // Poll until the event query is signaled. Spin only: `thread::sleep`
    // rounds up to the Windows scheduler tick (~1-2 ms even for a 50 us
    // request), which would oversleep every wait and bias every measured
    // stage in this crate by that much. Waits here are milliseconds at
    // most, so burning the core for their duration is the right trade for
    // a measurement tool; `yield_now` every 4096 misses keeps other
    // runnable threads moving.
    let mut misses = 0u32;
    unsafe {
        loop {
            match context.GetData(&query, None, 0, 0) {
                Ok(()) => return Ok(()),
                Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => {
                    misses += 1;
                    if misses % 4096 == 0 {
                        std::thread::yield_now();
                    } else {
                        std::hint::spin_loop();
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }
}
