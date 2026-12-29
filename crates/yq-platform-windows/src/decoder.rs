//! Media Foundation hardware video decoder fed with the Annex-B elementary
//! stream the [`crate::encoder`] produces, implemented behind the
//! [`Decoder`] trait and returning caller-owned NV12 textures wrapped as
//! [`VideoTexture`].
//!
//! Ported from the phase 0 `media-loop` spike (`decoder.rs`), with errors
//! mapped onto [`PlatformError`].
//!
//! Two MFT shapes are supported, because drivers differ in how they
//! register their decoders:
//!
//! - **async** (vendor hardware MFTs, e.g. Intel/NVIDIA/AMD silicon MFTs):
//!   driven through `IMFMediaEventGenerator` (`METransformNeedInput` /
//!   `METransformHaveOutput`, polled with `GetEvent(MF_EVENT_FLAG_NO_WAIT)`),
//!   unlocked with `MF_TRANSFORM_ASYNC_UNLOCK`, and the MFT allocates its own
//!   output samples (`MFT_OUTPUT_STREAM_PROVIDES_SAMPLES`);
//! - **sync** (the D3D11-aware inbox decoders, e.g. "Microsoft H264 Video
//!   Decoder MF" - on this OS build the only H264 decoder besides Intel's
//!   M-JPEG one): no event generator, `ProcessInput` whenever the MFT
//!   accepts (`MF_E_NOTACCEPTING` means "pull an output first"), and the
//!   client allocates each output sample by wrapping a freshly created NV12
//!   texture (sized from the negotiated output type's `MF_MT_FRAME_SIZE`,
//!   e.g. 1920x1088 for 1080p) in `MFCreateDXGISurfaceBuffer`.
//!
//! Both shapes are D3D11-aware and decode on the render GPU's video engine
//! (DXVA) via the `IMFDXGIDeviceManager` bound to its device.
//!
//! # Decoder output lifetime
//!
//! A decoder MFT fills its own output sample and **reuses that surface** for
//! a later frame (async MFTs) or decodes straight into a surface the MFT
//! treats as a decode target (sync path). Either way the `ID3D11Texture2D`
//! behind `ProcessOutput`'s sample must not be handed out raw: the texture
//! behind `IMFDXGIBuffer::GetResource` is often one slice of an array
//! texture (hence `IMFDXGIBuffer::GetSubresourceIndex` +
//! `CopySubresourceRegion` rather than a whole-texture `CopyResource`, which
//! would also fail on subresource-count mismatch). [`MfDecoder::decode`]
//! therefore copies the decoded subresource into a freshly created NV12
//! texture the caller owns, runs `gpu_flush_and_wait` so the copy is
//! finished before it is handed out, and wraps only that copy in a
//! [`VideoTexture`]. Holding the MFT's own surface across calls would
//! silently see its contents overwritten.

use std::collections::{HashSet, VecDeque};
use std::mem::ManuallyDrop;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::VARIANT_BOOL;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_DECODER, D3D11_BIND_FLAG, D3D11_BOX, D3D11_RESOURCE_MISC_FLAG, D3D11_TEXTURE2D_DESC,
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_NV12;
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVLowLatencyMode, ICodecAPI, IMFActivate, IMFDXGIBuffer, IMFDXGIDeviceManager,
    IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform, METransformDrainComplete,
    METransformHaveOutput, METransformNeedInput, MF_E_BUFFERTOOSMALL, MF_E_NO_EVENTS_AVAILABLE,
    MF_E_NO_MORE_TYPES, MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_E_TRANSFORM_TYPE_NOT_SET, MF_EVENT_FLAG_NO_WAIT,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE, MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC,
    MF_TRANSFORM_ASYNC_UNLOCK, MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
    MFSampleExtension_CleanPoint, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_ALL,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::{VARIANT, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4};
use windows::core::{GUID, Interface};

use crate::encoder::{ensure_mta, init_mf};
use crate::gpu::{Gpu, create_nv12_texture};
use crate::gpu_wait::GpuSync;
use crate::mf_common::{
    coded_subtype, enumerate_hardware_mfts_on_adapter, friendly_name, map_mf_err, pack_two32,
};
use crate::texture::WinTexture;
use yq_core::platform::{CodedFrame, Decoder, PlatformError, VideoTexture};
use yq_core::protocol::Codec;

/// Poll interval for [`MfDecoder::wait_output`]'s event-driven wait. Short
/// enough to add at most a fraction of a millisecond to a frame's latency,
/// long enough to keep the CPU mostly idle while the MFT works.
const DECODER_WAIT_POLL: Duration = Duration::from_micros(200);

/// How long [`Decoder::decode`] waits for an output the submit path did not
/// deliver yet: the hardware decoder posts `METransformHaveOutput` about
/// 2 ms after its input, so without this wait every such frame would only
/// surface one call later.
const OUTPUT_WAIT: Duration = Duration::from_secs(2);

/// Same best-effort boolean codec-API knob as the encoder uses for
/// low-latency mode; unsupported knobs log a warning instead of failing.
/// The inbox H264 decoder's ICodecAPI wants the flag as VT_UI4 instead of
/// the documented VT_BOOL, so both spellings are tried.
fn codec_set_bool(api: &ICodecAPI, guid: &GUID, value: bool, what: &str) {
    let mut bool_var = VARIANT::default();
    bool_var.Anonymous.Anonymous = core::mem::ManuallyDrop::new(VARIANT_0_0 {
        vt: VT_BOOL,
        wReserved1: 0,
        wReserved2: 0,
        wReserved3: 0,
        Anonymous: VARIANT_0_0_0 {
            boolVal: VARIANT_BOOL(if value { -1 } else { 0 }),
        },
    });
    let mut ui4_var = VARIANT::default();
    ui4_var.Anonymous.Anonymous = core::mem::ManuallyDrop::new(VARIANT_0_0 {
        vt: VT_UI4,
        wReserved1: 0,
        wReserved2: 0,
        wReserved3: 0,
        Anonymous: VARIANT_0_0_0 {
            ulVal: u32::from(value),
        },
    });
    unsafe {
        match api.SetValue(guid, &bool_var) {
            Ok(()) => {}
            Err(_) => {
                if let Err(err) = api.SetValue(guid, &ui4_var) {
                    tracing::warn!("codec API {what} not accepted: {err}");
                }
            }
        }
    }
}

/// Maximum free NV12 textures retained by the decoder's reference-safe output
/// pool so steady-state decoding reuses GPU surfaces without overwriting any
/// surface still held downstream.
const DECODER_OUT_POOL_SIZE: usize = 4;

struct DecoderOutPool {
    width: u32,
    height: u32,
    free: Vec<ID3D11Texture2D>,
}

