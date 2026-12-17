//! Screen capture through Windows.Graphics.Capture. The frame pool delivers
//! BGRA textures on the render GPU's device; `TryGetNextFrame` polling keeps
//! the whole pipeline on one thread and needs no dispatcher queue.

use std::time::{Duration, Instant};

use windows::Foundation::TimeSpan;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{E_FAIL, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use windows::core::{BOOL, Error, Interface, factory, init_mta};

use crate::capture::{Capture, CapturedFrame};
use crate::d3d11::Gpu;

/// Monitor capture: one `GraphicsCaptureItem` per monitor, a two-buffer
/// frame pool of BGRA textures, and the QPC/`Instant` calibration pair that
/// turns frame timestamps into this process's clock.
pub struct WgcCapture {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: (u32, u32),
    qpc_origin: i64,
    qpc_freq: i64,
    instant_origin: Instant,
    // Timestamp clamps, reported via `stamp_clamp_counts` so a saturating
    // zero latency is never mistaken for a measured zero.
    stamps_before_origin: u64,
    stamps_after_receipt: u64,
}

impl WgcCapture {
    pub fn new(gpu: &Gpu, monitor_index: u32) -> windows::core::Result<Self> {
        // The first WinRT call on a thread needs an initialized apartment;
        // this is a no-op if one is already up.
        init_mta()?;
        unsafe {
            let monitor = monitor_by_index(monitor_index)?;
            let interop: IGraphicsCaptureItemInterop =
                factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = interop.CreateForMonitor(monitor)?;

            let device = direct3d_device(&gpu.device)?;
            let size = item.Size()?;
            let (qpc_origin, qpc_freq, instant_origin) = qpc_calibration()?;

            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                size,
            )?;
            let session = pool.CreateCaptureSession(&item)?;
            session.StartCapture()?;

            Ok(Self {
                pool,
                session,
                size: (size.Width as u32, size.Height as u32),
                qpc_origin,
                qpc_freq,
                instant_origin,
                stamps_before_origin: 0,
                stamps_after_receipt: 0,
            })
        }
    }

    /// Stamp clamps seen so far: (stamps that predated session creation and
    /// were clamped to the origin instant, stamps that postdated the receive
    /// instant and therefore read as a saturating zero latency).
    pub fn stamp_clamp_counts(&self) -> (u64, u64) {
        (self.stamps_before_origin, self.stamps_after_receipt)
    }

    /// Converts a frame's `SystemRelativeTime` onto this process's `Instant`
    /// clock. `TimeSpan` counts in 100ns units from boot on the QPC clock;
    /// the raw QPC origin recorded at creation normalizes to the same units,
    /// so the delta is exact and `Instant`-relative. Returns the instant
    /// plus whether it was clamped: a stamp that predates session creation
    /// (only possible in the first moments) is clamped to the origin. A
    /// stamp that *postdates* receipt is not and cannot be fixed here;
    /// downstream `received_at - captured_at` saturates to zero for those,
    /// and they are counted in `stamps_after_receipt`.
    fn instant_at(&self, frame_time: TimeSpan) -> (Instant, bool) {
        let origin_100ns = (self.qpc_origin as i128) * 10_000_000 / self.qpc_freq as i128;
        let delta_100ns = frame_time.duration as i128 - origin_100ns;
        let clamped = delta_100ns < 0;
        let delta_ns = (delta_100ns * 100).max(0) as u64;
        (
            self.instant_origin + Duration::from_nanos(delta_ns),
            clamped,
        )
    }

    /// Unwraps the frame's WinRT surface into the plain `ID3D11Texture2D`
    /// the rest of the pipeline copies from. The frame itself travels inside
    /// the `CapturedFrame`: dropping it hands one of the pool's two buffers
    /// back to the pool, so the texture stays valid exactly as long as the
    /// `CapturedFrame` is held.
    fn into_captured(
        &mut self,
        frame: Direct3D11CaptureFrame,
    ) -> windows::core::Result<CapturedFrame> {
        let received_at = Instant::now();
        let (captured_at, clamped_at_origin) = self.instant_at(frame.SystemRelativeTime()?);
        if clamped_at_origin {
            self.stamps_before_origin += 1;
        }
        if captured_at > received_at {
            self.stamps_after_receipt += 1;
        }
        let surface = frame.Surface()?;
        let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
        let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        Ok(CapturedFrame {
            texture,
            width: desc.Width,
            height: desc.Height,
            captured_at,
            received_at,
            frame,
        })
    }
}

impl Capture for WgcCapture {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn next_frame(&mut self, timeout: Duration) -> windows::core::Result<Option<CapturedFrame>> {
        let deadline = Instant::now() + timeout;
        let empty = Error::empty().code();
        loop {
            match self.pool.TryGetNextFrame() {
                Ok(frame) => return Ok(Some(self.into_captured(frame)?)),
                // With nothing buffered yet TryGetNextFrame returns a null
                // frame, which windows-core maps to its sentinel error.
                Err(e) if e.code() == empty => {}
                Err(e) => return Err(e),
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

/// Reads `QueryPerformanceCounter` paired with `Instant::now()`, back to
/// back, right before the session starts. On Windows both clocks share the
/// QPC tick source, so this pair converts every frame timestamp the session
/// produces afterwards onto the process `Instant` timeline.
fn qpc_calibration() -> windows::core::Result<(i64, i64, Instant)> {
    let mut freq = 0i64;
    let mut qpc = 0i64;
    unsafe {
        QueryPerformanceFrequency(&mut freq)?;
        QueryPerformanceCounter(&mut qpc)?;
    }
    Ok((qpc, freq, Instant::now()))
}

/// The nth monitor in `EnumDisplayMonitors` order (0 = first, which on a
/// single-monitor desktop is the primary).
fn monitor_by_index(index: u32) -> windows::core::Result<HMONITOR> {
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
        .get(index as usize)
        .copied()
        .ok_or_else(|| Error::new(E_FAIL, "no such monitor"))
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
fn direct3d_device(device: &ID3D11Device) -> windows::core::Result<IDirect3DDevice> {
    let dxgi: IDXGIDevice = device.cast()?;
    let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? };
    inspectable.cast::<IDirect3DDevice>()
}
