//! Screen capture through DXGI desktop duplication: one
//! `IDXGIOutputDuplication` per output, driven by blocking
//! `AcquireNextFrame` calls. Ported from the phase 0 `media-loop` spike
//! (`capture_dxgi.rs`), adapted to the product's `Capture` trait and
//! `PlatformError`.
//!
//! Ownership: the duplicated desktop image is only guaranteed valid until
//! `ReleaseFrame`, so every frame is `CopyResource`d into a texture from a
//! small pool ([`texture_pool::TexturePool`], up to four copies of the
//! duplication's size) and a full `gpu_flush_and_wait` completes the copy
//! before `ReleaseFrame` hands the frame back to DXGI. The pool texture
//! travels with the frame as the `WinTexture`'s keepalive guard, so a frame
//! stays valid exactly as long as the pipeline holds it - even while the
//! capture thread is already copying the next frame into another pool
//! texture. When all pool textures are still in flight the frame is
//! skipped (`Ok(None)`, latest-wins) and counted in
//! [`DxgiCapture::pool_exhausted_skips`].
//!
//! Timestamps: `DXGI_OUTDUPL_FRAME_INFO::LastPresentTime` counts in QPC
//! 100ns units. The session's QPC/`Instant` calibration pair maps it onto an
//! `Instant`, and [`yq_core::clock::monotonic_ns_at`] puts that `Instant` on
//! the `monotonic_ns()` timeline every other pipeline timestamp uses. When
//! `LastPresentTime` is 0 the update carried no new desktop image
//! (pointer-only or metadata-only change): the frame is released and
//! `next_frame` returns `None`, so every returned frame is compositor-
//! stamped. Skips are counted in [`DxgiCapture::pointer_only_skips`].
//!
//! Errors: `DXGI_ERROR_WAIT_TIMEOUT` is `Ok(None)`. Access denied and
//! `DXGI_ERROR_ACCESS_LOST` (lock screen, secure desktop, display mode
//! change, DWM restart) surface as `PlatformError::SessionUnavailable`, so
//! the sender pipeline can log and keep polling; this code does not
//! re-create the duplication itself.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_TEXTURE2D_DESC, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    IDXGIAdapter, IDXGIDevice, IDXGIOutput, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::core::Interface;

use yq_core::clock::monotonic_ns_at;
use yq_core::platform::{Capture, CapturedFrame, PlatformError};
use yq_core::protocol::DisplayInfo;

use crate::gpu::Gpu;
use crate::gpu_wait::gpu_flush_and_wait;
use crate::texture::WinTexture;
use crate::texture_pool::{PooledTexture, TexturePool};

/// Calibration pair recorded once per capture session: the session's
/// position on this process's `Instant` timeline, and the same moment as a
/// QPC timestamp normalized to 100ns units (what `LastPresentTime` counts
/// in).
type QpcOrigin = (Instant, i128);

/// Reads `QueryPerformanceCounter` paired with `Instant::now()`, back to
/// back, right before a capture session starts. On Windows both clocks
/// share the QPC tick source, so this pair converts every stamp the session
/// produces afterwards onto the process `Instant` timeline.
fn qpc_origin_pair() -> Result<QpcOrigin, PlatformError> {
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    let mut freq = 0i64;
    let mut qpc = 0i64;
    unsafe {
        QueryPerformanceFrequency(&mut freq).map_err(|e| other("QueryPerformanceFrequency", e))?;
        QueryPerformanceCounter(&mut qpc).map_err(|e| other("QueryPerformanceCounter", e))?;
    }
    let origin_100ns = (qpc as i128) * 10_000_000 / freq as i128;
    Ok((Instant::now(), origin_100ns))
}

/// Converts one capture stamp in QPC 100ns units onto the process `Instant`
/// clock using the session's calibration pair. A stamp that predates
/// session creation (only possible in the first moments) is clamped to the
/// origin.
fn instant_from_qpc_100ns(origin: QpcOrigin, stamp_100ns: i128) -> Instant {
    let delta_100ns = stamp_100ns - origin.1;
    let delta_ns = (delta_100ns.max(0) * 100) as u64;
    origin.0 + Duration::from_nanos(delta_ns)
}

/// Desktop duplication of one output: the duplication interface, the device
/// context that performs the per-frame copy, the pool of copy targets, and
/// the QPC/`Instant` calibration pair that turns `LastPresentTime` stamps
/// into `capture_ns` on the `monotonic_ns()` timeline.
pub struct DxgiCapture {
    dup: IDXGIOutputDuplication,
    context: ID3D11DeviceContext,
    /// Copy targets the frames are blitted into before `ReleaseFrame` (see
    /// the module header for why there is more than one).
    pool: TexturePool,
    display_id: u8,
    size: (u32, u32),
    origin: QpcOrigin,
    /// AcquireNextFrame calls that returned no new desktop image
    /// (`LastPresentTime == 0`, cursor or metadata-only change).
    pointer_only_skips: u64,
}

