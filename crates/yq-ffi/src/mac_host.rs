//! Authorized macOS desktop. The control channel, capture and input have
//! separate lifetimes: neither file nor terminal access opens a display.
use crate::mac_desktop::native::{WheelRemainder, annex_b, dimensions, keycode, segmented_annex_b};
use crate::state::AppState;
use std::{
    collections::BTreeSet,
    ffi::c_void,
    net::SocketAddr,
    sync::{Arc, Mutex, PoisonError, Weak},
    time::{Duration, Instant},
};
use tokio::sync::watch;
use yq_core::{
    clock::monotonic_ns,
    media::send::{AdaptMode, SenderConfig, run_sender},
    platform::{
        Capture, CapturedFrame, EncodedBytes, Encoder, InputInjector, PlatformError, VideoTexture,
    },
    protocol::{self, Codec, ControlMessage, DisplayInfo, InputKind, permission},
    transport::controlled::{ControlledSession, VideoOffer},
};
type Ptr = *mut c_void;
const KBPS: u32 = 4_000;
const LAN_KBPS: u32 = 24_000;

fn desktop_bitrate(selected: Option<SocketAddr>, physical: impl FnOnce(SocketAddr) -> bool) -> u32 {
    if selected.is_some_and(|addr| !addr.ip().to_canonical().is_loopback() && physical(addr)) {
        LAN_KBPS
    } else {
        KBPS
    }
}

#[derive(Default)]
#[repr(C)]
struct Packet {
    data: *const u8,
    sps: *const u8,
    pps: *const u8,
    size: usize,
    sps_size: usize,
    pps_size: usize,
    length_size: i32,
}

unsafe extern "C" {
    fn yqm_supported() -> bool;
    fn yqm_screen() -> bool;
    fn yqm_input() -> bool;
    fn yqm_display(width: *mut u32, height: *mut u32) -> u32;
    fn yqm_start(
        display: u32,
        width: u16,
        height: u16,
        context: *const c_void,
        generation: u64,
        active: unsafe extern "C" fn(*const c_void, u64) -> bool,
    ) -> Ptr;
    fn yqm_stop(screen: Ptr);
    fn yqm_next(screen: Ptr, timeout: i32, status: *mut i32) -> Ptr;
    fn yqm_release(buffer: Ptr);
    fn yqm_encoder(width: u16, height: u16, kbps: u32) -> Ptr;
    fn yqm_bitrate(encoder: Ptr, kbps: u32) -> bool;
    fn yqm_destroy_encoder(encoder: Ptr);
    fn yqm_encode(encoder: Ptr, pixel: Ptr, timestamp: i64, key: bool, packet: *mut Packet) -> Ptr;
    fn yqm_copy_data(sample: Ptr, bytes: *mut u8, len: usize) -> bool;
    fn yqm_key(code: u16, down: bool, flags: u64);
    fn yqm_text(units: *const u16, len: usize);
    fn yqm_mouse(action: i32, button: i32, x: u16, y: u16, dx: i32, dy: i32, flags: u64);
}

// Source geometry must remain distinct from the capped NV12 surface.
// A 4K display and a 1440p display can both encode at 1920x1080.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Surface {
    id: u32,
    width: u32,
    height: u32,
}

impl Surface {
    fn current() -> Self {
        let (mut width, mut height) = (0, 0);
        let id = unsafe { yqm_display(&mut width, &mut height) };
        Self { id, width, height }
    }
}

fn display() -> Option<(Surface, DisplayInfo)> {
    let surface = Surface::current();
    let (width, height) = dimensions(surface.width, surface.height)?;
    (surface.id != 0).then_some((
        surface,
        DisplayInfo {
            display_id: 0,
            width,
            height,
        },
    ))
}

pub(super) fn offer(mut fallback: VideoOffer) -> VideoOffer {
    if let Some((_, current)) = display() {
        fallback.width = current.width;
        fallback.height = current.height;
        fallback.display = current;
    }
    fallback
}

