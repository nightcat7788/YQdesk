//! D3D11 device creation on the render GPU plus the CPU<->GPU texture
//! movers every later spike task builds on.

use core::ffi::c_void;

use windows::Win32::Foundation::{E_FAIL, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_FLAG, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_RESOURCE_MISC_FLAG, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_DESC1, DXGI_ERROR_NOT_FOUND, IDXGIFactory1,
};

/// The render GPU: the device/context pair plus the adapter description
/// that identifies the hardware it runs on.
pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub adapter: DXGI_ADAPTER_DESC1,
}

/// Adapter description as a trimmed Rust string; the raw field is a
/// NUL-padded `[u16; 128]`.
pub fn adapter_name(desc: &DXGI_ADAPTER_DESC1) -> String {
    let end = desc
        .Description
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(desc.Description.len());
    String::from_utf16_lossy(&desc.Description[..end])
}

/// Picks the adapter that drives the primary display (the output whose
/// desktop coordinates cover the origin (0,0)) and creates a D3D11 device
/// on it. Software adapters (`Microsoft Basic Render Driver`) are skipped.
pub fn pick_render_gpu() -> windows::core::Result<Gpu> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut index = 0u32;
        loop {
            let adapter = match factory.EnumAdapters1(index) {
                Ok(adapter) => adapter,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e),
            };
            let desc = adapter.GetDesc1()?;
            let name = String::from_utf16_lossy(&desc.Description);
            if name.contains("Microsoft Basic Render Driver") {
                index += 1;
                continue;
            }
            if drives_primary_display(&adapter)? {
                let (device, context) = create_device(&adapter)?;
                return Ok(Gpu {
                    device,
                    context,
                    adapter: desc,
                });
            }
            index += 1;
        }
        Err(windows::core::Error::new(
            E_FAIL,
            "no adapter drives the primary display",
        ))
    }
}

/// True when one of the adapter's outputs has desktop coordinates that
/// contain the desktop origin (0,0) - i.e. it drives the primary monitor.
fn drives_primary_display(
    adapter: &windows::Win32::Graphics::Dxgi::IDXGIAdapter1,
) -> windows::core::Result<bool> {
    let origin = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let mut index = 0u32;
    unsafe {
        loop {
            let output = match adapter.EnumOutputs(index) {
                Ok(output) => output,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => return Ok(false),
                Err(e) => return Err(e),
            };
            let desc = output.GetDesc()?;
            // Outputs not attached to the desktop carry a degenerate
            // (0,0,0,0) rect; only truly attached ones can own the origin.
            if desc.AttachedToDesktop.as_bool() && rect_contains(&desc.DesktopCoordinates, &origin)
            {
                return Ok(true);
            }
            index += 1;
        }
    }
}

fn rect_contains(outer: &RECT, inner: &RECT) -> bool {
    outer.left <= inner.left
        && outer.top <= inner.top
        && outer.right >= inner.right
        && outer.bottom >= inner.bottom
}

unsafe fn create_device(
    adapter: &windows::Win32::Graphics::Dxgi::IDXGIAdapter1,
) -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let feature_levels = [
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    ];
    let mut device = None;
    let mut context = None;
    let mut level = D3D_FEATURE_LEVEL::default();
    unsafe {
        D3D11CreateDevice(
            adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            Default::default(),
            D3D11_CREATE_DEVICE_FLAG(0),
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            Some(&mut level),
            Some(&mut context),
        )?;
    }
    let device = device.ok_or_else(|| null("D3D11CreateDevice produced no device"))?;
    let context = context.ok_or_else(|| null("D3D11CreateDevice produced no context"))?;
    Ok((device, context))
}

fn null(what: &'static str) -> windows::core::Error {
    windows::core::Error::new(E_FAIL, what)
}

/// Creates an NV12 (Y + interleaved UV) texture, `w * h * 3 / 2` bytes of
/// GPU memory.
pub fn create_nv12_texture(
    device: &ID3D11Device,
    w: u32,
    h: u32,
    bind: D3D11_BIND_FLAG,
    misc: D3D11_RESOURCE_MISC_FLAG,
) -> windows::core::Result<ID3D11Texture2D> {
    create_texture(device, w, h, DXGI_FORMAT_NV12, bind, misc)
}

/// Creates a 32-bit BGRA texture (DXGI_FORMAT_B8G8R8A8_UNORM, the byte
/// order desktop capture delivers) of `w * h * 4` bytes.
pub fn create_bgra_texture(
    device: &ID3D11Device,
    w: u32,
    h: u32,
    bind: D3D11_BIND_FLAG,
    misc: D3D11_RESOURCE_MISC_FLAG,
) -> windows::core::Result<ID3D11Texture2D> {
    create_texture(device, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, bind, misc)
}

fn create_texture(
    device: &ID3D11Device,
    w: u32,
    h: u32,
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    bind: D3D11_BIND_FLAG,
    misc: D3D11_RESOURCE_MISC_FLAG,
) -> windows::core::Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: misc.0 as u32,
    };
    let mut tex = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex))? };
    tex.ok_or_else(|| null("CreateTexture2D returned no texture"))
}

/// Copies `data` into GPU texture memory (CPU -> GPU).
/// `row_bytes` is the stride of the tightly-packed source buffer;
/// NV12 buffers are laid out as the Y plane followed immediately by the
/// interleaved UV plane, so one call covers both planes.
pub fn upload_bytes(
    context: &ID3D11DeviceContext,
    tex: &ID3D11Texture2D,
    data: &[u8],
    row_bytes: u32,
) -> windows::core::Result<()> {
    if row_bytes == 0 {
        return Err(windows::core::Error::new(
            E_FAIL,
            "row_bytes must be nonzero",
        ));
    }
    let depth_pitch = (data.len() as u32).div_ceil(row_bytes) * row_bytes;
    unsafe {
        context.UpdateSubresource(
            tex,
            0,
            None,
            data.as_ptr().cast::<c_void>(),
            row_bytes,
            depth_pitch,
        );
    }
    Ok(())
}

/// Copies a whole texture back to CPU memory (GPU -> CPU) through a
/// staging texture: CopyResource, Map, copy `row_bytes` per row for `rows`
/// rows honoring the staging texture's own padded `RowPitch`, Unmap.
pub fn readback_bytes(
    context: &ID3D11DeviceContext,
    tex: &ID3D11Texture2D,
    row_bytes: u32,
    rows: u32,
) -> windows::core::Result<Vec<u8>> {
    let device = unsafe { context.GetDevice()? };
    let mut src_desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { tex.GetDesc(&mut src_desc) };

    let staging = {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: src_desc.Width,
            Height: src_desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: src_desc.Format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut staging))? };
        staging.ok_or_else(|| null("CreateTexture2D(staging) returned no texture"))?
    };

    unsafe {
        context.CopyResource(&staging, tex);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let mut out = vec![0u8; (row_bytes as usize) * (rows as usize)];
        let base = mapped.pData.cast::<u8>();
        for row in 0..rows {
            let src = base.add((row as usize) * (mapped.RowPitch as usize));
            let dst = (row as usize) * (row_bytes as usize);
            out[dst..dst + row_bytes as usize]
                .copy_from_slice(core::slice::from_raw_parts(src, row_bytes as usize));
        }
        context.Unmap(&staging, 0);
        Ok(out)
    }
}
