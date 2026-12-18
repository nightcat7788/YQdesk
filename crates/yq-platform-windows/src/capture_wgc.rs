//! Screen capture through Windows.Graphics.Capture. The frame pool delivers
//! BGRA textures on the render GPU's device; `TryGetNextFrame` polling keeps
//! the whole pipeline on one thread and needs no dispatcher queue. Ported
//! from the phase 0 `media-loop` spike (`capture_wgc.rs`), adapted to the
//! product's `Capture` trait and `PlatformError`.
//!
//! Timestamps: the spike's `SystemRelativeTime` mapping is deliberately not
//! used - on this machine that stamp cannot serve as a capture timestamp -
//! so `capture_ns` is the moment the frame was received, taken with
//! [`yq_core::clock::monotonic_ns`].
//!
//! Lifetime: the live `Direct3D11CaptureFrame` travels inside the frame's
//! [`WinTexture`] as its keepalive, so the pool buffer backing the texture
//! stays checked out until the frame's `VideoTexture` is dropped; dropping
//! it hands the buffer back to the pool.

use std::time::{Duration, Instant};

use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use windows::core::{BOOL, Error, Interface, factory, init_mta};

use yq_core::clock::monotonic_ns;
use yq_core::platform::{Capture, CapturedFrame, PlatformError, VideoTexture};
use yq_core::protocol::DisplayInfo;

use crate::gpu::Gpu;
use crate::texture::WinTexture;

/// Monitor capture: one `GraphicsCaptureItem` per monitor and a two-buffer
/// frame pool of BGRA textures on the render GPU.
pub struct WgcCapture {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    display_id: u8,
    size: (u32, u32),
}

impl WgcCapture {
    pub fn new(gpu: &Gpu, display_id: u8) -> Result<Self, PlatformError> {
        // The first WinRT call on a thread needs an initialized apartment;
        // this is a no-op if one is already up.
        init_mta().map_err(|e| other("init_mta", e))?;
        unsafe {
            let monitor = monitor_by_index(display_id)?;
            let interop: IGraphicsCaptureItemInterop =
                factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                    .map_err(|e| other("GraphicsCaptureItem interop factory", e))?;
            let item: GraphicsCaptureItem = interop
                .CreateForMonitor(monitor)
                .map_err(|e| other("CreateForMonitor", e))?;

            let device = direct3d_device(&gpu.device)?;
            let size = item
                .Size()
                .map_err(|e| other("GraphicsCaptureItem::Size", e))?;

            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                size,
            )
            .map_err(|e| other("CreateFreeThreaded frame pool", e))?;
            let session = pool
                .CreateCaptureSession(&item)
                .map_err(|e| other("CreateCaptureSession", e))?;
            session
                .StartCapture()
                .map_err(|e| other("StartCapture", e))?;

            Ok(Self {
                pool,
                session,
                display_id,
                size: (size.Width.max(0) as u32, size.Height.max(0) as u32),
            })
        }
    }

    /// Unwraps the frame's WinRT surface into the plain `ID3D11Texture2D`
    /// the rest of the pipeline copies from, and wraps texture and frame
    /// together into the frame's `VideoTexture` (see the module header).
    fn captured_frame(
        &self,
        frame: Direct3D11CaptureFrame,
    ) -> Result<CapturedFrame, PlatformError> {
        // `capture_ns` is the receive moment: `SystemRelativeTime` is not
        // usable as a capture timestamp on this machine.
        let capture_ns = monotonic_ns();
        let surface = frame.Surface().map_err(|e| other("frame.Surface", e))?;
        let access: IDirect3DDxgiInterfaceAccess = surface
            .cast()
            .map_err(|e| other("cast to IDirect3DDxgiInterfaceAccess", e))?;
        let texture: ID3D11Texture2D =
            unsafe { access.GetInterface() }.map_err(|e| other("GetInterface", e))?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        let size = (desc.Width, desc.Height);
        Ok(CapturedFrame {
            texture: VideoTexture::new(WinTexture::with_keepalive(texture, frame)),
            capture_ns,
            display: display_info(self.display_id, size),
        })
    }
}

impl Capture for WgcCapture {
    fn display(&self) -> DisplayInfo {
        display_info(self.display_id, self.size)
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>, PlatformError> {
        let deadline = Instant::now() + timeout;
        let empty = Error::empty().code();
        loop {
            match self.pool.TryGetNextFrame() {
                Ok(frame) => return Ok(Some(self.captured_frame(frame)?)),
                // With nothing buffered yet TryGetNextFrame returns a null
                // frame, which windows-core maps to its sentinel error.
                Err(e) if e.code() == empty => {}
                Err(e) => return Err(other("TryGetNextFrame", e)),
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_micros(400));
        }
    }
}

impl Drop for WgcCapture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// The nth monitor in `EnumDisplayMonitors` order (0 = first, which on a
/// single-monitor desktop is the primary).
fn monitor_by_index(index: u8) -> Result<HMONITOR, PlatformError> {
    let mut monitors: Vec<HMONITOR> = Vec::new();
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor_cb),
            LPARAM(&mut monitors as *mut Vec<HMONITOR> as isize),
        )
    };
    monitors
        .get(usize::from(index))
        .copied()
        .ok_or_else(|| PlatformError::Other(format!("no monitor #{index} (E_FAIL)")))
}

unsafe extern "system" fn enum_monitor_cb(
    monitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    unsafe {
        let list = &mut *(lparam.0 as *mut Vec<HMONITOR>);
        list.push(monitor);
        BOOL(1)
    }
}

/// Wraps the raw D3D11 device into the WinRT `IDirect3DDevice` the frame
/// pool takes.
fn direct3d_device(device: &ID3D11Device) -> Result<IDirect3DDevice, PlatformError> {
    let dxgi: IDXGIDevice = device.cast().map_err(|e| other("cast to IDXGIDevice", e))?;
    let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
        .map_err(|e| other("CreateDirect3D11DeviceFromDXGIDevice", e))?;
    inspectable
        .cast::<IDirect3DDevice>()
        .map_err(|e| other("cast to IDirect3DDevice", e))
}

fn other(context: &str, e: windows::core::Error) -> PlatformError {
    PlatformError::Other(format!("{context}: {e}"))
}

/// Builds the `DisplayInfo` reported on every frame, with the capture size
/// narrowed to the wire's u16 fields.
fn display_info(display_id: u8, size: (u32, u32)) -> DisplayInfo {
    let (width, height) = size;
    DisplayInfo {
        display_id,
        width: width.min(u16::MAX as u32) as u16,
        height: height.min(u16::MAX as u32) as u16,
    }
}
