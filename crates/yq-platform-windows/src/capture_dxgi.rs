//! Screen capture through DXGI desktop duplication: one
//! `IDXGIOutputDuplication` per output, driven by non-blocking
//! `AcquireNextFrame` calls in a polling loop. Ported from the phase 0
//! `media-loop` spike (`capture_dxgi.rs`), adapted to the product's
//! `Capture` trait and `PlatformError`.
//!
//! Why polling instead of one blocking call: `AcquireNextFrame` holds the
//! D3D11 device while it waits. The sender runs capture and encode on two
//! threads of the same device, so a capture thread parked in a blocking
//! acquire stalled the encoder's conversion, its flush and the encoder MFT
//! itself until the next desktop frame arrived - measured on the reference
//! machine, an encode that takes 7 ms alone took 50-150 ms. Each acquire
//! call therefore uses a zero timeout and returns at once; the waiting
//! happens in a sleep outside the call ([`ACQUIRE_POLL_ACTIVE`] while frames
//! keep coming, [`ACQUIRE_POLL_IDLE`] once the desktop has been still for
//! [`ACQUIRE_IDLE_AFTER`]).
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
//! Errors and recovery: `DXGI_ERROR_WAIT_TIMEOUT` is `Ok(None)`. Access
//! denied and `DXGI_ERROR_ACCESS_LOST` (lock screen, secure desktop,
//! display mode change, DWM restart) kill the duplication: the dead session
//! state (duplication, pool, size, QPC origin) is dropped, a retry time is
//! remembered and `PlatformError::SessionUnavailable` is returned, so the
//! sender pipeline logs it and keeps polling. Once the 500 ms backoff
//! ([`CAPTURE_RETRY_BACKOFF`]) has elapsed, `next_frame` re-runs the same
//! setup `new` does (`DuplicateOutput` on the same GPU/output pairing) and
//! continues on success; a failed re-creation backs off again and reports
//! `SessionUnavailable`. A stream therefore survives lock screens, UAC
//! prompts and mode changes.
//!
//! Manual verification: start a stream from the controlled machine, lock
//! the desktop (Win+L), wait a few seconds, unlock - the sender log shows
//! the `SessionUnavailable` errors during the lock and an info line about
//! the re-created session, and frames keep flowing afterwards. The COM
//! re-creation cannot be exercised in an automated test without actually
//! locking/unlocking a desktop (that run is owed by the controller); the
//! pure backoff decision logic has a unit test in this file.

use std::time::{Duration, Instant};

use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_TEXTURE2D_DESC, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    IDXGIAdapter, IDXGIDevice, IDXGIOutput, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
};
use windows::core::Interface;

use tracing::{info, warn};

use yq_core::clock::monotonic_ns_at;
use yq_core::platform::{Capture, CapturedFrame, PlatformError};
use yq_core::protocol::DisplayInfo;

use crate::gpu::Gpu;
use crate::gpu_wait::gpu_flush_and_wait;
use crate::texture::WinTexture;
use crate::texture_pool::{PooledTexture, TexturePool};

/// How long to wait between attempts to (re-)create a duplication session
/// after the previous one died or a re-creation failed.
pub(crate) const CAPTURE_RETRY_BACKOFF: Duration = Duration::from_millis(500);

/// How long the capture thread sleeps between two `AcquireNextFrame`
/// attempts while frames keep arriving (the desktop is moving): the most a
/// frame can wait for this thread on top of the call itself.
const ACQUIRE_POLL_ACTIVE: Duration = Duration::from_millis(1);

/// The same once no frame has arrived for [`ACQUIRE_IDLE_AFTER`] (the
/// desktop is still): fewer wakeups on an idle controlled machine. Only the
/// first frame after such a stillness can be this late.
const ACQUIRE_POLL_IDLE: Duration = Duration::from_millis(5);

/// How long without any desktop update until polling slows from
/// [`ACQUIRE_POLL_ACTIVE`] to [`ACQUIRE_POLL_IDLE`]. Longer than a frame
/// interval at any refresh rate, so a live stream never sees the slow rate.
const ACQUIRE_IDLE_AFTER: Duration = Duration::from_millis(100);

