//! The wgpu + Slint present path: decoded NV12 frames are converted to RGBA
//! on the D3D11 render GPU and displayed inside a Slint window rendered by
//! Slint's own wgpu-30 renderer.
//!
//! Frame import routes, tried in this order once at startup:
//! 1. `wgpu-hal` D3D12 `texture_from_raw`: the converted frame goes into a
//!    D3D11 texture created with `MISC_SHARED | MISC_SHARED_NTHANDLE`; the
//!    NT handle is opened on wgpu's own D3D12 device and the resulting
//!    `ID3D12Resource` is wrapped into a wgpu texture that Slint samples
//!    directly (zero copy).
//! 2. CPU fallback: the frame is read back to the CPU and re-uploaded with
//!    `Queue::write_texture` (`zero_copy = false`).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slint::wgpu_30::{WGPUConfiguration, wgpu};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE,
    D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE, IDXGIResource1,
};
use windows::core::{Interface, PCWSTR};
// The `windows` major wgpu-hal (inside slint's wgpu) builds against; the
// hal import route's D3D12 calls must use these exact types.
use windows_d3d12::Win32::Foundation as w62_foundation;
use windows_d3d12::Win32::Graphics::Direct3D12 as w62_d3d12;
use windows_d3d12::Win32::Graphics::Dxgi as w62_dxgi;

use crate::color::ColorConverter;
use crate::d3d11::{self, Gpu};
use crate::gpu_wait::gpu_flush_and_wait;

// The generated Slint component (`MainWindow` from ui/spike.slint).
slint::include_modules!();

/// Title of the presenter's Slint window; also the key `screenshot` uses to
/// find its HWND among this process's windows.
const WINDOW_TITLE: &str = "YQdesk media-loop present";

/// How frames reach wgpu.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImportRoute {
    /// Shared NT handle opened on wgpu's D3D12 device (zero copy).
    HalDx12Shared,
    /// CPU readback + `Queue::write_texture` upload.
    CpuReadbackUpload,
}

/// Message sent from the presenting (media) thread to the Slint UI thread.
enum UiMsg {
    /// Show this wgpu texture as the frame image.
    Frame(wgpu::Texture),
    /// Update the stats overlay text.
    Stats(String),
    /// Hide the window and leave the event loop.
    Shutdown,
}

pub struct WgpuSlintPresenter {
    width: u32,
    height: u32,
    zero_copy: bool,
    route: ImportRoute,
    /// Why the route ended up as it did (the concrete error of the route
    /// that was tried first and failed), for the report notes.
    route_detail: String,

    // D3D11 side (render GPU).
    d3d11_device: ID3D11Device,
    d3d11_context: ID3D11DeviceContext,
    adapter: windows::Win32::Graphics::Dxgi::DXGI_ADAPTER_DESC1,
    converter: ColorConverter,

    // wgpu side.
    wgpu_device: wgpu::Device,
    wgpu_queue: wgpu::Queue,

    // Route state, per route:
    /// HalDx12Shared: the D3D11 shared RGBA targets the converter writes
    /// into (ping-pong pair).
    shared_rgba: Option<[ID3D11Texture2D; 2]>,
    /// HalDx12Shared: the same memory as wgpu textures Slint samples.
    imported: Option<[wgpu::Texture; 2]>,
    /// CpuReadbackUpload: D3D11 RGBA render target + staging readback.
    stage_rgba: Option<ID3D11Texture2D>,
    /// CpuReadbackUpload: the wgpu texture `write_texture` fills.
    wgpu_tex: Option<wgpu::Texture>,

    next_buffer: usize,

    // UI plumbing.
    tx: Sender<UiMsg>,
    closed: Arc<AtomicBool>,
    /// The UI thread's failure message, if it failed (read when `closed`
    /// is observed so the real cause reaches the caller).
    ui_error: Arc<Mutex<Option<String>>>,
    ui_thread: Option<std::thread::JoinHandle<()>>,
}

