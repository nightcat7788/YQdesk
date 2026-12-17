//! Screen capture through DXGI desktop duplication: one
//! `IDXGIOutputDuplication` per output, driven by blocking
//! `AcquireNextFrame` calls. This is the comparison source for the WGC path
//! in `capture_wgc`.
//!
//! Ownership choice: the duplicated desktop image is only guaranteed valid
//! until `ReleaseFrame`, so every frame is `CopyResource`d into one owned
//! BGRA texture (created once in `new`, monitor size) and a full
//! `gpu_flush_and_wait` completes the copy before `ReleaseFrame` hands the
//! frame back to DXGI. The returned `CapturedFrame.texture` is that owned
//! copy, so no pooled buffer travels with the frame
//! (`CapturedFrame.frame` is `None`). Two consequences, both fine for this
//! measurement spike: the per-frame safety copy plus GPU wait is included
//! in every `capture_latency_ms` sample, and holding one `CapturedFrame`
//! across the *next* `next_frame` call would see its content overwritten
//! by that call's copy (the measurement loop never does this).
//!
//! Timestamps: `DXGI_OUTDUPL_FRAME_INFO::LastPresentTime` counts in QPC
//! 100ns units, the same clock as WGC's `SystemRelativeTime`; the shared
//! `instant_from_qpc_100ns` mapping converts it. When `LastPresentTime` is
//! 0 the update carried no new desktop image (pointer-only or metadata-only
//! change): the frame is released and `next_frame` returns `None`, so every
//! returned frame is compositor-stamped and `from_last_present` is always
//! true. Skips are counted in `pointer_only_skips` and the JSON notes.
//!
//! `DXGI_ERROR_ACCESS_LOST` (display mode change, secure desktop, DWM
//! restart) surfaces as a clear error; this spike does not re-create the
//! duplication automatically.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_RESOURCE_MISC_FLAG, D3D11_TEXTURE2D_DESC, ID3D11DeviceContext,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    IDXGIAdapter, IDXGIDevice, IDXGIOutput, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};

use windows::core::{Error, Interface};

use crate::capture::{Capture, CapturedFrame, QpcOrigin, instant_from_qpc_100ns, qpc_origin_pair};
use crate::d3d11::{self, Gpu};
use crate::gpu_wait::gpu_flush_and_wait;

/// Desktop duplication of one output: the duplication interface, the device
/// context that performs the per-frame safety copy, the owned copy target,
/// and the QPC/`Instant` calibration pair that turns `LastPresentTime`
/// stamps into this process's clock.
pub struct DxgiCapture {
    dup: IDXGIOutputDuplication,
    context: ID3D11DeviceContext,
    /// The owned copy target every frame is blitted into before
    /// `ReleaseFrame` (see the module header for why).
    owned: ID3D11Texture2D,
    size: (u32, u32),
    origin: QpcOrigin,
    // Timestamp clamps and pointer-only skips, reported through the
    // `Capture` trait so a saturating zero latency is never mistaken for a
    // measured zero.
    stamps_before_origin: u64,
    stamps_after_receipt: u64,
    pointer_only_skips: u64,
}