/// Keepalive guard attached to each pooled [`WinTexture`] handed out by
/// [`MfDecoder`]. Returns the texture to the pool's free list on drop only
/// when the pool's active dimensions still match and capacity allows;
/// otherwise releases the texture cleanly.
struct DecoderOutGuard {
    texture: Option<ID3D11Texture2D>,
    width: u32,
    height: u32,
    pool: Arc<Mutex<DecoderOutPool>>,
}

impl Drop for DecoderOutGuard {
    fn drop(&mut self) {
        let Some(tex) = self.texture.take() else {
            return;
        };
        if let Ok(mut inner) = self.pool.lock()
            && inner.width == self.width
            && inner.height == self.height
            && inner.free.len() < DECODER_OUT_POOL_SIZE
        {
            inner.free.push(tex);
        }
    }
}

pub struct MfDecoder {
    transform: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    async_mft: bool,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    sync: GpuSync,
    width: u32,
    height: u32,
    /// Size the MFT actually decodes into (from the negotiated output
    /// type's `MF_MT_FRAME_SIZE`; drivers decode into 16-aligned heights,
    /// e.g. 1920x1088 for 1080p).
    output_size: (u32, u32),
    /// Reusable sync-MFT scratch surface sized to `output_size`.
    client_surface: Option<(u32, u32, ID3D11Texture2D)>,
    /// Reference-safe free-list of caller-owned NV12 output textures sized to
    /// `(width, height)`. Textures are checked out via [`WinTexture::with_keepalive`]
    /// and returned on drop; if all pooled surfaces are still held downstream,
    /// a fresh overflow texture is allocated so live GPU surfaces are never
    /// overwritten in place.
    out_pool: Arc<Mutex<DecoderOutPool>>,
    // Held (not read) to keep the D3D device manager alive for the decoder's lifetime.
    #[allow(dead_code)]
    device_manager: IMFDXGIDeviceManager,
    output_type: IMFMediaType,
    frame_ticks: i64,
    sample_time: i64,
    /// Output textures already copied out of the MFT but not yet returned to
    /// the caller; served before new output so none is ever lost.
    pending: VecDeque<WinTexture>,
    need_input: bool,
    have_output: bool,
    drain_complete: bool,
    drain_started: bool,
    mft_provides_output_samples: bool,
    /// `display_aperture` has already warned once (per decoder instance)
    /// about an aperture whose offsets are not the top-left corner.
    aperture_offset_warned: bool,
}

/// Probes which hardware/D3D11-aware video decoders are available on `gpu`,
/// ordered by bandwidth efficiency (`HEVC > AV1 > H.264`). Always keeps
/// `Codec::H264` as the last fallback when present (or alone if probing fails).
pub fn list_supported_decoders(gpu: &Gpu) -> Vec<Codec> {
    init_mf();
    let mut out = Vec::with_capacity(3);
    for codec in [Codec::Hevc, Codec::Av1, Codec::H264] {
        if let Ok(matches) = decoder_candidates(gpu, codec)
            && !matches.is_empty()
        {
            out.push(codec);
        }
    }
    if !out.contains(&Codec::H264) {
        out.push(Codec::H264);
    }
    out
}

impl MfDecoder {
    /// Activates the first decoder of `codec` usable on the render GPU
    /// (adapter hardware MFT, else inbox D3D11-aware decoder) and configures
    /// it: D3D11-aware, async-unlocked when the MFT is async, NV12 output,
    /// low-latency mode on (best effort). Input is the codec's Annex-B
    /// elementary stream; the sample cadence is a nominal 60 fps (decoders
    /// only need monotonic timestamps; `new` deliberately carries no fps
    /// parameter).
    pub fn new(gpu: &Gpu, codec: Codec, width: u16, height: u16) -> Result<Self, PlatformError> {
        init_mf();
        let matches = decoder_candidates(gpu, codec)?;
        if matches.is_empty() {
            return Err(PlatformError::Unsupported(format!(
                "no {codec:?} decoder MFT found for the render GPU (adapter \
                 hardware list and inbox/Store decoder list are both empty)"
            )));
        }
        let (w, h) = (u32::from(width), u32::from(height));
        let mut last_err = None;
        for (idx, activate) in matches.into_iter().enumerate() {
            match Self::init_candidate(gpu, &activate, codec, w, h) {
                Ok(dec) => return Ok(dec),
                Err(err) => {
                    tracing::debug!(
                        ?codec,
                        candidate_idx = idx,
                        error = %err,
                        "decoder MFT candidate failed; trying next fallback"
                    );
                    last_err = Some(err);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| {
            PlatformError::Unsupported(format!("all {codec:?} decoder MFT candidates failed"))
        }))
    }

    fn init_candidate(
        gpu: &Gpu,
        activate: &IMFActivate,
        codec: Codec,
        w: u32,
        h: u32,
    ) -> Result<Self, PlatformError> {
        unsafe {
            let transform: IMFTransform = activate
                .ActivateObject()
                .map_err(|e| map_mf_err("ActivateObject", e))?;
            let attrs = transform
                .GetAttributes()
                .map_err(|e| map_mf_err("GetAttributes", e))?;
            let async_mft = attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0;
            // `MF_SA_D3D11_AWARE` is read-only on AMD AMF MFTs; keep best-effort.
            if let Err(err) = attrs.SetUINT32(&MF_SA_D3D11_AWARE, 1) {
                tracing::debug!("decoder MFT MF_SA_D3D11_AWARE is read-only ({err}); continuing");
            }
            if async_mft {
                // Async MFTs stay locked until the caller sets the unlock flag.
                attrs
                    .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                    .map_err(|e| map_mf_err("set MF_TRANSFORM_ASYNC_UNLOCK", e))?;
            }
            let events = if async_mft {
                Some(
                    transform
                        .cast::<IMFMediaEventGenerator>()
                        .map_err(|e| map_mf_err("cast to IMFMediaEventGenerator", e))?,
                )
            } else {
                None
            };

            // Device manager bound to the render GPU's D3D11 device; the
            // decoder allocates its decode surfaces there.
            let mut reset_token = 0u32;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut reset_token, &mut manager)
                .map_err(|e| map_mf_err("MFCreateDXGIDeviceManager", e))?;
            let device_manager = manager.ok_or_else(|| {
                PlatformError::Other("MFCreateDXGIDeviceManager produced no manager".into())
            })?;
            device_manager
                .ResetDevice(&gpu.device, reset_token)
                .map_err(|e| map_mf_err("IMFDXGIDeviceManager::ResetDevice", e))?;
            transform
                .ProcessMessage(
                    MFT_MESSAGE_SET_D3D_MANAGER,
                    device_manager.as_raw() as usize,
                )
                .map_err(|e| map_mf_err("MFT_MESSAGE_SET_D3D_MANAGER", e))?;

            // Type negotiation. Intel/async MFTs want the output type set
            // before the input type; some decoder MFTs refuse
            // GetOutputAvailableType (MF_E_TRANSFORM_TYPE_NOT_SET) until a
            // compressed input type exists, so fall back to input-first
            // when that happens.
            let mut input_set = false;
            let offered = match find_nv12_output(&transform) {
                Ok(t) => t,
                Err(err) if err.code() == MF_E_TRANSFORM_TYPE_NOT_SET => None,
                Err(err) => return Err(map_mf_err("GetOutputAvailableType", err)),
            };
            let output_type = match offered {
                Some(t) => t,
                None => {
                    let input_type = make_input_type(codec, w, h)?;
                    transform
                        .SetInputType(0, &input_type, 0)
                        .map_err(|e| map_mf_err("SetInputType", e))?;
                    input_set = true;
                    find_nv12_output(&transform)
                        .map_err(|e| map_mf_err("GetOutputAvailableType", e))?
                        .ok_or_else(|| {
                            PlatformError::Unsupported(format!(
                                "decoder offers no NV12 output for {codec:?}"
                            ))
                        })?
                }
            };
            transform
                .SetOutputType(0, &output_type, 0)
                .map_err(|e| map_mf_err("SetOutputType", e))?;
            if !input_set {
                let input_type = make_input_type(codec, w, h)?;
                transform
                    .SetInputType(0, &input_type, 0)
                    .map_err(|e| map_mf_err("SetInputType", e))?;
            }

            // The size the MFT decodes into; client-allocated output
            // surfaces must match it (1080p typically decodes into a
            // 1920x1088 surface).
            let frame_size = output_type.GetUINT64(&MF_MT_FRAME_SIZE).ok();
            let output_size = match frame_size {
                Some(packed) => ((packed >> 32) as u32, packed as u32),
                None => (w, h.next_multiple_of(16)),
            };

            // Low-latency mode keeps the decoder from buffering output past
            // the reference depth. Best effort: unsupported knobs log a
            // warning instead of failing.
            let codec_api = transform.cast::<ICodecAPI>().ok();
            if let Some(api) = &codec_api {
                codec_set_bool(api, &CODECAPI_AVLowLatencyMode, true, "low latency mode");
            }

            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(|e| map_mf_err("MFT_MESSAGE_NOTIFY_BEGIN_STREAMING", e))?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(|e| map_mf_err("MFT_MESSAGE_NOTIFY_START_OF_STREAM", e))?;

            let stream_info = transform
                .GetOutputStreamInfo(0)
                .map_err(|e| map_mf_err("GetOutputStreamInfo", e))?;
            let mft_provides_output_samples = stream_info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                    as u32
                != 0;

            Ok(Self {
                events,
                async_mft,
                device: gpu.device.clone(),
                context: gpu.context.clone(),
                sync: GpuSync::new(&gpu.device)?,
                width: w,
                height: h,
                output_size,
                client_surface: None,
                out_pool: Arc::new(Mutex::new(DecoderOutPool {
                    width: w,
                    height: h,
                    free: Vec::with_capacity(DECODER_OUT_POOL_SIZE),
                })),
                device_manager,
                transform,
                output_type,
                frame_ticks: 10_000_000i64 / 60, // nominal 60 fps cadence
                sample_time: 0,
                pending: VecDeque::new(),
                need_input: false,
                have_output: false,
                drain_complete: false,
                drain_started: false,
                mft_provides_output_samples,
                aperture_offset_warned: false,
            })
        }
    }