fn features(has_display: bool) -> u64 {
    use protocol::*;
    let mut bits = FEATURE_MAC_HOST
        | FEATURE_FILE_TRANSFER
        | FEATURE_FOLDER_TRANSFER
        | FEATURE_ULTRA_FILE_TRANSFER
        | FEATURE_FEC
        | FEATURE_TERMINAL
        | FEATURE_PORT_FORWARD
        | FEATURE_WOL_RELAY
        | FEATURE_AGENT_CONTROL;
    // Preflight only. A remote connection cannot trigger a permission dialog.
    if !unsafe { yqm_supported() } || !has_display {
        bits |= FEATURE_MAC_UNAVAILABLE;
    } else if unsafe { yqm_screen() } {
        bits |= FEATURE_MAC_SCREEN;
        if unsafe { yqm_input() } {
            bits |= FEATURE_MAC_INPUT;
        }
    }
    bits
}

struct Buffer(Ptr);
// SAFETY: an immutable retained CVPixelBuffer/CMSampleBuffer, never locked
// for writes. Native ownership lasts until the final Arc reference is gone.
unsafe impl Send for Buffer {}
unsafe impl Sync for Buffer {}
impl Drop for Buffer {
    fn drop(&mut self) {
        unsafe { yqm_release(self.0) };
    }
}

struct Screen {
    ptr: Ptr,
    surface: Surface,
    encoder: Arc<Mutex<VideoToolbox>>,
    generation: u64,
    display: DisplayInfo,
    first: Option<Instant>,
}
// SAFETY: only the capture thread calls next, and native callbacks synchronize
// access to the single latest frame through NSCondition.
unsafe impl Send for Screen {}
impl Drop for Screen {
    fn drop(&mut self) {
        unsafe { yqm_stop(self.ptr) };
    }
}
impl Capture for Screen {
    fn display(&self) -> DisplayInfo {
        self.display.clone()
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>, PlatformError> {
        let mut status = 0;
        let ms = timeout.as_millis().clamp(1, 100) as i32;
        let pixel = unsafe { yqm_next(self.ptr, ms, &mut status) };
        if pixel.is_null() {
            if status != 0
                || self
                    .first
                    .is_some_and(|t| t.elapsed() > Duration::from_secs(5))
            {
                return Err(PlatformError::DeviceLost(
                    "ScreenCaptureKit stream unavailable".into(),
                ));
            }
            return Ok(None);
        }
        self.first = None;
        Ok(Some(CapturedFrame {
            texture: VideoTexture::new(Pixel {
                buffer: Buffer(pixel),
                surface: self.surface,
                generation: self.generation,
                encoder: Arc::downgrade(&self.encoder),
            }),
            capture_ns: monotonic_ns(),
            display: self.display(),
        }))
    }
}

// Restart the native resources, never the sender. The receiver and FEC
// windows require strictly increasing sequence numbers across a pause.
struct Source {
    active: watch::Sender<Option<u64>>,
    input: Input,
    current: Option<Screen>,
    display: DisplayInfo,
    surface: Surface,
    last_check: Instant,
}

// Called synchronously by yqm_start only. Neither the context nor this
// function is captured by the asynchronous ScreenCaptureKit completion.
unsafe extern "C" fn active_generation(context: *const c_void, generation: u64) -> bool {
    let active = unsafe { &*context.cast::<watch::Sender<Option<u64>>>() };
    *active.borrow() == Some(generation)
}

impl Capture for Source {
    fn display(&self) -> DisplayInfo {
        self.display.clone()
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>, PlatformError> {
        // Even while paused, a revoked screen grant must end this desktop.
        let recheck = self.last_check.elapsed() >= Duration::from_millis(500);
        if recheck {
            self.last_check = Instant::now();
            if !unsafe { yqm_screen() } {
                self.input.deactivate();
                return Err(PlatformError::DeviceLost(
                    "screen permission revoked".into(),
                ));
            }
        }
        // Release the watch read lock before sleeping or entering native code.
        let active = *self.active.borrow();
        let Some(generation) = active else {
            self.current = None;
            std::thread::sleep(timeout.min(Duration::from_millis(25)));
            return Ok(None);
        };
        let result = self.poll_active(generation, timeout, recheck);
        // A lost display can already have been replaced by another main
        // display. Close input before the sender starts draining its writer.
        if matches!(&result, Err(PlatformError::DeviceLost(_))) {
            // ScreenCaptureKit can stop the old stream during a mode switch,
            // before the next periodic display check. Reopen only on evidence
            // of a resize of the same authorized display, never on a generic
            // stream failure or when the main display has been replaced.
            if unsafe { yqm_screen() }
                && let Some((surface, size)) = display()
                && surface.id == self.surface.id
                && surface != self.surface
            {
                self.update_display(generation, surface, size);
                return Ok(None);
            }
            let mut keys = self.input.lock();
            if keys.generation != generation {
                return Ok(None);
            }
            keys.deactivate();
        }
        result
    }
}

impl Source {
    fn display_ready(&mut self, generation: u64) -> Result<bool, PlatformError> {
        let (surface, size) = display()
            .filter(|(surface, _)| surface.id == self.surface.id)
            .ok_or_else(|| PlatformError::DeviceLost("main display changed".into()))?;
        Ok(self.update_display(generation, surface, size))
    }

