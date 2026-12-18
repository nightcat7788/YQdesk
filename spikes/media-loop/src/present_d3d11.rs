//! The direct D3D11 present path: decoded NV12 frames are converted to BGRA
//! on the render GPU straight into a flip-model swap chain's back buffer
//! and presented through `IDXGISwapChain1::Present1`. No wgpu, no Slint,
//! no UI thread: the pixels never leave GPU memory (`zero_copy` is always
//! true), which is the upper bound the Slint/wgpu route of Task 9 is
//! measured against.
//!
//! Per frame the presenter runs `GetBuffer(0)` -> NV12->BGRA
//! `VideoProcessorBlt` into the back buffer -> flush-and-wait (the import
//! timestamp is completion-inclusive, like Task 9's) -> `Present1(0, 0)`
//! (sync interval 0). The brief expected the loop to be paced near the
//! display refresh by flip-model back-pressure; measured on this stack
//! (Intel Arc 130T iGPU, Windows 11, DWM-composed window), `Present1`
//! with sync interval 0 never blocks, so the loop runs as fast as
//! synthesis + blt + flush-wait + present enqueue allow (~5-7 ms per
//! 1080p frame) - the same qualitative behavior as the Slint/wgpu loop of
//! Task 9. A display-paced loop would need sync interval 1 or a
//! frame-latency waitable object.

use std::path::Path;
use std::time::{Duration, Instant};

use spike_common::now_ms;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_PRESENT_PARAMETERS, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter, IDXGIDevice,
    IDXGIFactory1, IDXGIFactory2, IDXGISwapChain1,
};
use windows::core::{BOOL, Interface};

use crate::color::ColorConverter;
use crate::d3d11::Gpu;
use crate::gpu_wait::gpu_flush_and_wait;
use crate::present::PresentTiming;
use crate::win32_window::Win32Window;

/// Title of the presenter's window; the screenshot helper locates it by
/// handle directly, but the title keeps the window recognizable on the
/// desktop (same convention as the Slint presenter).
const WINDOW_TITLE: &str = "YQdesk media-loop present";

/// How long the WGC screenshot may wait for its first captured frame.
const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(5);

pub struct D3d11Presenter {
    width: u32,
    height: u32,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// Kept only so the screenshot helper can assemble a [`Gpu`]; copied
    /// from the `Gpu` the presenter was built with.
    adapter: windows::Win32::Graphics::Dxgi::DXGI_ADAPTER_DESC1,
    /// Warms itself up in `new`; one conversion pass runs at a time.
    converter: ColorConverter,
    /// Field order matters: the swap chain must release before the window
    /// it was created against is destroyed (fields drop in declaration
    /// order).
    swap_chain: IDXGISwapChain1,
    window: Win32Window,
}

impl D3d11Presenter {
    /// Creates the window and a 2-buffer flip-model BGRA swap chain on
    /// `gpu`'s device, sized to the window's client area.
    pub fn new(gpu: &Gpu, width: u32, height: u32) -> Result<Self, String> {
        let converter = ColorConverter::new(gpu).map_err(|e| format!("ColorConverter: {e}"))?;
        let window = Win32Window::new(WINDOW_TITLE, width, height)?;

        // The swap chain must live on the same adapter as the device that
        // converts into it, so take the factory the device came from:
        // device -> adapter -> factory (each GetParent one hop; QueryInterface
        // then reaches the IDXGIFactory2 method set that
        // CreateSwapChainForHwnd lives on).
        let dxgi_device: IDXGIDevice = gpu
            .device
            .cast()
            .map_err(|e| format!("cast IDXGIDevice: {e}"))?;
        let adapter: IDXGIAdapter = unsafe { dxgi_device.GetParent() }
            .map_err(|e| format!("IDXGIAdapter GetParent: {e}"))?;
        let factory1: IDXGIFactory1 =
            unsafe { adapter.GetParent() }.map_err(|e| format!("IDXGIFactory1 GetParent: {e}"))?;
        let factory: IDXGIFactory2 = factory1
            .cast()
            .map_err(|e| format!("cast IDXGIFactory2: {e}"))?;

        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: BOOL(0),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
        };
        let swap_chain = unsafe {
            factory.CreateSwapChainForHwnd(&gpu.device, window.hwnd, &desc, None, None::<_>)
        }
        .map_err(|e| format!("CreateSwapChainForHwnd: {e}"))?;

