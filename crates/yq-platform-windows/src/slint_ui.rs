//! The UI-thread side of the present path: the wgpu setup Slint renders
//! with, the UI thread spawner, and the Slint [`VideoBridge`]. Ported from
//! the phase 0 `media-loop` spike (`present_wgpu.rs`: `create_wgpu_manual`
//! and the `BackendSelector` configuration in `spawn_ui`), reshaped so the
//! Slint window and the event loop belong to the app or bench tool: their
//! `build` closure runs on the event loop thread and hands back a
//! [`UiHandle`], while the presenter stays on the decode thread.
//!
//! Slint enables winit's any-thread event loop on Windows, so the event
//! loop can run on this spawned thread (the spike's `spawn_ui` relies on
//! the same behavior).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slint::wgpu_30::{WGPUConfiguration, wgpu};
use windows_d3d12::Win32::Graphics::Dxgi as w62_dxgi;

use yq_core::clock::monotonic_ns;
use yq_core::platform::PlatformError;

use crate::gpu::Gpu;
use crate::present::VideoBridge;

/// The wgpu (instance, adapter, device, queue) Slint renders with: the same
/// device the presenter feeds textures into, pinned to the render GPU.
/// All four are `Send + Sync`, so the device/queue can travel from the
/// event loop thread (where `build` sees them) to the decode thread (where
/// the presenter uses them).
pub struct UiGlobals {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

/// The present mode the process's windows present with.
///
/// `Immediate` (unless `YQ_STREAM_PRESENT_MODE=vsync`, see
/// [`requested_present_mode`]) — except the bench's click-scenario window,
/// which asks for the paced mode (see [`present_mode_for`]). With Slint's
/// own `AutoVsync` the wgpu backend takes Fifo on the reference machine,
/// and there a 1920x1080 window presenting 60 frames a second blocks in
/// `present()` for a whole refresh on every frame (15.1 ms p50 with a bare
/// wgpu window; 0.4 ms with `Immediate`). A stream's frames arrive already
/// paced by their source, so that wait only costs a frame of latency
/// (`render_ms` 15-20 instead of 2-3). `Immediate` does not wait for the
/// vertical blank: a window the display scans out directly can tear, one
/// the desktop compositor composes cannot.
///
/// It is what every window but the click scenario's asked for, except on a
/// surface that does not support `Immediate`: wgpu rejects a present mode
/// the adapter does not list (a driver without the tearing feature lists
/// none), so the renderer stays with `AutoVsync` there. That is settled
/// when the first surface is configured; until then this reports the
/// request.
pub fn stream_present_mode() -> wgpu::PresentMode {
    i_slint_renderer_femtovg::wgpu::present_mode()
}

/// Which window of which process asks for its present mode. The bench's
/// controller window serves the stream, first-frame and click scenarios
/// with one role and one window, so the choice is per scenario, not per
/// process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowRole {
    /// The product's stream window (`yq-app-desktop`): its frames arrive
    /// already paced by their source.
    ProductStream,
    /// The bench controller's window in the stream and first-frame
    /// scenarios: its runs are measured under `Immediate` (the baselines
    /// and the gates were taken there) and the compositor note guards them.
    BenchStream,
    /// The bench controller's window in the click scenario: on that
    /// scenario's otherwise quiet desktop the window's own presents are the
    /// only unpaced thing (see [`present_mode_for`]).
    BenchClick,
}

/// The mode the product's stream window asks the renderer for:
/// `YQ_STREAM_PRESENT_MODE=vsync` keeps Slint's mode - a measurement aid,
/// to compare the two with one binary; anything else asks for `Immediate`.
fn requested_present_mode() -> wgpu::PresentMode {
    present_mode_for(
        WindowRole::ProductStream,
        std::env::var("YQ_STREAM_PRESENT_MODE").ok().as_deref(),
    )
}

