//! Windows inbox synchronous Media Foundation H.264 software encoder fallback
//! (`Microsoft H264 Video Encoder MFT`, preinstalled on Windows 10/11).
//!
//! Used automatically by [`crate::media::controlled_encoder_for`] whenever all
//! hardware MFT encoders on the render GPU are absent or reject initialization
//! (e.g., broken/headless GPU driver, VM, or hybrid-GPU LUID mismatch).

use windows::Win32::Foundation::VARIANT_BOOL;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_FLAG, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode, ICodecAPI, IMFActivate, IMFSample,
    IMFTransform, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_AVG_BITRATE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG2_PROFILE, MF_MT_SUBTYPE, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFSampleExtension_CleanPoint, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFTEnum2, MFVideoFormat_H264, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, eAVEncCommonRateControlMode_CBR, eAVEncH264VProfile_Base,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::{VARIANT, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4};
use windows::core::Interface;

use yq_core::clock::monotonic_ns;
use yq_core::platform::{CapturedFrame, EncodedBytes, Encoder, EncoderCapabilities, PlatformError};
use yq_core::protocol::Codec;

use crate::color::ColorConverter;
use crate::encoder::init_mf;
use crate::gpu::{Gpu, create_nv12_texture, create_staging_texture, readback_into};
use crate::mf_common::{map_mf_err, pack_two32, sample_is_keyframe};
use crate::texture::WinTexture;

pub struct SwMfH264Encoder {
    transform: IMFTransform,
    codec_api: Option<ICodecAPI>,
    gpu: Gpu,
    converter: ColorConverter,
    nv12_gpu: ID3D11Texture2D,
    nv12_staging: ID3D11Texture2D,
    nv12_buf: Vec<u8>,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    gop: u32,
    fps: u32,
    frame_ticks: i64,
    sample_time: i64,
    mft_provides_output_samples: bool,
    output_cb_size: u32,
    force_next_keyframe: bool,
    emitted_first_frame: bool,
}

// SAFETY: `SwMfH264Encoder` is owned exclusively by the sender thread after
// construction; COM MTA is joined before every entry point via `init_mf()`.
unsafe impl Send for SwMfH264Encoder {}

fn set_ui4(api: &ICodecAPI, guid: &windows::core::GUID, val: u32) {
    let mut var = VARIANT::default();
    var.Anonymous.Anonymous = core::mem::ManuallyDrop::new(VARIANT_0_0 {
        vt: VT_UI4,
        wReserved1: 0,
        wReserved2: 0,
        wReserved3: 0,
        Anonymous: VARIANT_0_0_0 { ulVal: val },
    });
    let _ = unsafe { api.SetValue(guid, &var) };
}

fn set_bool(api: &ICodecAPI, guid: &windows::core::GUID, val: bool) {
    let mut var = VARIANT::default();
    var.Anonymous.Anonymous = core::mem::ManuallyDrop::new(VARIANT_0_0 {
        vt: VT_BOOL,
        wReserved1: 0,
        wReserved2: 0,
        wReserved3: 0,
        Anonymous: VARIANT_0_0_0 {
            boolVal: VARIANT_BOOL(if val { -1 } else { 0 }),
        },
    });
    let _ = unsafe { api.SetValue(guid, &var) };
}

fn enumerate_sw_h264_encoders() -> Result<Vec<IMFActivate>, PlatformError> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
    let mut count = 0u32;
    let mut activations: *mut Option<IMFActivate> = std::ptr::null_mut();
    unsafe {
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            Some(&input),
            Some(&output),
            None,
            &mut activations,
            &mut count,
        )
        .map_err(|e| map_mf_err("MFTEnum2(sw H264)", e))?;
        if activations.is_null() {
            return Ok(Vec::new());
        }
        let out = if count == 0 {
            Vec::new()
        } else {
            let slice = std::slice::from_raw_parts(activations, count as usize);
            slice
                .iter()
                .filter_map(|slot| std::ptr::read(slot))
                .collect()
        };
        CoTaskMemFree(Some(activations.cast()));
        Ok(out)
    }
}

