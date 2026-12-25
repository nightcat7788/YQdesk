//! Windows 4:4:4 true-color lossless-text encoder and decoder wrapping
//! [`yq_core::media::yuv444`] with cached D3D11 staging readback, GPU
//! resize, and pooled BGRA8 output textures.

use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_RESOURCE_MISC_FLAG,
    D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

use crate::color::ColorConverter;
use crate::gpu::{Gpu, create_bgra_texture, create_staging_texture, readback_into, upload_bytes};
use crate::gpu_wait::GpuSync;
use crate::texture::WinTexture;
use yq_core::clock::monotonic_ns;
use yq_core::media::yuv444::{Yuv444Decoder, Yuv444Encoder};
use yq_core::platform::{
    CapturedFrame, CodedFrame, Decoder, EncodedBytes, Encoder, EncoderCapabilities, PlatformError,
    VideoTexture,
};
use yq_core::protocol::Codec;

/// Maximum free BGRA8 textures retained by [`WinYuv444Decoder`]'s output pool.
const BGRA_OUT_POOL_SIZE: usize = 4;

/// Windows `Encoder` producing [`Codec::Yuv444`] lossless-text frames from
/// captured D3D11 `BGRA8` textures.
///
/// Reuses one staging texture, one optional GPU resize surface, and one CPU
/// `Vec<u8>` buffer across frames to eliminate per-frame heap/texture churn.
pub struct WinYuv444Encoder {
    gpu: Gpu,
    width: u16,
    height: u16,
    inner: Yuv444Encoder,
    staging: Option<(u32, u32, ID3D11Texture2D)>,
    resize_tex: Option<(u32, u32, ID3D11Texture2D)>,
    converter: Option<ColorConverter>,
    gpu_sync: GpuSync,
    scratch_bgra: Vec<u8>,
    force_next_keyframe: bool,
}

impl WinYuv444Encoder {
    /// Creates a new `WinYuv444Encoder` targeting `width` x `height`.
    pub fn new(gpu: &Gpu, width: u16, height: u16) -> Result<Self, PlatformError> {
        if width == 0 || height == 0 {
            return Err(PlatformError::Other(format!(
                "WinYuv444Encoder dimensions must be non-zero, got {width}x{height}"
            )));
        }
        Ok(Self {
            gpu: gpu.clone(),
            width,
            height,
            inner: Yuv444Encoder::new(),
            staging: None,
            resize_tex: None,
            converter: None,
            gpu_sync: GpuSync::new(&gpu.device)?,
            scratch_bgra: Vec::with_capacity(usize::from(width) * usize::from(height) * 4),
            force_next_keyframe: true,
        })
    }

    pub fn width(&self) -> u16 {
        self.width
    }

    pub fn height(&self) -> u16 {
        self.height
    }

    fn ensure_staging(&mut self, w: u32, h: u32) -> Result<ID3D11Texture2D, PlatformError> {
        if let Some((sw, sh, tex)) = &self.staging
            && *sw == w
            && *sh == h
        {
            return Ok(tex.clone());
        }
        let tex = create_staging_texture(&self.gpu.device, w, h, DXGI_FORMAT_B8G8R8A8_UNORM)?;
        self.staging = Some((w, h, tex.clone()));
        Ok(tex)
    }

    fn ensure_resize_surface(&mut self, w: u32, h: u32) -> Result<ID3D11Texture2D, PlatformError> {
        if let Some((rw, rh, tex)) = &self.resize_tex
            && *rw == w
            && *rh == h
        {
            return Ok(tex.clone());
        }
        let tex = create_bgra_texture(
            &self.gpu.device,
            w,
            h,
            D3D11_BIND_RENDER_TARGET,
            D3D11_RESOURCE_MISC_FLAG(0),
        )?;
        self.resize_tex = Some((w, h, tex.clone()));
        Ok(tex)
    }
}

impl Encoder for WinYuv444Encoder {
    fn encode(
        &mut self,
        frame: CapturedFrame,
        force_keyframe: bool,
    ) -> Result<EncodedBytes, PlatformError> {
        let src_tex = WinTexture::from_video(&frame.texture)?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `src_tex` is a valid D3D11 texture reference.
        unsafe { src_tex.GetDesc(&mut desc) };
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(PlatformError::Other(format!(
                "WinYuv444Encoder expected BGRA8 input texture, got {:?}",
                desc.Format
            )));
        }
        if desc.Width == 0 || desc.Height == 0 {
            return Err(PlatformError::Other(
                "captured BGRA texture has zero dimensions".into(),
            ));
        }

        let target_w = u32::from(self.width);
        let target_h = u32::from(self.height);
        let readback_src = if desc.Width != target_w || desc.Height != target_h {
            if self.converter.is_none() {
                self.converter = Some(ColorConverter::new(&self.gpu)?);
            }
            let resize_tex = self.ensure_resize_surface(target_w, target_h)?;
            let converter = self
                .converter
                .as_ref()
                .expect("ColorConverter initialized above");
            converter.bgra_to_bgra(&self.gpu.context, src_tex, &resize_tex, target_w, target_h)?;
            self.gpu_sync.flush_and_wait(&self.gpu.context)?;
            resize_tex
        } else {
            src_tex.clone()
        };

