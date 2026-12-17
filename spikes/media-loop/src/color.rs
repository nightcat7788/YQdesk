//! GPU colour conversion BGRA <-> NV12 through the D3D11 video processor
//! (`ID3D11VideoContext::VideoProcessorBlt`), pinned to BT.709 with the
//! YCbCr side in limited range. Hardware encoders take NV12, screen capture
//! delivers BGRA, so this is the per-frame stage between them, including
//! the scale-down to the encode resolution.

use std::error::Error;
use std::mem::ManuallyDrop;
use std::time::Instant;

use spike_common::{Report, Samples, StageStat, collect_env, now_ms, write_json};
use windows::Win32::Foundation::{E_FAIL, RECT, TRUE};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_FLAG, D3D11_TEX2D_VPIV,
    D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11DeviceContext, ID3D11Texture2D, ID3D11VideoContext1,
    ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_TYPE,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709, DXGI_RATIONAL,
};
use windows::core::Interface;

use crate::args::Args;
use crate::d3d11::{self, Gpu};
use crate::gpu_wait::gpu_flush_and_wait;
use crate::synth;

/// Input side of the BGRA -> NV12 pass: RGB full range on BT.709 primaries,
/// which is what desktop capture delivers. RGB capture content has no
/// limited-range variant; the limited range is pinned on the YCbCr output.
const BGRA_COLOR_SPACE: DXGI_COLOR_SPACE_TYPE = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
/// Output side of the BGRA -> NV12 pass: YCbCr BT.709, limited ("studio")
/// range - the encoding target, matching [`bt709_limited_y`] on the CPU.
const NV12_COLOR_SPACE: DXGI_COLOR_SPACE_TYPE = DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709;

/// CPU reference for the BT.709 luma of an 8-bit RGB triple in a
/// limited-range output: `16 + (0.2126r + 0.7152g + 0.0722b) x 219 / 255`.
/// The GPU conversion is validated against this in tests/color.rs.
pub fn bt709_limited_y(r: u8, g: u8, b: u8) -> f64 {
    16.0 + (0.2126 * f64::from(r) + 0.7152 * f64::from(g) + 0.0722 * f64::from(b)) * 219.0 / 255.0
}

/// Which way a conversion pass runs; only the pinned colour spaces differ.
#[derive(Clone, Copy)]
enum Direction {
    BgraToNv12,
    Nv12ToBgra,
}

/// The video processor for one device: enumerator, processor and the video
/// device used to create input/output views. Colour spaces are not state
/// this struct carries - each pass pins them explicitly, so a converter
/// used in both directions never runs on stale driver defaults.
pub struct ColorConverter {
    video_device: ID3D11VideoDevice,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
}