impl WgpuSlintPresenter {
    pub fn new(gpu: &Gpu, width: u32, height: u32) -> Result<Self, String> {
        let converter = ColorConverter::new(gpu).map_err(|e| format!("ColorConverter: {e}"))?;

        // Slint must render with the same wgpu device we feed textures into,
        // on the same physical GPU as the D3D11 render device, on the DX12
        // backend (the hal import route is DX12-only). Manual configuration
        // pins all three.
        let (instance, adapter, wgpu_device, wgpu_queue) = create_wgpu_manual(&gpu.adapter)?;

        // Route 1: shared NT handle -> wgpu-hal D3D12 texture_from_raw.
        let route1 =
            try_import_route_hal_dx12(&gpu.device, &wgpu_device, &wgpu_queue, width, height);
        let (route, route_detail, shared_rgba, imported, stage_rgba, wgpu_tex, zero_copy) =
            match route1 {
                Ok((shared, imported)) => (
                    ImportRoute::HalDx12Shared,
                    String::new(),
                    Some(shared),
                    Some(imported),
                    None,
                    None,
                    true,
                ),
                Err(err) => {
                    println!("present: hal-dx12 import route unavailable: {err}");
                    println!("present: falling back to CPU readback + write_texture upload");
                    let stage = crate::present::create_rgba_texture(
                        &gpu.device,
                        width,
                        height,
                        D3D11_BIND_RENDER_TARGET,
                        windows::Win32::Graphics::Direct3D11::D3D11_RESOURCE_MISC_FLAG(0),
                    )
                    .map_err(|e| format!("create stage RGBA texture: {e}"))?;
                    let tex = wgpu_device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("present-cpu-upload"),
                        size: wgpu::Extent3d {
                            width,
                            height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        usage: wgpu::TextureUsages::COPY_DST
                            | wgpu::TextureUsages::TEXTURE_BINDING
                            | wgpu::TextureUsages::RENDER_ATTACHMENT,
                        view_formats: &[],
                    });
                    (
                        ImportRoute::CpuReadbackUpload,
                        err,
                        None,
                        None,
                        Some(stage),
                        Some(tex),
                        false,
                    )
                }
            };

        // UI thread: owns the Slint component and the event loop (Slint
        // enables winit's any-thread event loop on Windows).
        let (tx, rx) = channel::<UiMsg>();
        let closed = Arc::new(AtomicBool::new(false));
        let started = Arc::new(AtomicBool::new(false));
        let ui_error = Arc::new(Mutex::new(None));
        let ui_thread = spawn_ui(
            instance,
            adapter,
            wgpu_device.clone(),
            wgpu_queue.clone(),
            rx,
            (width, height),
            Arc::clone(&closed),
            Arc::clone(&started),
            Arc::clone(&ui_error),
        );

        // Wait for the window to be shown (or the thread to fail) so the
        // first present() lands on a visible window.
        let deadline = Instant::now() + Duration::from_secs(15);
        while !started.load(Ordering::SeqCst) {
            if closed.load(Ordering::SeqCst) {
                let err = ui_error
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| "UI thread exited early".to_string());
                return Err(err);
            }
            if Instant::now() >= deadline {
                // Bring the (possibly late) UI thread down so no window is
                // left behind.
                let _ = tx.send(UiMsg::Shutdown);
                let _ = ui_thread.join();
                return Err("Slint window did not come up within 15s".to_string());
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        Ok(Self {
            width,
            height,
            zero_copy,
            route,
            route_detail,
            d3d11_device: gpu.device.clone(),
            d3d11_context: gpu.context.clone(),
            adapter: gpu.adapter,
            converter,
            wgpu_device,
            wgpu_queue,
            shared_rgba,
            imported,
            stage_rgba,
            wgpu_tex,
            next_buffer: 0,
            tx,
            closed,
            ui_error,
            ui_thread: Some(ui_thread),
        })
    }