    /// Submits one encoded frame and returns a decoded NV12 texture when one
    /// is already ready (possibly from an earlier submission; the pipeline
    /// runs at depth >= 1). The texture is the caller's own copy - see the
    /// module header on decoder output lifetime.
    fn decode_internal(
        &mut self,
        data: &[u8],
        keyframe: bool,
    ) -> Result<Option<WinTexture>, PlatformError> {
        if self.async_mft {
            self.decode_async(data, keyframe)
        } else {
            self.decode_sync(data, keyframe)
        }
    }

    /// Async-MFT path: wait for `METransformNeedInput`, submit, then pull
    /// any output that became ready.
    fn decode_async(
        &mut self,
        data: &[u8],
        keyframe: bool,
    ) -> Result<Option<WinTexture>, PlatformError> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            self.pump_events()?;
            if self.need_input {
                break;
            }
            // The MFT will not post METransformNeedInput while output is
            // pending, so take output while waiting or we deadlock.
            if self.have_output {
                self.have_output = false;
                if let Some(tex) = self.take_output()? {
                    self.pending.push_back(tex);
                }
                continue;
            }
            if Instant::now() >= deadline {
                return Err(PlatformError::Other(
                    "timed out waiting for METransformNeedInput".into(),
                ));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        self.need_input = false;

        self.submit_bytes(data, keyframe)?;

        // Grab output that has become ready in the meantime.
        self.pump_events()?;
        if self.have_output {
            self.have_output = false;
            if let Some(tex) = self.take_output()? {
                self.pending.push_back(tex);
            }
        }
        Ok(self.pending.pop_front())
    }

    /// Sync-MFT path: drain whatever output is ready, submit the input
    /// (pulling an output when the MFT refuses more input), and try once
    /// more - sync decoders often emit the frame right after its input.
    fn decode_sync(
        &mut self,
        data: &[u8],
        keyframe: bool,
    ) -> Result<Option<WinTexture>, PlatformError> {
        if let Some(tex) = self.take_output()? {
            self.pending.push_back(tex);
        }
        unsafe {
            let sample = self.make_input_sample(data, keyframe)?;
            match self.transform.ProcessInput(0, &sample, 0) {
                Ok(()) => {}
                Err(err) if err.code() == MF_E_NOTACCEPTING => {
                    // Input queue full: produce one output, then retry once.
                    if let Some(tex) = self.take_output()? {
                        self.pending.push_back(tex);
                    }
                    self.transform
                        .ProcessInput(0, &sample, 0)
                        .map_err(|e| map_mf_err("ProcessInput", e))?;
                }
                Err(err) => return Err(map_mf_err("ProcessInput", err)),
            }
        }
        if let Some(tex) = self.take_output()? {
            self.pending.push_back(tex);
        }
        Ok(self.pending.pop_front())
    }

