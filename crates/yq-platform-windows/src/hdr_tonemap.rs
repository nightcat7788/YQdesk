//! Zero-CPU D3D11 GPU shader converter from non-BGRA DXGI Desktop Duplication
//! surfaces (`R16G16B16A16_FLOAT` HDR/ACM scRGB, `R10G10B10A2_UNORM`, and
//! `R8G8B8A8_UNORM`) into SDR `DXGI_FORMAT_B8G8R8A8_UNORM` textures.
//!
//! Windows 11 Auto Color Management (ACM) and HDR deliver `R16G16B16A16_FLOAT`
//! (`DXGI_FORMAT(10)`) from `DuplicateOutput` even when `DuplicateOutput1`
//! requests `B8G8R8A8_UNORM`, and `ID3D11VideoProcessor` often reports
//! unsupported (`flags = 0`) for FP16 input. A D3D11 FL10.0+ fullscreen-triangle
//! pixel shader runs on every NVIDIA, AMD, and Intel GPU with zero CPU readback.
//! The controller uses the same draw infrastructure with a separate SDR
//! text shader. The two entry points never run on the same surface.

use std::ffi::c_void;
use std::mem::size_of;

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BUFFER_DESC,
    D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIEWPORT,
    ID3D11Buffer, ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader, ID3D11RenderTargetView,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC,
};
use windows::core::{PCSTR, s};

use yq_core::platform::PlatformError;

const HLSL_SOURCE: &str = r#"
Texture2D<float4> srcTex : register(t0);
cbuffer Params : register(b0) {
    uint mode;
    float inv_white;
    float2 _pad;
};
struct VsOut {
    float4 pos : SV_Position;
};
VsOut vs_main(uint vid : SV_VertexID) {
    VsOut o;
    float2 uv = float2((vid << 1) & 2, vid & 2);
    o.pos = float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    return o;
}
float3 linear_to_srgb(float3 c) {
    c = saturate(c);
    float3 lo = c * 12.92;
    float3 hi = 1.055 * pow(max(c, 1e-6), 1.0 / 2.4) - 0.055;
    return lerp(lo, hi, step(0.0031308, c));
}
float3 pq_to_nits(float3 pq) {
    pq = saturate(pq);
    const float m1 = 0.1593017578125;
    const float m2 = 78.84375;
    const float c1 = 0.8359375;
    const float c2 = 18.8515625;
    const float c3 = 18.6875;
    float3 p = pow(max(pq, 1e-6), 1.0 / m2);
    float3 num = max(p - c1, 0.0);
    float3 den = max(c2 - c3 * p, 1e-6);
    return 10000.0 * pow(num / den, 1.0 / m1);
}
float3 bt2020_to_bt709(float3 c) {
    return float3(
         1.6604910 * c.r - 0.5876411 * c.g - 0.0728499 * c.b,
        -0.1245505 * c.r + 1.1328999 * c.g - 0.0083494 * c.b,
        -0.0181508 * c.r - 0.1005789 * c.g + 1.1187297 * c.b
    );
}
float3 tonemap_hdr_linear(float3 c) {
    float peak = max(c.r, max(c.g, c.b));
    if (peak > 0.9) {
        float excess = peak - 0.9;
        float mapped = 0.9 + 0.1 * (excess / (excess + 0.1));
        c *= (mapped / peak);
    }
    return c;
}
float4 ps_main(VsOut inp) : SV_Target {
    int2 xy = int2(inp.pos.xy);
    float4 px = srcTex.Load(int3(xy, 0));
    if (mode == 0u) {
        float3 c = max(px.rgb * inv_white, 0.0);
        if (inv_white < 0.99) {
            c = tonemap_hdr_linear(c);
        }
        return float4(linear_to_srgb(c), 1.0);
    }
    if (mode == 2u) {
        float3 linear_2020 = (pq_to_nits(px.rgb) / 80.0) * inv_white;
        float3 linear_709 = max(bt2020_to_bt709(linear_2020), 0.0);
        return float4(linear_to_srgb(tonemap_hdr_linear(linear_709)), 1.0);
    }
    return float4(saturate(px.rgb), 1.0);
}