impl SwMfH264Encoder {
    pub fn new(
        gpu: &Gpu,
        width: u16,
        height: u16,
        bitrate_kbps: u32,
        gop: u32,
        frame_rate: u32,
    ) -> Result<Self, PlatformError> {
        init_mf();
        let w = u32::from(width.max(16) & !1);
        let h = u32::from(height.max(16) & !1);
        let fps = if frame_rate == 0 {
            60
        } else {
            frame_rate.min(60)
        };
        let candidates = enumerate_sw_h264_encoders()?;
        let Some(activate) = candidates.into_iter().next() else {
            return Err(PlatformError::Unsupported(
                "no Windows inbox software H.264 encoder MFT available".into(),
            ));
        };

        unsafe {
            let transform: IMFTransform = activate
                .ActivateObject()
                .map_err(|e| map_mf_err("ActivateObject(sw H264)", e))?;

            let codec_api = transform.cast::<ICodecAPI>().ok();
            if let Some(api) = &codec_api {
                set_bool(api, &CODECAPI_AVLowLatencyMode, true);
                set_ui4(api, &CODECAPI_AVEncMPVDefaultBPictureCount, 0);
            }

            let out_type =
                MFCreateMediaType().map_err(|e| map_mf_err("MFCreateMediaType(out)", e))?;
            out_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| map_mf_err("sw out MAJOR_TYPE", e))?;
            out_type
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
                .map_err(|e| map_mf_err("sw out SUBTYPE", e))?;
            out_type
                .SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Base.0 as u32)
                .map_err(|e| map_mf_err("sw out PROFILE", e))?;
            out_type
                .SetUINT32(&MF_MT_AVG_BITRATE, bitrate_kbps.saturating_mul(1000))
                .map_err(|e| map_mf_err("sw out BITRATE", e))?;
            out_type
                .SetUINT64(&MF_MT_FRAME_SIZE, pack_two32(w, h))
                .map_err(|e| map_mf_err("sw out FRAME_SIZE", e))?;
            out_type
                .SetUINT64(&MF_MT_FRAME_RATE, pack_two32(fps, 1))
                .map_err(|e| map_mf_err("sw out FRAME_RATE", e))?;
            out_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|e| map_mf_err("sw out INTERLACE_MODE", e))?;
            transform
                .SetOutputType(0, &out_type, 0)
                .map_err(|e| map_mf_err("sw SetOutputType", e))?;

            let in_type =
                MFCreateMediaType().map_err(|e| map_mf_err("MFCreateMediaType(in)", e))?;
            in_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| map_mf_err("sw in MAJOR_TYPE", e))?;
            in_type
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
                .map_err(|e| map_mf_err("sw in SUBTYPE", e))?;
            in_type
                .SetUINT64(&MF_MT_FRAME_SIZE, pack_two32(w, h))
                .map_err(|e| map_mf_err("sw in FRAME_SIZE", e))?;
            in_type
                .SetUINT64(&MF_MT_FRAME_RATE, pack_two32(fps, 1))
                .map_err(|e| map_mf_err("sw in FRAME_RATE", e))?;
            in_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|e| map_mf_err("sw in INTERLACE_MODE", e))?;
            transform
                .SetInputType(0, &in_type, 0)
                .map_err(|e| map_mf_err("sw SetInputType", e))?;

            if let Some(api) = &codec_api {
                set_ui4(
                    api,
                    &CODECAPI_AVEncCommonRateControlMode,
                    eAVEncCommonRateControlMode_CBR.0 as u32,
                );
                set_ui4(
                    api,
                    &CODECAPI_AVEncCommonMeanBitRate,
                    bitrate_kbps.saturating_mul(1000),
                );
                set_ui4(api, &CODECAPI_AVEncMPVGOPSize, gop);
                set_ui4(api, &CODECAPI_AVEncMPVDefaultBPictureCount, 0);
                set_bool(api, &CODECAPI_AVLowLatencyMode, true);
            }

            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(|e| map_mf_err("sw BEGIN_STREAMING", e))?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(|e| map_mf_err("sw START_OF_STREAM", e))?;

            let stream_info = transform
                .GetOutputStreamInfo(0)
                .map_err(|e| map_mf_err("sw GetOutputStreamInfo", e))?;
            let mft_provides_output_samples = stream_info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                    as u32
                != 0;

            let converter = ColorConverter::new(gpu)?;
            let nv12_gpu = create_nv12_texture(
                &gpu.device,
                w,
                h,
                D3D11_BIND_RENDER_TARGET,
                D3D11_RESOURCE_MISC_FLAG(0),
            )?;
            let nv12_staging = create_staging_texture(&gpu.device, w, h, DXGI_FORMAT_NV12)?;

            Ok(Self {
                transform,
                codec_api,
                gpu: gpu.clone(),
                converter,
                nv12_gpu,
                nv12_staging,
                nv12_buf: Vec::with_capacity((w as usize) * (h as usize) * 3 / 2),
                width: w as u16,
                height: h as u16,
                bitrate_kbps,
                gop,
                fps,
                frame_ticks: 10_000_000i64 / i64::from(fps),
                sample_time: 0,
                mft_provides_output_samples,
                output_cb_size: stream_info.cbSize.max(512 * 1024),
                force_next_keyframe: true,
                emitted_first_frame: false,
            })
        }
    }

    fn pull_output(&mut self) -> Result<Option<(Vec<u8>, bool)>, PlatformError> {
        unsafe {
            for _ in 0..4 {
                let mut allocated: Option<IMFSample> = None;
                if !self.mft_provides_output_samples {
                    let s = MFCreateSample().map_err(|e| map_mf_err("sw out sample", e))?;
                    let b = MFCreateMemoryBuffer(self.output_cb_size)
                        .map_err(|e| map_mf_err("sw out buffer", e))?;
                    s.AddBuffer(&b)
                        .map_err(|e| map_mf_err("sw out AddBuffer", e))?;
                    allocated = Some(s);
                }
                let mut out_buf = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: core::mem::ManuallyDrop::new(allocated),
                    dwStatus: 0,
                    pEvents: core::mem::ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let res = self.transform.ProcessOutput(0, &mut out_buf, &mut status);
                let sample =
                    core::mem::ManuallyDrop::into_inner(std::ptr::read(&out_buf[0].pSample));
                let _events =
                    core::mem::ManuallyDrop::into_inner(std::ptr::read(&out_buf[0].pEvents));
                match res {
                    Ok(()) => {
                        let Some(sample) = sample else {
                            return Ok(None);
                        };
                        let clean_point = sample.GetUINT32(&MFSampleExtension_CleanPoint).ok();
                        let contig = sample
                            .ConvertToContiguousBuffer()
                            .map_err(|e| map_mf_err("sw ConvertToContiguousBuffer", e))?;
                        let mut ptr = std::ptr::null_mut::<u8>();
                        let mut max_len = 0u32;
                        let mut cur_len = 0u32;
                        contig
                            .Lock(&mut ptr, Some(&mut max_len), Some(&mut cur_len))
                            .map_err(|e| map_mf_err("sw Lock", e))?;
                        let len = cur_len as usize;
                        let bytes = if len > 0 && !ptr.is_null() && len <= max_len as usize {
                            std::slice::from_raw_parts(ptr, len).to_vec()
                        } else {
                            Vec::new()
                        };
                        let _ = contig.Unlock();
                        let keyframe = sample_is_keyframe(Codec::H264, &bytes, clean_point);
                        return Ok(Some((bytes, keyframe)));
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        if let Ok(new_type) = self.transform.GetOutputAvailableType(0, 0) {
                            let _ = self.transform.SetOutputType(0, &new_type, 0);
                            if let Ok(info) = self.transform.GetOutputStreamInfo(0) {
                                self.mft_provides_output_samples = info.dwFlags
                                    & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                                        | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                                        as u32
                                    != 0;
                                self.output_cb_size = info.cbSize.max(512 * 1024);
                            }
                        }
                        continue;
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                    Err(e) => return Err(map_mf_err("sw ProcessOutput", e)),
                }
            }
            Ok(None)
        }
    }
}