/// Pure decision for a window's present mode from its [`WindowRole`] and
/// the `YQ_STREAM_PRESENT_MODE` setting. The click scenario's window always
/// asks for `AutoVsync`, whatever the setting says: that scenario's desktop
/// is otherwise quiet (the pad repaints ~2 times a second), so the window's
/// own `Immediate` presents can feed the compositor past the refresh rate
/// and void the run (the first click run: 67 compositions in one second on
/// a 60 Hz display, the `compositor: UNPACED` note). Every other window —
/// the product's stream window and the bench's stream and first-frame
/// windows — keeps the setting's decision, `Immediate` unless `vsync`,
/// unchanged: their runs are measured under `Immediate` (the baselines and
/// gates were taken there) and their compositor note guards them too (a
/// loop that outruns the refresh voids those runs equally).
fn present_mode_for(role: WindowRole, setting: Option<&str>) -> wgpu::PresentMode {
    match role {
        WindowRole::BenchClick => wgpu::PresentMode::AutoVsync,
        WindowRole::BenchStream | WindowRole::ProductStream => present_mode_from_setting(setting),
    }
}

/// Pure decision for [`requested_present_mode`] from the setting's value.
fn present_mode_from_setting(value: Option<&str>) -> wgpu::PresentMode {
    match value {
        Some("vsync") => wgpu::PresentMode::AutoVsync,
        _ => wgpu::PresentMode::Immediate,
    }
}

/// Creates the wgpu (instance, adapter, device, queue) Slint will render
/// with: DX12 backend, on the adapter whose DXGI LUID matches the render
/// GPU `gpu` was created on. Slint must render with the same device the
/// presenter feeds textures into, on the same physical GPU, on the DX12
/// backend (the hal import route is DX12-only); the manual configuration
/// pins all three.
///
/// Also asks for the present mode every surface of the process is
/// configured with ([`requested_present_mode`]): this is the one place that
/// runs before the first window exists, and Slint reads the mode when it
/// configures a surface.
pub fn create_wgpu_manual(gpu: &Gpu) -> Result<UiGlobals, PlatformError> {
    create_wgpu_manual_with_present_mode(gpu, requested_present_mode())
}

/// [`create_wgpu_manual`] with the present-mode request named instead of
/// read from the setting: the bench's click-scenario window asks for the
/// paced one (see [`present_mode_for`]).
fn create_wgpu_manual_with_present_mode(
    gpu: &Gpu,
    present_mode: wgpu::PresentMode,
) -> Result<UiGlobals, PlatformError> {
    i_slint_renderer_femtovg::wgpu::set_present_mode(present_mode);
    let mut instance_desc = wgpu::InstanceDescriptor::new_without_display_handle();
    instance_desc.backends = wgpu::Backends::DX12;
    let instance = wgpu::Instance::new(instance_desc);

    let mut picked: Option<wgpu::Adapter> = None;
    let adapters = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::DX12));
    for adapter in adapters {
        // SAFETY: the hal adapter guard is only read here; wgpu keeps the
        // adapter alive through `picked`.
        let guard = unsafe { adapter.as_hal::<wgpu::hal::api::Dx12>() };
        let Some(guard) = guard else { continue };
        // The hal adapter's DXGI interface is from the windows 0.62 crate
        // (wgpu-hal's); its LUID is compared field-wise against the render
        // GPU's, which comes from the 0.101 crate.
        let dxgi: &w62_dxgi::IDXGIAdapter3 = guard.as_raw();
        let Ok(adapter_desc) = (unsafe { dxgi.GetDesc1() }) else {
            continue;
        };
        if adapter_desc.AdapterLuid.LowPart == gpu.adapter.AdapterLuid.LowPart
            && adapter_desc.AdapterLuid.HighPart == gpu.adapter.AdapterLuid.HighPart
        {
            picked = Some(adapter);
            break;
        }
    }
    let adapter = picked.ok_or_else(|| {
        PlatformError::Other(format!(
            "no DX12 wgpu adapter matches the render GPU LUID \
             (0x{:04x}:0x{:08x})",
            gpu.adapter.AdapterLuid.HighPart as u32, gpu.adapter.AdapterLuid.LowPart
        ))
    })?;

    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("yqdesk present"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        experimental_features: wgpu::ExperimentalFeatures::default(),
        memory_hints: wgpu::MemoryHints::default(),
        trace: wgpu::Trace::Off,
    }))
    .map_err(|e| PlatformError::Other(format!("wgpu request_device: {e}")))?;

    Ok(UiGlobals {
        instance,
        adapter,
        device,
        queue,
    })
}