    fn update_display(&mut self, generation: u64, surface: Surface, size: DisplayInfo) -> bool {
        let mut keys = self.input.lock();
        if keys.generation != generation {
            return false;
        }
        if !keys.refresh && surface == self.surface {
            return true;
        }
        self.surface = surface;
        self.display = size;
        // Invalidate even an in-flight encode before dropping the old
        // surface. Never overwrite a pause which won the race.
        let next = keys.deactivate();
        drop(keys);
        self.active.send_if_modified(|active| {
            if *active != Some(generation) {
                return false;
            }
            *active = Some(next);
            true
        });
        self.current = None;
        false
    }

    fn poll_active(
        &mut self,
        generation: u64,
        timeout: Duration,
        recheck: bool,
    ) -> Result<Option<CapturedFrame>, PlatformError> {
        let opening = self
            .current
            .as_ref()
            .is_none_or(|s| s.generation != generation);
        // Input or the encoder may already have noticed a resize. Rebuild
        // on the next capture poll instead of waiting for the periodic check.
        let check_display = opening || recheck || self.input.lock().refresh;
        if check_display && !self.display_ready(generation)? {
            return Ok(None);
        }
        if opening {
            self.current = None;
            let ptr = unsafe {
                yqm_start(
                    self.surface.id,
                    self.display.width,
                    self.display.height,
                    std::ptr::from_ref(&self.active).cast(),
                    generation,
                    active_generation,
                )
            };
            if *self.active.borrow() != Some(generation) {
                if !ptr.is_null() {
                    unsafe { yqm_stop(ptr) };
                }
                return Ok(None);
            }
            if ptr.is_null() {
                return Err(PlatformError::DeviceLost(
                    "cannot start ScreenCaptureKit".into(),
                ));
            }
            // Prepare while ScreenCaptureKit is warming up. There is no
            // encoder allocation during device enumeration or idle pause.
            let started = Instant::now();
            let encoder = unsafe { yqm_encoder(self.display.width, self.display.height, KBPS) };
            if encoder.is_null() {
                unsafe { yqm_stop(ptr) };
                if *self.active.borrow() != Some(generation) {
                    return Ok(None);
                }
                return Err(PlatformError::DeviceLost(
                    "cannot start VideoToolbox".into(),
                ));
            }
            let encoder = Arc::new(Mutex::new(VideoToolbox(encoder)));
            self.current = Some(Screen {
                ptr,
                surface: self.surface,
                encoder,
                generation,
                display: self.display.clone(),
                first: Some(started),
            });
            if *self.active.borrow() != Some(generation) {
                self.current = None;
                return Ok(None);
            }
        }
        let screen = self.current.as_mut().unwrap();
        let first = screen.first.is_some();
        let next = screen.next_frame(timeout);
        if *self.active.borrow() != Some(generation) {
            self.current = None;
            return Ok(None);
        }
        // Enumeration and the asynchronous stream startup can span a
        // display change. Never publish an obsolete first keyframe.
        if first && matches!(&next, Ok(Some(_))) && !self.display_ready(generation)? {
            return Ok(None);
        }
        next
    }
}

struct VideoToolbox(Ptr);
// SAFETY: VideoToolbox permits cross-thread ownership. The encoder worker
// serializes all mutations, and holds a strong reference until they finish.
unsafe impl Send for VideoToolbox {}
impl Drop for VideoToolbox {
    fn drop(&mut self) {
        unsafe { yqm_destroy_encoder(self.0) };
    }
}

// Queued or cached frames cannot keep the encoder pool alive after pause,
// or feed stale pixels into the next generation's reference chain.
struct Pixel {
    buffer: Buffer,
    surface: Surface,
    generation: u64,
    encoder: Weak<Mutex<VideoToolbox>>,
}

struct H264 {
    encoder: Weak<Mutex<VideoToolbox>>,
    kbps: u32,
    input: Input,
    can_input: bool,
    generation: Option<u64>,
}

impl H264 {
    fn encode_pixel(
        &mut self,
        frame: &CapturedFrame,
        pixel: &Pixel,
        encoder: &Mutex<VideoToolbox>,
        force: bool,
        resumed: bool,
    ) -> Result<EncodedBytes, PlatformError> {
        let encoder = encoder.lock().unwrap_or_else(PoisonError::into_inner);
        if resumed {
            self.encoder = pixel.encoder.clone();
            if self.kbps != KBPS && !unsafe { yqm_bitrate(encoder.0, self.kbps) } {
                return Err(PlatformError::Other(
                    "cannot restore VideoToolbox bitrate".into(),
                ));
            }
        }
        let mut packet = Packet::default();
        let ptr = unsafe {
            yqm_encode(
                encoder.0,
                pixel.buffer.0,
                frame.capture_ns as i64,
                force || resumed,
                &mut packet,
            )
        };
        if ptr.is_null() {
            return Err(PlatformError::Other(
                "VideoToolbox dropped the frame".into(),
            ));
        }
        let _sample = Buffer(ptr);
        if resumed && packet.sps_size == 0 {
            // Do not activate input until an independently decodable frame
            // exists. Retry the keyframe request on the next captured frame.
            return Err(PlatformError::Other(
                "VideoToolbox did not emit the requested keyframe".into(),
            ));
        }
        // SAFETY: the C bridge exposes contiguous ranges owned by the retained
        // sample. Copy into the wire buffer before that sample is released.
        let bytes = |p: *const u8, len: usize| -> Option<&[u8]> {
            if len == 0 {
                return Some(&[]);
            }
            if p.is_null() || len > protocol::MAX_VIDEO_FRAME_BYTES as usize {
                return None;
            }
            Some(unsafe { std::slice::from_raw_parts(p, len) })
        };
        let data = (|| {
            let sps = bytes(packet.sps, packet.sps_size)?;
            let pps = bytes(packet.pps, packet.pps_size)?;
            if packet.data.is_null() {
                segmented_annex_b(packet.size, packet.length_size, sps, pps, |dst| unsafe {
                    yqm_copy_data(ptr, dst.as_mut_ptr(), dst.len())
                })
            } else {
                annex_b(
                    bytes(packet.data, packet.size)?,
                    packet.length_size,
                    sps,
                    pps,
                )
            }
        })()
        .ok_or_else(|| PlatformError::Other("invalid VideoToolbox H264 sample".into()))?;
        if resumed && !unsafe { yqm_screen() } {
            return Err(PlatformError::SessionUnavailable(
                "screen permission revoked".into(),
            ));
        }
        Ok(EncodedBytes {
            width: frame.display.width,
            height: frame.display.height,
            codec: Codec::H264,
            keyframe: packet.sps_size != 0,
            encode_done_ns: monotonic_ns(),
            data,
        })
    }
}

impl Encoder for H264 {
    fn encode(&mut self, frame: CapturedFrame, force: bool) -> Result<EncodedBytes, PlatformError> {
        let pixel = frame
            .texture
            .downcast_ref::<Pixel>()
            .ok_or_else(|| PlatformError::Other("expected a CVPixelBuffer".into()))?;
        // The sender treats an empty payload as warmup: a cancelled frame
        // consumes neither a sequence number nor an encoder failure.
        let skipped = || EncodedBytes {
            width: frame.display.width,
            height: frame.display.height,
            codec: Codec::H264,
            keyframe: false,
            encode_done_ns: monotonic_ns(),
            data: Vec::new(),
        };
        if self.input.lock().generation != pixel.generation {
            return Ok(skipped());
        }
        let Some(encoder) = pixel.encoder.upgrade() else {
            return Ok(skipped());
        };
        let resumed = self.generation != Some(pixel.generation);
        let result = self.encode_pixel(&frame, pixel, &encoder, force, resumed);
        let current = Surface::current();
        // Pause or device loss can win while VideoToolbox is running. Check
        // before propagating an obsolete result or authorizing input.
        let mut keys = self.input.lock();
        if keys.generation != pixel.generation {
            return Ok(skipped());
        }
        // A live resize can race any frame, including a delta on an already
        // authorized desktop. Never publish or continue that reference chain.
        if keys.refresh || current != pixel.surface {
            keys.invalidate_surface();
            return Ok(skipped());
        }
        // VideoToolbox can advance its reference chain before a sample is
        // dropped or fails conversion. Require a fresh IDR on the next
        // frame, without reopening capture or hiding the encoder failure.
        let bytes = result.inspect_err(|_| {
            self.generation = None;
            // Don't keep dragging or typing against an obsolete image.
            // Keep the stream generation so the next IDR can resume input
            // without reopening ScreenCaptureKit or resetting permissions.
            keys.surface = None;
            keys.release();
        })?;
        if resumed {
            self.generation = Some(pixel.generation);
            keys.surface = (self.can_input && !keys.revoked).then_some(pixel.surface);
        }
        Ok(bytes)
    }

