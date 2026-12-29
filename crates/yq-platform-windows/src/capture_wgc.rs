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
//!
//! Errors and recovery: when `next_frame` fails, or the capture item
//! reports `Closed` (display unplug, mode change, session torn down by the
//! system), the dead capture item / frame pool are dropped and re-created
//! with the same setup `new` runs, after the same 500 ms backoff the DXGI
//! path uses ([`CAPTURE_RETRY_BACKOFF`]); `PlatformError::SessionUnavailable`
//! is reported in between so the sender pipeline logs it and keeps polling.
//! `new` itself still fails immediately when the monitor is not available.
//! Manual verification: start a stream, lock the desktop (Win+L), wait a
//! few seconds, unlock - the sender log shows the `SessionUnavailable`
//! errors during the lock and an info line about the re-created session,
//! and frames keep flowing afterwards. The automated re-creation test needs
//! a real lock/unlock on an unlocked desktop (that run is owed by the
//! controller); the backoff logic is unit-tested in
//! `capture_dxgi` ([`wait_for_retry`], shared by both capture paths).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Graphics::Direct3D11::{D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use windows::core::{Error, Interface, factory, init_mta};

use tracing::info;

use yq_core::clock::monotonic_ns;
use yq_core::platform::{Capture, CapturedFrame, PlatformError, VideoTexture};
use yq_core::protocol::DisplayInfo;

use crate::capture_dxgi::{CAPTURE_RETRY_BACKOFF, wait_for_retry};
use crate::gpu::{Gpu, map_gpu_error};
use crate::texture::WinTexture;

/// One live capture session: the item, its frame pool and the capture
/// session. Everything here dies with the item's `Closed` event or a
/// `next_frame` failure, and is re-created after the backoff.
struct WgcSession {
    /// Held so the item (and with it the `Closed` event registration and
    /// the capture session) stays alive for the pool's lifetime; only the
    /// `closed` flag is read.
    #[allow(dead_code)]
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    /// Keep the session interface alive for the pool's lifetime (closing it
    /// is the teardown path's job).
    session: GraphicsCaptureSession,
    /// Set by the item's `Closed` event handler; polled every `next_frame`.
    closed: Arc<AtomicBool>,
    /// The capture size at creation; also what `display()` reports while
    /// this session is live.
    size: (u32, u32),
}

/// Monitor capture: one `GraphicsCaptureItem` per monitor and a two-buffer
/// frame pool of BGRA textures on the render GPU. When the session dies
/// (display unplug, mode change, lock screen teardown), the item and frame
/// pool are re-created after [`CAPTURE_RETRY_BACKOFF`] - see the module
/// header.
pub struct WgcCapture {
    /// The render GPU the frame pool hands out textures on; kept so a dead
    /// session can be re-created with the same setup `new` ran.
    gpu: Gpu,
    display_id: u8,
    /// The live capture session; `None` from its death until the backoff
    /// elapsed and a re-create attempt ran.
    session: Option<WgcSession>,
    /// When the next re-create attempt may run; `None` while a session is
    /// live and before the first failure.
    retry_at: Option<Instant>,
    /// The display size of the newest live (or last live) session - what
    /// `display()` reports, current while a session exists, last known
    /// otherwise.
    size: (u32, u32),
}

impl WgcCapture {
    pub fn new(gpu: &Gpu, display_id: u8) -> Result<Self, PlatformError> {
        let session = open_session(gpu, display_id)?;
        Ok(Self {
            gpu: gpu.clone(),
            display_id,
            size: session.size,
            session: Some(session),
            retry_at: None,
        })
    }
}