impl DxgiCapture {
    /// Duplicates the `display_id`th desktop-attached output of the adapter
    /// that backs `gpu`'s device (`DuplicateOutput` requires that
    /// device/output pairing). On a single-monitor desktop that is display
    /// 0, matching the WGC side's `EnumDisplayMonitors` order.
    pub fn new(gpu: &Gpu, display_id: u8) -> Result<Self, PlatformError> {
        unsafe {
            let dxgi_device: IDXGIDevice = gpu
                .device
                .cast()
                .map_err(|e| other("cast to IDXGIDevice", e))?;
            let adapter = dxgi_device
                .GetAdapter()
                .map_err(|e| other("GetAdapter", e))?;
            let output = attached_output(&adapter, display_id)?;
            let output1: IDXGIOutput1 = output
                .cast()
                .map_err(|e| other("cast to IDXGIOutput1", e))?;
            let dup = output1.DuplicateOutput(&gpu.device).map_err(|e| {
                if is_session_unavailable(&e) {
                    session_unavailable(
                        "DuplicateOutput: the display is not available (locked or \
                                                 secure desktop)",
                        e,
                    )
                } else {
                    other("DuplicateOutput", e)
                }
            })?;

            let dup_desc = dup.GetDesc();
            if dup_desc.ModeDesc.Format
                != windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM
            {
                return Err(PlatformError::Other(format!(
                    "desktop duplication delivers format {:?}, not BGRA; the owned copy assumes BGRA",
                    dup_desc.ModeDesc.Format
                )));
            }
            let (width, height) = (dup_desc.ModeDesc.Width, dup_desc.ModeDesc.Height);
            let pool = TexturePool::new(gpu.device.clone(), (width, height));
            let origin = qpc_origin_pair()?;
            Ok(Self {
                dup,
                context: gpu.context.clone(),
                pool,
                display_id,
                size: (width, height),
                origin,
                pointer_only_skips: 0,
            })
        }
    }

    /// Frames whose `AcquireNextFrame` returned `LastPresentTime == 0`
    /// (cursor or metadata-only change); they are released and dropped, so
    /// every returned frame carries the compositor's stamp.
    pub fn pointer_only_skips(&self) -> u64 {
        self.pointer_only_skips
    }

    /// Frames skipped because every pool texture was still in flight (a
    /// slow consumer holds them); latest-wins, so the pipeline simply moves
    /// on to the next frame.
    pub fn pool_exhausted_skips(&self) -> u64 {
        self.pool.exhausted_skips()
    }

    /// `LastPresentTime` as nanoseconds on the [`monotonic_ns()`] timeline,
    /// through the QPC -> `Instant` -> `monotonic_ns` mapping.
    fn capture_ns_from_stamp(&self, last_present_100ns: i64) -> u64 {
        let captured = instant_from_qpc_100ns(self.origin, last_present_100ns as i128);
        monotonic_ns_at(captured)
    }
}