impl Encoder for SwMfH264Encoder {
    fn encode(
        &mut self,
        frame: CapturedFrame,
        force_keyframe: bool,
    ) -> Result<EncodedBytes, PlatformError> {
        init_mf();
        let bgra = WinTexture::from_video(&frame.texture)?;
        let (w_u32, h_u32) = (u32::from(self.width), u32::from(self.height));
        self.converter
            .bgra_to_nv12(&self.gpu.context, bgra, &self.nv12_gpu, w_u32, h_u32)?;
        let w = usize::from(self.width);
        let rows = usize::from(self.height) * 3 / 2;
        readback_into(
            &self.gpu.context,
            &self.nv12_gpu,
            &self.nv12_staging,
            w,
            rows,
            &mut self.nv12_buf,
        )?;

        if force_keyframe || self.force_next_keyframe {
            self.force_next_keyframe = false;
            if let Some(api) = &self.codec_api {
                set_ui4(api, &CODECAPI_AVEncVideoForceKeyFrame, 1);
            }
        }

        unsafe {
            let len_u32 = u32::try_from(self.nv12_buf.len())
                .map_err(|_| PlatformError::Other("NV12 buffer too large".into()))?;
            let mem = MFCreateMemoryBuffer(len_u32)
                .map_err(|e| map_mf_err("sw MFCreateMemoryBuffer", e))?;
            let mut ptr = std::ptr::null_mut::<u8>();
            let mut max_len = 0u32;
            mem.Lock(&mut ptr, Some(&mut max_len), None)
                .map_err(|e| map_mf_err("sw in Lock", e))?;
            if ptr.is_null() || (max_len as usize) < self.nv12_buf.len() {
                let _ = mem.Unlock();
                return Err(PlatformError::Other("sw MF buffer too small or null".into()));
            }
            std::ptr::copy_nonoverlapping(self.nv12_buf.as_ptr(), ptr, self.nv12_buf.len());
            mem.Unlock().map_err(|e| map_mf_err("sw in Unlock", e))?;
            mem.SetCurrentLength(len_u32)
                .map_err(|e| map_mf_err("sw SetCurrentLength", e))?;

            let sample = MFCreateSample().map_err(|e| map_mf_err("sw in sample", e))?;
            sample
                .AddBuffer(&mem)
                .map_err(|e| map_mf_err("sw in AddBuffer", e))?;
            sample
                .SetSampleTime(self.sample_time)
                .map_err(|e| map_mf_err("sw SetSampleTime", e))?;
            sample
                .SetSampleDuration(self.frame_ticks)
                .map_err(|e| map_mf_err("sw SetSampleDuration", e))?;
            self.sample_time = self.sample_time.saturating_add(self.frame_ticks);

            self.transform
                .ProcessInput(0, &sample, 0)
                .map_err(|e| map_mf_err("sw ProcessInput", e))?;

            let mut out = self.pull_output()?;
            // Microsoft inbox H.264 MFT often buffers the very first input
            // frame before emitting the opening IDR; prime with up to 2 extra
            // copies of the initial static frame so static desktops render
            // immediately instead of stalling at 0 frames.
            if out.is_none() && !self.emitted_first_frame {
                for _ in 0..2 {
                    let prime_sample =
                        MFCreateSample().map_err(|e| map_mf_err("sw prime sample", e))?;
                    prime_sample
                        .AddBuffer(&mem)
                        .map_err(|e| map_mf_err("sw prime AddBuffer", e))?;
                    prime_sample
                        .SetSampleTime(self.sample_time)
                        .map_err(|e| map_mf_err("sw prime SetSampleTime", e))?;
                    prime_sample
                        .SetSampleDuration(self.frame_ticks)
                        .map_err(|e| map_mf_err("sw prime SetSampleDuration", e))?;
                    self.sample_time = self.sample_time.saturating_add(self.frame_ticks);
                    if self.transform.ProcessInput(0, &prime_sample, 0).is_err() {
                        break;
                    }
                    out = self.pull_output()?;
                    if out.is_some() {
                        break;
                    }
                }
            }
            let (data, keyframe) = out.unwrap_or_default();
            if !data.is_empty() {
                self.emitted_first_frame = true;
            }
            Ok(EncodedBytes {
                width: self.width,
                height: self.height,
                keyframe,
                codec: Codec::H264,
                data,
                encode_done_ns: monotonic_ns(),
            })
        }
    }