/// Creates one capture item / frame pool / session for `display_id` - the
/// setup `WgcCapture::new` runs, and the only thing a re-creation needs to
/// run again. Fails immediately when the monitor is not available.
fn open_session(gpu: &Gpu, display_id: u8) -> Result<WgcSession, PlatformError> {
    // The first WinRT call on a thread needs an initialized apartment;
    // this is a no-op if one is already up.
    init_mta().map_err(|e| map_gpu_error("init_mta", e))?;
    unsafe {
        let monitor = display_monitor(gpu, display_id)?;
        let interop: IGraphicsCaptureItemInterop =
            factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                .map_err(|e| map_gpu_error("GraphicsCaptureItem interop factory", e))?;
        let item: GraphicsCaptureItem = interop
            .CreateForMonitor(monitor)
            .map_err(|e| map_gpu_error("CreateForMonitor", e))?;

        let device = direct3d_device(&gpu.device)?;
        let size = item
            .Size()
            .map_err(|e| map_gpu_error("GraphicsCaptureItem::Size", e))?;

        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )
        .map_err(|e| map_gpu_error("CreateFreeThreaded frame pool", e))?;
        let session = pool
            .CreateCaptureSession(&item)
            .map_err(|e| map_gpu_error("CreateCaptureSession", e))?;
        // Hide the OS cursor embedded in WGC frames so the controller renders
        // a single 0ms local hardware cursor without double-cursor ghosting.
        // Older Windows builds lacking IGraphicsCaptureSession2 return an
        // unsupported HRESULT, which we ignore gracefully.
        let _ = session.SetIsCursorCaptureEnabled(false);
        session
            .StartCapture()
            .map_err(|e| map_gpu_error("StartCapture", e))?;

        // The Closed event is the only "the session died" signal WGC
        // offers: a flag it sets is polled on every `next_frame`.
        let closed = Arc::new(AtomicBool::new(false));
        let closed_for_handler = Arc::clone(&closed);
        item.Closed(&TypedEventHandler::new(move |_item, _args| {
            closed_for_handler.store(true, Ordering::SeqCst);
            Ok(())
        }))
        .map_err(|e| map_gpu_error("GraphicsCaptureItem::Closed handler", e))?;

        Ok(WgcSession {
            item,
            pool,
            session,
            closed,
            size: (size.Width.max(0) as u32, size.Height.max(0) as u32),
        })
    }
}

/// What one poll cycle decided about the session's fate.
enum PollOutcome {
    /// A frame, `None` (timeout), or a per-frame error that leaves the
    /// session alive.
    Frame(Result<Option<CapturedFrame>, PlatformError>),
    /// The session is dead (item closed, `TryGetNextFrame` or frame
    /// wrapping failed): tear it down, back off, surface the message as
    /// `SessionUnavailable`.
    Dead(String),
}

impl WgcSession {
    /// Polls until a frame arrives or `deadline` passes. `display_id`
    /// stamps the returned frame.
    fn poll(&mut self, display_id: u8, deadline: Instant) -> PollOutcome {
        let empty = Error::empty().code();
        loop {
            if self.closed.load(Ordering::SeqCst) {
                return PollOutcome::Dead(
                    "the WGC capture item was closed (display unplug, mode change, \
                     or the system tore the session down)"
                        .into(),
                );
            }
            match self.pool.TryGetNextFrame() {
                Ok(frame) => {
                    return match captured_frame(display_id, frame) {
                        Ok(f) => PollOutcome::Frame(Ok(Some(f))),
                        Err(e @ PlatformError::DeviceLost(_)) => PollOutcome::Frame(Err(e)),
                        Err(e) => {
                            PollOutcome::Dead(format!("wrapping the captured frame failed: {e}"))
                        }
                    };
                }
                // With nothing buffered yet TryGetNextFrame returns a null
                // frame, which windows-core maps to its sentinel error.
                Err(e) if e.code() == empty => {}
                Err(e) => {
                    return match map_gpu_error("TryGetNextFrame", e) {
                        e @ PlatformError::DeviceLost(_) => PollOutcome::Frame(Err(e)),
                        e => PollOutcome::Dead(e.to_string()),
                    };
                }
            }
            if Instant::now() >= deadline {
                return PollOutcome::Frame(Ok(None));
            }
            std::thread::sleep(Duration::from_micros(400));
        }
    }