float luma(float3 c) { return dot(c, float3(0.2126, 0.7152, 0.0722)); }
float4 ps_hd_text(VsOut inp) : SV_Target {
    int2 xy = int2(inp.pos.xy);
    float4 src = srcTex.Load(int3(xy, 0));
    uint w, h;
    srcTex.GetDimensions(w, h);
    // Load outside the texture returns black, which would outline its border.
    if (xy.x == 0 || xy.y == 0 || xy.x + 1 >= int(w) || xy.y + 1 >= int(h))
        return src;
    float4 n = float4(
        luma(srcTex.Load(int3(xy, 0), int2(-1,-1)).rgb),
        luma(srcTex.Load(int3(xy, 0), int2( 1,-1)).rgb),
        luma(srcTex.Load(int3(xy, 0), int2(-1, 1)).rgb),
        luma(srcTex.Load(int3(xy, 0), int2( 1, 1)).rgb));
    float y = luma(src.rgb);
    float high = max(y, max(max(n.x, n.y), max(n.z, n.w)));
    float low = min(y, min(min(n.x, n.y), min(n.z, n.w)));
    // Suppress codec noise and coloured pixels. Diagonal taps restore both
    // horizontal and vertical strokes without a second pass or extra sync.
    float chroma = max(src.r, max(src.g, src.b)) - min(src.r, min(src.g, src.b));
    float contrast = (high - low) * 255.0;
    float gain = saturate((48.0 - chroma * 255.0) / 32.0);
    // At the same target bitrate a UHD desktop leaves far fewer bits per
    // stroke. On smaller frames a high-pass filter accentuates ringing:
    // modestly expand edge contrast instead, leaving flat areas untouched.
    bool uhd = w * h >= 3840u * 2160u;
    gain *= uhd ? saturate((contrast - 16.0) / 48.0)
                : saturate((contrast - 8.0) / 32.0);
    // Restrict the lighter pass to near-white and near-black details.
    // Preserve antialiased mid-tones in small fonts.
    float endpoints = max(0.0, y - 191.0 / 255.0) - max(0.0, 64.0 / 255.0 - y);
    float delta = uhd ? clamp(y - dot(n, 0.25), -24.0 / 255.0, 24.0 / 255.0)
                      : endpoints * (6.0 / 64.0);
    return float4(saturate(src.rgb + gain * delta), src.a);
}
"#;

#[repr(C)]
#[derive(Clone, Copy)]
struct ShaderParams {
    mode: u32,
    inv_white: f32,
    _pad: [f32; 2],
}

/// Returns whether [`crate::capture_dxgi::DxgiCapture`] can capture this DXGI
/// surface format directly (BGRA8) or through [`BgraPass`].
pub(crate) fn is_supported_capture_format(fmt: DXGI_FORMAT) -> bool {
    matches!(
        fmt,
        DXGI_FORMAT_B8G8R8A8_UNORM
            | DXGI_FORMAT_R16G16B16A16_FLOAT
            | DXGI_FORMAT_R10G10B10A2_UNORM
            | DXGI_FORMAT_R8G8B8A8_UNORM
    )
}