    fn set_bitrate_kbps(&mut self, kbps: u32) -> Result<bool, PlatformError> {
        if let Some(encoder) = self.encoder.upgrade() {
            let encoder = encoder.lock().unwrap_or_else(PoisonError::into_inner);
            if !unsafe { yqm_bitrate(encoder.0, kbps) } {
                return Ok(false);
            }
        }
        self.kbps = kbps;
        Ok(true)
    }
}

fn open(
    active: watch::Sender<Option<u64>>,
    input: Input,
    can_input: bool,
    (surface, display): (Surface, DisplayInfo),
    kbps: u32,
) -> (Source, H264) {
    let encoder = H264 {
        encoder: Weak::new(),
        kbps,
        input: input.clone(),
        can_input,
        generation: None,
    };
    (
        Source {
            active,
            input,
            current: None,
            display,
            surface,
            last_check: Instant::now(),
        },
        encoder,
    )
}

#[derive(Clone, Default)]
pub(super) struct Input(Arc<Mutex<Keys>>);

impl Input {
    fn lock(&self) -> std::sync::MutexGuard<'_, Keys> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn deactivate(&self) -> u64 {
        self.lock().deactivate()
    }
}

#[derive(Default)]
struct Keys {
    generation: u64,
    surface: Option<Surface>,
    refresh: bool,
    revoked: bool,
    held: BTreeSet<u16>,
    buttons: BTreeSet<i32>,
    wheel: WheelRemainder,
    x: u16,
    y: u16,
}

impl Keys {
    fn invalidate_surface(&mut self) {
        self.surface = None;
        self.refresh = true;
        self.release();
    }