    /// Converts `nv12` to RGBA on the D3D11 device, gets it into wgpu
    /// through the selected import route, and hands the wgpu texture to the
    /// Slint UI thread for display.
    pub fn present(
        &mut self,
        nv12: &ID3D11Texture2D,
    ) -> Result<crate::present::PresentTiming, String> {
        if self.closed.load(Ordering::SeqCst) {
            let detail = self
                .ui_error
                .lock()
                .unwrap()
                .clone()
                .map(|e| format!(" ({e})"))
                .unwrap_or_default();
            return Err(format!("present window closed{detail}"));
        }
        let buf = self.next_buffer;
        self.next_buffer = 1 - buf;
        let t0 = Instant::now();
        match self.route {
            ImportRoute::HalDx12Shared => {
                // Serialize against Slint's previous wgpu render of the
                // other ping-pong buffer before D3D11 overwrites it.
                self.wgpu_device
                    .poll(wgpu::PollType::wait_indefinitely())
                    .map_err(|e| format!("wgpu poll: {e}"))?;
                let shared = self.shared_rgba.as_ref().unwrap();
                self.converter
                    .nv12_to_bgra(
                        &self.d3d11_context,
                        nv12,
                        &shared[buf],
                        self.width,
                        self.height,
                    )
                    .map_err(|e| format!("nv12->rgba blt: {e}"))?;
                // The Blt must be complete on the GPU before Slint samples
                // the shared texture (no cross-device fence in this spike;
                // the CPU-side flush is the barrier).
                gpu_flush_and_wait(&self.d3d11_context).map_err(|e| format!("d3d11 flush: {e}"))?;
            }
            ImportRoute::CpuReadbackUpload => {
                let stage = self.stage_rgba.as_ref().unwrap();
                self.converter
                    .nv12_to_bgra(&self.d3d11_context, nv12, stage, self.width, self.height)
                    .map_err(|e| format!("nv12->rgba blt: {e}"))?;
                // `readback_bytes` Maps a staging copy, which blocks until
                // the Blt above has completed.
                let bytes =
                    d3d11::readback_bytes(&self.d3d11_context, stage, self.width * 4, self.height)
                        .map_err(|e| format!("rgba readback: {e}"))?;
                let tex = self.wgpu_tex.as_ref().unwrap();
                self.wgpu_queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: tex,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    &bytes,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(self.width * 4),
                        rows_per_image: Some(self.height),
                    },
                    wgpu::Extent3d {
                        width: self.width,
                        height: self.height,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }
        let import_or_upload_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let t1 = Instant::now();
        let tex = match self.route {
            ImportRoute::HalDx12Shared => self.imported.as_ref().unwrap()[buf].clone(),
            ImportRoute::CpuReadbackUpload => self.wgpu_tex.as_ref().unwrap().clone(),
        };
        self.tx
            .send(UiMsg::Frame(tex))
            .map_err(|_| "Slint UI thread is gone".to_string())?;
        let submit_ms = t1.elapsed().as_secs_f64() * 1000.0;

        Ok(crate::present::PresentTiming {
            zero_copy: self.zero_copy,
            import_or_upload_ms,
            submit_ms,
        })
    }

    /// True while the presenter's window is still open. The Slint event
    /// loop pumps itself on the UI thread; this only reports its state.
    pub fn pump_events(&mut self) -> bool {
        !self.closed.load(Ordering::SeqCst)
    }

    /// Updates the overlay text (send-only, rendered by the UI thread).
    pub fn set_stats(&self, stats: String) {
        let _ = self.tx.send(UiMsg::Stats(stats));
    }

    /// The selected frame import route.
    pub fn import_route(&self) -> ImportRoute {
        self.route
    }

    /// The concrete error that disqualified the first-choice route (empty
    /// when the hal route worked).
    pub fn route_detail(&self) -> String {
        self.route_detail.clone()
    }

    /// Captures the presenter's own window through WGC and stores it as a
    /// PNG at `path`.
    pub fn screenshot(&self, path: &Path) -> Result<(), String> {
        let gpu = Gpu {
            device: self.d3d11_device.clone(),
            context: self.d3d11_context.clone(),
            adapter: self.adapter,
        };
        let hwnd = crate::capture_window::find_window_by_title(WINDOW_TITLE)
            .ok_or_else(|| format!("no window titled {WINDOW_TITLE:?}"))?;
        let tex = crate::capture_window::capture_window(&gpu, hwnd, Duration::from_secs(5))?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut desc) };
        let bytes = d3d11::readback_bytes(&self.d3d11_context, &tex, desc.Width * 4, desc.Height)
            .map_err(|e| format!("screenshot readback: {e}"))?;

        // The capture is BGRA; the PNG encoder wants RGBA.
        let mut rgba = vec![0u8; bytes.len()];
        for (src, dst) in bytes.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }
        let img = image::RgbaImage::from_raw(desc.Width, desc.Height, rgba)
            .ok_or_else(|| "screenshot buffer size mismatch".to_string())?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("create screenshot dir: {e}"))?;
            }
        }
        img.save_with_format(path, image::ImageFormat::Png)
            .map_err(|e| format!("png save: {e}"))?;
        Ok(())
    }
}

impl Drop for WgpuSlintPresenter {
    fn drop(&mut self) {
        // Close the window and stop the event loop, then wait for the UI
        // thread so nothing outlives the presenter.
        let _ = self.tx.send(UiMsg::Shutdown);
        if let Some(handle) = self.ui_thread.take() {
            let _ = handle.join();
        }
    }
}

