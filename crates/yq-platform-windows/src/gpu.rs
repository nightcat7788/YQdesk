//! D3D11 device creation on the render GPU plus the CPU<->GPU texture
//! movers the capture and encode stages build on. Ported from the phase 0
//! `media-loop` spike (`d3d11.rs`), with errors mapped onto
//! [`PlatformError`].

use core::ffi::c_void;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_FLAG, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_RESOURCE_MISC_FLAG, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_DESC1, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED,
    DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_NOT_FOUND, IDXGIFactory1,
};
use windows::core::Interface;

use yq_core::platform::PlatformError;

/// The render GPU: the adapter description that identifies the hardware,
/// plus the device/context pair that runs on it.
#[derive(Clone)]
pub struct Gpu {
    pub adapter: DXGI_ADAPTER_DESC1,
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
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
pub fn pick_render_gpu() -> Result<Gpu, PlatformError> {
    unsafe {
        let factory: IDXGIFactory1 =
            CreateDXGIFactory1().map_err(|e| map_gpu_error("CreateDXGIFactory1", e))?;
        let mut index = 0u32;
        let mut fallback_adapter: Option<(
            windows::Win32::Graphics::Dxgi::IDXGIAdapter1,
            DXGI_ADAPTER_DESC1,
        )> = None;
        loop {
            let adapter = match factory.EnumAdapters1(index) {
                Ok(adapter) => adapter,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(map_gpu_error("EnumAdapters1", e)),
            };
            let desc = adapter
                .GetDesc1()
                .map_err(|e| map_gpu_error("GetDesc1", e))?;
            let name = String::from_utf16_lossy(&desc.Description);
            if name.contains("Microsoft Basic Render Driver") {
                index += 1;
                continue;
            }
            if drives_primary_display(&adapter)? {
                let (device, context) = create_device(&adapter)?;
                return Ok(Gpu {
                    adapter: desc,
                    device,
                    context,
                });
            }
            if fallback_adapter.is_none() {
                fallback_adapter = Some((adapter, desc));
            }
            index += 1;
        }
        if let Some((adapter, desc)) = fallback_adapter {
            tracing::warn!(
                adapter = %adapter_name(&desc),
                "未检测到带主显示器的显卡输出（可能息屏或无显示器），回退至首个硬件 GPU"
            );
            let (device, context) = create_device(&adapter)?;
            return Ok(Gpu {
                adapter: desc,
                device,
                context,
            });
        }
        Err(PlatformError::Unsupported(
            "no adapter drives the primary display".into(),
        ))
    }
}

/// True when one of the adapter's outputs has desktop coordinates that
/// contain the desktop origin (0,0) - i.e. it drives the primary monitor.
fn drives_primary_display(
    adapter: &windows::Win32::Graphics::Dxgi::IDXGIAdapter1,
) -> Result<bool, PlatformError> {
    let mut index = 0u32;
    unsafe {
        loop {
            let output = match adapter.EnumOutputs(index) {
                Ok(output) => output,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => return Ok(false),
                Err(e) => return Err(map_gpu_error("EnumOutputs", e)),
            };
            let desc = output.GetDesc().map_err(|e| map_gpu_error("GetDesc", e))?;
            // Outputs not attached to the desktop carry a degenerate
            // (0,0,0,0) rect; only truly attached ones can own the origin.
            if desc.AttachedToDesktop.as_bool() && rect_contains_origin(&desc.DesktopCoordinates) {
                return Ok(true);
            }
            index += 1;
        }
    }
}

/// Half-open containment of desktop origin `(0, 0)` within `[left, right) × [top, bottom)`.
///
/// Using half-open bounds prevents a secondary monitor placed to the left
/// (`[-1920, 0) × [0, 1080)`) or above (`[0, 1920) × [-1080, 0)`) from falsely
/// matching the primary display.
fn rect_contains_origin(outer: &RECT) -> bool {
    outer.left <= 0 && 0 < outer.right && outer.top <= 0 && 0 < outer.bottom
}

unsafe fn create_device(
    adapter: &windows::Win32::Graphics::Dxgi::IDXGIAdapter1,
) -> Result<(ID3D11Device, ID3D11DeviceContext), PlatformError> {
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
        )
        .map_err(|e| map_gpu_error("D3D11CreateDevice", e))?;
    }
    let device = device.ok_or_else(|| null("D3D11CreateDevice produced no device"))?;
    let context = context.ok_or_else(|| null("D3D11CreateDevice produced no context"))?;
    // By D3D11's contract only one thread at a time may use an immediate
    // context, and it may not be used concurrently with the DXGI calls made
    // on the same device. The sender copies each captured frame on its
    // capture thread while the encode thread converts and encodes the
    // previous one, and the Media Foundation transforms reach the device
    // from their own threads. Multithread protection makes the runtime
    // serialise every context call. It does not cover the second rule: the
    // capture thread's duplication calls (`AcquireNextFrame` with a zero
    // timeout, `ReleaseFrame`) still overlap the encode thread's context
    // calls by design. Those windows are microseconds per frame, and an
    // application-level lock around both was rejected because capture would
    // queue behind the encoder's flush on every frame.
    let multithread: ID3D11Multithread = device
        .cast()
        .map_err(|e| map_gpu_error("cast to ID3D11Multithread", e))?;
    unsafe {
        // Returns the previous protection state; nothing depends on it.
        let _ = multithread.SetMultithreadProtected(true);
    }
    Ok((device, context))
}

