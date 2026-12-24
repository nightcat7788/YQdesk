//! The Slint present path: decoded NV12 frames are converted to RGBA on the
//! D3D11 render GPU and handed to Slint's wgpu renderer through a shared
//! D3D texture (no CPU round trip when the driver allows it). Ported from
//! the phase 0 `media-loop` spike (`present_wgpu.rs`: `try_import_route_hal_dx12`
//! and the NV12->RGBA->shared-texture first half of `present`), reshaped so
//! the UI thread lives in the app or bench tool: the presenter runs on the
//! decode thread and reaches the window only through the [`VideoBridge`].
//!
//! Frame import routes, tried in this order once at construction:
//! 1. [`ImportRoute::HalDx12Shared`] - the converted frame goes into a D3D11
//!    texture created with `MISC_SHARED | MISC_SHARED_NTHANDLE`; the NT
//!    handle is opened on wgpu's own D3D12 device and the resulting
//!    `ID3D12Resource` is wrapped into a wgpu texture that Slint samples
//!    directly (zero copy).
//! 2. [`ImportRoute::CpuReadbackUpload`] - the frame is read back to the CPU
//!    and re-uploaded with `Queue::write_texture`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use slint::wgpu_30::wgpu;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_FLAG, D3D11_RESOURCE_MISC_SHARED,
    D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device,
    ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE, IDXGIResource1,
};
use windows::core::{Interface, PCWSTR};
// The `windows` major wgpu-hal (inside slint's wgpu) builds against; the
// hal import route's D3D12 calls must use these exact types.
use windows_d3d12::Win32::Foundation as w62_foundation;
use windows_d3d12::Win32::Graphics::Direct3D12 as w62_d3d12;

use yq_core::clock::monotonic_ns;
use yq_core::platform::{PlatformError, Presenter, VideoTexture};

use crate::color::ColorConverter;
use crate::gpu::{Gpu, readback_bytes};
use crate::gpu_wait::GpuSync;
use crate::texture::WinTexture;

/// How frames reach wgpu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportRoute {
    /// Shared NT handle opened on wgpu's D3D12 device (zero copy).
    HalDx12Shared,
    /// CPU readback + `Queue::write_texture` upload.
    CpuReadbackUpload,
}

/// The Slint-facing half of the presenter: it receives finished wgpu
/// textures and the stats overlay text. Implemented by
/// [`crate::slint_ui::VideoView`] on the UI thread's behalf; the presenter
/// runs on the decode thread and never touches Slint UI objects itself.
pub trait VideoBridge: Send + 'static {
    /// Hands over the frame's wgpu texture (format `Rgba8Unorm`, usage
    /// `TEXTURE_BINDING | RENDER_ATTACHMENT`, so `slint::Image::try_from`
    /// accepts it). `on_rendered` is invoked once this frame has been
    /// rendered, with the `monotonic_ns()` of that moment.
    fn submit_frame(&self, texture: wgpu::Texture, on_rendered: Box<dyn FnOnce(u64) + Send>);
    /// Updates the stats overlay text.
    fn set_stats(&self, text: String);
}

/// The presenter behind the [`Presenter`] trait: converts decoder NV12
/// output to RGBA on the D3D11 device, moves it into Slint's wgpu device
/// through the selected [`ImportRoute`], and hands the matching wgpu
/// texture to the [`VideoBridge`]. It is driven from the receiver
/// pipeline's decode thread; nothing in it touches Slint UI objects.
pub struct SlintPresenter {
    width: u32,
    height: u32,
    route: ImportRoute,

    // D3D11 side (render GPU).
    d3d11_context: ID3D11DeviceContext,
    d3d11_sync: GpuSync,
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

    // Bridge and render confirmations.
    bridge: Box<dyn VideoBridge>,
    /// (submitted_ns, render_done_ns) pairs, pushed by the `on_rendered`
    /// callbacks, oldest first.
    rendered: Arc<Mutex<VecDeque<(u64, u64)>>>,
}