    /// Blocks until one decoded frame is ready (or the timeout expires):
    /// pumps events and pulls the output as soon as `METransformHaveOutput`
    /// arrives. Serves frames already pulled into the pending queue first.
    /// Unlike [`MfDecoder::decode_internal`], this never submits input - it
    /// only waits for the output of an already-submitted frame, the same
    /// additive shape the encoder's `wait_output` has. Needed because after
    /// a submit the async MFT posts `HaveOutput` ~2 ms later, so the frame
    /// would otherwise only surface at the next call, one full frame
    /// interval later. Returns `None` on timeout or once the MFT reports
    /// `METransformDrainComplete` with nothing left to pull.
    fn wait_output(&mut self, timeout: Duration) -> Result<Option<WinTexture>, PlatformError> {
        if let Some(tex) = self.pending.pop_front() {
            return Ok(Some(tex));
        }
        let deadline = Instant::now() + timeout;
        loop {
            self.pump_events()?;
            if self.have_output {
                self.have_output = false;
                match self.take_output()? {
                    Some(tex) => return Ok(Some(tex)),
                    // The type-change renegotiation path can eat the event;
                    // keep waiting, the MFT will post the output again.
                    None => continue,
                }
            }
            // Sync MFTs have no event generator: poll ProcessOutput directly
            // (`MF_E_TRANSFORM_NEED_MORE_INPUT` just means "not ready yet").
            if !self.async_mft
                && let Some(tex) = self.take_output()?
            {
                return Ok(Some(tex));
            }
            if self.drain_complete && self.pending.is_empty() {
                return Ok(None);
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(DECODER_WAIT_POLL);
        }
    }

    /// Waits up to `timeout` for pending output after a drain command.
    /// Returns `None` once the decoder reports `METransformDrainComplete`
    /// (async) / `MF_E_TRANSFORM_NEED_MORE_INPUT` (sync) with no more output
    /// pending, or on timeout.
    pub fn drain(&mut self, timeout: Duration) -> Result<Option<VideoTexture>, PlatformError> {
        ensure_mta();
        let tex = self.drain_internal(timeout)?;
        Ok(tex.map(|tex| tex.as_video_texture()))
    }

    /// [`MfDecoder::drain`] on the [`WinTexture`] level (the wrap into a
    /// [`VideoTexture`] happens at the trait boundary).
    fn drain_internal(&mut self, timeout: Duration) -> Result<Option<WinTexture>, PlatformError> {
        if let Some(tex) = self.pending.pop_front() {
            return Ok(Some(tex));
        }
        if !self.drain_started {
            self.drain_started = true;
            unsafe {
                if let Err(err) = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) {
                    if self.async_mft {
                        return Err(map_mf_err("MFT_MESSAGE_COMMAND_DRAIN", err));
                    }
                    // Sync MFTs need the drain message to flush their
                    // internal buffer, but refuse to hard-fail over it.
                    tracing::warn!("drain message not accepted: {err}");
                }
            }
        }
        if self.async_mft {
            self.drain_async(timeout)
        } else {
            self.take_output()
        }
    }

