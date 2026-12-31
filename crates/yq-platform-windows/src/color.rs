//! GPU colour conversion BGRA <-> NV12 through the D3D11 video processor
//! (`ID3D11VideoContext::VideoProcessorBlt`), pinned to BT.709 with the
//! YCbCr side in limited range. Hardware encoders take NV12, screen capture
//! delivers BGRA, so this is the per-frame stage between them, including
//! the scale-down to the encode resolution. Ported from the phase 0
//! `media-loop` spike (`color.rs`, without the measurement harness), with
//! errors mapped onto [`PlatformError`].

use std::mem::ManuallyDrop;

use windows::Win32::Foundation::{RECT, TRUE};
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

use crate::gpu::{Gpu, create_bgra_texture, create_nv12_texture};
use crate::gpu_wait::gpu_flush_and_wait;
use yq_core::platform::PlatformError;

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
    BgraToBgra,
}

/// The video processor for one device: enumerator, processor and the video
/// device used to create input/output views. Colour spaces are not state
/// this struct carries - each pass pins them explicitly, so a converter
/// used in both directions never runs on stale driver defaults.
pub struct ColorConverter {
    video_device: ID3D11VideoDevice,
    cached_context: ID3D11DeviceContext,
    video_context: ID3D11VideoContext1,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
}

/// Owns one of the encoder's existing rotating destinations. The view must
/// stay paired with the texture it writes, including across size rebuilds.
pub(crate) struct Nv12Target {
    pub(crate) texture: ID3D11Texture2D,
    view: ID3D11VideoProcessorOutputView,
}

impl ColorConverter {
    /// Creates the video processor on `gpu`'s device.
    pub fn new(gpu: &Gpu) -> Result<Self, PlatformError> {
        let video_device: ID3D11VideoDevice = gpu
            .device
            .cast()
            .map_err(|e| other("cast to ID3D11VideoDevice", e))?;
        let video_context: ID3D11VideoContext1 = gpu
            .context
            .cast()
            .map_err(|e| other("cast to ID3D11VideoContext1", e))?;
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
            })
        }
        .map_err(|e| other("CreateVideoProcessorEnumerator", e))?;
        let processor = unsafe { video_device.CreateVideoProcessor(&enumerator, 0) }
            .map_err(|e| other("CreateVideoProcessor", e))?;
        let this = Self {
            video_device,
            cached_context: gpu.context.clone(),
            video_context,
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
        let warm_src = create_bgra_texture(&gpu.device, 64, 64, none, misc)?;
        let warm_dst = create_nv12_texture(&gpu.device, 64, 64, D3D11_BIND_RENDER_TARGET, misc)?;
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
    /// setup are paid per call. Repeated encoding uses a prepared output.
    pub fn bgra_to_nv12(
        &self,
        context: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        dst: &ID3D11Texture2D,
        dst_w: u32,
        dst_h: u32,
    ) -> Result<(), PlatformError> {
        self.make_pass(context, src, dst, dst_w, dst_h, Direction::BgraToNv12)?
            .submit()
    }

    /// Converts one NV12 frame back to BGRA (same one-shot trade-off as
    /// [`ColorConverter::bgra_to_nv12`]). The decode/present path uses this
    /// to inspect decoder output on the CPU.
    pub fn nv12_to_bgra(
        &self,
        context: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        dst: &ID3D11Texture2D,
        dst_w: u32,
        dst_h: u32,
    ) -> Result<(), PlatformError> {
        self.make_pass(context, src, dst, dst_w, dst_h, Direction::Nv12ToBgra)?
            .submit()
    }

    /// GPU-scales/copies a BGRA8 texture onto a BGRA8 destination texture of
    /// `dst_w x dst_h` without leaving the RGB full-range color space.
    pub fn bgra_to_bgra(
        &self,
        context: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        dst: &ID3D11Texture2D,
        dst_w: u32,
        dst_h: u32,
    ) -> Result<(), PlatformError> {
        self.make_pass(context, src, dst, dst_w, dst_h, Direction::BgraToBgra)?
            .submit()
    }

    fn make_pass(
        &self,
        context: &ID3D11DeviceContext,
        src: &ID3D11Texture2D,
        dst: &ID3D11Texture2D,
        dst_w: u32,
        dst_h: u32,
        direction: Direction,
    ) -> Result<ConvertPass, PlatformError> {
        let output_view = self.create_output_view(dst)?;
        let video_context: ID3D11VideoContext1 = if context == &self.cached_context {
            self.video_context.clone()
        } else {
            context
                .cast()
                .map_err(|e| other("cast to ID3D11VideoContext1", e))?
        };
        let (src_w, src_h) = texture_size(src);
        let input_view = self.create_input_view(src)?;
        self.configure(&video_context, (src_w, src_h), (dst_w, dst_h), direction);
        Ok(ConvertPass {
            video_context,
            processor: self.processor.clone(),
            input_view,
            output_view,
        })
    }

    fn configure(
        &self,
        video_context: &ID3D11VideoContext1,
        (src_w, src_h): (u32, u32),
        (dst_w, dst_h): (u32, u32),
        direction: Direction,
    ) {
        let (stream_space, output_space) = match direction {
            Direction::BgraToNv12 => (BGRA_COLOR_SPACE, NV12_COLOR_SPACE),
            Direction::Nv12ToBgra => (NV12_COLOR_SPACE, BGRA_COLOR_SPACE),
            Direction::BgraToBgra => (BGRA_COLOR_SPACE, BGRA_COLOR_SPACE),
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
    }

    fn create_input_view(
        &self,
        src: &ID3D11Texture2D,
    ) -> Result<ID3D11VideoProcessorInputView, PlatformError> {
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
            )
        }
        .map_err(|e| other("CreateVideoProcessorInputView", e))?;
        view.ok_or_else(|| null("CreateVideoProcessorInputView returned no view"))
    }

    fn create_output_view(
        &self,
        dst: &ID3D11Texture2D,
    ) -> Result<ID3D11VideoProcessorOutputView, PlatformError> {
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
            )
        }
        .map_err(|e| other("CreateVideoProcessorOutputView", e))?;
        view.ok_or_else(|| null("CreateVideoProcessorOutputView returned no view"))
    }
}