/// The longest `next_frame` timeout honoured. `Capture` is a public trait,
/// and a caller's huge timeout must not overflow the `Instant` addition; no
/// frame is worth waiting an hour for.
const ACQUIRE_MAX_TIMEOUT: Duration = Duration::from_secs(3600);

/// Pure decision for the acquire loop's sleep between two attempts: the
/// active interval while frames keep coming (including before the first
/// one), the idle interval once `since_last_frame` says the desktop has
/// been still for [`ACQUIRE_IDLE_AFTER`].
fn acquire_poll_interval(since_last_frame: Option<Duration>) -> Duration {
    match since_last_frame {
        Some(idle) if idle >= ACQUIRE_IDLE_AFTER => ACQUIRE_POLL_IDLE,
        _ => ACQUIRE_POLL_ACTIVE,
    }
}

/// Pure decision for the re-create path: an attempt is due when no retry
/// time is pending (nothing failed yet), or the backoff since the last
/// failure has elapsed.
pub(crate) fn retry_due(retry_at: Option<Instant>, now: Instant) -> bool {
    retry_at.is_none_or(|at| now >= at)
}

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

/// One live duplication session: everything `DuplicateOutput` created that
/// dies with it - on `DXGI_ERROR_ACCESS_LOST` (lock screen, secure desktop,
/// display mode change, DWM restart) or on the mid-run size mismatch. Held
/// behind an `Option` on [`DxgiCapture`]; torn down and re-created after
/// the backoff.
struct DxgiSession {
    dup: IDXGIOutputDuplication,
    /// Copy targets the frames are blitted into before `ReleaseFrame` (see
    /// the module header for why there is more than one).
    pool: TexturePool,
    /// The duplication's size at creation time; also what `display()`
    /// reports while this session is live.
    size: (u32, u32),
    /// The QPC/`Instant` calibration pair that turns `LastPresentTime`
    /// stamps into `capture_ns` on the `monotonic_ns()` timeline.
    origin: QpcOrigin,
}

/// Desktop duplication of one output. The per-session state lives behind an
/// `Option`: after `DXGI_ERROR_ACCESS_LOST` / access denied / a mid-run
/// size mismatch the dead session is dropped and re-created (same setup as
/// `new`) once [`CAPTURE_RETRY_BACKOFF`] has elapsed - see the module
/// header. `new` itself still fails immediately when the display is not
/// available.
pub struct DxgiCapture {
    /// The render GPU whose device/output pairing `DuplicateOutput`
    /// requires; kept so a dead session can be re-created with the same
    /// setup `new` ran.
    gpu: Gpu,
    /// The device context that performs the per-frame copy (device-level,
    /// survives session death).
    context: ID3D11DeviceContext,
    display_id: u8,
    /// The live duplication session; `None` from a session's death until
    /// the backoff elapsed and a re-create attempt ran.
    session: Option<DxgiSession>,
    /// When the next re-create attempt may run; `None` while a session is
    /// live and before the first failure.
    retry_at: Option<Instant>,
    /// The display size of the newest live (or last live) session - what
    /// `display()` reports, current while a session exists, last known
    /// otherwise.
    size: (u32, u32),
    /// When the duplication last delivered an update (image or pointer
    /// only); device-level, so it survives session re-creations. Selects the
    /// acquire loop's poll interval - see the module header.
    last_update_at: Option<Instant>,
    /// AcquireNextFrame calls that returned no new desktop image
    /// (`LastPresentTime == 0`, cursor or metadata-only change).
    pointer_only_skips: u64,
    /// Pool-exhaustion skips accumulated from sessions that were torn
    /// down, so the counter survives a re-creation.
    dropped_pool_skips: u64,
}

impl DxgiCapture {
    /// Duplicates the `display_id`th desktop-attached output of the adapter
    /// that backs `gpu`'s device (`DuplicateOutput` requires that
    /// device/output pairing). On a single-monitor desktop that is display
    /// 0, matching the WGC side's `EnumDisplayMonitors` order.
    ///
    /// Note the two capture paths disagree on multi-monitor machines: this
    /// module maps `display_id` through the adapter's `EnumOutputs` order
    /// while `capture_wgc` maps it through `EnumDisplayMonitors` order; the
    /// numbers need not denote the same monitor. Plan B's multi-display
    /// work must unify them (same TODO noted in `capture_wgc`).
    pub fn new(gpu: &Gpu, display_id: u8) -> Result<Self, PlatformError> {
        let session = open_session(gpu, display_id)?;
        Ok(Self {
            gpu: gpu.clone(),
            context: gpu.context.clone(),
            display_id,
            size: session.size,
            session: Some(session),
            retry_at: None,
            last_update_at: None,
            pointer_only_skips: 0,
            dropped_pool_skips: 0,
        })
    }