        Ok(Self {
            width,
            height,
            device: gpu.device.clone(),
            context: gpu.context.clone(),
            adapter: gpu.adapter,
            converter,
            swap_chain,
            window,
        })
    }

    /// Converts `nv12` into the swap chain's current back buffer (a GPU-side
    /// video-processor blt, no CPU involvement) and presents it. The import
    /// stage is a completion cost, matching Task 9's definition: the timer
    /// stops after a flush-and-wait, so the blt has finished on the GPU when
    /// the timestamp is taken. The submit stage is the `Present1` call;
    /// with sync interval 0 it returned without ever blocking in
    /// measurement, so the loop is not paced by the display (module doc).
    pub fn present(&mut self, nv12: &ID3D11Texture2D) -> Result<PresentTiming, String> {
        let t0 = Instant::now();
        let back_buffer: ID3D11Texture2D =
            unsafe { self.swap_chain.GetBuffer(0) }.map_err(|e| format!("GetBuffer(0): {e}"))?;
        self.converter
            .nv12_to_bgra(&self.context, nv12, &back_buffer, self.width, self.height)
            .map_err(|e| format!("nv12->bgra blt: {e}"))?;
        // The same CPU-side barrier the Slint route pays inside its import
        // stage: wait until the blt has finished so the import timestamp is
        // completion-inclusive (and the back buffer is known-ready when
        // Present1 hands it to DXGI).
        gpu_flush_and_wait(&self.context).map_err(|e| format!("d3d11 flush: {e}"))?;
        let import_or_upload_ms = now_ms(t0);

        let t1 = Instant::now();
        // Sync interval 0: measured on this stack Present1 returns without
        // waiting on the compositor, so this stage is an enqueue cost and
        // the loop is not display-paced.
        let params = DXGI_PRESENT_PARAMETERS::default();
        unsafe { self.swap_chain.Present1(0, DXGI_PRESENT(0), &params) }
            .ok()
            .map_err(|e| format!("Present1: {e}"))?;
        let submit_ms = now_ms(t1);

        Ok(PresentTiming {
            zero_copy: true,
            import_or_upload_ms,
            submit_ms,
        })
    }

    /// True while the presenter's window is still open.
    pub fn pump_events(&mut self) -> bool {
        self.window.pump_events()
    }

    /// The window's actual client area when the OS clamped it below the
    /// requested swap-chain size (`None` when they match).
    pub fn clamped_client(&self) -> Option<(u32, u32)> {
        let (cw, ch) = self.window.actual_client();
        if cw != self.width || ch != self.height {
            Some((cw, ch))
        } else {
            None
        }
    }

    /// Captures the presenter's own window through WGC (the single-frame
    /// helper the capture spike built) and stores it as a PNG at `path`.
    /// The blt of the last present must be finished before the compositor
    /// can show it, so this flushes and waits first.
    pub fn screenshot(&self, path: &Path) -> Result<(), String> {
        gpu_flush_and_wait(&self.context).map_err(|e| format!("d3d11 flush: {e}"))?;
        let gpu = Gpu {
            device: self.device.clone(),
            context: self.context.clone(),
            adapter: self.adapter,
        };
        let tex =
            crate::capture_window::capture_window(&gpu, self.window.hwnd, SCREENSHOT_TIMEOUT)?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut desc) };
        let bytes = crate::d3d11::readback_bytes(&self.context, &tex, desc.Width * 4, desc.Height)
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