    /// Closes the frame pool and capture session (the item closes with
    /// them).
    fn close(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

impl Capture for WgcCapture {
    /// Current display size while a session exists, last known size
    /// otherwise (see the `size` field).
    fn display(&self) -> DisplayInfo {
        display_info(self.display_id, self.size)
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>, PlatformError> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
        // Dead session (previous failure / closed item): wait out the
        // backoff, then re-run the `new` setup - see the module header.
        if self.session.is_none() {
            if !wait_for_retry(self.retry_at, deadline) {
                return Ok(None);
            }
            match open_session(&self.gpu, self.display_id) {
                Ok(session) => {
                    self.size = session.size;
                    info!(
                        display_id = self.display_id,
                        size = ?session.size,
                        "WGC capture session (re-)created"
                    );
                    self.session = Some(session);
                    self.retry_at = None;
                }
                Err(e @ PlatformError::DeviceLost(_)) => return Err(e),
                Err(e) => {
                    self.retry_at = Some(Instant::now() + CAPTURE_RETRY_BACKOFF);
                    return Err(PlatformError::SessionUnavailable(format!(
                        "re-creating the WGC capture session failed: {e}"
                    )));
                }
            }
        }
        let Some(session) = self.session.as_mut() else {
            return Ok(None);
        };
        match session.poll(self.display_id, deadline) {
            PollOutcome::Frame(result) => result,
            PollOutcome::Dead(why) => {
                info!(
                    display_id = self.display_id,
                    reason = %why,
                    "WGC capture session lost; re-creating after the backoff"
                );
                session.close();
                self.session = None;
                self.retry_at = Some(Instant::now() + CAPTURE_RETRY_BACKOFF);
                Err(PlatformError::SessionUnavailable(why))
            }
        }
    }
}

impl Drop for WgcCapture {
    fn drop(&mut self) {
        if let Some(session) = self.session.as_mut() {
            session.close();
        }
    }
}

/// Unwraps the frame's WinRT surface into the plain `ID3D11Texture2D`
/// the rest of the pipeline copies from, and wraps texture and frame
/// together into the frame's `VideoTexture` (see the module header).
fn captured_frame(
    display_id: u8,
    frame: Direct3D11CaptureFrame,
) -> Result<CapturedFrame, PlatformError> {
    // `capture_ns` is the receive moment: `SystemRelativeTime` is not
    // usable as a capture timestamp on this machine.
    let capture_ns = monotonic_ns();
    let surface = frame
        .Surface()
        .map_err(|e| map_gpu_error("frame.Surface", e))?;
    let access: IDirect3DDxgiInterfaceAccess = surface
        .cast()
        .map_err(|e| map_gpu_error("cast to IDirect3DDxgiInterfaceAccess", e))?;
    let texture: ID3D11Texture2D =
        unsafe { access.GetInterface() }.map_err(|e| map_gpu_error("GetInterface", e))?;
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut desc) };
    let size = (desc.Width, desc.Height);
    Ok(CapturedFrame {
        texture: VideoTexture::new(WinTexture::with_keepalive(texture, frame)),
        capture_ns,
        display: display_info(display_id, size),
    })
}

/// The monitor `display_id`th desktop-attached output (0-based) of the
/// adapter that backs `gpu`'s device, resolved through the same
/// `EnumOutputs` walk the DXGI capture path uses — that order is what
/// defines `display_id` everywhere (see `enumerate_displays`, which pairs
/// every entry with its HMONITOR the same way). The two capture paths no
/// longer disagree: `capture_dxgi` and this module both map `display_id`
/// through the adapter's `EnumOutputs` order, and the HMONITOR the DXGI
/// desc carries is exactly what `CreateForMonitor` takes.
fn display_monitor(gpu: &Gpu, display_id: u8) -> Result<HMONITOR, PlatformError> {
    use windows::Win32::Graphics::Dxgi::IDXGIDevice;
    use windows::core::Interface;
    unsafe {
        let dxgi_device: IDXGIDevice = gpu
            .device
            .cast()
            .map_err(|e| map_gpu_error("cast to IDXGIDevice", e))?;
        let adapter = dxgi_device
            .GetAdapter()
            .map_err(|e| map_gpu_error("GetAdapter", e))?;
        let mut attached = 0u32;
        let mut index = 0u32;
        loop {
            let output = match adapter.EnumOutputs(index) {
                Ok(output) => output,
                Err(e) if e.code() == windows::Win32::Graphics::Dxgi::DXGI_ERROR_NOT_FOUND => {
                    return Err(PlatformError::Other(format!(
                        "no desktop-attached output #{display_id} on the render adapter (E_FAIL)"
                    )));
                }
                Err(e) => return Err(map_gpu_error("EnumOutputs", e)),
            };
            index += 1;
            let desc = output.GetDesc().map_err(|e| map_gpu_error("GetDesc", e))?;
            if !desc.AttachedToDesktop.as_bool() {
                continue;
            }
            if attached == u32::from(display_id) {
                return Ok(desc.Monitor);
            }
            attached += 1;
        }
    }
}

/// Wraps the raw D3D11 device into the WinRT `IDirect3DDevice` the frame
/// pool takes.
fn direct3d_device(device: &ID3D11Device) -> Result<IDirect3DDevice, PlatformError> {
    let dxgi: IDXGIDevice = device
        .cast()
        .map_err(|e| map_gpu_error("cast to IDXGIDevice", e))?;
    let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
        .map_err(|e| map_gpu_error("CreateDirect3D11DeviceFromDXGIDevice", e))?;
    inspectable
        .cast::<IDirect3DDevice>()
        .map_err(|e| map_gpu_error("cast to IDirect3DDevice", e))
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