    /// Frames whose `AcquireNextFrame` returned `LastPresentTime == 0`
    /// (cursor or metadata-only change); they are released and dropped, so
    /// every returned frame carries the compositor's stamp.
    pub fn pointer_only_skips(&self) -> u64 {
        self.pointer_only_skips
    }

    /// Frames skipped because every pool texture was still in flight (a
    /// slow consumer holds them); latest-wins, so the pipeline simply moves
    /// on to the next frame. Counts also the skips of torn-down sessions,
    /// so the number survives a re-creation.
    pub fn pool_exhausted_skips(&self) -> u64 {
        self.dropped_pool_skips
            + self
                .session
                .as_ref()
                .map_or(0, |s| s.pool.exhausted_skips())
    }

    /// Drops the dead session, keeping its pool's skip count and the last
    /// known display size.
    fn teardown_session(&mut self) {
        if let Some(session) = self.session.take() {
            self.dropped_pool_skips += session.pool.exhausted_skips();
        }
    }

    /// Re-creates the duplication session if none is live and the backoff
    /// has elapsed. `Ok` on success (session now live) and while the
    /// backoff is still running; `Err(SessionUnavailable)` when a re-create
    /// attempt failed (and backed off again).
    fn recreate_if_due(&mut self) -> Result<(), PlatformError> {
        debug_assert!(self.session.is_none());
        if !retry_due(self.retry_at, Instant::now()) {
            return Ok(());
        }
        match open_session(&self.gpu, self.display_id) {
            Ok(session) => {
                self.size = session.size;
                info!(
                    display_id = self.display_id,
                    size = ?session.size,
                    "desktop duplication capture session (re-)created"
                );
                self.session = Some(session);
                self.retry_at = None;
                Ok(())
            }
            Err(e) => {
                self.retry_at = Some(Instant::now() + CAPTURE_RETRY_BACKOFF);
                Err(PlatformError::SessionUnavailable(format!(
                    "re-creating the desktop duplication failed: {e}"
                )))
            }
        }
    }
}

/// The setup `DxgiCapture::new` runs - and the only thing a re-creation
/// after `DXGI_ERROR_ACCESS_LOST` needs to run again. Fails immediately
/// when the display is not available (locked or secure desktop).
fn open_session(gpu: &Gpu, display_id: u8) -> Result<DxgiSession, PlatformError> {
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
        Ok(DxgiSession {
            dup,
            pool,
            size: (width, height),
            origin,
        })
    }
}

/// `LastPresentTime` as nanoseconds on the [`monotonic_ns()`] timeline,
/// through the session's QPC -> `Instant` -> `monotonic_ns` mapping.
fn capture_ns_from_stamp(origin: &QpcOrigin, last_present_100ns: i64) -> u64 {
    let captured = instant_from_qpc_100ns(*origin, last_present_100ns as i128);
    monotonic_ns_at(captured)
}