/// What the UI thread built: the component (or window) the app created in
/// its `build` closure. [`UiThread::shutdown`] runs `shutdown` on the event
/// loop thread, so it may touch Slint UI objects. Slint components are not
/// `Send`, so a handle cannot own one - keep the component's `slint::Weak`
/// (which is `Send`) instead: while the window is visible, Slint holds the
/// strong reference that keeps the component alive, and `shutdown` upgrades
/// the weak handle on the event loop thread.
pub trait UiHandle: Send {
    fn shutdown(&self);
}

/// A handle to the UI thread spawned by [`spawn_ui_thread`]. The owner
/// stops it with [`UiThread::shutdown`] + [`UiThread::join`]; dropping the
/// handle also triggers shutdown so timeout/error paths never leak the thread.
pub struct UiThread {
    shutdown_requested: Arc<AtomicBool>,
    handle_slot: Arc<Mutex<Option<Box<dyn UiHandle>>>>,
    started: Arc<AtomicBool>,
    /// The UI thread's failure message, if it failed (read when `started`
    /// is observed so the real cause reaches the caller).
    failure: Arc<Mutex<Option<String>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl UiThread {
    /// Blocks until the UI thread has set up Slint and run `build` (or
    /// failed, or exited early). Returns the UI thread's error message on
    /// failure.
    pub fn wait_started(&self, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.started.load(Ordering::SeqCst) {
                return match self
                    .failure
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone()
                {
                    Some(msg) => Err(msg),
                    None => Ok(()),
                };
            }
            match self.thread.as_ref() {
                Some(thread) if !thread.is_finished() => {}
                _ => {
                    // Exited (or panicked) without ever reporting started.
                    return Err(self
                        .failure
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone()
                        .unwrap_or_else(|| "Slint UI thread exited before starting".to_string()));
                }
            }
            if Instant::now() >= deadline {
                return Err("Slint UI thread did not come up in time".to_string());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Asks the UI thread to run the [`UiHandle`]'s `shutdown` and leave
    /// the event loop. Safe to call more than once; a UI thread that
    /// already exited ignores this.
    pub fn shutdown(&self) {
        self.shutdown_requested.store(true, Ordering::SeqCst);
        let slot = Arc::clone(&self.handle_slot);
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(handle) = slot.lock().unwrap_or_else(|e| e.into_inner()).take() {
                handle.shutdown();
            }
            let _ = slint::quit_event_loop();
        });
    }

    /// Waits for the UI thread to finish, returning its failure message if
    /// it failed. Sends a shutdown first, so an owner that forgot
    /// [`UiThread::shutdown`] does not hang forever.
    pub fn join(mut self) -> Result<(), String> {
        self.shutdown();
        let Some(thread) = self.thread.take() else {
            return Ok(());
        };
        thread
            .join()
            .map_err(|_| "Slint UI thread panicked".to_string())?;
        match self
            .failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            Some(msg) => Err(msg),
            None => Ok(()),
        }
    }
}

impl Drop for UiThread {
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.shutdown();
        }
    }
}