impl Capture for DxgiCapture {
    fn display(&self) -> DisplayInfo {
        display_info(self.display_id, self.size)
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>, PlatformError> {
        // AcquireNextFrame blocks inside DXGI for up to the whole timeout,
        // so one call per poll is exact - no extra sleep loop needed.
        let timeout_ms = timeout.as_millis().min(u32::MAX as u128) as u32;
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        unsafe {
            match self
                .dup
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
            {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
                Err(e) if is_session_unavailable(&e) => {
                    return Err(session_unavailable(
                        "desktop duplication access lost (lock screen, secure desktop, \
                         display mode change, or DWM restart)",
                        e,
                    ));
                }
                Err(e) => return Err(other("AcquireNextFrame", e)),
            }
            // Pointer-only / metadata-only update: no new desktop image.
            // Release it and report no frame, keeping every returned frame
            // compositor-stamped (see the module header).
            if info.LastPresentTime == 0 {
                self.pointer_only_skips += 1;
                self.dup
                    .ReleaseFrame()
                    .map_err(|e| other("ReleaseFrame", e))?;
                return Ok(None);
            }
        }

        // Take the copy target BEFORE copying: if every pool texture is
        // still in flight, skipping the frame (latest-wins) is the only
        // alternative to overwriting a texture a consumer still reads.
        let pooled = match self.pool.take() {
            Ok(Some(pooled)) => pooled,
            Ok(None) => {
                unsafe {
                    self.dup
                        .ReleaseFrame()
                        .map_err(|e| other("ReleaseFrame", e))?;
                }
                return Ok(None);
            }
            // Never leave a frame acquired: the next call would fail with
            // DXGI_ERROR_INVALID_CALL instead of a fresh timeout.
            Err(e) => {
                unsafe {
                    let _ = self.dup.ReleaseFrame();
                }
                return Err(e);
            }
        };

        let built = self.build_frame(pooled, resource.as_ref(), info.LastPresentTime);
        match built {
            Ok(frame) => {
                // The copy is complete and owned by the pool texture, so
                // the duplicated image can go: hand the frame back to DXGI
                // as soon as the texture has been handed out safely.
                unsafe {
                    self.dup
                        .ReleaseFrame()
                        .map_err(|e| other("ReleaseFrame", e))?
                };
                Ok(Some(frame))
            }
            Err(e) => {
                unsafe {
                    let _ = self.dup.ReleaseFrame();
                }
                Err(e)
            }
        }
    }
}

impl DxgiCapture {
    /// Blits the acquired desktop image into a pool texture and stamps it.
    /// Called with the frame still acquired; the caller releases the frame
    /// on error so the next `AcquireNextFrame` cannot fail with
    /// `DXGI_ERROR_INVALID_CALL`. The returned frame carries the pool
    /// texture with the [`PooledTexture`] guard as its keepalive, so the
    /// texture is back in rotation exactly when the last handle to the
    /// frame drops.
    fn build_frame(
        &self,
        pooled: PooledTexture,
        resource: Option<&IDXGIResource>,
        last_present_100ns: i64,
    ) -> Result<CapturedFrame, PlatformError> {
        let tex: ID3D11Texture2D = resource
            .ok_or_else(|| null("AcquireNextFrame returned no resource"))?
            .cast()
            .map_err(|e| other("cast to ID3D11Texture2D", e))?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut desc) };
        let mut dst_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { pooled.texture().GetDesc(&mut dst_desc) };
        // CopyResource needs identical extents and format; a mismatch means
        // the desktop rotated or changed mode mid-run.
        if (desc.Width, desc.Height, desc.Format)
            != (dst_desc.Width, dst_desc.Height, dst_desc.Format)
        {
            return Err(PlatformError::Other(format!(
                "desktop image {}x{} does not fit the pooled copy {}x{}; display mode or \
                 rotation changed mid-run",
                desc.Width, desc.Height, dst_desc.Width, dst_desc.Height
            )));
        }
        unsafe {
            self.context.CopyResource(pooled.texture(), &tex);
            gpu_flush_and_wait(&self.context)?;
        }

        let capture_ns = self.capture_ns_from_stamp(last_present_100ns);
        Ok(CapturedFrame {
            texture: WinTexture::with_keepalive(pooled.texture().clone(), pooled)
                .as_video_texture(),
            capture_ns,
            display: display_info(self.display_id, (dst_desc.Width, dst_desc.Height)),
        })
    }
}

/// True for the error codes that mean the display is not available right
/// now: access denied and `DXGI_ERROR_ACCESS_LOST`.
fn is_session_unavailable(e: &windows::core::Error) -> bool {
    e.code() == DXGI_ERROR_ACCESS_LOST || e.code() == E_ACCESSDENIED
}

fn session_unavailable(context: &str, e: windows::core::Error) -> PlatformError {
    PlatformError::SessionUnavailable(format!("{context}: {e}"))
}

fn null(what: &'static str) -> PlatformError {
    PlatformError::Other(format!("{what} (E_FAIL)"))
}

fn other(context: &str, e: windows::core::Error) -> PlatformError {
    PlatformError::Other(format!("{context}: {e}"))
}

/// The `display_id`th desktop-attached output (0-based) of `adapter`.
/// Outputs not attached to the desktop are skipped, matching the WGC side's
/// "attached monitors only" view.
fn attached_output(adapter: &IDXGIAdapter, display_id: u8) -> Result<IDXGIOutput, PlatformError> {
    let mut attached = 0u32;
    let mut index = 0u32;
    loop {
        let output = match unsafe { adapter.EnumOutputs(index) } {
            Ok(output) => output,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => {
                return Err(PlatformError::Other(format!(
                    "no desktop-attached output #{display_id} on the render adapter (E_FAIL)"
                )));
            }
            Err(e) => return Err(other("EnumOutputs", e)),
        };
        index += 1;
        let desc = unsafe { output.GetDesc() }.map_err(|e| other("GetDesc", e))?;
        if !desc.AttachedToDesktop.as_bool() {
            continue;
        }
        if attached == u32::from(display_id) {
            return Ok(output);
        }
        attached += 1;
    }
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