impl ColorConverter {
    /// Creates the video processor on `gpu`'s device.
    pub fn new(gpu: &Gpu) -> windows::core::Result<Self> {
        let video_device: ID3D11VideoDevice = gpu.device.cast()?;
        // The content descriptor only tells the driver what the processor
        // will be used for (progressive 4K-ish streams at 60 fps); the
        // actual per-pass sizes come from the views and rects.
        let enumerator = unsafe {
            video_device.CreateVideoProcessorEnumerator(&D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
                InputWidth: 3840,
                InputHeight: 2160,
                OutputFrameRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
                OutputWidth: 3840,
                OutputHeight: 2160,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            })?
        };
        let processor = unsafe { video_device.CreateVideoProcessor(&enumerator, 0)? };
        let this = Self {
            video_device,
            enumerator,
            processor,
        };
        // Warm the processor up: on this driver the very first
        // `VideoProcessorBlt` of a process outputs the background colour
        // (limited-range black) instead of the converted stream - a
        // video-engine cold start that no state setting changes. Burn one
        // throwaway blit on tiny textures so every real conversion is
        // deterministic.
        let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
        let warm_src = d3d11::create_bgra_texture(&gpu.device, 64, 64, none, misc)?;
        let warm_dst =
            d3d11::create_nv12_texture(&gpu.device, 64, 64, D3D11_BIND_RENDER_TARGET, misc)?;
        this.make_pass(
            &gpu.context,
            &warm_src,
            &warm_dst,
            64,
            64,
            Direction::BgraToNv12,
        )?
        .submit()?;
        gpu_flush_and_wait(&gpu.context)?;
        Ok(this)
    }

    /// Converts one BGRA frame to NV12, scaling the full source onto
    /// `dst_w x dst_h`. One-shot convenience: the views and colour-space
    /// setup are paid per call, so pipelines that convert a fixed texture
    /// pair every frame should prefer [`ColorConverter::bgra_to_nv12_pass`].
    pub fn bgra_to_nv12(
        &self,
        context: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        dst: &ID3D11Texture2D,
        dst_w: u32,
        dst_h: u32,
    ) -> windows::core::Result<()> {
        self.make_pass(context, src, dst, dst_w, dst_h, Direction::BgraToNv12)?
            .submit()
    }

    /// Converts one NV12 frame back to BGRA (same one-shot trade-off as
    /// [`ColorConverter::bgra_to_nv12`]). The decode/present spikes use this
    /// to inspect decoder output on the CPU.
    pub fn nv12_to_bgra(
        &self,
        context: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        dst: &ID3D11Texture2D,
        dst_w: u32,
        dst_h: u32,
    ) -> windows::core::Result<()> {
        self.make_pass(context, src, dst, dst_w, dst_h, Direction::Nv12ToBgra)?
            .submit()
    }

    /// Prepares a reusable BGRA -> NV12 pass for a fixed texture pair: views
    /// are created and the colour spaces pinned once, so
    /// [`ConvertPass::submit`] is a single `VideoProcessorBlt` per frame -
    /// the shape an encoder pipeline runs at.
    pub fn bgra_to_nv12_pass(
        &self,
        context: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        dst: &ID3D11Texture2D,
        dst_w: u32,
        dst_h: u32,
    ) -> windows::core::Result<ConvertPass> {
        self.make_pass(context, src, dst, dst_w, dst_h, Direction::BgraToNv12)
    }

    fn make_pass(
        &self,
        context: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        dst: &ID3D11Texture2D,
        dst_w: u32,
        dst_h: u32,
        direction: Direction,
    ) -> windows::core::Result<ConvertPass> {
        let video_context: ID3D11VideoContext1 = context.cast()?;
        let (src_w, src_h) = texture_size(src);
        let input_view = self.create_input_view(src)?;
        let output_view = self.create_output_view(dst)?;
        let (stream_space, output_space) = match direction {
            Direction::BgraToNv12 => (BGRA_COLOR_SPACE, NV12_COLOR_SPACE),
            Direction::Nv12ToBgra => (NV12_COLOR_SPACE, BGRA_COLOR_SPACE),
        };
        unsafe {
            video_context.VideoProcessorSetStreamFrameFormat(
                &self.processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            // Disable the driver's automatic processing (procamp-style
            // adjustments) so the pinned matrix and range are what runs.
            video_context.VideoProcessorSetStreamAutoProcessingMode(&self.processor, 0, false);
            // Pin source and destination rects explicitly: full input scaled
            // onto the whole output, so scaling never depends on defaults.
            video_context.VideoProcessorSetStreamSourceRect(
                &self.processor,
                0,
                true,
                Some(&full_rect(src_w, src_h)),
            );
            video_context.VideoProcessorSetStreamDestRect(
                &self.processor,
                0,
                true,
                Some(&full_rect(dst_w, dst_h)),
            );
            video_context.VideoProcessorSetStreamColorSpace1(&self.processor, 0, stream_space);
            video_context.VideoProcessorSetOutputColorSpace1(&self.processor, output_space);
        }
        Ok(ConvertPass {
            video_context,
            processor: self.processor.clone(),
            input_view,
            output_view,
        })
    }

    fn create_input_view(
        &self,
        src: &ID3D11Texture2D,
    ) -> windows::core::Result<ID3D11VideoProcessorInputView> {
        let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                },
            },
        };
        let mut view = None;
        unsafe {
            self.video_device.CreateVideoProcessorInputView(
                src,
                &self.enumerator,
                &desc,
                Some(&mut view),
            )?;
        }
        view.ok_or_else(|| null("CreateVideoProcessorInputView returned no view"))
    }

    fn create_output_view(
        &self,
        dst: &ID3D11Texture2D,
    ) -> windows::core::Result<ID3D11VideoProcessorOutputView> {
        let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
            },
        };
        let mut view = None;
        unsafe {
            self.video_device.CreateVideoProcessorOutputView(
                dst,
                &self.enumerator,
                &desc,
                Some(&mut view),
            )?;
        }
        view.ok_or_else(|| null("CreateVideoProcessorOutputView returned no view"))
    }
}