/// Registers wgpu's snatch-lock trace thread-local on the calling thread
/// *before* the first Slint call, by destroying one throwaway buffer (a
/// `SnatchLock` operation).
///
/// Why: Slint keeps the `WGPUConfiguration::Manual` handed to
/// `BackendSelector` (with our device and queue clones) inside its backend,
/// and the backend lives in Slint's own thread-local on this thread —
/// Slint 1.19.1 offers no API to tear that down inside the thread body
/// (`i_slint_core::context::GLOBAL_CONTEXT` is a `thread_local!` OnceCell
/// with no reset). So when this thread exits, the last reference to the
/// wgpu queue is dropped *inside Slint's thread-local destructor*, and the
/// queue's drop path enters wgpu's own thread-local
/// (`wgpu_core::snatch::SNATCH_LOCK_TRACE`, compiled in for debug builds).
/// std destroys thread-locals so that the most recently registered one goes
/// first: without help, wgpu's local (registered at the first render) is
/// already destroyed when Slint's context drops the queue, the access
/// panics ("cannot access a Thread Local Storage value during or after
/// destruction") and — because it happens inside a destructor — aborts the
/// process (exit code 0xc0000409). Evidence: the `bench_loopback`
/// controller child's `RUST_BACKTRACE=1` stack, ending
/// `OnceCell<SlintContext>` dtor → `Rc<SlintContextInner>` → winit
/// `Backend` → `SharedBackendData` → `RequestedGraphicsAPI` → wgpu
/// `Queue` drop → `SnatchLock::read` → `LockTrace::enter` → AccessError.
///
/// Taking one snatch lock *here* registers wgpu's local before Slint's
/// context exists, so at thread exit Slint's local is destroyed first (it
/// drops the queue) while wgpu's local is still accessible. That rests on
/// one fact, not two: std runs a thread's thread-local destructors with the
/// most recently registered one first — an implementation behaviour of this
/// toolchain on Windows, not a documented guarantee (the pre-fix stack above
/// shows it: wgpu's later-registered local died before Slint's). Under the
/// opposite order the probe would not help — wgpu's local would die first
/// and Slint's destructor would hit it again. In release builds the probe is
/// a harmless no-op (`SNATCH_LOCK_TRACE` is compiled out). The regression
/// net for this ordering is `bench_loopback` (every controller child must
/// exit 0) and the `present` test (it spawns and joins the UI thread).
fn register_wgpu_snatch_tls_early(device: &wgpu::Device) {
    let probe = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("yqdesk ui-thread snatch-tls probe"),
        size: 16,
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    probe.destroy();
    drop(probe);
}

/// Spawns the Slint UI thread: it selects the Slint backend with the manual
/// wgpu configuration from [`create_wgpu_manual`], calls `build` on that
/// thread (the component must be created there, where `slint::Image` and
/// the event loop live), and then runs the event loop. Use the returned
/// [`UiThread`] to wait for startup and to stop it.
pub fn spawn_ui_thread<F>(gpu: &Gpu, build: F) -> Result<UiThread, String>
where
    F: FnOnce(&UiGlobals) -> Result<Box<dyn UiHandle>, String> + Send + 'static,
{
    spawn_ui_thread_with_present_mode(gpu, requested_present_mode(), build)
}

/// [`spawn_ui_thread`] with the window's role named (see [`WindowRole`]):
/// the bench's controller role serves the stream, first-frame and click
/// scenarios with one window, and only the click scenario's window presents
/// paced — see [`present_mode_for`].
pub fn spawn_ui_thread_with_role<F>(
    gpu: &Gpu,
    role: WindowRole,
    build: F,
) -> Result<UiThread, String>
where
    F: FnOnce(&UiGlobals) -> Result<Box<dyn UiHandle>, String> + Send + 'static,
{
    spawn_ui_thread_with_present_mode(
        gpu,
        present_mode_for(
            role,
            std::env::var("YQ_STREAM_PRESENT_MODE").ok().as_deref(),
        ),
        build,
    )
}