impl DxgiCapture {
    /// Duplicates the `monitor_index`th desktop-attached output of the
    /// adapter that backs `gpu`'s device (`DuplicateOutput` requires that
    /// device/output pairing). On a single-monitor desktop that is monitor
    /// 0, matching WGC's `EnumDisplayMonitors` order.
    pub fn new(gpu: &Gpu, monitor_index: u32) -> windows::core::Result<Self> {
        unsafe {
            let dxgi_device: IDXGIDevice = gpu.device.cast()?;
            let adapter = dxgi_device.GetAdapter()?;
            let output = attached_output(&adapter, monitor_index)?;
            let output1: IDXGIOutput1 = output.cast()?;
            let dup = output1.DuplicateOutput(&gpu.device)?;

            let dup_desc = dup.GetDesc();
            if dup_desc.ModeDesc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
                return Err(Error::new(
                    E_FAIL,
                    format!(
                        "desktop duplication delivers format {:?}, not BGRA; \
                         the owned copy assumes BGRA",
                        dup_desc.ModeDesc.Format
                    ),
                ));
            }
            let (w, h) = (dup_desc.ModeDesc.Width, dup_desc.ModeDesc.Height);
            let owned = d3d11::create_bgra_texture(
                &gpu.device,
                w,
                h,
                D3D11_BIND_FLAG(0),
                D3D11_RESOURCE_MISC_FLAG(0),
            )?;
            let origin = qpc_origin_pair()?;
            Ok(Self {
                dup,
                context: gpu.context.clone(),
                owned,
                size: (w, h),
                origin,
                stamps_before_origin: 0,
                stamps_after_receipt: 0,
                pointer_only_skips: 0,
            })
        }
    }

    /// Blits the acquired desktop image into the owned texture and stamps
    /// it. Called with the frame still acquired; the caller releases the
    /// frame on error so the next `AcquireNextFrame` cannot fail with
    /// `DXGI_ERROR_INVALID_CALL`. Returns the frame plus whether its stamp
    /// predated session creation (clamped to the origin).
    fn build_frame(
        &self,
        resource: Option<&IDXGIResource>,
        last_present_100ns: i64,
    ) -> windows::core::Result<(CapturedFrame, bool)> {
        let tex: ID3D11Texture2D = resource
            .ok_or_else(|| Error::new(E_FAIL, "AcquireNextFrame returned no resource"))?
            .cast()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut desc) };
        let mut owned_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { self.owned.GetDesc(&mut owned_desc) };
        // CopyResource needs identical extents and format; a mismatch means
        // the desktop rotated or changed mode mid-run.
        if (desc.Width, desc.Height, desc.Format)
            != (owned_desc.Width, owned_desc.Height, owned_desc.Format)
        {
            return Err(Error::new(
                E_FAIL,
                format!(
                    "desktop image {}x{} does not fit the owned copy {}x{}; \
                     display mode or rotation changed mid-run",
                    desc.Width, desc.Height, owned_desc.Width, owned_desc.Height
                ),
            ));
        }
        unsafe {
            self.context.CopyResource(&self.owned, &tex);
            gpu_flush_and_wait(&self.context)?;
        }

        let received_at = Instant::now();
        let (captured_at, clamped_at_origin) =
            instant_from_qpc_100ns(self.origin, last_present_100ns as i128);
        let frame = CapturedFrame {
            texture: self.owned.clone(),
            width: owned_desc.Width,
            height: owned_desc.Height,
            captured_at,
            received_at,
            // Every frame returned by this source carries the compositor's
            // `LastPresentTime`; stampless updates are dropped earlier.
            from_last_present: true,
            frame: None,
        };
        Ok((frame, clamped_at_origin))
    }
}

impl Capture for DxgiCapture {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn next_frame(&mut self, timeout: Duration) -> windows::core::Result<Option<CapturedFrame>> {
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
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                    return Err(Error::new(
                        e.code(),
                        "desktop duplication access lost (display mode change, \
                         secure desktop, or DWM restart); create a new \
                         DxgiCapture",
                    ));
                }
                Err(e) => return Err(e),
            }
            // Pointer-only / metadata-only update: no new desktop image.
            // Release it and report no frame, keeping every returned frame
            // compositor-stamped (see the module header).
            if info.LastPresentTime == 0 {
                self.pointer_only_skips += 1;
                self.dup.ReleaseFrame()?;
                return Ok(None);
            }
        }

        let built = self.build_frame(resource.as_ref(), info.LastPresentTime);
        let (frame, clamped_at_origin) = match built {
            Ok(pair) => {
                // The safety copy is complete and owned by us, so the
                // duplicated image can go: hand the frame back to DXGI as
                // soon as the texture has been handed out safely.
                unsafe { self.dup.ReleaseFrame()? };
                pair
            }
            Err(e) => {
                // Never leave a frame acquired: the next call would fail
                // with DXGI_ERROR_INVALID_CALL instead of a fresh timeout.
                unsafe {
                    let _ = self.dup.ReleaseFrame();
                }
                return Err(e);
            }
        };
        if clamped_at_origin {
            self.stamps_before_origin += 1;
        }
        if frame.captured_at > frame.received_at {
            self.stamps_after_receipt += 1;
        }
        Ok(Some(frame))
    }

    fn stamp_clamp_counts(&self) -> (u64, u64) {
        (self.stamps_before_origin, self.stamps_after_receipt)
    }

    fn pointer_only_skips(&self) -> u64 {
        self.pointer_only_skips
    }
}

/// The `monitor_index`th desktop-attached output (0-based) of `adapter`.
/// Outputs not attached to the desktop are skipped, matching the WGC side's
/// "attached monitors only" view.
fn attached_output(
    adapter: &IDXGIAdapter,
    monitor_index: u32,
) -> windows::core::Result<IDXGIOutput> {
    let mut attached = 0u32;
    let mut index = 0u32;
    loop {
        let output = match unsafe { adapter.EnumOutputs(index) } {
            Ok(output) => output,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => {
                return Err(Error::new(
                    E_FAIL,
                    format!(
                        "no desktop-attached output #{monitor_index} on the \
                         render adapter"
                    ),
                ));
            }
            Err(e) => return Err(e),
        };
        index += 1;
        let desc = unsafe { output.GetDesc()? };
        if !desc.AttachedToDesktop.as_bool() {
            continue;
        }
        if attached == monitor_index {
            return Ok(output);
        }
        attached += 1;
    }
}