/// Creates the wgpu (instance, adapter, device, queue) Slint will render
/// with: DX12 backend, on the adapter whose DXGI LUID matches the render
/// GPU `render_adapter` was created on.
fn create_wgpu_manual(
    render_adapter: &windows::Win32::Graphics::Dxgi::DXGI_ADAPTER_DESC1,
) -> Result<(wgpu::Instance, wgpu::Adapter, wgpu::Device, wgpu::Queue), String> {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::DX12;
    let instance = wgpu::Instance::new(desc);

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
        let Ok(desc) = (unsafe { dxgi.GetDesc1() }) else {
            continue;
        };
        if desc.AdapterLuid.LowPart == render_adapter.AdapterLuid.LowPart
            && desc.AdapterLuid.HighPart == render_adapter.AdapterLuid.HighPart
        {
            picked = Some(adapter);
            break;
        }
    }
    let adapter = picked.ok_or_else(|| {
        format!(
            "no DX12 wgpu adapter matches the render GPU LUID \
             (0x{:04x}:0x{:08x})",
            render_adapter.AdapterLuid.HighPart as u32, render_adapter.AdapterLuid.LowPart
        )
    })?;

    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("media-loop present"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        experimental_features: wgpu::ExperimentalFeatures::default(),
        memory_hints: wgpu::MemoryHints::default(),
        trace: wgpu::Trace::Off,
    }))
    .map_err(|e| format!("wgpu request_device: {e}"))?;

    Ok((instance, adapter, device, queue))
}