/// Both spawners' body; only the present-mode request differs.
fn spawn_ui_thread_with_present_mode<F>(
    gpu: &Gpu,
    present_mode: wgpu::PresentMode,
    build: F,
) -> Result<UiThread, String>
where
    F: FnOnce(&UiGlobals) -> Result<Box<dyn UiHandle>, String> + Send + 'static,
{
    let shutdown_requested = Arc::new(AtomicBool::new(false));
    let handle_slot: Arc<Mutex<Option<Box<dyn UiHandle>>>> = Arc::new(Mutex::new(None));
    let started = Arc::new(AtomicBool::new(false));
    let failure = Arc::new(Mutex::new(None));

    let gpu = gpu.clone();
    let thread = std::thread::Builder::new()
        .name("slint-ui".to_string())
        .spawn({
            let shutdown_requested = Arc::clone(&shutdown_requested);
            let handle_slot = Arc::clone(&handle_slot);
            let started = Arc::clone(&started);
            let failure = Arc::clone(&failure);
            move || {
                let fail = |msg: String| {
                    *failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
                    started.store(true, Ordering::SeqCst);
                };
                let setup = (|| -> Result<(), String> {
                    let globals = create_wgpu_manual_with_present_mode(&gpu, present_mode)
                        .map_err(|e| e.to_string())?;
                    // Must run before `BackendSelector::select` creates
                    // Slint's thread-local (see the function's doc).
                    register_wgpu_snatch_tls_early(&globals.device);
                    slint::BackendSelector::new()
                        .require_wgpu_30(WGPUConfiguration::Manual {
                            instance: globals.instance.clone(),
                            adapter: globals.adapter.clone(),
                            device: globals.device.clone(),
                            queue: globals.queue.clone(),
                        })
                        .select()
                        .map_err(|e| format!("BackendSelector::select: {e}"))?;
                    let handle = build(&globals)?;
                    *handle_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
                    started.store(true, Ordering::SeqCst);

                    if shutdown_requested.load(Ordering::SeqCst) {
                        if let Some(handle) =
                            handle_slot.lock().unwrap_or_else(|e| e.into_inner()).take()
                        {
                            handle.shutdown();
                        }
                        return Ok(());
                    }

                    slint::run_event_loop().map_err(|e| format!("run_event_loop: {e}"))?;
                    if let Some(handle) =
                        handle_slot.lock().unwrap_or_else(|e| e.into_inner()).take()
                    {
                        handle.shutdown();
                    }
                    Ok(())
                })();
                if let Err(e) = setup {
                    fail(e);
                }
            }
        })
        .map_err(|e| format!("spawn Slint UI thread: {e}"))?;

    Ok(UiThread {
        shutdown_requested,
        handle_slot,
        started,
        failure,
        thread: Some(thread),
    })
}

/// A frame-confirmation callback, invoked on the event loop thread with the
/// `monotonic_ns()` of the render completion.
type OnRendered = Box<dyn FnOnce(u64) + Send>;

/// The frame-confirmation queue shared between the bridge calls and the
/// rendering notifier.
type PendingRendered = Arc<Mutex<VecDeque<OnRendered>>>;

/// How many `on_rendered` callbacks may wait for their render confirmation
/// at once. While the window is covered or minimized the event loop stops
/// rendering, nothing drains the queue, and the decode path keeps
/// submitting (each frame leaving one boxed callback plus an `Arc` clone,
/// about 6 KB/s); the cap turns that growth into bounded latency.
const PENDING_CAP: usize = 8;

/// A UI-thread callback handed to [`VideoView::new`], shared with the
/// event-loop closures. In a `Mutex` because `dyn Fn + Send` is not `Sync`,
/// so a plain `Arc` would not be shareable without tightening `new`'s
/// bounds; the lock is uncontended - only the event loop thread calls it.
type UiCallback<A> = Arc<Mutex<Box<dyn Fn(A) + Send>>>;

/// Asks the window system to redraw `window` on the event loop's next
/// turn, without Slint's frame throttle. Call it on the event loop thread.
///
/// `slint::Window::request_redraw` goes through the winit backend's
/// throttle (Slint 1.19.1, `TimerBasedFrameThrottle`): a request that
/// arrives while its timer is running is held back until the next tick,
/// and the timer runs for 16 ms at 60 Hz (an integer division of the
/// refresh rate, shorter than a display interval). A stream that delivers
/// a frame every 16.7 ms can stay in a state where every frame lands
/// while the timer runs, and then every frame waits most of an interval
/// before it is drawn: measured 20 ms from submission to render instead
/// of 5, in some runs and not in others - a stream keeps the state it
/// starts in for its whole run. The stream's frame is already paced by
/// its source, so up to the display's refresh rate one redraw per frame
/// is the same work the throttle permits; a faster source would draw
/// more often than the throttle would (each draw is one render pass;
/// presenting still paces at the compositor). Asking winit directly
/// keeps the rendering notifier and the coalescing of requests as they
/// are. Other redraws (the stats overlay, user input) stay on Slint's
/// path. Windows not backed by winit, or without their winit window yet,
/// fall back to Slint's own request.
pub fn request_redraw_now(window: &slint::Window) {
    use slint::winit_030::WinitWindowAccessor;
    if window
        .with_winit_window(|winit_window| winit_window.request_redraw())
        .is_none()
    {
        window.request_redraw();
    }
}