impl SlintPresenter {
    /// Builds the presenter for `width x height` frames. `device`/`queue`
    /// must be the wgpu device and queue Slint renders with
    /// ([`crate::slint_ui::create_wgpu_manual`] makes them, pinned to the
    /// render GPU's LUID on the DX12 backend - the hal import route is
    /// DX12-only).
    pub fn new(
        gpu: &Gpu,
        device: wgpu::Device,
        queue: wgpu::Queue,
        width: u32,
        height: u32,
        bridge: Box<dyn VideoBridge>,
    ) -> Result<Self, PlatformError> {
        let converter = ColorConverter::new(gpu)?;

        // Route 1: shared NT handle -> wgpu-hal D3D12 texture_from_raw.
        let (route, shared_rgba, imported, stage_rgba, wgpu_tex) =
            match try_import_route_hal_dx12(&gpu.device, &device, &queue, width, height) {
                Ok((shared, imported)) => (
                    ImportRoute::HalDx12Shared,
                    Some(shared),
                    Some(imported),
                    None,
                    None,
                ),
                Err(err) => {
                    tracing::warn!(
                        "shared-handle import route unavailable ({err}); \
                         falling back to CPU readback + write_texture upload"
                    );
                    let stage = create_rgba_texture(
                        &gpu.device,
                        width,
                        height,
                        D3D11_RESOURCE_MISC_FLAG(0),
                    )?;
                    let tex = device.create_texture(&wgpu::TextureDescriptor {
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
                        None,
                        None,
                        Some(stage),
                        Some(tex),
                    )
                }
            };

        let d3d11_sync = GpuSync::new(&gpu.device)?;
        Ok(Self {
            width,
            height,
            route,
            d3d11_context: gpu.context.clone(),
            d3d11_sync,
            converter,
            wgpu_device: device,
            wgpu_queue: queue,
            shared_rgba,
            imported,
            stage_rgba,
            wgpu_tex,
            next_buffer: 0,
            bridge,
            rendered: Arc::new(Mutex::new(VecDeque::new())),
        })
    }

    /// The selected frame import route.
    pub fn route(&self) -> ImportRoute {
        self.route
    }
}

impl Presenter for SlintPresenter {
    /// Converts `texture`'s NV12 to RGBA on the D3D11 device, gets it into
    /// wgpu through the selected import route, hands the wgpu texture to
    /// the bridge, and returns the submit timestamp (`monotonic_ns()`).
    fn present(&mut self, texture: &VideoTexture) -> Result<u64, PlatformError> {
        let nv12 = WinTexture::from_video(texture)?;
        let buf = self.next_buffer;
        self.next_buffer = 1 - buf;
        let frame = match self.route {
            ImportRoute::HalDx12Shared => {
                // Serialize against Slint's previous wgpu render of this
                // ping-pong buffer before D3D11 overwrites it.
                self.wgpu_device
                    .poll(wgpu::PollType::wait_indefinitely())
                    .map_err(|e| PlatformError::Other(format!("wgpu poll: {e}")))?;
                let shared = &self
                    .shared_rgba
                    .as_ref()
                    .ok_or_else(|| missing("shared RGBA target"))?[buf];
                self.converter.nv12_to_bgra(
                    &self.d3d11_context,
                    nv12,
                    shared,
                    self.width,
                    self.height,
                )?;
                // The Blt must be complete on the GPU before Slint samples
                // the shared texture (no cross-device fence in phase 1A;
                // the CPU-side flush is the barrier).
                self.d3d11_sync.flush_and_wait(&self.d3d11_context)?;
                let imported = &self
                    .imported
                    .as_ref()
                    .ok_or_else(|| missing("imported wgpu texture"))?[buf];
                imported.clone()
            }
            ImportRoute::CpuReadbackUpload => {
                let stage = self
                    .stage_rgba
                    .as_ref()
                    .ok_or_else(|| missing("staging RGBA texture"))?;
                self.converter.nv12_to_bgra(
                    &self.d3d11_context,
                    nv12,
                    stage,
                    self.width,
                    self.height,
                )?;
                // `readback_bytes` Maps a staging copy, which blocks until
                // the Blt above has completed.
                let bytes = readback_bytes(
                    &self.d3d11_context,
                    stage,
                    self.width as usize * 4,
                    self.height as usize,
                )?;
                let tex = self
                    .wgpu_tex
                    .as_ref()
                    .ok_or_else(|| missing("upload wgpu texture"))?;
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
                tex.clone()
            }
        };

        let submitted = monotonic_ns();
        let rendered = Arc::clone(&self.rendered);
        self.bridge.submit_frame(
            frame,
            Box::new(move |render_done_ns| {
                rendered
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push_back((submitted, render_done_ns));
            }),
        );
        Ok(submitted)
    }