/// Queries the Windows SDR white-level divisor (`80.0 / sdr_white_nits`) for
/// the monitor identified by its GDI device name (`\\.\DISPLAY1`).
///
/// - Under Windows 11 Auto Color Management (`HDR = off`), scRGB SDR white sits
///   at `1.0`, so this returns `1.0`.
/// - Under Windows HDR (`HDR = on`), Windows scales SDR desktop content by
///   `SDRWhiteLevel / 1000.0`, so returning `1000.0 / SDRWhiteLevel` brings SDR
///   UI back to `[0, 1]` before highlight roll-off and sRGB encoding.
pub(crate) fn query_monitor_inv_white(gdi_device_name: &[u16]) -> f32 {
    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
        DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
        DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO,
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SDR_WHITE_LEVEL,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes,
        QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
    };

    let target_end = gdi_device_name
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(gdi_device_name.len());
    let target_name = &gdi_device_name[..target_end];
    if target_name.is_empty() {
        return 1.0;
    }

    unsafe {
        let mut path_count = 0u32;
        let mut mode_count = 0u32;
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count).0
            != 0
        {
            return 1.0;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        )
        .0 != 0
        {
            return 1.0;
        }
        paths.truncate(path_count as usize);

        for path in &paths {
            let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: path.sourceInfo.adapterId,
                    id: path.sourceInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut src.header) != 0 {
                continue;
            }
            let end = src
                .viewGdiDeviceName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(src.viewGdiDeviceName.len());
            if &src.viewGdiDeviceName[..end] != target_name {
                continue;
            }

            let mut adv = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
                    size: size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32,
                    adapterId: path.targetInfo.adapterId,
                    id: path.targetInfo.id,
                },
                ..Default::default()
            };
            if DisplayConfigGetDeviceInfo(&mut adv.header) != 0 {
                return 1.0;
            }
            // Bit 1 of `Anonymous.value` is `advancedColorEnabled` (true when HDR
            // is active; ACM without HDR leaves `advancedColorEnabled == 0` or
            // reports SDRWhiteLevel == 1000).
            let hdr_enabled = (adv.Anonymous.value & 0x2) != 0;
            if !hdr_enabled {
                return 1.0;
            }

            let mut sdr = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                    size: size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                    adapterId: path.targetInfo.adapterId,
                    id: path.targetInfo.id,
                },
                SDRWhiteLevel: 1000,
            };
            if DisplayConfigGetDeviceInfo(&mut sdr.header) == 0 && sdr.SDRWhiteLevel >= 1000 {
                return (1000.0 / sdr.SDRWhiteLevel as f32).clamp(0.125, 1.0);
            }
            return 1.0;
        }
    }
    1.0
}

fn compile_shader(entry: PCSTR, target: PCSTR) -> Result<Vec<u8>, PlatformError> {
    let mut code: Option<ID3DBlob> = None;
    let mut errs: Option<ID3DBlob> = None;
    unsafe {
        D3DCompile(
            HLSL_SOURCE.as_ptr().cast::<c_void>(),
            HLSL_SOURCE.len(),
            s!("hdr_tonemap.hlsl"),
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut code,
            Some(&mut errs),
        )
        .map_err(|e| {
            let msg = errs
                .as_ref()
                .map(|b| {
                    let slice = std::slice::from_raw_parts(
                        b.GetBufferPointer().cast::<u8>(),
                        b.GetBufferSize(),
                    );
                    String::from_utf8_lossy(slice).into_owned()
                })
                .unwrap_or_default();
            PlatformError::Other(format!("D3DCompile failed: {e} {msg}"))
        })?;
        let blob =
            code.ok_or_else(|| PlatformError::Other("D3DCompile returned no blob".into()))?;
        let bytes =
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
                .to_vec();
        Ok(bytes)
    }
}

/// Shared full-screen draw for capture tone mapping and HD text presentation.
pub(crate) struct BgraPass {
    device: ID3D11Device,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cbuf: ID3D11Buffer,
    last_params: (u32, u32),
    /// Fallback SRV-bound copy texture used only if a driver ever returns an
    /// acquired duplication texture lacking `D3D11_BIND_SHADER_RESOURCE`.
    srv_fallback: Option<(u32, u32, DXGI_FORMAT, ID3D11Texture2D)>,
    /// Cached render-target views for persistent pool textures (same lifetime as
    /// `DxgiSession`), avoiding per-frame `CreateRenderTargetView` allocations.
    rtv_cache: Vec<(usize, ID3D11RenderTargetView)>,
}

impl BgraPass {
    pub(crate) fn for_capture(device: &ID3D11Device) -> Result<Self, PlatformError> {
        Self::new(device, s!("ps_main"))
    }

    pub(crate) fn for_hd_text(device: &ID3D11Device) -> Result<Self, PlatformError> {
        Self::new(device, s!("ps_hd_text"))
    }