    fn set_bitrate_kbps(&mut self, kbps: u32) -> Result<bool, PlatformError> {
        self.bitrate_kbps = kbps;
        if let Some(api) = &self.codec_api {
            set_ui4(
                api,
                &CODECAPI_AVEncCommonMeanBitRate,
                kbps.saturating_mul(1000),
            );
        }
        Ok(false)
    }

    fn capabilities(&self) -> EncoderCapabilities {
        EncoderCapabilities {
            bitrate_honoured: false,
            scaled_rebuild: false,
            intra_refresh: false,
        }
    }

    fn rebuild_at(&mut self, bitrate_kbps: u32) -> Result<(), PlatformError> {
        let fresh = Self::new(
            &self.gpu,
            self.width,
            self.height,
            bitrate_kbps,
            self.gop,
            self.fps,
        )?;
        *self = fresh;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::{create_bgra_texture, pick_render_gpu};
    use yq_core::protocol::DisplayInfo;

    #[test]
    fn inbox_sw_h264_encoder_initializes_and_encodes_keyframe() {
        let Ok(gpu) = pick_render_gpu() else {
            return;
        };
        let mut enc = SwMfH264Encoder::new(&gpu, 640, 360, 2_000, 60, 30)
            .expect("Windows inbox SW H.264 MFT must initialize");
        let tex = create_bgra_texture(
            &gpu.device,
            640,
            360,
            D3D11_BIND_RENDER_TARGET,
            D3D11_RESOURCE_MISC_FLAG(0),
        )
        .unwrap();
        let video_tex = WinTexture::new(tex).as_video_texture();
        let frame = CapturedFrame {
            texture: video_tex,
            capture_ns: monotonic_ns(),
            display: DisplayInfo {
                display_id: 0,
                width: 640,
                height: 360,
            },
        };
        let out = enc.encode(frame, true).expect("sw encode");
        assert!(
            !out.data.is_empty(),
            "software H.264 encoder must emit encoded bitstream bytes on the first static frame"
        );
        assert!(
            out.keyframe,
            "first emitted software H.264 frame must be marked as a keyframe"
        );
    }
}