impl Capture for DxgiCapture {
    /// Current display size while a session exists, last known size
    /// otherwise (see the `size` field).
    fn display(&self) -> DisplayInfo {
        display_info(self.display_id, self.size)
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>, PlatformError> {
        // Dead session (previous ACCESS_LOST / size mismatch): wait out the
        // backoff, then re-run the `new` setup - see the module header.
        if self.session.is_none() {
            self.recreate_if_due()?;
        }
        // Backoff still running: no frame this poll; the pipeline logs and
        // keeps polling, and frames flow again once the display is back.
        let Some(session) = self.session.as_mut() else {
            return Ok(None);
        };
        match session.acquire(
            &self.context,
            self.display_id,
            timeout,
            &mut self.last_update_at,
            &mut self.pointer_only_skips,
        ) {
            AcquireOutcome::Frame(result) => result,
            AcquireOutcome::Dead(why) => {
                warn!(
                    display_id = self.display_id,
                    reason = %why,
                    "desktop duplication session lost; re-creating after the backoff"
                );
                self.teardown_session();
                self.retry_at = Some(Instant::now() + CAPTURE_RETRY_BACKOFF);
                Err(PlatformError::SessionUnavailable(why))
            }
        }
    }
}

/// What one acquire attempt decided about the session's fate.
enum AcquireOutcome {
    /// A frame, `None` (timeout, pointer-only update, pool exhausted), or
    /// a per-frame error that leaves the session alive.
    Frame(Result<Option<CapturedFrame>, PlatformError>),
    /// The session is dead (`DXGI_ERROR_ACCESS_LOST`, access denied, or the
    /// mid-run size mismatch): tear it down, back off, surface the message
    /// as `SessionUnavailable`.
    Dead(String),
}

/// Why `build_frame` failed; only the size mismatch kills the session.
enum BuildFailure {
    /// The desktop image no longer fits the pooled copy: mode or rotation
    /// changed mid-run and the duplication is stale - re-create it.
    SizeMismatch(PlatformError),
    /// Any other failure; the session stays as it is.
    Other(PlatformError),
}

impl DxgiSession {
    /// Waits up to `timeout` for the next frame of this duplication
    /// session. `context` performs the per-frame copy; `display_id` stamps
    /// the returned frame; `last_update_at` is the capture's record of the
    /// duplication's last delivery (it selects the poll interval and is
    /// advanced here); `pointer_only_skips` is the capture's lifetime
    /// counter (it survives session re-creations).
    fn acquire(
        &mut self,
        context: &ID3D11DeviceContext,
        display_id: u8,
        timeout: Duration,
        last_update_at: &mut Option<Instant>,
        pointer_only_skips: &mut u64,
    ) -> AcquireOutcome {
        // `AcquireNextFrame` holds the D3D11 device while it waits (see the
        // module header), so every call is made with a zero timeout and the
        // waiting is a sleep outside the call, until the caller's timeout.
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        let deadline = Instant::now() + timeout.min(ACQUIRE_MAX_TIMEOUT);
        unsafe {
            loop {
                match self.dup.AcquireNextFrame(0, &mut info, &mut resource) {
                    Ok(()) => break,
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                        let now = Instant::now();
                        if now >= deadline {
                            return AcquireOutcome::Frame(Ok(None));
                        }
                        let since = last_update_at.map(|at| now.saturating_duration_since(at));
                        std::thread::sleep(acquire_poll_interval(since).min(deadline - now));
                    }
                    Err(e) if is_session_unavailable(&e) => {
                        return AcquireOutcome::Dead(format!(
                            "desktop duplication access lost (lock screen, secure desktop, \
                             display mode change, or DWM restart): {e}"
                        ));
                    }
                    Err(e) => return AcquireOutcome::Frame(Err(other("AcquireNextFrame", e))),
                }
            }
            *last_update_at = Some(Instant::now());
            // Pointer-only / metadata-only update: no new desktop image.
            // Release it and report no frame, keeping every returned frame
            // compositor-stamped (see the module header).
            if info.LastPresentTime == 0 {
                *pointer_only_skips += 1;
                if let Err(e) = self.dup.ReleaseFrame() {
                    return AcquireOutcome::Frame(Err(other("ReleaseFrame", e)));
                }
                return AcquireOutcome::Frame(Ok(None));
            }
        }

        // Take the copy target BEFORE copying: if every pool texture is
        // still in flight, skipping the frame (latest-wins) is the only
        // alternative to overwriting a texture a consumer still reads.
        let pooled = match self.pool.take() {
            Ok(Some(pooled)) => pooled,
            Ok(None) => {
                unsafe {
                    if let Err(e) = self.dup.ReleaseFrame() {
                        return AcquireOutcome::Frame(Err(other("ReleaseFrame", e)));
                    }
                }
                return AcquireOutcome::Frame(Ok(None));
            }
            // Never leave a frame acquired: the next call would fail with
            // DXGI_ERROR_INVALID_CALL instead of a fresh timeout.
            Err(e) => {
                unsafe {
                    let _ = self.dup.ReleaseFrame();
                }
                return AcquireOutcome::Frame(Err(e));
            }
        };

