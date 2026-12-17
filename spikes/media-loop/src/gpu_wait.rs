//! GPU synchronization: flush the immediate context and block until the
//! driver has actually finished all queued work.

use std::time::Duration;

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
    // Poll until the event query is signaled. Tight spin first (the common
    // case finishes in microseconds), then back off to a tiny sleep so an
    // idle wait does not burn a whole core.
    let mut spins = 0u32;
    unsafe {
        loop {
            match context.GetData(&query, None, 0, 0) {
                Ok(()) => return Ok(()),
                Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => {
                    spins += 1;
                    if spins > 100_000 {
                        std::thread::sleep(Duration::from_micros(50));
                    } else {
                        std::hint::spin_loop();
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }
}