/// The Slint-side [`VideoBridge`]: shows submitted frames on a Slint window
/// and confirms each rendered frame through the window's rendering
/// notifier. The presenter may call it from any thread; everything Slint
/// touching happens inside `slint::invoke_from_event_loop` on the event
/// loop thread, where `slint::Image` must be built and used.
pub struct VideoView {
    /// `on_rendered` callbacks waiting for their render confirmation,
    /// drained on `RenderingState::AfterRendering`. Capped at
    /// [`PENDING_CAP`]: while the event loop is not rendering, submissions
    /// evict the oldest callback instead of growing the queue without
    /// bound; how many were evicted is in `dropped_callbacks`.
    pending: PendingRendered,
    /// How many queued callbacks were dropped uninvoked (queue full), for
    /// the first-drop and every-100th-drop warning.
    dropped_callbacks: Arc<AtomicU64>,
    /// The window's first-render observer, stamped inside the rendering
    /// notifier (see [`VideoView::first_render`]).
    first_render: Arc<AtomicU64>,
    /// Called on the event loop thread with each displayed frame.
    show_frame: UiCallback<slint::Image>,
    set_stats: UiCallback<String>,
}

impl VideoView {
    /// Creates the view for `window`. `show_frame` and `set_stats` run on
    /// the event loop thread (they typically upgrade the component's
    /// `slint::Weak` captured inside them); `show_frame` displays the frame
    /// and asks for its redraw with [`request_redraw_now`]. The rendering
    /// notifier is registered here, once: a second registration on the
    /// same window returns `SetRenderingNotifierError::AlreadySet`.
    pub fn new(
        window: &slint::Window,
        show_frame: impl Fn(slint::Image) + Send + 'static,
        set_stats: impl Fn(String) + Send + 'static,
    ) -> VideoView {
        let pending: PendingRendered = Arc::new(Mutex::new(VecDeque::<OnRendered>::new()));
        let pending_for_notifier = Arc::clone(&pending);
        let first_render = Arc::new(AtomicU64::new(0));
        let first_render_for_notifier = Arc::clone(&first_render);
        let notifier = window.set_rendering_notifier(move |state, _graphics_api| {
            if matches!(state, slint::RenderingState::AfterRendering) {
                // Stamp the FIRST render once (compare_exchange keeps the
                // first winner); the owner waits for this before it treats
                // the window as usable (t0 in the bench).
                let _ = first_render_for_notifier.compare_exchange(
                    0,
                    monotonic_ns(),
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                );
                let mut queue = pending_for_notifier
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                while let Some(on_rendered) = queue.pop_front() {
                    on_rendered(monotonic_ns());
                }
            }
        });
        if let Err(e) = notifier {
            // Without the notifier nothing confirms frames (`take_rendered`
            // starves). The wgpu renderer supports the notifier; this fires
            // on renderers that cannot report render completion.
            tracing::warn!("set_rendering_notifier failed: {e}");
        }
        Self {
            pending,
            dropped_callbacks: Arc::new(AtomicU64::new(0)),
            first_render,
            show_frame: Arc::new(Mutex::new(Box::new(show_frame))),
            set_stats: Arc::new(Mutex::new(Box::new(set_stats))),
        }
    }

    /// A cloneable observer for the window's first render: `0` until the
    /// rendering notifier fired `AfterRendering` for the first time, then
    /// the `monotonic_ns()` of that moment. The notifier is registered
    /// inside [`VideoView::new`], which runs in the UI `build` closure —
    /// before the event loop starts — so no first render can be missed;
    /// hand this out (one slot per window, never a second notifier).
    pub fn first_render(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.first_render)
    }
}