/// Route 1: creates the D3D11 shared RGBA targets, opens their NT handles
/// on wgpu's D3D12 device and wraps them as wgpu textures. Returns the
/// ping-pong pair (D3D11 side, wgpu side).
fn try_import_route_hal_dx12(
    d3d11_device: &ID3D11Device,
    wgpu_device: &wgpu::Device,
    wgpu_queue: &wgpu::Queue,
    width: u32,
    height: u32,
) -> Result<([ID3D11Texture2D; 2], [wgpu::Texture; 2]), String> {
    // wgpu's D3D12 device, reached through the hal queue's raw command
    // queue (the hal device's raw field is private, the queue's is not).
    // All D3D12 calls here use the windows 0.62 types wgpu-hal is built
    // against; the D3D11 side stays on windows 0.101 and the two sides
    // only exchange raw NT handle values.
    let hal_queue = unsafe { wgpu_queue.as_hal::<wgpu::hal::api::Dx12>() }
        .ok_or_else(|| "wgpu queue is not on the DX12 hal backend".to_string())?;
    let d3d12_queue: &w62_d3d12::ID3D12CommandQueue = hal_queue.as_raw();
    let mut d3d12_device_slot: Option<w62_d3d12::ID3D12Device> = None;
    let hr = unsafe { d3d12_queue.GetDevice(&mut d3d12_device_slot) };
    hr.map_err(|e| format!("ID3D12CommandQueue::GetDevice: {e}"))?;
    let d3d12_device =
        d3d12_device_slot.ok_or_else(|| "GetDevice returned no ID3D12Device".to_string())?;

    let mut d3d11_pair = Vec::new();
    let mut wgpu_pair = Vec::new();
    for _ in 0..2u32 {
        let shared = crate::present::create_rgba_texture(
            d3d11_device,
            width,
            height,
            D3D11_BIND_RENDER_TARGET,
            D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_NTHANDLE,
        )
        .map_err(|e| format!("create shared RGBA: {e}"))?;

        let resource: IDXGIResource1 = shared
            .cast()
            .map_err(|e| format!("cast IDXGIResource1: {e}"))?;
        let handle = unsafe {
            resource.CreateSharedHandle(
                None,
                (DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE).0,
                PCWSTR::null(),
            )
        }
        .map_err(|e| format!("CreateSharedHandle: {e}"))?;

        let mut d3d12_resource_slot: Option<w62_d3d12::ID3D12Resource> = None;
        let hr = unsafe {
            d3d12_device
                .OpenSharedHandle(w62_foundation::HANDLE(handle.0), &mut d3d12_resource_slot)
        };
        let open_err = hr.err().map(|e| e.to_string());
        let d3d12_resource = d3d12_resource_slot;
        unsafe {
            let _ = CloseHandle(handle);
        }
        let d3d12_resource = d3d12_resource.ok_or_else(|| {
            open_err.unwrap_or_else(|| "OpenSharedHandle returned no resource".to_string())
        })?;

        // Wrap the D3D12 resource as a wgpu texture. The hal device guard
        // must live across the call.
        // SAFETY: `d3d12_resource` was created on `wgpu_device`'s D3D12
        // device and stays alive as long as the imported texture is held.
        let imported = unsafe {
            let _hal_device = wgpu_device
                .as_hal::<wgpu::hal::api::Dx12>()
                .ok_or_else(|| "wgpu device is not on the DX12 hal backend".to_string())?;
            let hal_texture = wgpu::hal::dx12::Device::texture_from_raw(
                d3d12_resource,
                wgpu::TextureFormat::Rgba8Unorm,
                wgpu::TextureDimension::D2,
                wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                1,
                1,
            );
            let desc = wgpu::TextureDescriptor {
                label: Some("present-shared-import"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            };
            wgpu_device.create_texture_from_hal::<wgpu::hal::api::Dx12>(
                hal_texture,
                &desc,
                wgpu::TextureUses::UNINITIALIZED,
            )
        };

        d3d11_pair.push(shared);
        wgpu_pair.push(imported);
    }

    let [a, b]: [ID3D11Texture2D; 2] = d3d11_pair.try_into().expect("two shared buffers");
    let [c, d]: [wgpu::Texture; 2] = wgpu_pair.try_into().expect("two imported buffers");
    Ok(([a, b], [c, d]))
}

/// Spawns the Slint UI thread: backend selection, component creation, the
/// 1 ms message-drain timer, and the event loop itself.
#[allow(clippy::too_many_arguments)]
fn spawn_ui(
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    rx: Receiver<UiMsg>,
    size: (u32, u32),
    closed: Arc<AtomicBool>,
    started: Arc<AtomicBool>,
    ui_error: Arc<Mutex<Option<String>>>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("slint-ui".to_string())
        .spawn(move || {
            let fail = |msg: String| {
                eprintln!("media-loop present: UI thread failed: {msg}");
                *ui_error.lock().unwrap() = Some(msg);
                closed.store(true, Ordering::SeqCst);
                started.store(true, Ordering::SeqCst);
            };
            let setup = (|| -> Result<(), String> {
                slint::BackendSelector::new()
                    .require_wgpu_30(WGPUConfiguration::Manual {
                        instance,
                        adapter,
                        device,
                        queue,
                    })
                    .select()
                    .map_err(|e| format!("BackendSelector::select: {e}"))?;

                let ui = MainWindow::new().map_err(|e| format!("MainWindow::new: {e}"))?;
                ui.set_win_w(size.0 as f32);
                ui.set_win_h(size.1 as f32);
                ui.set_stats(format!("{}x{} starting", size.0, size.1).into());
                {
                    let closed = Arc::clone(&closed);
                    ui.window().on_close_requested(move || {
                        eprintln!("media-loop present: window close requested");
                        closed.store(true, Ordering::SeqCst);
                        let _ = slint::quit_event_loop();
                        slint::CloseRequestResponse::HideWindow
                    });
                }
                ui.show().map_err(|e| format!("show: {e}"))?;
                started.store(true, Ordering::SeqCst);

                // The media thread delivers frames through the channel; the
                // timer keeps only the newest and applies it on this (the UI)
                // thread, where `Image::try_from` must run.
                let weak = ui.as_weak();
                let timer = slint::Timer::default();
                timer.start(
                    slint::TimerMode::Repeated,
                    Duration::from_millis(1),
                    move || {
                        let mut last_frame: Option<wgpu::Texture> = None;
                        let mut stats: Option<String> = None;
                        let mut shutdown = false;
                        while let Ok(msg) = rx.try_recv() {
                            match msg {
                                UiMsg::Frame(t) => last_frame = Some(t),
                                UiMsg::Stats(s) => stats = Some(s),
                                UiMsg::Shutdown => shutdown = true,
                            }
                        }
                        if let Some(ui) = weak.upgrade() {
                            if let Some(tex) = last_frame {
                                match slint::Image::try_from(tex) {
                                    Ok(img) => ui.set_frame(img),
                                    Err(e) => {
                                        eprintln!("media-loop present: Image::try_from: {e}")
                                    }
                                }
                            }
                            if let Some(s) = stats {
                                ui.set_stats(s.into());
                            }
                            if shutdown {
                                let _ = ui.hide();
                            }
                        }
                        if shutdown {
                            let _ = slint::quit_event_loop();
                        }
                    },
                );

                slint::run_event_loop().map_err(|e| format!("run_event_loop: {e}"))?;
                Ok(())
            })();

            if let Err(e) = setup {
                fail(e);
            }
            // The timer stops when dropped, which happens when this closure
            // returns.
        })
        .expect("spawn Slint UI thread")
}