    /// Async-MFT drain: pull output until `METransformDrainComplete` or
    /// timeout (the drain command itself is sent by [`MfDecoder::drain`]).
    fn drain_async(&mut self, timeout: Duration) -> Result<Option<WinTexture>, PlatformError> {
        let deadline = Instant::now() + timeout;
        loop {
            self.pump_events()?;
            if self.have_output {
                self.have_output = false;
                return self.take_output();
            }
            if self.drain_complete {
                return Ok(None);
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Wraps the compressed bytes in an input sample and hands them to the
    /// MFT (async path: waits for the NeedInput event first; sync path
    /// cannot reach here).
    fn submit_bytes(&mut self, data: &[u8], keyframe: bool) -> Result<(), PlatformError> {
        let sample = self.make_input_sample(data, keyframe)?;
        unsafe {
            self.transform
                .ProcessInput(0, &sample, 0)
                .map_err(|e| map_mf_err("ProcessInput", e))?;
        }
        Ok(())
    }

    /// Builds the input sample for one compressed frame: ordinary memory
    /// buffer (DXGI buffers are only for raw video in/out).
    fn make_input_sample(
        &mut self,
        data: &[u8],
        keyframe: bool,
    ) -> Result<IMFSample, PlatformError> {
        let len_u32 = u32::try_from(data.len()).map_err(|_| {
            PlatformError::Other(format!(
                "decoder input frame length {} exceeds u32",
                data.len()
            ))
        })?;
        unsafe {
            let buffer =
                MFCreateMemoryBuffer(len_u32).map_err(|e| map_mf_err("MFCreateMemoryBuffer", e))?;
            if !data.is_empty() {
                let mut ptr = std::ptr::null_mut::<u8>();
                let mut max_len = 0u32;
                let mut cur_len = 0u32;
                buffer
                    .Lock(&mut ptr, Some(&mut max_len), Some(&mut cur_len))
                    .map_err(|e| map_mf_err("IMFMediaBuffer::Lock", e))?;
                let copy_res = if ptr.is_null() || (max_len as usize) < data.len() {
                    Err(PlatformError::Other(format!(
                        "IMFMediaBuffer::Lock returned invalid buffer \
                         (ptr_null={}, max_len={max_len}, needed={})",
                        ptr.is_null(),
                        data.len()
                    )))
                } else {
                    std::slice::from_raw_parts_mut(ptr, data.len()).copy_from_slice(data);
                    Ok(())
                };
                let unlock_res = buffer
                    .Unlock()
                    .map_err(|e| map_mf_err("IMFMediaBuffer::Unlock", e));
                copy_res?;
                unlock_res?;
            }
            buffer
                .SetCurrentLength(len_u32)
                .map_err(|e| map_mf_err("SetCurrentLength", e))?;
            let sample = MFCreateSample().map_err(|e| map_mf_err("MFCreateSample", e))?;
            sample
                .AddBuffer(&buffer)
                .map_err(|e| map_mf_err("IMFSample::AddBuffer", e))?;
            if keyframe {
                let _ = sample.SetUINT32(&MFSampleExtension_CleanPoint, 1);
            }
            sample
                .SetSampleTime(self.sample_time)
                .map_err(|e| map_mf_err("SetSampleTime", e))?;
            sample
                .SetSampleDuration(self.frame_ticks)
                .map_err(|e| map_mf_err("SetSampleDuration", e))?;
            self.sample_time += self.frame_ticks;
            Ok(sample)
        }
    }

    /// Consumes all currently queued media events, setting the per-event
    /// readiness flags the submit/drain loops act on. Fatal `GetEvent` errors
    /// propagate via [`map_mf_err`] instead of spinning until timeout.
    fn pump_events(&mut self) -> Result<(), PlatformError> {
        let Some(events) = &self.events else {
            return Ok(());
        };
        unsafe {
            loop {
                match events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    Ok(event) => {
                        let event_type = event.GetType().unwrap_or(0);
                        if event_type == METransformNeedInput.0 as u32 {
                            self.need_input = true;
                        } else if event_type == METransformHaveOutput.0 as u32 {
                            self.have_output = true;
                        } else if event_type == METransformDrainComplete.0 as u32 {
                            self.drain_complete = true;
                        }
                    }
                    Err(err) if err.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                    Err(err) => return Err(map_mf_err("GetEvent", err)),
                }
            }
        }
        Ok(())
    }

    /// Runs one `ProcessOutput` with whichever output-sample strategy the
    /// MFT announced: when it provides its own samples (the normal case for
    /// both hardware and D3D11-aware inbox decoders, visible only after the
    /// output type is set) `pSample` stays empty; otherwise the client
    /// allocates one. The first `ProcessOutput` of a stream returns
    /// `MF_E_TRANSFORM_STREAM_CHANGE`; that is handled by taking the MFT's
    /// offered output type and retrying.
    fn take_output(&mut self) -> Result<Option<WinTexture>, PlatformError> {
        if self.mft_provides_output_samples {
            self.take_output_provided()
        } else {
            self.take_output_client()
        }
    }

    /// `ProcessOutput` against an MFT-provided output sample.
    fn take_output_provided(&mut self) -> Result<Option<WinTexture>, PlatformError> {
        unsafe {
            let mut retries = 0u32;
            let mut buffers = loop {
                let mut buffers = [MFT_OUTPUT_DATA_BUFFER::default()];
                let mut status = 0u32;
                let res = self.transform.ProcessOutput(0, &mut buffers, &mut status);
                // Always release any COM event collection returned by ProcessOutput.
                let _ = ManuallyDrop::take(&mut buffers[0].pEvents);
                match res {
                    Ok(()) => break buffers,
                    Err(err) => {
                        // Release any COM sample populated on error before returning/retrying.
                        let _ = ManuallyDrop::take(&mut buffers[0].pSample);
                        if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                            return Ok(None);
                        }
                        if err.code() == MF_E_TRANSFORM_STREAM_CHANGE && retries < 4 {
                            retries += 1;
                            self.renegotiate_output_type()?;
                            if self.events.is_some() {
                                self.pump_events()?;
                                if !self.have_output {
                                    return Ok(None);
                                }
                                self.have_output = false;
                            }
                            continue;
                        }
                        return Err(map_mf_err("ProcessOutput", err));
                    }
                }
            };
            let sample = ManuallyDrop::take(&mut buffers[0].pSample);
            if buffers[0].dwStatus & MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE.0 as u32 != 0 {
                drop(sample);
                return Err(PlatformError::Other(
                    "decoder changed its output type mid-stream".into(),
                ));
            }
            let sample = sample.ok_or_else(|| {
                PlatformError::Other("ProcessOutput returned no output sample".into())
            })?;
            self.copy_out(&sample)
        }
    }

    /// Sync-MFT `ProcessOutput`: the MFT expects the client to allocate the
    /// output sample, which is a freshly created NV12 texture (sized to the
    /// negotiated output size) wrapped in an `MFCreateDXGISurfaceBuffer`.
    fn take_output_client(&mut self) -> Result<Option<WinTexture>, PlatformError> {
        let mut retries = 0u32;
        loop {
            let (w, h) = self.output_size;
            let surface = match &self.client_surface {
                Some((cw, ch, tex)) if *cw == w && *ch == h => tex.clone(),
                _ => {
                    let fresh = create_nv12_texture(
                        &self.device,
                        w,
                        h,
                        D3D11_BIND_DECODER,
                        D3D11_RESOURCE_MISC_FLAG(0),
                    )
                    .map_err(|e| {
                        PlatformError::Other(format!("create decoder output surface: {e}"))
                    })?;
                    self.client_surface = Some((w, h, fresh.clone()));
                    fresh
                }
            };
            let (outcome, dw_status) = unsafe {
                let buffer = MFCreateDXGISurfaceBuffer(
                    &<ID3D11Texture2D as Interface>::IID,
                    &surface,
                    0,
                    false,
                )
                .map_err(|e| map_mf_err("MFCreateDXGISurfaceBuffer", e))?;
                let sample = MFCreateSample().map_err(|e| map_mf_err("MFCreateSample", e))?;
                sample
                    .AddBuffer(&buffer)
                    .map_err(|e| map_mf_err("IMFSample::AddBuffer", e))?;
                let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                    pSample: ManuallyDrop::new(Some(sample)),
                    ..Default::default()
                }];
                let mut status = 0u32;
                let outcome = self.transform.ProcessOutput(0, &mut buffers, &mut status);
                // The sample and optional event collection sit in ManuallyDrop
                // slots; release our references whether the call succeeded or not.
                let _ = ManuallyDrop::take(&mut buffers[0].pEvents);
                let ours = ManuallyDrop::take(&mut buffers[0].pSample);
                drop(ours);
                (outcome, buffers[0].dwStatus)
            };
            match outcome {
                Ok(()) => {
                    if dw_status & MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE.0 as u32 != 0 {
                        return Err(PlatformError::Other(
                            "decoder changed its output type mid-stream".into(),
                        ));
                    }
                    return self.copy_out_texture(&surface, 0);
                }
                Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(err) if err.code() == MF_E_BUFFERTOOSMALL => {
                    // Surface smaller than the MFT expects: grow the aligned
                    // height and retry with a fresh texture.
                    self.output_size = (w, h.next_multiple_of(16) + 16);
                    retries += 1;
                    if retries > 4 {
                        return Err(map_mf_err("decoder output surface too small", err));
                    }
                }
                Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE && retries < 8 => {
                    retries += 1;
                    self.renegotiate_output_type()?;
                }
                Err(err) => return Err(map_mf_err("ProcessOutput", err)),
            }
        }
    }

    /// Pulls the decoded texture out of an MFT-provided output sample.
    fn copy_out(&mut self, sample: &IMFSample) -> Result<Option<WinTexture>, PlatformError> {
        let contiguous = unsafe {
            sample
                .ConvertToContiguousBuffer()
                .map_err(|e| map_mf_err("ConvertToContiguousBuffer", e))?
        };
        let dxgi: IMFDXGIBuffer = contiguous
            .cast()
            .map_err(|e| map_mf_err("cast output buffer to IMFDXGIBuffer", e))?;
        let mut resource: Option<ID3D11Texture2D> = None;
        unsafe {
            dxgi.GetResource(
                &<ID3D11Texture2D as Interface>::IID,
                (&mut resource as *mut Option<ID3D11Texture2D>).cast(),
            )
            .map_err(|e| map_mf_err("IMFDXGIBuffer::GetResource", e))?;
        }
        let decoded = resource.ok_or_else(|| {
            PlatformError::Other("decoder output buffer carries no D3D11 texture".into())
        })?;
        let subresource = unsafe { dxgi.GetSubresourceIndex().unwrap_or(0) };
        self.copy_out_texture(&decoded, subresource)
    }

    /// Copies one decoded subresource into a reference-safe caller-owned NV12
    /// texture (cropped to the stream's visible size - `width`/`height`, which
    /// follow the renegotiated output type - in case the driver decoded
    /// into an aligned, e.g. 1088-high, surface), waits for the copy, and
    /// hands out a [`WinTexture`] whose drop guard returns the surface to the
    /// free pool only after every downstream reference has been dropped.
    fn copy_out_texture(
        &mut self,
        decoded: &ID3D11Texture2D,
        subresource: u32,
    ) -> Result<Option<WinTexture>, PlatformError> {
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            decoded.GetDesc(&mut desc);
            if desc.Format != DXGI_FORMAT_NV12 {
                return Err(PlatformError::Other(format!(
                    "decoder output format is not NV12: {:?}",
                    desc.Format
                )));
            }
            if desc.Width < self.width || desc.Height < self.height {
                return Err(PlatformError::Other(format!(
                    "decoded surface {}x{} is smaller than the configured {}x{}",
                    desc.Width, desc.Height, self.width, self.height
                )));
            }
            let pooled = {
                let mut inner = self.out_pool.lock().unwrap_or_else(|e| e.into_inner());
                if inner.width != self.width || inner.height != self.height {
                    inner.width = self.width;
                    inner.height = self.height;
                    inner.free.clear();
                }
                inner.free.pop()
            };
            let owned = match pooled {
                Some(tex) => tex,
                None => create_nv12_texture(
                    &self.device,
                    self.width,
                    self.height,
                    D3D11_BIND_FLAG(0),
                    D3D11_RESOURCE_MISC_FLAG(0),
                )
                .map_err(|e| PlatformError::Other(format!("create owned NV12 texture: {e}")))?,
            };
            let box_ = D3D11_BOX {
                left: 0,
                top: 0,
                front: 0,
                right: self.width,
                bottom: self.height,
                back: 1,
            };
            self.context.CopySubresourceRegion(
                &owned,
                0,
                0,
                0,
                0,
                decoded,
                subresource,
                Some(&box_),
            );
            // The texture is handed out as finished GPU work, so wait for
            // the copy before returning it.
            self.sync.flush_and_wait(&self.context)?;
            let guard = DecoderOutGuard {
                texture: Some(owned.clone()),
                width: self.width,
                height: self.height,
                pool: Arc::clone(&self.out_pool),
            };
            Ok(Some(WinTexture::with_keepalive(owned, guard)))
        }
    }

    /// Re-applies the MFT's offered output type after a stream change (it
    /// carries the real stream parameters; the frame size must not be
    /// overridden here). Both tracked sizes follow the stream:
    /// `output_size` from the type's `MF_MT_FRAME_SIZE` (the coded,
    /// 16-aligned size the decode surface must have) and `width`/`height`
    /// from the type's visible picture size ([`visible_size`]), which
    /// sizes the owned NV12 texture `copy_out_texture` hands out. Missing
    /// the latter update is what rejected or silently cropped every frame
    /// of a stream whose size differs from the size the decoder was built
    /// for (the start-up diagnostic's D1/D2).
    fn renegotiate_output_type(&mut self) -> Result<(), PlatformError> {
        unsafe {
            let new_type = find_nv12_output(&self.transform)
                .map_err(|e| map_mf_err("GetOutputAvailableType (renegotiate)", e))?
                .ok_or_else(|| {
                    PlatformError::Unsupported(
                        "decoder offers no NV12 output after stream change".into(),
                    )
                })?;
            self.transform
                .SetOutputType(0, &new_type, 0)
                .map_err(|e| map_mf_err("SetOutputType (renegotiate)", e))?;
            self.output_type = new_type;
            let frame_size = self.output_type.GetUINT64(&MF_MT_FRAME_SIZE).ok();
            if let Some(packed) = frame_size {
                let frame = ((packed >> 32) as u32, packed as u32);
                self.output_size = frame;
                // The visible size derives from the same type, before
                // `copy_out_texture` reads `width`/`height` again. Both
                // output paths (`take_output_client` and
                // `take_output_provided`) renegotiate through here, so no
                // path keeps a stale visible size. The offsets are read but
                // ignored; a non-(0, 0) pair warns once per instance.
                let aperture = display_aperture(&self.output_type);
                if let Some((x, y)) = aperture.offsets
                    && !self.aperture_offset_warned
                {
                    self.aperture_offset_warned = true;
                    tracing::warn!(
                        "the display aperture's offset ({x}, {y}) is not the \
                         top-left corner; keeping the top-left crop as before \
                         and following only the aperture's extent"
                    );
                }
                let (width, height) =
                    visible_size(frame, aperture.extent, (self.width, self.height));
                self.width = width;
                self.height = height;
            }
            Ok(())
        }
    }
}