    fn deactivate(&mut self) -> u64 {
        self.surface = None;
        self.refresh = false;
        self.release();
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    fn modifiers(&self) -> u64 {
        self.held.iter().fold(0u64, |flags, code| {
            flags
                | match code {
                    56 | 60 => 1 << 17, // Shift
                    59 | 62 => 1 << 18, // Control
                    58 | 61 => 1 << 19, // Option
                    54 | 55 => 1 << 20, // Command
                    _ => 0,
                }
        })
    }

    fn release(&mut self) {
        self.wheel = WheelRemainder::default();
        if self.held.is_empty() && self.buttons.is_empty() {
            return;
        }
        if unsafe { yqm_input() } {
            while let Some(code) = self.held.pop_first() {
                unsafe { yqm_key(code, false, self.modifiers()) };
            }
            while let Some(button) = self.buttons.pop_first() {
                unsafe { yqm_mouse(2, button, self.x, self.y, 0, 0, 0) };
            }
        }
        self.held.clear();
        self.buttons.clear();
    }

    fn mouse(&mut self, action: i32, button: i32, x: u16, y: u16, dx: i32, dy: i32) {
        self.x = x;
        self.y = y;
        unsafe { yqm_mouse(action, button, x, y, dx, dy, self.modifiers()) };
    }
}

impl InputInjector for Input {
    fn inject(&mut self, event: &InputKind) -> Result<(), PlatformError> {
        self.inject_for_receipt(event).map(drop)
    }