        let staging = self.ensure_staging(target_w, target_h)?;
        let row_bytes = target_w as usize * 4;
        readback_into(
            &self.gpu.context,
            &readback_src,
            &staging,
            row_bytes,
            target_h as usize,
            &mut self.scratch_bgra,
        )?;

        let force = force_keyframe || self.force_next_keyframe;
        let (data, keyframe) =
            self.inner
                .encode_bgra(&self.scratch_bgra, self.width, self.height, force)?;
        self.force_next_keyframe = false;

        Ok(EncodedBytes {
            width: self.width,
            height: self.height,
            keyframe,
            codec: Codec::Yuv444,
            data,
            encode_done_ns: monotonic_ns(),
        })
    }

    fn rebuild_at(&mut self, _bitrate_kbps: u32) -> Result<(), PlatformError> {
        self.inner.reset();
        self.force_next_keyframe = true;
        Ok(())
    }

    fn capabilities(&self) -> EncoderCapabilities {
        // Keep bitrate_honoured, intra_refresh, and scaled_rebuild false so
        // adaptive bitrate/scaling never blurs lossless text.
        EncoderCapabilities {
            bitrate_honoured: false,
            scaled_rebuild: false,
            intra_refresh: false,
        }
    }
}

struct BgraOutPool {
    width: u32,
    height: u32,
    free: Vec<ID3D11Texture2D>,
}

struct BgraOutGuard {
    texture: Option<ID3D11Texture2D>,
    width: u32,
    height: u32,
    pool: Arc<Mutex<BgraOutPool>>,
}

impl Drop for BgraOutGuard {
    fn drop(&mut self) {
        let Some(tex) = self.texture.take() else {
            return;
        };
        if let Ok(mut inner) = self.pool.lock()
            && inner.width == self.width
            && inner.height == self.height
            && inner.free.len() < BGRA_OUT_POOL_SIZE
        {
            inner.free.push(tex);
        }
    }
}

/// Windows `Decoder` turning [`Codec::Yuv444`] frames back into pooled D3D11
/// `BGRA8` textures (`D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET`).
pub struct WinYuv444Decoder {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    inner: Yuv444Decoder,
    out_pool: Arc<Mutex<BgraOutPool>>,
    gpu_sync: GpuSync,
}

impl WinYuv444Decoder {
    pub fn new(gpu: &Gpu, width: u16, height: u16) -> Result<Self, PlatformError> {
        Ok(Self {
            device: gpu.device.clone(),
            context: gpu.context.clone(),
            inner: Yuv444Decoder::new(),
            out_pool: Arc::new(Mutex::new(BgraOutPool {
                width: u32::from(width),
                height: u32::from(height),
                free: Vec::with_capacity(BGRA_OUT_POOL_SIZE),
            })),
            gpu_sync: GpuSync::new(&gpu.device)?,
        })
    }
}

fn acquire_bgra_target(
    device: &ID3D11Device,
    out_pool: &Arc<Mutex<BgraOutPool>>,
    width: u32,
    height: u32,
) -> Result<ID3D11Texture2D, PlatformError> {
    let pooled = {
        let mut inner = out_pool.lock().unwrap_or_else(|e| e.into_inner());
        if inner.width != width || inner.height != height {
            inner.width = width;
            inner.height = height;
            inner.free.clear();
        }
        inner.free.pop()
    };
    match pooled {
        Some(tex) => Ok(tex),
        None => create_bgra_texture(
            device,
            width,
            height,
            D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET,
            D3D11_RESOURCE_MISC_FLAG(0),
        ),
    }
}