impl VideoBridge for VideoView {
    fn submit_frame(
        &self,
        texture: slint::wgpu_30::wgpu::Texture,
        on_rendered: Box<dyn FnOnce(u64) + Send>,
    ) {
        let pending = Arc::clone(&self.pending);
        let dropped_callbacks = Arc::clone(&self.dropped_callbacks);
        let show_frame = Arc::clone(&self.show_frame);
        // `show_frame` sets the image property and asks for the redraw that
        // renders this frame (through [`request_redraw_now`], not Slint's
        // throttle - see there); frames submitted meanwhile coalesce into
        // it - only the newest is displayed, and all of them settle FIFO
        // with the same render-done timestamp.
        let posted = slint::invoke_from_event_loop(move || {
            let img = match slint::Image::try_from(texture) {
                Ok(img) => img,
                Err(e) => {
                    // The frame is never rendered; dropping the callback
                    // keeps the (submit, done) pairs honest.
                    tracing::warn!("Image::try_from failed, frame dropped: {e}");
                    return;
                }
            };
            let show = show_frame.lock().unwrap_or_else(|e| e.into_inner());
            show(img);
            let mut queue = pending.lock().unwrap_or_else(|e| e.into_inner());
            // The queue is capped: when the event loop stops rendering
            // (window covered or minimized), submissions would otherwise
            // pile up here without bound. The oldest callback is dropped
            // without being called - the receiver already expires its
            // trace after 200 ms, so an unconfirmed pair is expected -
            // with a warning on the first drop and every 100th after.
            if queue.len() >= PENDING_CAP {
                let dropped = dropped_callbacks.fetch_add(1, Ordering::Relaxed) + 1;
                queue.pop_front();
                if dropped == 1 || dropped.is_multiple_of(100) {
                    tracing::warn!(
                        dropped,
                        "render-confirmation queue full; dropping the oldest callback"
                    );
                }
            }
            queue.push_back(on_rendered);
        });
        if let Err(e) = posted {
            tracing::warn!("event loop is gone, frame dropped: {e}");
        }
    }

    fn set_stats(&self, text: String) {
        let set_stats = Arc::clone(&self.set_stats);
        let _ = slint::invoke_from_event_loop(move || {
            let apply = set_stats.lock().unwrap_or_else(|e| e.into_inner());
            apply(text);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{WindowRole, present_mode_for, present_mode_from_setting, wgpu::PresentMode};

    /// Only the `vsync` setting asks for Slint's own mode: no setting, an
    /// empty one and any other word ask for `Immediate`.
    #[test]
    fn only_the_vsync_setting_keeps_slints_present_mode() {
        assert!(matches!(
            present_mode_from_setting(None),
            PresentMode::Immediate
        ));
        assert!(matches!(
            present_mode_from_setting(Some("vsync")),
            PresentMode::AutoVsync
        ));
        assert!(matches!(
            present_mode_from_setting(Some("")),
            PresentMode::Immediate
        ));
        assert!(matches!(
            present_mode_from_setting(Some("fifo")),
            PresentMode::Immediate
        ));
    }

    /// Per scenario (review of fix F4): the click scenario's window
    /// presents paced whatever the setting says — an unpaced window on the
    /// captured desktop fed the compositor past the refresh rate and
    /// voided the first click run. The stream and first-frame scenarios'
    /// window and the product's stream window keep the setting's decision:
    /// their runs are measured under `Immediate` (the baselines and gates
    /// assume it) and their compositor note guards them.
    #[test]
    fn the_click_window_presents_paced_and_every_other_window_keeps_its_setting() {
        // The click scenario: paced, whatever the setting says.
        assert!(matches!(
            present_mode_for(WindowRole::BenchClick, None),
            PresentMode::AutoVsync
        ));
        assert!(matches!(
            present_mode_for(WindowRole::BenchClick, Some("vsync")),
            PresentMode::AutoVsync
        ));
        assert!(matches!(
            present_mode_for(WindowRole::BenchClick, Some("immediate")),
            PresentMode::AutoVsync
        ));
        // The bench's stream and first-frame scenarios: the setting's
        // decision — `Immediate` unless `vsync`.
        assert!(matches!(
            present_mode_for(WindowRole::BenchStream, None),
            PresentMode::Immediate
        ));
        assert!(matches!(
            present_mode_for(WindowRole::BenchStream, Some("vsync")),
            PresentMode::AutoVsync
        ));
        // The product's stream window: unchanged.
        assert!(matches!(
            present_mode_for(WindowRole::ProductStream, None),
            PresentMode::Immediate
        ));
        assert!(matches!(
            present_mode_for(WindowRole::ProductStream, Some("vsync")),
            PresentMode::AutoVsync
        ));
        assert!(matches!(
            present_mode_for(WindowRole::ProductStream, Some("")),
            PresentMode::Immediate
        ));
        assert!(matches!(
            present_mode_for(WindowRole::ProductStream, Some("fifo")),
            PresentMode::Immediate
        ));
    }
}