    fn inject_for_receipt(&mut self, event: &InputKind) -> Result<bool, PlatformError> {
        use InputKind::*;
        let mut keys = self.lock();
        let Some(surface) = keys.surface else {
            return Ok(false);
        };
        if !unsafe { yqm_screen() && yqm_input() } {
            keys.surface = None;
            keys.revoked = true;
            keys.release();
            return Ok(false);
        }
        // The Quartz coordinate space may change before the next capture
        // poll. Block input until the new geometry has a fresh keyframe.
        if Surface::current() != surface {
            keys.invalidate_surface();
            return Ok(false);
        }
        match *event {
            KeyDown { scan, extended } | KeyUp { scan, extended } => {
                let Some(code) = keycode(scan, extended) else {
                    return Ok(false);
                };
                let down = matches!(event, KeyDown { .. });
                if down {
                    keys.held.insert(code);
                } else if !keys.held.remove(&code) {
                    return Ok(false);
                }
                unsafe { yqm_key(code, down, keys.modifiers()) };
            }
            MouseMove { x, y } => {
                let button = keys.buttons.first().copied().unwrap_or(-1);
                keys.mouse(0, button, x, y, 0, 0);
            }
            MouseButton { button, down, x, y } => {
                let id = button as i32;
                if down {
                    keys.buttons.insert(id);
                } else if !keys.buttons.remove(&id) {
                    return Ok(false);
                }
                keys.mouse(if down { 1 } else { 2 }, id, x, y, 0, 0);
            }
            Wheel { dx, dy, x, y } => {
                let Some((horizontal, vertical)) = keys.wheel.lines(dx, dy) else {
                    return Ok(false);
                };
                keys.mouse(3, -1, x, y, horizontal, vertical);
            }
            Text(ref text) => {
                if text.is_empty() {
                    return Ok(false);
                }
                for ch in text.chars() {
                    let mut units = [0; 2];
                    let encoded = ch.encode_utf16(&mut units);
                    unsafe { yqm_text(encoded.as_ptr(), encoded.len()) };
                }
            }
            ReleaseAll => keys.release(),
            PointerMode { .. } | MouseRel { .. } | GamepadState { .. } => return Ok(false),
        }
        Ok(true)
    }
    fn release_all(&mut self) -> Result<(), PlatformError> {
        self.lock().release();
        Ok(())
    }
}

/// One serialized setup worker, even if the peer rapidly toggles pause.
/// Pausing invalidates in-flight work and releases input synchronously.
pub(super) struct Desktop {
    active: watch::Sender<Option<u64>>,
    pub input: Input,
    pub can_input: bool,
    permission_monitor: Option<tokio::task::JoinHandle<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl Desktop {
    pub async fn new(session: Arc<ControlledSession>, state: Arc<AppState>) -> Self {
        // Bind the desktop when advertising capabilities, not on the first
        // unpause: the user may have switched primary displays in between.
        let initial_display = display();
        let bits = features(initial_display.is_some());
        let can_input =
            session.granted() == permission::CONTROL && bits & protocol::FEATURE_MAC_INPUT != 0;
        let (active, mut rx) = watch::channel(None);
        let input = Input::default();
        let target = input.clone();
        // Advertise only after run_controlled_session subscribed. Otherwise an
        // immediate unpause can be lost between Welcome and the first listener.
        let _ = session
            .send_control(ControlMessage::Features { flags: bits })
            .await;
        // Never regain a permission within a session. Check even when idle
        // so the controller gets the read-only update without sending a key.
        let permission_monitor = can_input.then(|| {
            let session = Arc::clone(&session);
            let input = input.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    let revoked = input.lock().revoked;
                    if revoked || !unsafe { yqm_input() } {
                        {
                            let mut keys = input.lock();
                            keys.surface = None;
                            keys.revoked = true;
                            keys.release();
                        }
                        let _ = session
                            .send_control(ControlMessage::Features {
                                flags: bits & !protocol::FEATURE_MAC_INPUT,
                            })
                            .await;
                        break;
                    }
                }
            })
        });
        let capture_monitor = permission_monitor.as_ref().map(|m| m.abort_handle());
        let capture_active = active.clone();
        let task = tokio::spawn(async move {
            while rx.changed().await.is_ok() {
                if rx.borrow().is_none() {
                    continue;
                }
                if bits & protocol::FEATURE_MAC_SCREEN == 0
                    || session.negotiated_codec() != Codec::H264
                {
                    continue;
                }
                // Sample once at first unpause. The physical-interface check
                // excludes configured GNB peers, including custom subnets.
                let kbps = desktop_bitrate(session.selected_peer_addr(), |addr| {
                    crate::intranet::is_physical_peer(&state, addr)
                });
                let opened = initial_display
                    .map(|initial| open(capture_active, target.clone(), can_input, initial, kbps));
                let cfg = SenderConfig {
                    codec: Codec::H264,
                    bitrate_kbps: kbps,
                    keyframe_interval: 60,
                    max_fps: 30,
                    adapt: AdaptMode::V2,
                    rebuild_shrinks_frames: false,
                    ..SenderConfig::default()
                };
                let pipeline = opened.and_then(|(capture, encoder)| {
                    run_sender(Arc::clone(&session), capture, encoder, cfg).ok()
                });
                if let Some(sender) = pipeline
                    && let Err(error) = sender.join().await
                {
                    tracing::warn!(%error, "Mac desktop pipeline stopped");
                }
                target.deactivate();
                if let Some(monitor) = &capture_monitor {
                    monitor.abort();
                }
                let current = features(display().is_some());
                let flags = if current & protocol::FEATURE_MAC_SCREEN == 0 {
                    current
                } else {
                    current | protocol::FEATURE_MAC_UNAVAILABLE
                };
                let _ = session
                    .send_control(ControlMessage::Features {
                        flags: flags & !protocol::FEATURE_MAC_INPUT,
                    })
                    .await;
                break;
            }
        });
        Self {
            active,
            input,
            can_input,
            permission_monitor,
            task,
        }
    }