    /// Pops one `(submitted_ns, render_done_ns)` pair, oldest first; the
    /// queue is fed by the `on_rendered` callbacks as frames render.
    fn take_rendered(&mut self) -> Option<(u64, u64)> {
        self.rendered
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
    }
}

/// Creates an RGBA (`DXGI_FORMAT_R8G8B8A8_UNORM`) render-target texture.
/// The present path converts NV12 into this format because Slint's
/// `Image::try_from` accepts only Rgba8 textures, unlike the BGRA capture
/// path. `misc` selects the sharing mode (`MISC_SHARED |
/// MISC_SHARED_NTHANDLE` for the import route, none for the CPU stage).
fn create_rgba_texture(
    device: &ID3D11Device,
    w: u32,
    h: u32,
    misc: D3D11_RESOURCE_MISC_FLAG,
) -> Result<ID3D11Texture2D, PlatformError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: misc.0 as u32,
    };
    let mut tex = None;
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut tex))
            .map_err(|e| PlatformError::Other(format!("CreateTexture2D(rgba): {e}")))?
    };
    tex.ok_or_else(|| PlatformError::Other("CreateTexture2D(rgba) returned no texture".into()))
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
) -> Result<([ID3D11Texture2D; 2], [wgpu::Texture; 2]), PlatformError> {
    // wgpu's D3D12 device, reached through the hal queue's raw command
    // queue (the hal device's raw field is private, the queue's is not).
    // All D3D12 calls here use the windows 0.62 types wgpu-hal is built
    // against; the D3D11 side stays on windows 0.101 and the two sides
    // only exchange raw NT handle values.
    let hal_queue = unsafe { wgpu_queue.as_hal::<wgpu::hal::api::Dx12>() }
        .ok_or_else(|| PlatformError::Other("wgpu queue is not on the DX12 hal backend".into()))?;
    let d3d12_queue: &w62_d3d12::ID3D12CommandQueue = hal_queue.as_raw();
    let mut d3d12_device_slot: Option<w62_d3d12::ID3D12Device> = None;
    unsafe { d3d12_queue.GetDevice(&mut d3d12_device_slot) }
        .map_err(|e| PlatformError::Other(format!("ID3D12CommandQueue::GetDevice: {e}")))?;
    let d3d12_device = d3d12_device_slot
        .ok_or_else(|| PlatformError::Other("GetDevice returned no ID3D12Device".into()))?;

    let mut d3d11_pair = Vec::new();
    let mut wgpu_pair = Vec::new();
    for _ in 0..2u32 {
        let shared = create_rgba_texture(
            d3d11_device,
            width,
            height,
            D3D11_RESOURCE_MISC_SHARED | D3D11_RESOURCE_MISC_SHARED_NTHANDLE,
        )?;

        let resource: IDXGIResource1 = shared
            .cast()
            .map_err(|e| PlatformError::Other(format!("cast IDXGIResource1: {e}")))?;
        let handle = unsafe {
            resource.CreateSharedHandle(
                None,
                (DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE).0,
                PCWSTR::null(),
            )
        }
        .map_err(|e| PlatformError::Other(format!("CreateSharedHandle: {e}")))?;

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
            open_err.map(PlatformError::Other).unwrap_or_else(|| {
                PlatformError::Other("OpenSharedHandle returned no resource".into())
            })
        })?;

        // Wrap the D3D12 resource as a wgpu texture. The hal device guard
        // must live across the call.
        // SAFETY: `d3d12_resource` was created on `wgpu_device`'s D3D12
        // device and stays alive as long as the imported texture is held.
        let imported = unsafe {
            let _hal_device = wgpu_device
                .as_hal::<wgpu::hal::api::Dx12>()
                .ok_or_else(|| {
                    PlatformError::Other("wgpu device is not on the DX12 hal backend".into())
                })?;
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

    let [a, b]: [ID3D11Texture2D; 2] = d3d11_pair
        .try_into()
        .map_err(|v: Vec<_>| missing_pair("shared RGBA", v.len()))?;
    let [c, d]: [wgpu::Texture; 2] = wgpu_pair
        .try_into()
        .map_err(|v: Vec<_>| missing_pair("imported wgpu", v.len()))?;
    Ok(([a, b], [c, d]))
}

fn missing_pair(what: &str, count: usize) -> PlatformError {
    PlatformError::Other(format!(
        "{what} ping-pong pair came out with {count} textures"
    ))
}

fn missing(what: &'static str) -> PlatformError {
    PlatformError::Other(format!("{what} missing (E_FAIL)"))
}