        let built = self.build_frame(
            context,
            display_id,
            pooled,
            resource.as_ref(),
            info.LastPresentTime,
        );
        match built {
            Ok(frame) => {
                // The copy is complete and owned by the pool texture, so
                // the duplicated image can go: hand the frame back to DXGI
                // as soon as the texture has been handed out safely.
                unsafe {
                    if let Err(e) = self.dup.ReleaseFrame() {
                        return AcquireOutcome::Frame(Err(other("ReleaseFrame", e)));
                    }
                }
                AcquireOutcome::Frame(Ok(Some(frame)))
            }
            Err(BuildFailure::SizeMismatch(e)) => {
                unsafe {
                    let _ = self.dup.ReleaseFrame();
                }
                AcquireOutcome::Dead(e.to_string())
            }
            Err(BuildFailure::Other(e)) => {
                unsafe {
                    let _ = self.dup.ReleaseFrame();
                }
                AcquireOutcome::Frame(Err(e))
            }
        }
    }

    /// Blits the acquired desktop image into a pool texture and stamps it.
    /// Called with the frame still acquired; the caller releases the frame
    /// on error so the next `AcquireNextFrame` cannot fail with
    /// `DXGI_ERROR_INVALID_CALL`. The returned frame carries the pool
    /// texture with the [`PooledTexture`] guard as its keepalive, so the
    /// texture is back in rotation exactly when the last handle to the
    /// frame drops. A size mismatch (`BuildFailure::SizeMismatch`) means
    /// the mode or rotation changed mid-run: the caller tears this session
    /// down and re-creates it after the backoff.
    fn build_frame(
        &self,
        context: &ID3D11DeviceContext,
        display_id: u8,
        pooled: PooledTexture,
        resource: Option<&IDXGIResource>,
        last_present_100ns: i64,
    ) -> Result<CapturedFrame, BuildFailure> {
        let tex: ID3D11Texture2D = resource
            .ok_or_else(|| BuildFailure::Other(null("AcquireNextFrame returned no resource")))?
            .cast()
            .map_err(|e| BuildFailure::Other(other("cast to ID3D11Texture2D", e)))?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut desc) };
        let mut dst_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { pooled.texture().GetDesc(&mut dst_desc) };
        // CopyResource needs identical extents and format; a mismatch means
        // the desktop rotated or changed mode mid-run - the duplication is
        // stale and a fresh one will pick up the new mode.
        if !image_fits_pool(
            (desc.Width, desc.Height, desc.Format),
            (dst_desc.Width, dst_desc.Height, dst_desc.Format),
        ) {
            return Err(BuildFailure::SizeMismatch(PlatformError::Other(format!(
                "desktop image {}x{} does not fit the pooled copy {}x{}; display mode or \
                 rotation changed mid-run",
                desc.Width, desc.Height, dst_desc.Width, dst_desc.Height
            ))));
        }
        unsafe {
            context.CopyResource(pooled.texture(), &tex);
            gpu_flush_and_wait(context).map_err(BuildFailure::Other)?;
        }

        let capture_ns = capture_ns_from_stamp(&self.origin, last_present_100ns);
        Ok(CapturedFrame {
            texture: WinTexture::with_keepalive(pooled.texture().clone(), pooled)
                .as_video_texture(),
            capture_ns,
            display: display_info(display_id, (dst_desc.Width, dst_desc.Height)),
        })
    }
}