    pub fn pause(&self, paused: bool) {
        if self.active.borrow().is_none() == paused {
            return;
        }
        let generation = self.input.deactivate();
        self.active.send_replace((!paused).then_some(generation));
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.input.deactivate();
        self.active.send_replace(None);
        if let Some(monitor) = &self.permission_monitor {
            monitor.abort();
        }
        self.task.abort();
    }
}

#[test]
fn input_without_an_active_surface_does_not_issue_receipts() {
    let mut input: Box<dyn InputInjector> = Box::new(Input::default());
    let event = InputKind::Text("中".into());
    assert!(!input.inject_for_receipt(&event).unwrap());
}

#[test]
fn only_physical_lan_raises_the_mac_adaptive_ceiling() {
    use yq_core::media::adapt::{AdaptConfig, AdaptController, Report};
    let lan = "192.168.1.9:4567".parse().unwrap();
    let physical = |addr| addr == lan;
    assert_eq!(desktop_bitrate(None, |_| unreachable!()), 4_000);
    assert_eq!(desktop_bitrate(Some(lan), |_| false), 4_000);
    for addr in ["10.199.0.2:4567", "172.19.0.2:4567", "8.8.8.8:4567"] {
        assert_eq!(
            desktop_bitrate(Some(addr.parse().unwrap()), physical),
            4_000
        );
    }
    let local = "127.0.0.1:4567".parse().unwrap();
    assert_eq!(desktop_bitrate(Some(local), |_| true), 4_000);
    let bitrate_kbps = desktop_bitrate(Some(lan), physical);
    assert_eq!(bitrate_kbps, 24_000);
    let mut adapt = AdaptController::new(AdaptConfig {
        bitrate_kbps,
        scaled_rebuild: false,
    });
    for tick in 0..=100 {
        let d = adapt.step(&Report {
            now_ns: tick * 100_000_000,
            written: tick * 3,
            received: tick * 3,
            written_bytes: tick * 300_000,
            completed_bytes: tick * 300_000,
            source_fps: 30,
            rtt_ns: 2_000_000,
            ..Default::default()
        });
        assert!(d.bitrate_kbps <= bitrate_kbps);
    }
    assert_eq!(adapt.decision_now().bitrate_kbps, bitrate_kbps);
}