fn null(what: &'static str) -> PlatformError {
    PlatformError::Other(format!("{what} (E_FAIL)"))
}

/// A reset invalidates the device shared by capture and encode. Retrying
/// duplication or switching capture APIs on that device cannot repair it.
pub(crate) fn map_gpu_error(context: &str, e: windows::core::Error) -> PlatformError {
    let code = e.code();
    if code == DXGI_ERROR_DEVICE_REMOVED
        || code == DXGI_ERROR_DEVICE_HUNG
        || code == DXGI_ERROR_DEVICE_RESET
    {
        PlatformError::DeviceLost(format!("{context}: {e}"))
    } else {
        PlatformError::Other(format!("{context}: {e}"))
    }
}

/// Creates an NV12 (Y + interleaved UV) texture, `width * height * 3 / 2`
/// bytes of GPU memory.
pub fn create_nv12_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    bind: D3D11_BIND_FLAG,
    misc: D3D11_RESOURCE_MISC_FLAG,
) -> Result<ID3D11Texture2D, PlatformError> {
    create_texture(device, width, height, DXGI_FORMAT_NV12, bind, misc)
}

/// Creates a 32-bit BGRA texture (DXGI_FORMAT_B8G8R8A8_UNORM, the byte
/// order desktop capture delivers) of `width * height * 4` bytes.
pub fn create_bgra_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    bind: D3D11_BIND_FLAG,
    misc: D3D11_RESOURCE_MISC_FLAG,
) -> Result<ID3D11Texture2D, PlatformError> {
    create_texture(
        device,
        width,
        height,
        DXGI_FORMAT_B8G8R8A8_UNORM,
        bind,
        misc,
    )
}

fn create_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    bind: D3D11_BIND_FLAG,
    misc: D3D11_RESOURCE_MISC_FLAG,
) -> Result<ID3D11Texture2D, PlatformError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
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
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut tex))
            .map_err(|e| map_gpu_error("CreateTexture2D", e))?
    };
    tex.ok_or_else(|| null("CreateTexture2D returned no texture"))
}

/// Copies `data` into GPU texture memory (CPU -> GPU).
/// `row_bytes` is the stride of the tightly-packed source buffer;
/// NV12 buffers are laid out as the Y plane followed immediately by the
/// interleaved UV plane, so one call covers both planes.
pub fn upload_bytes(
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    data: &[u8],
    row_bytes: usize,
) -> Result<(), PlatformError> {
    if row_bytes == 0 {
        return Err(PlatformError::Other("row_bytes must be nonzero".into()));
    }
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut desc) };
    let min_rows = if desc.Format == DXGI_FORMAT_NV12 {
        (desc.Height as usize).saturating_mul(3) / 2
    } else {
        desc.Height as usize
    };
    let required = row_bytes
        .checked_mul(min_rows)
        .ok_or_else(|| PlatformError::Other("upload buffer size overflow".into()))?;
    if data.len() < required {
        return Err(PlatformError::Other(format!(
            "upload buffer too small: got {} bytes, need at least {required}",
            data.len()
        )));
    }
    let row_bytes_u32 = u32::try_from(row_bytes)
        .map_err(|_| PlatformError::Other(format!("row_bytes {row_bytes} exceeds u32")))?;
    let depth_pitch = u32::try_from(required)
        .map_err(|_| PlatformError::Other(format!("depth_pitch {required} exceeds u32")))?;
    unsafe {
        context.UpdateSubresource(
            texture,
            0,
            None,
            data.as_ptr().cast::<c_void>(),
            row_bytes_u32,
            depth_pitch,
        );
    }
    Ok(())
}

/// Creates a CPU-readable staging texture (`D3D11_USAGE_STAGING`) of
/// `width` × `height` in `format`. Callers on hot paths should allocate one
/// staging texture and reuse it across frames via [`readback_into`].
pub fn create_staging_texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
) -> Result<ID3D11Texture2D, PlatformError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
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
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut staging))
            .map_err(|e| map_gpu_error("CreateTexture2D(staging)", e))?
    };
    staging.ok_or_else(|| null("CreateTexture2D(staging) returned no texture"))
}