/// A prepared conversion pass for one fixed texture pair: everything
/// expensive about a conversion (views, colour-space and rect state) done
/// once. [`ConvertPass::submit`] is then exactly one `VideoProcessorBlt`
/// call per frame, which is what the convert-mode stage timing measures.
pub struct ConvertPass {
    video_context: ID3D11VideoContext1,
    processor: ID3D11VideoProcessor,
    input_view: ID3D11VideoProcessorInputView,
    output_view: ID3D11VideoProcessorOutputView,
}

impl ConvertPass {
    /// Issues one `VideoProcessorBlt` for the prepared pass. The GPU runs it
    /// asynchronously; wait through `gpu_flush_and_wait` before reading the
    /// output texture.
    pub fn submit(&self) -> windows::core::Result<()> {
        // `pInputSurface` carries a bitwise (non-owning) copy of the view
        // pointer for the duration of the call: the current SDK header types
        // it as a single `ID3D11VideoProcessorInputView *pInputSurface` (the
        // pre-2020 headers had `ID3D11VideoProcessorInputView **
        // ppInputSurfaces` instead), and windows 0.101 wraps it in
        // `ManuallyDrop` so this borrowed copy is never released;
        // `self.input_view` owns the real reference.
        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: TRUE,
            OutputIndex: 0,
            InputFrameOrField: 0,
            PastFrames: 0,
            FutureFrames: 0,
            ppPastSurfaces: core::ptr::null_mut(),
            pInputSurface: ManuallyDrop::new(Some(unsafe { core::ptr::read(&self.input_view) })),
            ppFutureSurfaces: core::ptr::null_mut(),
            ppPastSurfacesRight: core::ptr::null_mut(),
            pInputSurfaceRight: ManuallyDrop::new(None),
            ppFutureSurfacesRight: core::ptr::null_mut(),
        };
        unsafe {
            self.video_context.VideoProcessorBlt(
                &self.processor,
                &self.output_view,
                0,
                core::slice::from_ref(&stream),
            )
        }
    }
}

