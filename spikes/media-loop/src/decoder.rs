//! Media Foundation hardware video decoder fed with the Annex-B elementary
//! stream the Task 7 encoder dumped, producing NV12 textures on the render
//! GPU's D3D11 device.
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
//! would also fail on subresource-count mismatch). `decode`/`drain`
//! therefore copy the decoded subresource into a freshly created NV12
//! texture the caller owns, run `gpu_flush_and_wait` so the copy is finished
//! before the ready timestamp, and hand out only that copy. Holding the
//! MFT's own surface across calls would silently see its contents
//! overwritten.
//!
//! Intel-MFT order applies here too (mirrors `encoder.rs`, which is owned
//! by another task, hence the local copies of its small helpers):
//! `MFStartup` before the first MFT call, and hardware MFT enumeration
//! through `MFTEnum2` with the 8-byte `MFT_ENUM_ADAPTER_LUID` blob (the
//! only adapter filter that works on this OS build). Async MFTs want
//! `SetOutputType` before `SetInputType`; sync inbox decoders refuse to
//! enumerate output types until the input type is set, so the negotiation
//! falls back to input-first whenever the MFT says so.

use std::collections::VecDeque;
use std::error::Error;
use std::mem::ManuallyDrop;
use std::path::Path;
use std::sync::Once;
use std::time::{Duration, Instant};

use spike_common::{Report, Samples, StageStat, collect_env, write_json};
use windows::Win32::Foundation::LUID;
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
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
    MFCreateAttributes, MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer, MFCreateMediaType,
    MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video, MFSTARTUP_LITE,
    MFSampleExtension_CleanPoint, MFStartup, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_ADAPTER_LUID,
    MFT_ENUM_FLAG_ALL, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnum2, MFTEnumEx,
    MFVideoFormat_AV1, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4};
use windows::core::{GUID, Interface, PWSTR};

use crate::args::Args;
use crate::d3d11::{self, Gpu};
use crate::encoder::Codec;
use crate::gpu_wait::gpu_flush_and_wait;

static MF_STARTUP: Once = Once::new();

/// Poll interval for [`MfDecoder::wait_output`]'s event-driven wait. Short
/// enough to add at most a fraction of a millisecond to a frame's measured
/// latency, long enough to keep the CPU mostly idle while the MFT works.
const DECODER_WAIT_POLL: Duration = Duration::from_micros(200);

/// COM (multithreaded apartment) on the calling thread plus Media Foundation
/// for the process. Same recipe as `encoder.rs`'s `init_thread` (local copy:
/// that file belongs to another task).
fn init_thread() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    MF_STARTUP.call_once(|| unsafe {
        if let Err(err) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
            eprintln!("decode: MFStartup failed: {err}");
        }
    });
}

fn err_string(context: &str) -> impl Fn(windows::core::Error) -> String + '_ {
    move |err| format!("{context}: {err}")
}

/// The compressed elementary-stream GUID a decoder MFT takes as input for
/// `codec` (the encoder's private `output_subtype`, mirrored locally).
fn coded_subtype(codec: Codec) -> GUID {
    match codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::Hevc => MFVideoFormat_HEVC,
        Codec::Av1 => MFVideoFormat_AV1,
    }
}

/// Parses the `--codec` CLI value (the encoder's private `Codec::parse`,
/// mirrored locally).
fn parse_codec(s: &str) -> Option<Codec> {
    match s.to_ascii_lowercase().as_str() {
        "h264" | "h.264" | "avc" => Some(Codec::H264),
        "hevc" | "h.265" | "h265" => Some(Codec::Hevc),
        "av1" => Some(Codec::Av1),
        _ => None,
    }
}

/// Same best-effort boolean codec-API knob as the encoder uses for
/// low-latency mode; unsupported knobs print a warning instead of failing.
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
            boolVal: windows::Win32::Foundation::VARIANT_BOOL(if value { -1 } else { 0 }),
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
                    eprintln!("decode: codec API {what} not accepted: {err}");
                }
            }
        }
    }
}

pub struct DecoderInfo {
    pub name: String,
    pub codec: Codec,
    pub adapter_luid: LUID,
}

pub struct MfDecoder {
    transform: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    async_mft: bool,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    width: u32,
    height: u32,
    /// Size the MFT actually decodes into (from the negotiated output
    /// type's `MF_MT_FRAME_SIZE`; drivers decode into 16-aligned heights,
    /// e.g. 1920x1088 for 1080p).
    output_size: (u32, u32),
    // Held (not read) to keep the D3D device manager and the negotiated
    // output media type alive for the decoder's lifetime.
    #[allow(dead_code)]
    device_manager: IMFDXGIDeviceManager,
    #[allow(dead_code)]
    output_type: IMFMediaType,
    frame_ticks: i64,
    sample_time: i64,
    submitted: VecDeque<Instant>,
    /// Output textures already copied out of the MFT but not yet returned to
    /// the caller; served before new output so none is ever lost.
    pending: VecDeque<ID3D11Texture2D>,
    need_input: bool,
    have_output: bool,
    drain_complete: bool,
    drain_started: bool,
    mft_provides_output_samples: bool,
    /// Wall time of the last submit -> ready span for one decoded frame, in
    /// milliseconds (the `decode_latency_ms` measurement). Updated whenever
    /// `decode`/`drain` hands out a texture; read by the caller right after.
    pub last_decode_latency_ms: f64,
}