/// Copies a whole GPU `texture` into `dst` through a pre-allocated `staging`
/// texture (`CopyResource` -> `Map` -> row-by-row copy honoring `RowPitch` ->
/// `Unmap`), reusing `dst`'s heap allocation when its capacity is already large
/// enough.
pub fn readback_into(
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    staging: &ID3D11Texture2D,
    row_bytes: usize,
    rows: usize,
    dst: &mut Vec<u8>,
) -> Result<(), PlatformError> {
    let mut src_desc = D3D11_TEXTURE2D_DESC::default();
    let mut stg_desc = D3D11_TEXTURE2D_DESC::default();
    unsafe {
        texture.GetDesc(&mut src_desc);
        staging.GetDesc(&mut stg_desc);
    }
    if src_desc.Width != stg_desc.Width
        || src_desc.Height != stg_desc.Height
        || src_desc.Format != stg_desc.Format
    {
        return Err(PlatformError::Other(format!(
            "staging texture ({}x{}, {:?}) does not match source ({}x{}, {:?})",
            stg_desc.Width,
            stg_desc.Height,
            stg_desc.Format,
            src_desc.Width,
            src_desc.Height,
            src_desc.Format
        )));
    }
    let row_bytes_u32 = u32::try_from(row_bytes)
        .map_err(|_| PlatformError::Other(format!("row_bytes {row_bytes} exceeds u32")))?;
    let rows_u32 = u32::try_from(rows)
        .map_err(|_| PlatformError::Other(format!("rows {rows} exceeds u32")))?;
    let max_rows = if src_desc.Format == DXGI_FORMAT_NV12 {
        src_desc.Height.saturating_mul(3) / 2
    } else {
        src_desc.Height
    };
    if rows_u32 > max_rows {
        return Err(PlatformError::Other(format!(
            "readback rows {rows_u32} exceeds texture rows {max_rows}"
        )));
    }
    let total = row_bytes
        .checked_mul(rows)
        .ok_or_else(|| PlatformError::Other("readback buffer size overflow".into()))?;

    unsafe {
        context.CopyResource(staging, texture);
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        context
            .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|e| map_gpu_error("Map(staging)", e))?;
        if row_bytes_u32 > mapped.RowPitch || mapped.pData.is_null() {
            context.Unmap(staging, 0);
            return Err(PlatformError::Other(format!(
                "readback row_bytes {row_bytes_u32} exceeds mapped RowPitch {}",
                mapped.RowPitch
            )));
        }
        dst.resize(total, 0);
        let base = mapped.pData.cast::<u8>();
        for row in 0..rows {
            let src = base.add(row * (mapped.RowPitch as usize));
            let dst_off = row * row_bytes;
            dst[dst_off..dst_off + row_bytes]
                .copy_from_slice(core::slice::from_raw_parts(src, row_bytes));
        }
        context.Unmap(staging, 0);
    }
    Ok(())
}

/// Copies a whole texture back to CPU memory (GPU -> CPU) through a
/// staging texture: CopyResource, Map, copy `row_bytes` per row for `rows`
/// rows honoring the staging texture's own padded `RowPitch`, Unmap.
pub fn readback_bytes(
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    row_bytes: usize,
    rows: usize,
) -> Result<Vec<u8>, PlatformError> {
    let device = unsafe { context.GetDevice() }.map_err(|e| map_gpu_error("GetDevice", e))?;
    let mut src_desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut src_desc) };
    let staging =
        create_staging_texture(&device, src_desc.Width, src_desc.Height, src_desc.Format)?;
    let mut out = Vec::new();
    readback_into(context, texture, &staging, row_bytes, rows, &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::rect_contains_origin;
    use windows::Win32::Foundation::RECT;

    #[test]
    fn rect_contains_origin_uses_half_open_bounds() {
        let primary = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert!(rect_contains_origin(&primary));

        // Secondary monitor immediately to the left of primary: [-1920, 0).
        let left_monitor = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        assert!(!rect_contains_origin(&left_monitor));

        // Secondary monitor immediately above primary: [-1080, 0).
        let top_monitor = RECT {
            left: 0,
            top: -1080,
            right: 1920,
            bottom: 0,
        };
        assert!(!rect_contains_origin(&top_monitor));

        // Secondary monitor to the right of primary: [1920, 3840).
        let right_monitor = RECT {
            left: 1920,
            top: 0,
            right: 3840,
            bottom: 1080,
        };
        assert!(!rect_contains_origin(&right_monitor));

        // Degenerate zero-sized rect must not match.
        let degenerate = RECT::default();
        assert!(!rect_contains_origin(&degenerate));
    }
}