/// True when the delivered desktop image (first tuple) fits the pooled copy
/// (second tuple): identical extents and format, what `CopyResource`
/// requires. Pure function so a unit test can pin each field's role — in
/// particular that a height-only mode change is detected (round-2 re-review
/// regression guard: the check once compared the image's height against
/// itself and let height-only changes through to mismatched `CopyResource`).
fn image_fits_pool(src: (u32, u32, DXGI_FORMAT), dst: (u32, u32, DXGI_FORMAT)) -> bool {
    src == dst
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

/// The `display_id`th desktop-attached output (0-based) of `adapter`, in
/// the adapter's `EnumOutputs` order. Outputs not attached to the desktop
/// are skipped, matching the WGC side's "attached monitors only" view.
/// On multi-monitor machines this order need not agree with `capture_wgc`'s
/// `EnumDisplayMonitors` order - the two capture paths can map one
/// `display_id` to different monitors. Plan B's multi-display work lands
/// here (and in `capture_wgc`'s `monitor_by_index`) and must unify the two.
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

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{ACQUIRE_IDLE_AFTER, ACQUIRE_POLL_ACTIVE, ACQUIRE_POLL_IDLE};
    use super::{CAPTURE_RETRY_BACKOFF, acquire_poll_interval, image_fits_pool, retry_due};

    /// The acquire loop polls fast while frames keep coming and only slows
    /// down once the desktop has been still for the idle period; a frame
    /// interval at any refresh rate stays on the fast rate.
    #[test]
    fn acquire_polling_slows_down_only_after_a_still_desktop() {
        // The ruling's numbers, pinned: at most 1 ms of capture latency on a
        // moving desktop, 5 ms once it has been still for 100 ms.
        assert_eq!(ACQUIRE_POLL_ACTIVE, Duration::from_millis(1));
        assert_eq!(ACQUIRE_POLL_IDLE, Duration::from_millis(5));
        assert_eq!(ACQUIRE_IDLE_AFTER, Duration::from_millis(100));
        assert_eq!(acquire_poll_interval(None), ACQUIRE_POLL_ACTIVE);
        assert_eq!(
            acquire_poll_interval(Some(Duration::from_millis(16))),
            ACQUIRE_POLL_ACTIVE,
            "a 60 Hz stream must stay on the active rate"
        );
        assert_eq!(
            acquire_poll_interval(Some(ACQUIRE_IDLE_AFTER - Duration::from_millis(1))),
            ACQUIRE_POLL_ACTIVE
        );
        assert_eq!(
            acquire_poll_interval(Some(ACQUIRE_IDLE_AFTER)),
            ACQUIRE_POLL_IDLE
        );
        assert_eq!(
            acquire_poll_interval(Some(Duration::from_secs(30))),
            ACQUIRE_POLL_IDLE
        );
    }

    /// The re-creation backoff decision (pure logic; the COM re-creation
    /// itself needs a real `ACCESS_LOST` on an unlocked desktop and that
    /// run is owed by the controller).
    #[test]
    fn retry_decision_follows_the_backoff() {
        let now = Instant::now();
        // Nothing failed yet: an attempt is due immediately.
        assert!(retry_due(None, now));
        // A failure just scheduled a retry: inside the backoff, not due.
        assert!(!retry_due(Some(now + CAPTURE_RETRY_BACKOFF), now));
        // Exactly at the retry time: due again.
        assert!(retry_due(Some(now), now));
        // Backoff elapsed: due again.
        let earlier = now
            .checked_sub(Duration::from_secs(1))
            .expect("Instant supports stepping back one second on this platform");
        assert!(retry_due(Some(earlier), now));
    }

    /// 尺寸不匹配检查的回归防护：只改高度的显示模式变化必须被识别
    /// （round-2 复审曾发现该检查把桌面图像的高度和它自己比较，高度独变
    /// 的模式切换会被放行，直落进 extents 不符的 CopyResource）。
    #[test]
    fn height_only_mode_change_is_detected_as_a_mismatch() {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
        let image = (1920u32, 1080u32, DXGI_FORMAT_B8G8R8A8_UNORM);
        let pool = (1920u32, 1080u32, DXGI_FORMAT_B8G8R8A8_UNORM);
        assert!(image_fits_pool(image, pool), "matching extents must fit");
        // 只改高度（1920x1080 -> 1920x1200）：必须判为不匹配。
        let taller_pool = (1920u32, 1200u32, DXGI_FORMAT_B8G8R8A8_UNORM);
        assert!(
            !image_fits_pool(image, taller_pool),
            "a height-only mode change must be detected"
        );
        // 宽度独变与旋转同样要能识别（既有行为，一并钉住）。
        let wider_pool = (2560u32, 1080u32, DXGI_FORMAT_B8G8R8A8_UNORM);
        assert!(!image_fits_pool(image, wider_pool));
        let rotated_pool = (1080u32, 1920u32, DXGI_FORMAT_B8G8R8A8_UNORM);
        assert!(!image_fits_pool(image, rotated_pool));
    }
}