// SAFETY: `MfDecoder` holds only COM interface pointers obtained while the
// constructing thread was in the multithreaded apartment (`init_mf` runs
// before any MFT is activated). In the MTA such pointers may be used
// directly from any thread that has joined that apartment - and every
// public entry point (`decode`/`drain`) runs [`ensure_mta`] first, so
// whichever thread the `Send` moves the decoder to is in the MTA before any
// COM call happens. All MFT calls are additionally serialized through
// `&mut self`, so `Send` introduces no shared access. The `windows` crate
// grants exactly this `Send` (even `Sync`) to the D3D11 interface types
// stored alongside; the Media Foundation interfaces merely ship without the
// generated impls.
unsafe impl Send for MfDecoder {}

impl Decoder for MfDecoder {
    fn decode(&mut self, frame: &CodedFrame) -> Result<Option<VideoTexture>, PlatformError> {
        ensure_mta();
        let keyframe = frame.header.is_keyframe();
        let ready = match self.decode_internal(&frame.data, keyframe)? {
            Some(tex) => Some(tex),
            // Without this wait the hardware decoder's output would arrive
            // ~2 ms late and only surface at the next call; if even the
            // wait finds nothing (decoder still buffering), Ok(None) is the
            // trait contract and the caller collects the frame later.
            None => self.wait_output(OUTPUT_WAIT)?,
        };
        Ok(ready.map(|tex| tex.as_video_texture()))
    }
}