/// `--mode convert`: measures the BGRA -> NV12 conversion stage (including
/// the scale-down to the encode resolution) through the D3D11 video
/// processor. In this track the only source is synthetic (track ruling R10):
/// WGC capture is built in a parallel worktree and is not in this base, so
/// each frame uploads a 3072x1920 synthetic BGRA pattern instead. The `Blt`
/// cost is content-independent, which keeps the numbers valid for the stage.
pub fn run_convert(args: &Args) -> Result<(), Box<dyn Error>> {
    if args.source != "synthetic" {
        return Err(format!(
            "--mode convert in this track supports only --source synthetic \
             (got {:?}); real capture sources are wired up at integration time",
            args.source
        )
        .into());
    }
    let (src_w, src_h) = (3072u32, 1920u32);
    let (w, h) = (args.width, args.height);

    let gpu = d3d11::pick_render_gpu()?;
    let adapter_name = d3d11::adapter_name(&gpu.adapter);
    println!(
        "render gpu: {adapter_name} (vendor 0x{:04x}, device 0x{:04x})",
        gpu.adapter.VendorId, gpu.adapter.DeviceId
    );

    let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
    let bgra_tex = d3d11::create_bgra_texture(&gpu.device, src_w, src_h, none, misc)?;
    // VideoProcessorBlt writes through a video output view, which needs the
    // render-target bind flag on the NV12 texture.
    let nv12_tex = d3d11::create_nv12_texture(&gpu.device, w, h, D3D11_BIND_RENDER_TARGET, misc)?;
    let converter = ColorConverter::new(&gpu)?;
    let pass = converter.bgra_to_nv12_pass(&gpu.context, &bgra_tex, &nv12_tex, w, h)?;

    // One warm-up submission so one-time driver work for this exact scale
    // lands outside the samples.
    pass.submit()?;
    gpu_flush_and_wait(&gpu.context)?;

    let frames = args.seconds * 60;
    let mut convert_submit = Samples::new();
    let mut convert_gpu = Samples::new();
    for frame in 0..frames {
        // CPU-side pattern synthesis and the upload are not part of the
        // conversion stage; the upload is fully completed (untimed flush
        // below) before the timed Blt, so convert_gpu_ms waits on the Blt
        // alone.
        let bgra = synth::make_bgra_pattern(src_w, src_h, frame);
        d3d11::upload_bytes(&gpu.context, &bgra_tex, &bgra, src_w * 4)?;
        gpu_flush_and_wait(&gpu.context)?;

        let t0 = Instant::now();
        pass.submit()?;
        convert_submit.push(now_ms(t0));

        let t0 = Instant::now();
        gpu_flush_and_wait(&gpu.context)?;
        convert_gpu.push(now_ms(t0));
    }

    let stages = vec![
        StageStat::new("convert_submit_ms", "ms", &convert_submit),
        StageStat::new("convert_gpu_ms", "ms", &convert_gpu),
    ];
    let env = collect_env();
    let on_ac = env.get("on_ac").and_then(|v| v.as_bool()).unwrap_or(false);
    let notes = vec![
        format!(
            "source: synthetic (track ruling R10) - WGC capture is not in \
             this base, so each frame uploads a {src_w}x{src_h} synthetic \
             BGRA pattern; VideoProcessorBlt cost is content-independent, \
             which keeps the stage numbers valid"
        ),
        format!(
            "resolution: {src_w}x{src_h} BGRA -> {w}x{h} NV12, frames: {frames} (seconds x 60 fps)"
        ),
        format!(
            "render adapter: {adapter_name} (vendor 0x{:04x})",
            gpu.adapter.VendorId
        ),
        format!("power: {}", if on_ac { "AC" } else { "battery or unknown" }),
        format!(
            "build profile: {}",
            if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            }
        ),
        "colour spaces pinned once per run: input stream \
         DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, output \
         DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709 (BT.709 limited \
         range); stream auto processing disabled"
            .to_string(),
        "convert_submit_ms times the VideoProcessorBlt call itself (views \
         and colour-space state are prepared once per run, outside the \
         timer); convert_gpu_ms times gpu_flush_and_wait for that \
         submission; the upload and its own completion wait sit outside \
         both timers"
            .to_string(),
    ];
    let report = Report {
        title: format!("media-loop convert {w}x{h}"),
        env,
        network_label: "none".to_string(),
        stages,
        notes,
    };
    if let Some(parent) = args.out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_json(&args.out, &report)?;

    for s in &report.stages {
        println!(
            "{:<18} n={} p50={:.3?}ms p95={:.3?}ms mean={:.3?}ms",
            s.name, s.count, s.p50, s.p95, s.mean
        );
    }
    println!("report: {}", args.out.display());
    Ok(())
}

/// (width, height) of a texture, from its cached description (no GPU call).
fn texture_size(tex: &ID3D11Texture2D) -> (u32, u32) {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { tex.GetDesc(&mut desc) };
    (desc.Width, desc.Height)
}

fn full_rect(w: u32, h: u32) -> RECT {
    RECT {
        left: 0,
        top: 0,
        right: w as i32,
        bottom: h as i32,
    }
}

fn null(what: &'static str) -> windows::core::Error {
    windows::core::Error::new(E_FAIL, what)
}