impl MfDecoder {
    /// Lists decoder MFTs usable on the render GPU: hardware MFTs registered
    /// for the render GPU's adapter first, then the D3D11-aware inbox/Store
    /// decoders (they take whatever device the `IMFDXGIDeviceManager` hands
    /// them, so they decode on the render GPU's video engine too).
    pub fn list_hardware(gpu: &Gpu) -> Result<Vec<DecoderInfo>, String> {
        init_thread();
        let mut out = Vec::new();
        for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
            for (info, _activate) in decoder_candidates(gpu, codec)? {
                out.push(info);
            }
        }
        Ok(out)
    }

    /// Activates the first decoder of `codec` usable on the render GPU
    /// (adapter hardware MFT, else inbox D3D11-aware decoder) and configures
    /// it: D3D11-aware, async-unlocked when the MFT is async, NV12 output,
    /// low-latency mode on (best effort). Input is the codec's Annex-B
    /// elementary stream; the sample cadence is a nominal 60 fps (decoders
    /// only need monotonic timestamps; `new` deliberately carries no fps
    /// parameter).
    pub fn new(gpu: &Gpu, codec: Codec, width: u32, height: u32) -> Result<Self, String> {
        init_thread();
        let mut matches = decoder_candidates(gpu, codec)?;
        let Some((_info, activate)) = matches.pop() else {
            return Err(format!(
                "no {:?} decoder MFT found for the render GPU (adapter \
                 hardware list and inbox/Store decoder list are both empty)",
                codec
            ));
        };
        drop(matches);
        unsafe {
            let transform: IMFTransform = activate
                .ActivateObject()
                .map_err(err_string("ActivateObject"))?;
            let attrs = transform
                .GetAttributes()
                .map_err(err_string("GetAttributes"))?;
            let async_mft = attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0;
            // D3D11-awareness is advertised by the MFT, set here defensively.
            attrs
                .SetUINT32(&MF_SA_D3D11_AWARE, 1)
                .map_err(err_string("set MF_SA_D3D11_AWARE"))?;
            if async_mft {
                // Async MFTs stay locked until the caller sets the unlock flag.
                attrs
                    .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                    .map_err(err_string("set MF_TRANSFORM_ASYNC_UNLOCK"))?;
            }
            let events = if async_mft {
                Some(
                    transform
                        .cast::<IMFMediaEventGenerator>()
                        .map_err(err_string("cast to IMFMediaEventGenerator"))?,
                )
            } else {
                None
            };

            // Device manager bound to the render GPU's D3D11 device; the
            // decoder allocates its decode surfaces there.
            let mut reset_token = 0u32;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut reset_token, &mut manager)
                .map_err(err_string("MFCreateDXGIDeviceManager"))?;
            let device_manager = manager.ok_or("MFCreateDXGIDeviceManager produced no manager")?;
            device_manager
                .ResetDevice(&gpu.device, reset_token)
                .map_err(err_string("IMFDXGIDeviceManager::ResetDevice"))?;
            transform
                .ProcessMessage(
                    MFT_MESSAGE_SET_D3D_MANAGER,
                    device_manager.as_raw() as usize,
                )
                .map_err(err_string("MFT_MESSAGE_SET_D3D_MANAGER"))?;

            // Type negotiation. Intel/async MFTs want the output type set
            // before the input type; some decoder MFTs refuse
            // GetOutputAvailableType (MF_E_TRANSFORM_TYPE_NOT_SET) until a
            // compressed input type exists, so fall back to input-first
            // when that happens.
            let mut input_set = false;
            let offered = match find_nv12_output(&transform) {
                Ok(t) => t,
                Err(err) if err.code() == MF_E_TRANSFORM_TYPE_NOT_SET => None,
                Err(err) => return Err(format!("GetOutputAvailableType: {err}")),
            };
            let output_type = match offered {
                Some(t) => t,
                None => {
                    let input_type = make_input_type(codec, width, height)?;
                    transform
                        .SetInputType(0, &input_type, 0)
                        .map_err(err_string("SetInputType"))?;
                    input_set = true;
                    find_nv12_output(&transform)
                        .map_err(err_string("GetOutputAvailableType"))?
                        .ok_or_else(|| format!("decoder offers no NV12 output for {codec:?}"))?
                }
            };
            transform
                .SetOutputType(0, &output_type, 0)
                .map_err(err_string("SetOutputType"))?;
            if !input_set {
                let input_type = make_input_type(codec, width, height)?;
                transform
                    .SetInputType(0, &input_type, 0)
                    .map_err(err_string("SetInputType"))?;
            }

            // The size the MFT decodes into; client-allocated output
            // surfaces must match it (1080p typically decodes into a
            // 1920x1088 surface).
            let frame_size = output_type.GetUINT64(&MF_MT_FRAME_SIZE).ok();
            let output_size = match frame_size {
                Some(packed) => ((packed >> 32) as u32, packed as u32),
                None => (width, height.next_multiple_of(16)),
            };

            // Low-latency mode keeps the decoder from buffering output past
            // the reference depth. Best effort: unsupported knobs print a
            // warning instead of failing the run.
            let codec_api = transform.cast::<ICodecAPI>().ok();
            if let Some(api) = &codec_api {
                codec_set_bool(api, &CODECAPI_AVLowLatencyMode, true, "low latency mode");
            }

            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(err_string("MFT_MESSAGE_NOTIFY_BEGIN_STREAMING"))?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(err_string("MFT_MESSAGE_NOTIFY_START_OF_STREAM"))?;

            let stream_info = transform
                .GetOutputStreamInfo(0)
                .map_err(err_string("GetOutputStreamInfo"))?;
            let mft_provides_output_samples = stream_info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0)
                    as u32
                != 0;

            Ok(Self {
                events,
                async_mft,
                device: gpu.device.clone(),
                context: gpu.context.clone(),
                width,
                height,
                output_size,
                device_manager,
                transform,
                output_type,
                frame_ticks: 10_000_000i64 / 60, // nominal 60 fps cadence
                sample_time: 0,
                submitted: VecDeque::new(),
                pending: VecDeque::new(),
                need_input: false,
                have_output: false,
                drain_complete: false,
                drain_started: false,
                mft_provides_output_samples,
                last_decode_latency_ms: 0.0,
            })
        }
    }

    /// Submits one encoded frame and returns a decoded NV12 texture when one
    /// is already ready (possibly from an earlier submission; the pipeline
    /// runs at depth >= 1). The texture is the caller's own copy - see the
    /// module header on decoder output lifetime.
    pub fn decode(
        &mut self,
        data: &[u8],
        keyframe: bool,
    ) -> Result<Option<ID3D11Texture2D>, String> {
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
    ) -> Result<Option<ID3D11Texture2D>, String> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            self.pump_events();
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
                return Err("timed out waiting for METransformNeedInput".to_string());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        self.need_input = false;

        self.submit_bytes(data, keyframe)?;

        // Grab output that has become ready in the meantime.
        self.pump_events();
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
    ) -> Result<Option<ID3D11Texture2D>, String> {
        if let Some(tex) = self.take_output()? {
            self.pending.push_back(tex);
        }
        unsafe {
            let sample = self.make_input_sample(data, keyframe)?;
            let submitted_at = Instant::now();
            match self.transform.ProcessInput(0, &sample, 0) {
                Ok(()) => {}
                Err(err) if err.code() == MF_E_NOTACCEPTING => {
                    // Input queue full: produce one output, then retry once.
                    if let Some(tex) = self.take_output()? {
                        self.pending.push_back(tex);
                    }
                    self.transform
                        .ProcessInput(0, &sample, 0)
                        .map_err(err_string("ProcessInput"))?;
                }
                Err(err) => return Err(format!("ProcessInput: {err}")),
            }
            self.submitted.push_back(submitted_at);
        }
        if let Some(tex) = self.take_output()? {
            self.pending.push_back(tex);
        }
        Ok(self.pending.pop_front())
    }

    /// Blocks until one decoded frame is ready (or the timeout expires):
    /// pumps events and pulls the output as soon as `METransformHaveOutput`
    /// arrives. Serves frames already pulled into the pending queue first.
    /// Unlike [`MfDecoder::decode`], this never submits input - it only
    /// waits for the output of an already-submitted frame, the same additive
    /// shape the encoder's `wait_output` has. Needed by paced loops: after
    /// `decode` submits frame n, the async MFT posts `HaveOutput` ~2 ms
    /// later, so the paced loop's single `decode` call returns `None` and
    /// the texture would otherwise only surface at the next call, one full
    /// frame interval later. Returns `None` on timeout or once the MFT
    /// reports `METransformDrainComplete` with nothing left to pull.
    pub fn wait_output(&mut self, timeout: Duration) -> Result<Option<ID3D11Texture2D>, String> {
        if let Some(tex) = self.pending.pop_front() {
            return Ok(Some(tex));
        }
        let deadline = Instant::now() + timeout;
        loop {
            self.pump_events();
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
            if !self.async_mft {
                if let Some(tex) = self.take_output()? {
                    return Ok(Some(tex));
                }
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
    pub fn drain(&mut self, timeout: Duration) -> Result<Option<ID3D11Texture2D>, String> {
        if let Some(tex) = self.pending.pop_front() {
            return Ok(Some(tex));
        }
        if !self.drain_started {
            self.drain_started = true;
            unsafe {
                if let Err(err) = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) {
                    if self.async_mft {
                        return Err(format!("MFT_MESSAGE_COMMAND_DRAIN: {err}"));
                    }
                    // Sync MFTs need the drain message to flush their
                    // internal buffer, but refuse to hard-fail over it.
                    eprintln!("decode: drain message not accepted: {err}");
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
    fn drain_async(&mut self, timeout: Duration) -> Result<Option<ID3D11Texture2D>, String> {
        let deadline = Instant::now() + timeout;
        loop {
            self.pump_events();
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
    fn submit_bytes(&mut self, data: &[u8], keyframe: bool) -> Result<(), String> {
        let sample = self.make_input_sample(data, keyframe)?;
        unsafe {
            let submitted_at = Instant::now();
            self.transform
                .ProcessInput(0, &sample, 0)
                .map_err(err_string("ProcessInput"))?;
            self.submitted.push_back(submitted_at);
        }
        Ok(())
    }

    /// Builds the input sample for one compressed frame: ordinary memory
    /// buffer (DXGI buffers are only for raw video in/out).
    fn make_input_sample(&mut self, data: &[u8], keyframe: bool) -> Result<IMFSample, String> {
        unsafe {
            let buffer = MFCreateMemoryBuffer(data.len() as u32)
                .map_err(err_string("MFCreateMemoryBuffer"))?;
            let mut ptr = std::ptr::null_mut::<u8>();
            let mut max_len = 0u32;
            let mut cur_len = 0u32;
            buffer
                .Lock(&mut ptr, Some(&mut max_len), Some(&mut cur_len))
                .map_err(err_string("IMFMediaBuffer::Lock"))?;
            std::slice::from_raw_parts_mut(ptr, data.len()).copy_from_slice(data);
            buffer
                .Unlock()
                .map_err(err_string("IMFMediaBuffer::Unlock"))?;
            buffer
                .SetCurrentLength(data.len() as u32)
                .map_err(err_string("SetCurrentLength"))?;
            let sample = MFCreateSample().map_err(err_string("MFCreateSample"))?;
            sample
                .AddBuffer(&buffer)
                .map_err(err_string("IMFSample::AddBuffer"))?;
            if keyframe {
                let _ = sample.SetUINT32(&MFSampleExtension_CleanPoint, 1);
            }
            sample
                .SetSampleTime(self.sample_time)
                .map_err(err_string("SetSampleTime"))?;
            sample
                .SetSampleDuration(self.frame_ticks)
                .map_err(err_string("SetSampleDuration"))?;
            self.sample_time += self.frame_ticks;
            Ok(sample)
        }
    }

    /// Consumes all currently queued media events, setting the per-event
    /// readiness flags the submit/drain loops act on.
    fn pump_events(&mut self) {
        let Some(events) = &self.events else {
            return;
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
                    Err(_) => break,
                }
            }
        }
    }

    /// Runs one `ProcessOutput` with whichever output-sample strategy the
    /// MFT announced: when it provides its own samples (the normal case for
    /// both hardware and D3D11-aware inbox decoders, visible only after the
    /// output type is set) `pSample` stays empty; otherwise the client
    /// allocates one. The first `ProcessOutput` of a stream returns
    /// `MF_E_TRANSFORM_STREAM_CHANGE`; that is handled by taking the MFT's
    /// offered output type and retrying.
    fn take_output(&mut self) -> Result<Option<ID3D11Texture2D>, String> {
        if self.mft_provides_output_samples {
            self.take_output_provided()
        } else {
            self.take_output_client()
        }
    }

    /// `ProcessOutput` against an MFT-provided output sample.
    fn take_output_provided(&mut self) -> Result<Option<ID3D11Texture2D>, String> {
        unsafe {
            let mut retries = 0u32;
            let buffers = loop {
                let mut buffers = [MFT_OUTPUT_DATA_BUFFER::default()];
                let mut status = 0u32;
                match self.transform.ProcessOutput(0, &mut buffers, &mut status) {
                    Ok(()) => break buffers,
                    Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                    Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE && retries < 4 => {
                        retries += 1;
                        self.renegotiate_output_type()?;
                        self.pump_events();
                        if !self.have_output {
                            return Ok(None);
                        }
                        self.have_output = false;
                    }
                    Err(err) => return Err(format!("ProcessOutput: {err}")),
                }
            };
            if buffers[0].dwStatus & MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE.0 as u32 != 0 {
                return Err("decoder changed its output type mid-stream".to_string());
            }
            let [output] = buffers;
            let sample: IMFSample = ManuallyDrop::into_inner(output.pSample)
                .ok_or("ProcessOutput returned no output sample")?;
            self.copy_out(&sample)
        }
    }

    /// Sync-MFT `ProcessOutput`: the MFT expects the client to allocate the
    /// output sample, which is a freshly created NV12 texture (sized to the
    /// negotiated output size) wrapped in an `MFCreateDXGISurfaceBuffer`.
    fn take_output_client(&mut self) -> Result<Option<ID3D11Texture2D>, String> {
        let mut retries = 0u32;
        loop {
            let (w, h) = self.output_size;
            let surface = d3d11::create_nv12_texture(
                &self.device,
                w,
                h,
                D3D11_BIND_DECODER,
                D3D11_RESOURCE_MISC_FLAG(0),
            )
            .map_err(err_string("create decoder output surface"))?;
            let (outcome, dw_status) = unsafe {
                let buffer = MFCreateDXGISurfaceBuffer(
                    &<ID3D11Texture2D as Interface>::IID,
                    &surface,
                    0,
                    false,
                )
                .map_err(err_string("MFCreateDXGISurfaceBuffer"))?;
                let sample = MFCreateSample().map_err(err_string("MFCreateSample"))?;
                sample
                    .AddBuffer(&buffer)
                    .map_err(err_string("IMFSample::AddBuffer"))?;
                let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                    pSample: ManuallyDrop::new(Some(sample)),
                    ..Default::default()
                }];
                let mut status = 0u32;
                let outcome = self.transform.ProcessOutput(0, &mut buffers, &mut status);
                // The sample sits in a ManuallyDrop slot; release our
                // reference whether the call succeeded or not.
                let ours = ManuallyDrop::take(&mut buffers[0].pSample);
                drop(ours);
                (outcome, buffers[0].dwStatus)
            };
            match outcome {
                Ok(()) => {
                    if dw_status & MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE.0 as u32 != 0 {
                        return Err("decoder changed its output type mid-stream".to_string());
                    }
                    return self.copy_out_surface(&surface);
                }
                Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(err) if err.code() == MF_E_BUFFERTOOSMALL => {
                    // Surface smaller than the MFT expects: grow the aligned
                    // height and retry with a fresh texture.
                    self.output_size = (w, h.next_multiple_of(16) + 16);
                    retries += 1;
                    if retries > 4 {
                        return Err(format!("decoder output surface too small: {err}"));
                    }
                }
                Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE && retries < 8 => {
                    retries += 1;
                    self.renegotiate_output_type()?;
                }
                Err(err) => return Err(format!("ProcessOutput: {err}")),
            }
        }
    }

    /// Pulls the decoded texture out of an MFT-provided output sample.
    fn copy_out(&mut self, sample: &IMFSample) -> Result<Option<ID3D11Texture2D>, String> {
        let contiguous = unsafe {
            sample
                .ConvertToContiguousBuffer()
                .map_err(err_string("ConvertToContiguousBuffer"))?
        };
        let dxgi: IMFDXGIBuffer = contiguous
            .cast()
            .map_err(err_string("cast output buffer to IMFDXGIBuffer"))?;
        let mut resource: Option<ID3D11Texture2D> = None;
        unsafe {
            dxgi.GetResource(
                &<ID3D11Texture2D as Interface>::IID,
                (&mut resource as *mut Option<ID3D11Texture2D>).cast(),
            )
            .map_err(err_string("IMFDXGIBuffer::GetResource"))?;
        }
        let decoded = resource.ok_or("decoder output buffer carries no D3D11 texture")?;
        let subresource = unsafe { dxgi.GetSubresourceIndex().unwrap_or(0) };
        self.copy_out_texture(&decoded, subresource)
    }

    /// Sync path: the MFT decoded straight into `surface` (client-created),
    /// so no buffer walk is needed - just the caller-owned copy.
    fn copy_out_surface(
        &mut self,
        surface: &ID3D11Texture2D,
    ) -> Result<Option<ID3D11Texture2D>, String> {
        self.copy_out_texture(surface, 0)
    }

    /// Copies one decoded subresource into a fresh caller-owned NV12 texture
    /// (cropped to the configured size in case the driver decoded into an
    /// aligned, e.g. 1088-high, surface), waits for the copy, and stamps the
    /// submit -> ready latency.
    fn copy_out_texture(
        &mut self,
        decoded: &ID3D11Texture2D,
        subresource: u32,
    ) -> Result<Option<ID3D11Texture2D>, String> {
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            decoded.GetDesc(&mut desc);
            if desc.Format != DXGI_FORMAT_NV12 {
                return Err(format!(
                    "decoder output format is not NV12: {:?}",
                    desc.Format
                ));
            }
            if desc.Width < self.width || desc.Height < self.height {
                return Err(format!(
                    "decoded surface {}x{} is smaller than the configured {}x{}",
                    desc.Width, desc.Height, self.width, self.height
                ));
            }
            let owned = d3d11::create_nv12_texture(
                &self.device,
                self.width,
                self.height,
                D3D11_BIND_FLAG(0),
                D3D11_RESOURCE_MISC_FLAG(0),
            )
            .map_err(err_string("create owned NV12 texture"))?;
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
            // The timestamp must reflect finished GPU work, so wait for the
            // copy before stamping ready.
            gpu_flush_and_wait(&self.context).map_err(err_string("gpu_flush_and_wait"))?;

            let ready_at = Instant::now();
            let submitted_at = self.submitted.pop_front().unwrap_or(ready_at);
            self.last_decode_latency_ms = (ready_at - submitted_at).as_secs_f64() * 1000.0;
            Ok(Some(owned))
        }
    }

    /// Re-applies the MFT's offered output type after a stream change (it
    /// carries the real stream parameters; the frame size must not be
    /// overridden here).
    fn renegotiate_output_type(&mut self) -> Result<(), String> {
        unsafe {
            let new_type = self
                .transform
                .GetOutputAvailableType(0, 0)
                .map_err(err_string("GetOutputAvailableType (renegotiate)"))?;
            self.transform
                .SetOutputType(0, &new_type, 0)
                .map_err(err_string("SetOutputType (renegotiate)"))?;
            self.output_type = new_type;
            let frame_size = self.output_type.GetUINT64(&MF_MT_FRAME_SIZE).ok();
            if let Some(packed) = frame_size {
                self.output_size = ((packed >> 32) as u32, packed as u32);
            }
            Ok(())
        }
    }
}

/// Builds the compressed input media type: codec's elementary stream,
/// progressive, configured frame size, nominal 60 fps cadence.
fn make_input_type(codec: Codec, width: u32, height: u32) -> Result<IMFMediaType, String> {
    unsafe {
        let input_type = MFCreateMediaType().map_err(err_string("MFCreateMediaType"))?;
        input_type
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(err_string("set MF_MT_MAJOR_TYPE"))?;
        input_type
            .SetGUID(&MF_MT_SUBTYPE, &coded_subtype(codec))
            .map_err(err_string("set input MF_MT_SUBTYPE"))?;
        input_type
            .SetUINT64(&MF_MT_FRAME_SIZE, pack_two32(width, height))
            .map_err(err_string("set input MF_MT_FRAME_SIZE"))?;
        input_type
            .SetUINT64(&MF_MT_FRAME_RATE, pack_two32(60, 1))
            .map_err(err_string("set input MF_MT_FRAME_RATE"))?;
        input_type
            .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(err_string("set MF_MT_INTERLACE_MODE"))?;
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

fn pack_two32(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

/// Every decoder MFT of `codec` usable on the render GPU: hardware MFTs
/// registered for the render GPU's adapter first (they run on their own
/// silicon), then the D3D11-aware inbox/Store decoders (registered as
/// software MFTs, but their decode work lands on whatever adapter the
/// handed-in D3D device lives on, so they still decode on the render GPU's
/// video engine). Deduplicated by friendly name.
fn decoder_candidates(gpu: &Gpu, codec: Codec) -> Result<Vec<(DecoderInfo, IMFActivate)>, String> {
    let mut out = Vec::new();
    let mut seen_names = std::collections::HashSet::new();
    let lists = [
        decoders_on_adapter(gpu, codec)?,
        decoders_inbox(gpu, codec)?,
    ];
    for list in lists {
        for (info, activate) in list {
            if seen_names.insert(info.name.clone()) {
                out.push((info, activate));
            }
        }
    }
    Ok(out)
}

/// `MFTEnumEx` over the inbox/Store decoder MFTs (software-registered, but
/// D3D11-aware and therefore still GPU-accelerated on the render adapter),
/// filtered to `codec`'s elementary stream in and NV12 out. Hardware-only
/// enumeration misses these on drivers that do not register vendor decoder
/// MFTs - e.g. this Intel driver registers only its M-JPEG decoder in the
/// hardware category, while H.264 goes through the inbox "Microsoft H264
/// Video Decoder MF" backed by DXVA.
fn decoders_inbox(gpu: &Gpu, codec: Codec) -> Result<Vec<(DecoderInfo, IMFActivate)>, String> {
    let input_type = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: coded_subtype(codec),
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
        .map_err(err_string("MFTEnumEx"))?;
    }
    let mut out = Vec::new();
    if count > 0 && !activations.is_null() {
        let slice = unsafe { std::slice::from_raw_parts(activations, count as usize) };
        for slot in slice {
            let Some(activate) = slot.as_ref().cloned() else {
                continue;
            };
            let name = friendly_name(&activate);
            out.push((
                DecoderInfo {
                    name,
                    codec,
                    adapter_luid: gpu.adapter.AdapterLuid,
                },
                activate,
            ));
        }
        unsafe {
            CoTaskMemFree(Some(activations.cast()));
        }
    }
    Ok(out)
}

/// Enumerates hardware decoder MFTs of one codec on the render GPU's adapter
/// (the OS filters by the `MFT_ENUM_ADAPTER_LUID` blob attribute handed to
/// `MFTEnum2`). Returns the info plus the still-deactivated activation
/// object, deduplicated by friendly name (the driver registers each decoder
/// MFT more than once).
fn decoders_on_adapter(gpu: &Gpu, codec: Codec) -> Result<Vec<(DecoderInfo, IMFActivate)>, String> {
    let mut out = Vec::new();
    let mut seen_names = std::collections::HashSet::new();
    for activate in enumerate_hardware_decoders(gpu, codec)? {
        let name = friendly_name(&activate);
        if seen_names.insert(name.clone()) {
            out.push((
                DecoderInfo {
                    name,
                    codec,
                    adapter_luid: gpu.adapter.AdapterLuid,
                },
                activate,
            ));
        }
    }
    Ok(out)
}

/// `MFTEnum2` for one decoder category: hardware MFTs only, sorted and
/// deduplicated, restricted to the adapter carrying `gpu`'s LUID, producing
/// `codec`'s elementary stream in and NV12 out. The adapter attribute blob
/// is exactly 8 bytes (the LUID) on current Windows builds; anything else
/// fails with ERROR_INSUFFICIENT_BUFFER. (Mirrors the encoder's enumeration,
/// which is owned by another task.)
fn enumerate_hardware_decoders(gpu: &Gpu, codec: Codec) -> Result<Vec<IMFActivate>, String> {
    let input_type = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: coded_subtype(codec),
    };
    let output_type = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
    let mut attrs = None;
    unsafe {
        MFCreateAttributes(&mut attrs, 1).map_err(err_string("MFCreateAttributes"))?;
    }
    let attrs = attrs.ok_or("MFCreateAttributes produced no attribute store")?;
    let mut luid_blob = [0u8; 8];
    luid_blob[0..4].copy_from_slice(&gpu.adapter.AdapterLuid.LowPart.to_le_bytes());
    luid_blob[4..8].copy_from_slice(&gpu.adapter.AdapterLuid.HighPart.to_le_bytes());
    unsafe {
        attrs
            .SetBlob(&MFT_ENUM_ADAPTER_LUID, &luid_blob)
            .map_err(err_string("set MFT_ENUM_ADAPTER_LUID"))?;
    }
    let mut count = 0u32;
    // MFTEnum2 allocates the activation array itself (CoTaskMemAlloc); the
    // caller takes the references and frees the array with CoTaskMemFree.
    let mut activations: *mut Option<IMFActivate> = std::ptr::null_mut();
    unsafe {
        MFTEnum2(
            MFT_CATEGORY_VIDEO_DECODER,
            flags,
            Some(&input_type),
            Some(&output_type),
            Some(&attrs),
            &mut activations,
            &mut count,
        )
        .map_err(err_string("MFTEnum2"))?;
        if count == 0 || activations.is_null() {
            return Ok(Vec::new());
        }
        let slice = std::slice::from_raw_parts(activations, count as usize);
        let out: Vec<IMFActivate> = slice
            .iter()
            .filter_map(|slot| slot.as_ref().cloned())
            .collect();
        CoTaskMemFree(Some(activations.cast()));
        Ok(out)
    }
}

fn friendly_name(activation: &IMFActivate) -> String {
    unsafe {
        let mut pwstr = PWSTR::null();
        let mut len = 0u32;
        if activation
            .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut pwstr, &mut len)
            .is_err()
        {
            return "unknown hardware decoder".to_string();
        }
        let chars = (len as usize).saturating_sub(1).min(512);
        let name = String::from_utf16_lossy(std::slice::from_raw_parts(pwstr.0, chars));
        CoTaskMemFree(Some(pwstr.0.cast()));
        name
    }
}

// ---------------------------------------------------------------------------
// `--mode decode`: measurement driver.
// ---------------------------------------------------------------------------

/// Self-describing dump header (first ASCII line of a `--mode encode --dump`
/// file; format documented in `encoder.rs`).
struct DumpHeader {
    codec: Codec,
    width: u32,
    height: u32,
    fps: u32,
}

/// One encoded frame from the dump.
struct DumpFrame {
    keyframe: bool,
    data: Vec<u8>,
}

/// Reads a whole YQMF1 dump into memory: header line, then per frame a
/// little-endian record `u32 magic 0x5945_4E43 | u64 frame_no | u8 keyframe
/// | u32 data_len | payload`.
fn read_dump(path: &Path) -> Result<(DumpHeader, Vec<DumpFrame>), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let nl = bytes
        .iter()
        .position(|&b| b == b'\n')
        .ok_or("dump has no header line")?;
    let header_line =
        std::str::from_utf8(&bytes[..nl]).map_err(|e| format!("dump header is not UTF-8: {e}"))?;
    let parts: Vec<&str> = header_line.split('\t').collect();
    if parts.len() != 4 || parts[0] != "YQMF1" {
        return Err(format!("not a YQMF1 dump header: {header_line:?}"));
    }
    let codec = match parts[1] {
        "H264" => Codec::H264,
        "Hevc" => Codec::Hevc,
        "Av1" => Codec::Av1,
        other => return Err(format!("unknown dump codec {other:?}")),
    };
    let (width, height) = parts[2].split_once('x').ok_or("dump header lacks WxH")?;
    let width: u32 = width.parse().map_err(|e| format!("dump width: {e}"))?;
    let height: u32 = height.parse().map_err(|e| format!("dump height: {e}"))?;
    let fps: u32 = parts[3].parse().map_err(|e| format!("dump fps: {e}"))?;

    const RECORD_HEAD: usize = 4 + 8 + 1 + 4; // magic + frame_no + keyframe + data_len
    let mut frames = Vec::new();
    let mut cur = nl + 1;
    while cur < bytes.len() {
        let rec = &bytes[cur..];
        if rec.len() < RECORD_HEAD {
            return Err(format!("truncated record header at offset {cur}"));
        }
        let magic = u32::from_le_bytes(rec[0..4].try_into().unwrap());
        if magic != 0x5945_4E43 {
            return Err(format!("bad record magic 0x{magic:08x} at offset {cur}"));
        }
        let keyframe = rec[12] != 0;
        let data_len = u32::from_le_bytes(rec[13..17].try_into().unwrap()) as usize;
        if rec.len() < RECORD_HEAD + data_len {
            return Err(format!("truncated payload at offset {cur}"));
        }
        frames.push(DumpFrame {
            keyframe,
            data: rec[RECORD_HEAD..RECORD_HEAD + data_len].to_vec(),
        });
        cur += RECORD_HEAD + data_len;
    }
    Ok((
        DumpHeader {
            codec,
            width,
            height,
            fps,
        },
        frames,
    ))
}

/// `--mode decode`: reads a whole dump file into memory up front (the timed
/// loop does no file I/O), feeds every frame to the hardware decoder, and
/// reports submit -> ready latency plus the wall-clock throughput of the
/// serial decode loop.
pub fn run_decode(args: &Args) -> Result<(), Box<dyn Error>> {
    let codec = parse_codec(&args.codec)
        .ok_or_else(|| format!("unknown codec {:?} (expected h264|hevc|av1)", args.codec))?;
    let Some(input_path) = &args.input else {
        return Err("--mode decode needs --input FILE (a YQMF1 dump written by \
             --mode encode --dump)"
            .into());
    };
    let (header, frames) = read_dump(input_path)?;
    if frames.is_empty() {
        return Err(format!("dump {} has no frames", input_path.display()).into());
    }
    if header.codec != codec {
        return Err(format!(
            "dump holds {:?} frames but --codec says {codec:?}",
            header.codec
        )
        .into());
    }
    if (header.width, header.height) != (args.width, args.height) {
        return Err(format!(
            "dump is {}x{} but --width/--height say {}x{}",
            header.width, header.height, args.width, args.height
        )
        .into());
    }

    let gpu = d3d11::pick_render_gpu()?;
    let adapter = d3d11::adapter_name(&gpu.adapter);
    println!("render gpu: {adapter}");

    let available = MfDecoder::list_hardware(&gpu)?;
    if available.is_empty() {
        return Err("no decoder found for the render GPU".into());
    }
    for info in &available {
        println!("  decoder for render GPU: {} ({:?})", info.name, info.codec);
    }
    let Some(chosen) = available.iter().find(|d| d.codec == codec) else {
        return Err(format!("no {codec:?} decoder for the render GPU").into());
    };
    println!("using: {} ({codec:?})", chosen.name);

    let mut dec = MfDecoder::new(&gpu, codec, header.width, header.height)?;

    let mut latency = Samples::new();
    let decode_start = Instant::now();
    for frame in &frames {
        if dec.decode(&frame.data, frame.keyframe)?.is_some() {
            latency.push(dec.last_decode_latency_ms);
        }
    }
    while dec.drain(Duration::from_secs(2))?.is_some() {
        latency.push(dec.last_decode_latency_ms);
    }
    let decode_wall = decode_start.elapsed();
    let count = latency.len();
    if count != frames.len() {
        eprintln!(
            "decode: warning: {count} decoded frames for {} submitted (drain timed out?)",
            frames.len()
        );
    }

    let env = collect_env();
    let on_ac = env.get("on_ac").and_then(|v| v.as_bool()).unwrap_or(false);
    let wall_fps = count as f64 / decode_wall.as_secs_f64().max(1e-9);
    let notes = vec![
        format!(
            "resolution: {}x{}, frames: {}, codec: {codec:?}, dump fps: {}",
            header.width,
            header.height,
            frames.len(),
            header.fps
        ),
        format!("decoder: {} ({codec:?})", chosen.name),
        format!(
            "decoders usable on render GPU: {}",
            available
                .iter()
                .map(|d| format!("{} ({:?})", d.name, d.codec))
                .collect::<Vec<_>>()
                .join("; ")
        ),
        format!(
            "decode_wall_fps: {wall_fps:.1} (frames decoded divided by wall \
             time of the decode loop; the loop submits one frame at a time, \
             which serialises the hardware pipeline)"
        ),
        format!(
            "decode_latency_ms pairs each output with its producing input \
             FIFO (decoder output order == input order); the submit stamp is \
             taken immediately before IMFTransform::ProcessInput, the ready \
             stamp after CopySubresourceRegion and gpu_flush_and_wait"
        ),
        format!("decoded frames: {count}"),
        // Load provenance, shared with `--mode loop` (overridable per run
        // via MEDIA_LOOP_LOAD_NOTE).
        crate::loop_run::load_note(),
        format!(
            "input: {} (YQMF1 dump, see spikes/media-loop/src/encoder.rs header)",
            input_path.display()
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
        "decoder runs in low-latency mode (CODECAPI_AVLowLatencyMode, best \
         effort); output textures are caller-owned copies of the MFT's \
         decode surfaces"
            .to_string(),
    ];

    let report = Report {
        title: format!(
            "media-loop decode {codec:?} {}x{}",
            header.width, header.height
        ),
        env,
        network_label: "none".to_string(),
        stages: vec![StageStat::new("decode_latency_ms", "ms", &latency)],
        notes,
    };
    if let Some(parent) = args.out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_json(&args.out, &report)?;

    for stage in &report.stages {
        println!(
            "{:<20} n={} p50={:.3}{} p95={:.3}{} p99={:.3}{} mean={:.3}{}",
            stage.name,
            stage.count,
            stage.p50.unwrap_or(0.0),
            stage.unit,
            stage.p95.unwrap_or(0.0),
            stage.unit,
            stage.p99.unwrap_or(0.0),
            stage.unit,
            stage.mean.unwrap_or(0.0),
            stage.unit
        );
    }
    println!("decode_wall_fps: {wall_fps:.1}");
    println!("report: {}", args.out.display());
    Ok(())
}