/// Unlike the bidirectional public converter, this processor belongs to
/// exactly one encoder, always in BGRA -> NV12 mode on its own context.
/// Only geometry survives a frame. Never retain a capture surface.
pub(crate) struct EncoderConverter {
    inner: ColorConverter,
    layout: Option<Layout>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Layout {
    source: (u32, u32),
    target: (u32, u32),
}

impl Layout {
    fn submit<E>(
        self,
        cached: &mut Option<Self>,
        blit: impl FnOnce(bool) -> Result<(), E>,
    ) -> Result<(), E> {
        let changed = cached.take() != Some(self);
        blit(changed)?;
        *cached = Some(self);
        Ok(())
    }
}

impl EncoderConverter {
    pub(crate) fn new(gpu: &Gpu) -> Result<Self, PlatformError> {
        Ok(Self {
            inner: ColorConverter::new(gpu)?,
            layout: None,
        })
    }
    pub(crate) fn nv12_target(
        &self,
        texture: ID3D11Texture2D,
    ) -> Result<Nv12Target, PlatformError> {
        let view = self.inner.create_output_view(&texture)?;
        Ok(Nv12Target { texture, view })
    }

    pub(crate) fn bgra_to_target(
        &mut self,
        src: &ID3D11Texture2D,
        dst: &Nv12Target,
        dst_w: u32,
        dst_h: u32,
    ) -> Result<(), PlatformError> {
        let inner = &self.inner;
        let input = inner.create_input_view(src)?;
        let layout = Layout {
            source: texture_size(src),
            target: (dst_w, dst_h),
        };
        layout.submit(&mut self.layout, |changed| {
            if changed {
                inner.configure(
                    &inner.video_context,
                    layout.source,
                    layout.target,
                    Direction::BgraToNv12,
                );
            }
            submit_views(&inner.video_context, &inner.processor, &input, &dst.view)
        })
    }
}

/// Prepared views for one-shot conversions.
pub(crate) struct ConvertPass {
    video_context: ID3D11VideoContext1,
    processor: ID3D11VideoProcessor,
    input_view: ID3D11VideoProcessorInputView,
    output_view: ID3D11VideoProcessorOutputView,
}

impl ConvertPass {
    /// Issues one `VideoProcessorBlt` for the prepared pass. The GPU runs it
    /// asynchronously; wait through `gpu_flush_and_wait` before reading the
    /// output texture.
    pub(crate) fn submit(&self) -> Result<(), PlatformError> {
        submit_views(
            &self.video_context,
            &self.processor,
            &self.input_view,
            &self.output_view,
        )
    }
}

fn submit_views(
    video_context: &ID3D11VideoContext1,
    processor: &ID3D11VideoProcessor,
    input_view: &ID3D11VideoProcessorInputView,
    output_view: &ID3D11VideoProcessorOutputView,
) -> Result<(), PlatformError> {
    // `pInputSurface` carries a bitwise (non-owning) copy of the view
    // pointer for the duration of the call: the current SDK header types
    // it as a single `ID3D11VideoProcessorInputView *pInputSurface` (the
    // pre-2020 headers had `ID3D11VideoProcessorInputView **
    // ppInputSurfaces` instead), and windows 0.101 wraps it in
    // `ManuallyDrop` so this borrowed copy is never released;
    // `input_view` owns the real reference.
    let stream = D3D11_VIDEO_PROCESSOR_STREAM {
        Enable: TRUE,
        OutputIndex: 0,
        InputFrameOrField: 0,
        PastFrames: 0,
        FutureFrames: 0,
        ppPastSurfaces: core::ptr::null_mut(),
        pInputSurface: ManuallyDrop::new(Some(unsafe { core::ptr::read(input_view) })),
        ppFutureSurfaces: core::ptr::null_mut(),
        ppPastSurfacesRight: core::ptr::null_mut(),
        pInputSurfaceRight: ManuallyDrop::new(None),
        ppFutureSurfacesRight: core::ptr::null_mut(),
    };
    unsafe {
        video_context.VideoProcessorBlt(processor, output_view, 0, core::slice::from_ref(&stream))
    }
    .map_err(|e| other("VideoProcessorBlt", e))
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

fn null(what: &'static str) -> PlatformError {
    PlatformError::Other(format!("{what} (E_FAIL)"))
}

fn other(context: &str, e: windows::core::Error) -> PlatformError {
    PlatformError::Other(format!("{context}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::Layout;

    #[test]
    fn encoder_layout_reconfigures_after_source_resize_output_resize_or_failed_blit() {
        let mut cache = None;
        let a = Layout {
            source: (3840, 2160),
            target: (1920, 1080),
        };
        let b = Layout {
            source: (1920, 1080),
            ..a
        };
        let c = Layout {
            target: (1280, 720),
            ..b
        };
        for (layout, expected, fail) in [
            (a, true, false),
            (a, false, false),
            (b, true, false),
            (c, true, false),
            (c, false, true),
            (c, true, false),
        ] {
            let result = layout.submit(&mut cache, |changed| {
                assert_eq!(changed, expected);
                if fail { Err(()) } else { Ok(()) }
            });
            assert_eq!(result.is_err(), fail);
        }
    }
}