impl Decoder for WinYuv444Decoder {
    fn decode(&mut self, frame: &CodedFrame) -> Result<Option<VideoTexture>, PlatformError> {
        if Codec::from_u8(frame.header.codec) != Some(Codec::Yuv444) {
            return Err(PlatformError::Other(format!(
                "WinYuv444Decoder received unexpected codec byte {}",
                frame.header.codec
            )));
        }
        let (w, h, bgra) = self.inner.decode_to_bgra(&frame.data)?;
        let (wu, hu) = (u32::from(w), u32::from(h));
        let tex = acquire_bgra_target(&self.device, &self.out_pool, wu, hu)?;
        upload_bytes(&self.context, &tex, bgra, usize::from(w) * 4)?;
        self.gpu_sync.flush_and_wait(&self.context)?;
        let guard = BgraOutGuard {
            texture: Some(tex.clone()),
            width: wu,
            height: hu,
            pool: Arc::clone(&self.out_pool),
        };
        Ok(Some(
            WinTexture::with_keepalive(tex, guard).as_video_texture(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::readback_bytes;
    use windows::Win32::Graphics::Direct3D11::D3D11_BIND_FLAG;
    use yq_core::protocol::{DisplayInfo, FrameHeader};

    fn assert_send<T: Send>() {}
    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn encoder_and_decoder_are_send() {
        assert_send::<WinYuv444Encoder>();
        assert_send::<WinYuv444Decoder>();
        assert_send_sync::<BgraOutGuard>();
    }

    #[test]
    fn yuv444_d3d11_roundtrip_is_bit_exact_when_gpu_available() {
        let Ok(gpu) = crate::gpu::pick_render_gpu() else {
            return;
        };
        let (w, h) = (160u16, 96u16);
        let mut src_bgra = vec![0u8; usize::from(w) * usize::from(h) * 4];
        for y in 0..usize::from(h) {
            for x in 0..usize::from(w) {
                let off = (y * usize::from(w) + x) * 4;
                src_bgra[off] = ((x * 5) & 0xFF) as u8;
                src_bgra[off + 1] = ((y * 7) & 0xFF) as u8;
                src_bgra[off + 2] = (((x + y) * 3) & 0xFF) as u8;
                src_bgra[off + 3] = 255;
            }
        }
        // Sharp 1px red-on-black text stroke.
        for x in 20..80usize {
            let off = (24 * usize::from(w) + x) * 4;
            src_bgra[off] = 0;
            src_bgra[off + 1] = 0;
            src_bgra[off + 2] = 255;
            src_bgra[off + 3] = 255;
        }

        let src_tex = create_bgra_texture(
            &gpu.device,
            u32::from(w),
            u32::from(h),
            D3D11_BIND_FLAG(0),
            D3D11_RESOURCE_MISC_FLAG(0),
        )
        .unwrap();
        upload_bytes(&gpu.context, &src_tex, &src_bgra, usize::from(w) * 4).unwrap();

        let mut enc = WinYuv444Encoder::new(&gpu, w, h).unwrap();
        assert_eq!(
            enc.capabilities(),
            EncoderCapabilities {
                bitrate_honoured: false,
                scaled_rebuild: false,
                intra_refresh: false,
            }
        );

        let encoded = enc
            .encode(
                CapturedFrame {
                    texture: WinTexture::new(src_tex).as_video_texture(),
                    capture_ns: 1,
                    display: DisplayInfo {
                        display_id: 0,
                        width: w,
                        height: h,
                    },
                },
                false,
            )
            .unwrap();
        assert_eq!(encoded.codec, Codec::Yuv444);
        assert!(encoded.keyframe);

        let mut dec = WinYuv444Decoder::new(&gpu, w, h).unwrap();
        let coded = CodedFrame {
            header: FrameHeader {
                seq: 0,
                capture_ns: 1,
                codec: Codec::Yuv444.as_u8(),
                flags: yq_core::protocol::FLAG_KEYFRAME,
                display_id: 0,
                width: w,
                height: h,
                payload_len: encoded.data.len() as u32,
            },
            data: encoded.data,
        };
        let out_vt = dec.decode(&coded).unwrap().expect("decoded texture");
        let out_tex = WinTexture::from_video(&out_vt).unwrap();
        let out_bgra =
            readback_bytes(&gpu.context, out_tex, usize::from(w) * 4, usize::from(h)).unwrap();
        assert_eq!(out_bgra, src_bgra);

        // Also verify FlutterDxgiPresenter BGRA8 direct-copy fast-path.
        let pool = std::sync::Arc::new(crate::flutter_present::FlutterSurfacePool::new());
        let mut presenter = crate::flutter_present::FlutterDxgiPresenter::new(
            &gpu,
            std::sync::Arc::clone(&pool),
            u32::from(w),
            u32::from(h),
        )
        .unwrap();
        let submitted_ns = yq_core::platform::Presenter::present(&mut presenter, &out_vt).unwrap();
        assert!(submitted_ns > 0);
        let surface = pool.acquire_surface().expect("BGRA8 surface published");
        assert_eq!(
            (surface.width, surface.height),
            (u32::from(w), u32::from(h))
        );
        pool.release_surface(surface.slot_id, surface.submitted_ns);
        assert!(yq_core::platform::Presenter::take_rendered(&mut presenter).is_some());

        // Exercise GPU BGRA->BGRA resize path when source texture size != target size.
        let (src_w, src_h) = (320u16, 192u16);
        let big_bgra = vec![128u8; usize::from(src_w) * usize::from(src_h) * 4];
        let big_tex = create_bgra_texture(
            &gpu.device,
            u32::from(src_w),
            u32::from(src_h),
            D3D11_BIND_FLAG(0),
            D3D11_RESOURCE_MISC_FLAG(0),
        )
        .unwrap();
        upload_bytes(&gpu.context, &big_tex, &big_bgra, usize::from(src_w) * 4).unwrap();
        let resized = enc
            .encode(
                CapturedFrame {
                    texture: WinTexture::new(big_tex).as_video_texture(),
                    capture_ns: 2,
                    display: DisplayInfo {
                        display_id: 0,
                        width: src_w,
                        height: src_h,
                    },
                },
                false,
            )
            .unwrap();
        assert_eq!((resized.width, resized.height), (w, h));
        assert_eq!(resized.codec, Codec::Yuv444);
    }
}