    fn new(device: &ID3D11Device, pixel_entry: PCSTR) -> Result<Self, PlatformError> {
        let vs_bytes = compile_shader(s!("vs_main"), s!("vs_4_0"))?;
        let ps_bytes = compile_shader(pixel_entry, s!("ps_4_0"))?;
        let mut vs = None;
        let mut ps = None;
        let mut cbuf = None;
        let init_params = ShaderParams {
            mode: 0,
            inv_white: 1.0,
            _pad: [0.0; 2],
        };
        let cb_desc = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<ShaderParams>() as u32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let init_data = D3D11_SUBRESOURCE_DATA {
            pSysMem: (&init_params as *const ShaderParams).cast::<c_void>(),
            SysMemPitch: 0,
            SysMemSlicePitch: 0,
        };
        unsafe {
            device
                .CreateVertexShader(&vs_bytes, None, Some(&mut vs))
                .map_err(|e| PlatformError::Other(format!("CreateVertexShader: {e}")))?;
            device
                .CreatePixelShader(&ps_bytes, None, Some(&mut ps))
                .map_err(|e| PlatformError::Other(format!("CreatePixelShader: {e}")))?;
            device
                .CreateBuffer(&cb_desc, Some(&init_data), Some(&mut cbuf))
                .map_err(|e| PlatformError::Other(format!("CreateBuffer(cbuf): {e}")))?;
        }
        Ok(Self {
            device: device.clone(),
            vs: vs
                .ok_or_else(|| PlatformError::Other("CreateVertexShader returned null".into()))?,
            ps: ps.ok_or_else(|| PlatformError::Other("CreatePixelShader returned null".into()))?,
            cbuf: cbuf.ok_or_else(|| PlatformError::Other("CreateBuffer returned null".into()))?,
            last_params: (0, 1.0f32.to_bits()),
            srv_fallback: None,
            rtv_cache: Vec::with_capacity(4),
        })
    }

    fn get_or_create_rtv(
        &mut self,
        dst_bgra: &ID3D11Texture2D,
    ) -> Result<ID3D11RenderTargetView, PlatformError> {
        use windows::core::Interface;
        let key = dst_bgra.as_raw() as usize;
        if let Some((_, existing)) = self.rtv_cache.iter().find(|(k, _)| *k == key) {
            return Ok(existing.clone());
        }
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        unsafe {
            self.device
                .CreateRenderTargetView(dst_bgra, None, Some(&mut rtv))
                .map_err(|e| PlatformError::Other(format!("CreateRenderTargetView: {e}")))?;
        }
        let rtv =
            rtv.ok_or_else(|| PlatformError::Other("CreateRenderTargetView returned null".into()))?;
        if self.rtv_cache.len() >= 4 {
            self.rtv_cache.clear();
        }
        self.rtv_cache.push((key, rtv.clone()));
        Ok(rtv)
    }

    #[allow(dead_code)]
    pub(crate) fn clear_rtv_cache(&mut self) {
        self.rtv_cache.clear();
    }

    fn ensure_srv_source(
        &mut self,
        context: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        desc: &D3D11_TEXTURE2D_DESC,
    ) -> Result<ID3D11Texture2D, PlatformError> {
        if (desc.BindFlags & (D3D11_BIND_SHADER_RESOURCE.0 as u32)) != 0 {
            return Ok(src.clone());
        }
        let need_new = match &self.srv_fallback {
            Some((w, h, f, _)) => *w != desc.Width || *h != desc.Height || *f != desc.Format,
            None => true,
        };
        if need_new {
            let fb_desc = D3D11_TEXTURE2D_DESC {
                Width: desc.Width,
                Height: desc.Height,
                MipLevels: 1,
                ArraySize: 1,
                Format: desc.Format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut tex = None;
            unsafe {
                self.device
                    .CreateTexture2D(&fb_desc, None, Some(&mut tex))
                    .map_err(|e| {
                        PlatformError::Other(format!("CreateTexture2D(srv_fallback): {e}"))
                    })?;
            }
            let tex = tex.ok_or_else(|| {
                PlatformError::Other("CreateTexture2D(srv_fallback) returned null".into())
            })?;
            self.srv_fallback = Some((desc.Width, desc.Height, desc.Format, tex));
        }
        let fb = self.srv_fallback.as_ref().unwrap().3.clone();
        unsafe {
            context.CopyResource(&fb, src);
        }
        Ok(fb)
    }

    /// Converts `src` (`R16G16B16A16_FLOAT`, `R10G10B10A2_UNORM`, or
    /// `R8G8B8A8_UNORM`) onto `dst_bgra` (which MUST carry
    /// `D3D11_BIND_RENDER_TARGET` and `DXGI_FORMAT_B8G8R8A8_UNORM`).
    pub(crate) fn convert_to_bgra(
        &mut self,
        context: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        dst_bgra: &ID3D11Texture2D,
        inv_white: f32,
        is_hdr10: bool,
    ) -> Result<(), PlatformError> {
        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            src.GetDesc(&mut src_desc);
        }
        let mode: u32 = if src_desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
            0
        } else if src_desc.Format == DXGI_FORMAT_R10G10B10A2_UNORM && is_hdr10 {
            2
        } else {
            1
        };
        let key = (mode, inv_white.to_bits());
        if self.last_params != key {
            let params = ShaderParams {
                mode,
                inv_white,
                _pad: [0.0; 2],
            };
            unsafe {
                context.UpdateSubresource(
                    &self.cbuf,
                    0,
                    None,
                    (&params as *const ShaderParams).cast::<c_void>(),
                    0,
                    0,
                );
            }
            self.last_params = key;
        }