/// Derives the visible picture size from a renegotiated decoder output
/// type. `frame` is the type's `MF_MT_FRAME_SIZE` (the coded size the MFT
/// decodes into, padded up to 16 per dimension, e.g. 1920x1088 for 1080p),
/// `aperture` the size from the type's `MF_MT_MINIMUM_DISPLAY_APERTURE`
/// when it carries one, `configured` the size the decoder tracked before
/// the renegotiation (its construction size or the previous stream's
/// size).
///
/// Candidates, tried in this order:
///
/// 1. **the display aperture** - the MFT's own statement of the visible
///    picture rect, clamped to the coded frame (the crop box can only
///    shrink what the frame carries, never grow it, so an oversized
///    aperture cannot make every frame fail the surface guard in
///    `copy_out_texture`). This is what this machine's decoder (the inbox
///    "Microsoft H264 Video Decoder MF", sync path) actually renegotiates
///    with: a scratch run (2026-12-18) showed every renegotiated type
///    carrying `MF_MT_MINIMUM_DISPLAY_APERTURE` with the exact stream size
///    alongside the coded frame size - 1920x1080 on a 1920x1088 frame,
///    1366x768 on a 1376x768 frame, unpadded 1280x720 and 2560x1600 on
///    their own frames;
/// 2. **the frame size**, when it is not exactly the configured size
///    padded up to 16 per dimension: such a frame size is a real stream
///    size (a smaller stream like 1280x720 against a 1920x1080 build, or
///    a larger 16-aligned stream like 2560x1600), not padding;
/// 3. **the configured size**, when the frame size is exactly the
///    configured size padded up to 16 (1920x1088 for 1920x1080): the
///    extra rows/columns are decode-surface padding, not picture.
fn visible_size(
    frame: (u32, u32),
    aperture: Option<(u32, u32)>,
    configured: (u32, u32),
) -> (u32, u32) {
    if let Some((w, h)) = aperture {
        // The aperture crops the coded frame; it can never enlarge it. An
        // aperture larger than its frame (a bogus type) tracked verbatim
        // would make `copy_out_texture`'s "decoded surface smaller than
        // configured" guard fail on every frame, because the decoded
        // surface is the frame's size - clamp instead.
        return (w.min(frame.0), h.min(frame.1));
    }
    let padded = (
        configured.0.next_multiple_of(16),
        configured.1.next_multiple_of(16),
    );
    if frame == padded { configured } else { frame }
}

/// `MF_MT_MINIMUM_DISPLAY_APERTURE` decoded: the aperture's offset (`Some`
/// when it is not the top-left corner, 16.16 fixed point scaled to a
/// float; handed to the caller for the once-per-instance warning) and its
/// extent (the visible size; `None` when missing or degenerate, which
/// makes the caller fall back to [`visible_size`]'s frame-size
/// candidates).
struct Aperture {
    offsets: Option<(f64, f64)>,
    extent: Option<(u32, u32)>,
}

/// Reads a decoder output type's `MF_MT_MINIMUM_DISPLAY_APERTURE`: a
/// 16-byte `MFVideoArea` blob whose leading two `MFOffset`s are the
/// aperture's offset (read and reported so the caller can warn about
/// non-top-left values, but otherwise still ignored - the crop box stays
/// top-left-anchored) and whose trailing `SIZE` is the aperture's extent.
fn display_aperture(media_type: &IMFMediaType) -> Aperture {
    let mut blob = [0u8; 16];
    let mut written = 0u32;
    let read = unsafe {
        media_type
            .GetBlob(
                &MF_MT_MINIMUM_DISPLAY_APERTURE,
                &mut blob,
                Some(&mut written),
            )
            .is_ok()
    };
    if !read || written != 16 {
        return Aperture {
            offsets: None,
            extent: None,
        };
    }
    let le32 = |range: std::ops::Range<usize>| {
        let mut bytes = [0u8; 4];
        bytes.copy_from_slice(&blob[range]);
        bytes
    };
    // MFOffset is 16.16 fixed point: `fract` in the low half, the integer
    // part in the high half, so the whole word scales by 1/65536.
    let (ox, oy) = (
        i32::from_le_bytes(le32(0..4)),
        i32::from_le_bytes(le32(4..8)),
    );
    let offsets = if ox != 0 || oy != 0 {
        Some((f64::from(ox) / 65536.0, f64::from(oy) / 65536.0))
    } else {
        None
    };
    let cx = i32::from_le_bytes(le32(8..12));
    let cy = i32::from_le_bytes(le32(12..16));
    let extent = match (u32::try_from(cx), u32::try_from(cy)) {
        (Ok(w), Ok(h)) if w > 0 && h > 0 => Some((w, h)),
        _ => None,
    };
    Aperture { offsets, extent }
}

/// Builds the compressed input media type: codec's elementary stream,
/// progressive, configured frame size, nominal 60 fps cadence.
fn make_input_type(codec: Codec, width: u32, height: u32) -> Result<IMFMediaType, PlatformError> {
    let subtype = coded_subtype(codec)?;
    unsafe {
        let input_type = MFCreateMediaType().map_err(|e| map_mf_err("MFCreateMediaType", e))?;
        input_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(|e| map_mf_err("set MF_MT_MAJOR_TYPE", e))?;
        input_type
            .SetGUID(&MF_MT_SUBTYPE, &subtype)
            .map_err(|e| map_mf_err("set input MF_MT_SUBTYPE", e))?;
        input_type
            .SetUINT64(&MF_MT_FRAME_SIZE, pack_two32(width, height))
            .map_err(|e| map_mf_err("set input MF_MT_FRAME_SIZE", e))?;
        input_type
            .SetUINT64(&MF_MT_FRAME_RATE, pack_two32(60, 1))
            .map_err(|e| map_mf_err("set input MF_MT_FRAME_RATE", e))?;
        input_type
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(|e| map_mf_err("set MF_MT_INTERLACE_MODE", e))?;
        Ok(input_type)
    }
}

/// Enumerates the output types a decoder offers, returning the NV12 one.
/// `Ok(None)` means NV12 is not among the offered types; the caller decides
/// whether that is a "set the input type first" situation or a hard error.
fn find_nv12_output(transform: &IMFTransform) -> windows::core::Result<Option<IMFMediaType>> {
    for index in 0..64u32 {
        match unsafe { transform.GetOutputAvailableType(0, index) } {
            Ok(t) => {
                let subtype = unsafe { t.GetGUID(&MF_MT_SUBTYPE) }?;
                if subtype == MFVideoFormat_NV12 {
                    return Ok(Some(t));
                }
            }
            Err(err) if err.code() == MF_E_NO_MORE_TYPES => break,
            Err(err) => return Err(err),
        }
    }
    Ok(None)
}

/// Every decoder MFT of `codec` usable on the render GPU: hardware MFTs
/// registered for the render GPU's adapter first (they run on their own
/// silicon), then the D3D11-aware inbox/Store decoders (`MFT_ENUM_FLAG_ALL`
/// covers those plus every hardware MFT; their decode work lands on whatever
/// adapter the handed-in D3D device lives on, so they still decode on the
/// render GPU's video engine). Deduplicated by friendly name.
fn decoder_candidates(gpu: &Gpu, codec: Codec) -> Result<Vec<IMFActivate>, PlatformError> {
    let mut out = Vec::new();
    let mut seen_names = HashSet::new();
    let lists = [
        enumerate_hardware_decoders(gpu, codec)?,
        enum_all_decoders(codec)?,
    ];
    for list in lists {
        for activate in list {
            let name = friendly_name(&activate, "unknown hardware decoder");
            if seen_names.insert(name) {
                out.push(activate);
            }
        }
    }
    Ok(out)
}

/// `MFTEnumEx` over the decoder MFTs visible on the machine (`MFT_ENUM_FLAG_ALL`
/// includes the hardware category and the software-registered inbox/Store
/// decoders, which are D3D11-aware and therefore still GPU-accelerated on
/// the render adapter), filtered to `codec`'s elementary stream in and NV12
/// out. Hardware-only enumeration misses the inbox decoders on drivers that
/// do not register vendor decoder MFTs - e.g. this Intel driver registers
/// only its M-JPEG decoder in the hardware category, while H.264 goes
/// through the inbox "Microsoft H264 Video Decoder MF" backed by DXVA.
fn enum_all_decoders(codec: Codec) -> Result<Vec<IMFActivate>, PlatformError> {
    let subtype = coded_subtype(codec)?;
    let input_type = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };
    let output_type = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let flags = MFT_ENUM_FLAG_ALL | MFT_ENUM_FLAG_SORTANDFILTER;
    let mut count = 0u32;
    let mut activations: *mut Option<IMFActivate> = std::ptr::null_mut();
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            flags,
            Some(&input_type),
            Some(&output_type),
            &mut activations,
            &mut count,
        )
        .map_err(|e| map_mf_err("MFTEnumEx", e))?;
    }
    let mut out = Vec::new();
    if count > 0 && !activations.is_null() {
        // MFTEnumEx hands out each IMFActivate already AddRef'd for the
        // caller: transfer that reference out of the array (ptr::read)
        // instead of cloning it, which would leak the reference held by the
        // array slot (CoTaskMemFree below frees only the array memory, not
        // the COM refs).
        unsafe {
            let slice = std::slice::from_raw_parts(activations, count as usize);
            out = slice
                .iter()
                .filter_map(|slot| std::ptr::read(slot))
                .collect();
            CoTaskMemFree(Some(activations.cast()));
        }
    }
    Ok(out)
}

/// Enumerates hardware decoder MFTs of one codec on the render GPU's adapter
/// (the OS filters by the `MFT_ENUM_ADAPTER_LUID` blob attribute handed to
/// `MFTEnum2`).
fn enumerate_hardware_decoders(gpu: &Gpu, codec: Codec) -> Result<Vec<IMFActivate>, PlatformError> {
    let subtype = coded_subtype(codec)?;
    enumerate_hardware_mfts_on_adapter(gpu, MFT_CATEGORY_VIDEO_DECODER, subtype, MFVideoFormat_NV12)
}

#[cfg(test)]
impl MfDecoder {
    /// 只做“MFT 枚举里找得到这个编解码器的解码器吗”这一步：不建设备、
    /// 不激活 MFT。`MFT_ENUM_FLAG_ALL` 同时覆盖适配器硬件 MFT 与收件箱/
    /// Store 解码器，所以这一步与 `new` 的“找不到解码器”判定等价。
    fn lookup_subtype_for_test(codec: Codec) -> Result<(), PlatformError> {
        init_mf();
        let activations = enum_all_decoders(codec)?;
        if activations.is_empty() {
            Err(PlatformError::Unsupported(format!(
                "no {codec:?} decoder MFT found for the render GPU (adapter \
                 hardware list and inbox/Store decoder list are both empty)"
            )))
        } else {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{DecoderOutGuard, MfDecoder, visible_size};
    use yq_core::platform::PlatformError;
    use yq_core::protocol::Codec;

    #[test]
    fn decoder_out_guard_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<DecoderOutGuard>();
    }

    #[test]
    fn missing_hevc_decoder_is_a_typed_unsupported_error() {
        // 本机没装 HEVC 视频扩展时必须得到 Unsupported，而不是 panic 或别的错误
        if let Err(e) = MfDecoder::lookup_subtype_for_test(Codec::Hevc) {
            assert!(matches!(e, PlatformError::Unsupported(_)), "got {e:?}");
        }
    }

    #[test]
    fn visible_size_prefers_the_display_aperture() {
        // The aperture is the MFT's statement of the visible picture rect:
        // 1366x768 visible on a 1376x768 coded frame (the odd-width case
        // this machine's decoder actually renegotiates to).
        assert_eq!(
            visible_size((1376, 768), Some((1366, 768)), (1920, 1080)),
            (1366, 768)
        );
    }

    #[test]
    fn visible_size_clamps_an_aperture_larger_than_its_frame() {
        // An aperture larger than its own coded frame (a bogus output type)
        // is clamped to the frame: tracked verbatim it would make
        // `copy_out_texture`'s "decoded surface smaller than configured"
        // guard fail on every frame, because the decoded surface is the
        // frame's size, not the aperture's. The crop box can only shrink
        // what the frame carries, never grow it.
        assert_eq!(
            visible_size((1280, 720), Some((1920, 1080)), (1280, 720)),
            (1280, 720)
        );
        // Component-wise: one oversized dimension clamps, the other stays.
        assert_eq!(
            visible_size((1920, 1080), Some((3840, 500)), (1920, 1080)),
            (1920, 500)
        );
    }

    #[test]
    fn visible_size_strips_exact_16_padding_of_the_configured_size() {
        // 1920x1088 is exactly 1920x1080 padded up to 16: the bottom rows
        // are decode-surface padding, not picture.
        assert_eq!(visible_size((1920, 1088), None, (1920, 1080)), (1920, 1080));
    }

    #[test]
    fn visible_size_follows_a_smaller_frame_size() {
        // A frame size that is not the tracked size's 16-padding is a real
        // smaller stream (the D1 case).
        assert_eq!(visible_size((1280, 720), None, (1920, 1080)), (1280, 720));
    }

    #[test]
    fn visible_size_follows_a_larger_frame_size() {
        // A 16-aligned frame larger than the tracked size is a real larger
        // stream (the D2 case), not padding.
        assert_eq!(visible_size((2560, 1600), None, (1920, 1080)), (2560, 1600));
    }

    #[test]
    fn visible_size_machine_case_larger_stream_reports_the_aperture() {
        // What this machine's decoder renegotiates to (scratch run,
        // 2026-12-18): a 1280x720-built decoder fed a 1080p stream reports
        // frame size 1920x1088 (16-padded coded size) with a
        // MINIMUM_DISPLAY_APERTURE of 1920x1080 - the aperture carries the
        // true visible size where the raw frame size would overstate it.
        assert_eq!(
            visible_size((1920, 1088), Some((1920, 1080)), (1280, 720)),
            (1920, 1080)
        );
        // The same type shape on the matched-size renegotiation (the
        // control scenario renegotiates too, to 1920x1088 + aperture
        // 1920x1080).
        assert_eq!(
            visible_size((1920, 1088), Some((1920, 1080)), (1920, 1080)),
            (1920, 1080)
        );
    }
}