        let srv_tex = self.ensure_srv_source(context, src, &src_desc)?;
        self.draw(context, &srv_tex, dst_bgra)
    }

    pub(crate) fn draw(
        &mut self,
        context: &ID3D11DeviceContext,
        srv_tex: &ID3D11Texture2D,
        dst_bgra: &ID3D11Texture2D,
    ) -> Result<(), PlatformError> {
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        unsafe {
            self.device
                .CreateShaderResourceView(srv_tex, None, Some(&mut srv))
                .map_err(|e| PlatformError::Other(format!("CreateShaderResourceView: {e}")))?;
        }
        let srv = srv
            .ok_or_else(|| PlatformError::Other("CreateShaderResourceView returned null".into()))?;
        self.draw_with_srv(context, &srv, dst_bgra)
    }

    pub(crate) fn draw_with_srv(
        &mut self,
        context: &ID3D11DeviceContext,
        srv: &ID3D11ShaderResourceView,
        dst_bgra: &ID3D11Texture2D,
    ) -> Result<(), PlatformError> {
        let mut dst_desc = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            dst_bgra.GetDesc(&mut dst_desc);
        }
        let rtv = self.get_or_create_rtv(dst_bgra)?;

        let viewport = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: dst_desc.Width as f32,
            Height: dst_desc.Height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };

        unsafe {
            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vs, None);
            context.PSSetShader(&self.ps, None);
            context.PSSetConstantBuffers(0, Some(&[Some(self.cbuf.clone())]));
            context.PSSetShaderResources(0, Some(&[Some(srv.clone())]));
            context.RSSetViewports(Some(&[viewport]));
            context.OMSetRenderTargets(Some(&[Some(rtv)]), None);
            context.Draw(3, 0);
            // Unbind SRV & RTV immediately so downstream stages see no hazard.
            context.PSSetShaderResources(0, Some(&[None]));
            context.OMSetRenderTargets(Some(&[None]), None);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::{create_bgra_texture, pick_render_gpu, readback_bytes, upload_bytes};
    use crate::gpu_wait::gpu_flush_and_wait;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_FLAG,
    };

    #[test]
    fn supported_format_predicate_covers_bgra_fp16_10bit_rgba() {
        assert!(is_supported_capture_format(DXGI_FORMAT_B8G8R8A8_UNORM));
        assert!(is_supported_capture_format(DXGI_FORMAT_R16G16B16A16_FLOAT));
        assert!(is_supported_capture_format(DXGI_FORMAT_R10G10B10A2_UNORM));
        assert!(is_supported_capture_format(DXGI_FORMAT_R8G8B8A8_UNORM));
    }

    #[test]
    fn hd_text_preserves_flat_fields_colour_and_borders_and_limits_stroke_gain() {
        let Ok(gpu) = pick_render_gpu() else { return };
        let src = create_bgra_texture(
            &gpu.device,
            8,
            8,
            D3D11_BIND_SHADER_RESOURCE,
            Default::default(),
        )
        .unwrap();
        let dst = create_bgra_texture(
            &gpu.device,
            8,
            8,
            D3D11_BIND_RENDER_TARGET,
            Default::default(),
        )
        .unwrap();
        let mut pixels = [[192u8, 192, 192, 255]; 64];
        pixels[0] = [120, 120, 120, 255];
        pixels[18] = [110, 110, 110, 255];
        pixels[21] = [60, 95, 220, 255];
        pixels[42] = [10, 10, 10, 255];
        pixels[45] = [200, 200, 200, 255];
        pixels[49] = [255; 4];
        upload_bytes(&gpu.context, &src, pixels.as_flattened(), 32).unwrap();
        let mut shader = BgraPass::for_hd_text(&gpu.device).unwrap();
        shader.draw(&gpu.context, &src, &dst).unwrap();
        gpu_flush_and_wait(&gpu.context).unwrap();
        let out = readback_bytes(&gpu.context, &dst, 32, 8).unwrap();
        let result = out.as_chunks::<4>().0;
        for i in [0, 21, 32, 45, 49] {
            assert_eq!(result[i], pixels[i], "pixel {i}");
        }
        assert_eq!(result[18], pixels[18]);
        assert_eq!(result[42], [5, 5, 5, 255]);
    }

    #[test]
    fn fp16_scrgb_gpu_shader_converts_linear_colors_to_bgra8_srgb() {
        let Ok(gpu) = pick_render_gpu() else {
            return;
        };
        let mut mapper =
            BgraPass::for_capture(&gpu.device).expect("capture shader must compile on D3D11");

        // 4x1 R16G16B16A16_FLOAT pixels:
        // [0] black (0, 0, 0)
        // [1] white (1.0, 1.0, 1.0)
        // [2] pure linear red (1.0, 0.0, 0.0) -> BGRA [0, 0, 255, 255]
        // [3] mid gray linear ~0.2140 (f16 0x32D6) -> sRGB ~127
        const F16_0: u16 = 0x0000;
        const F16_1: u16 = 0x3C00;
        const F16_MID: u16 = 0x32D6;
        let pixels: [[u16; 4]; 4] = [
            [F16_0, F16_0, F16_0, F16_1],
            [F16_1, F16_1, F16_1, F16_1],
            [F16_1, F16_0, F16_0, F16_1],
            [F16_MID, F16_MID, F16_MID, F16_1],
        ];
        let src_desc = D3D11_TEXTURE2D_DESC {
            Width: 4,
            Height: 1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr().cast::<c_void>(),
            SysMemPitch: (4 * 8) as u32,
            SysMemSlicePitch: 0,
        };
        let mut src_tex = None;
        unsafe {
            gpu.device
                .CreateTexture2D(&src_desc, Some(&init), Some(&mut src_tex))
                .expect("CreateTexture2D(FP16)");
        }
        let src_tex = src_tex.unwrap();
        let dst_bgra = create_bgra_texture(
            &gpu.device,
            4,
            1,
            D3D11_BIND_RENDER_TARGET,
            D3D11_RESOURCE_MISC_FLAG(0),
        )
        .expect("create_bgra_texture");

        mapper
            .convert_to_bgra(&gpu.context, &src_tex, &dst_bgra, 1.0, false)
            .expect("convert_to_bgra");
        gpu_flush_and_wait(&gpu.context).expect("flush");

        let bytes = readback_bytes(&gpu.context, &dst_bgra, 4 * 4, 1).expect("readback");
        assert_eq!(&bytes[0..4], &[0, 0, 0, 255], "black pixel");
        assert_eq!(&bytes[4..8], &[255, 255, 255, 255], "white pixel");
        assert_eq!(&bytes[8..12], &[0, 0, 255, 255], "red pixel in BGRA order");
        assert!(
            (120..=135).contains(&bytes[12]),
            "mid-gray linear ~0.214 must map to sRGB ~127, got {}",
            bytes[12]
        );
    }
}
