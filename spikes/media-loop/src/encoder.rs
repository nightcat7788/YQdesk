//! Media Foundation hardware video encoder (H.264 / HEVC / AV1) fed with
//! NV12 textures straight from GPU memory. The encoder MFT is driven through
//! its `IMFMediaEventGenerator` (`METransformNeedInput` /
//! `METransformHaveOutput`, polled with `GetEvent(MF_EVENT_FLAG_NO_WAIT)`),
//! input textures are wrapped with `MFCreateDXGISurfaceBuffer` on the
//! render GPU's D3D11 device, so no CPU round trip touches the pixels until
//! the coded bytes are copied out of the output sample (design 7.5 allows
//! that single readback).
//!
//! Dump file format (`--dump FILE`, consumed by Task 8's decode mode):
//! - first line, ASCII, self-describing:
//!   `YQMF1<TAB><codec><TAB><width>x<height><TAB><fps>` followed by `\n`;
//! - then one little-endian binary record per encoded frame:
//!   | field    | type                     | meaning                                |
//!   |----------|--------------------------|----------------------------------------|
//!   | magic    | u32 (`0x5945_4E43`)      | ASCII `"YENC"`                         |
//!   | frame_no | u64                      | submission order, 0-based              |
//!   | keyframe | u8                       | 1 = clean point (IDR), 0 = predicted   |
//!   | data_len | u32                      | payload length in bytes                |
//!   | payload  | [u8; data_len]           | Annex-B elementary stream as the MFT   |
//!   |          |                          | delivered it (parameter sets included  |
//!   |          |                          | in keyframes when the MFT prepends)    |

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Once;
use std::time::{Duration, Instant};

use spike_common::{Report, Samples, StageStat, collect_env, now_ms, write_json};
use windows::Win32::Foundation::{LUID, VARIANT_BOOL};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_RESOURCE_MISC_FLAG, ID3D11Texture2D,
};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode, ICodecAPI, IMFActivate,
    IMFDXGIDeviceManager, IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform,
    METransformDrainComplete, METransformHaveOutput, METransformNeedInput,
    MF_E_NO_EVENTS_AVAILABLE, MF_E_NO_MORE_TYPES, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_EVENT_FLAG_NO_WAIT, MF_MT_ALL_SAMPLES_INDEPENDENT,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_SUBTYPE, MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION, MFCreateAttributes,
    MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFMediaType_Video, MFSTARTUP_LITE, MFSampleExtension_CleanPoint, MFStartup,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_ADAPTER_LUID, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
    MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFTEnum2, MFVideoFormat_AV1, MFVideoFormat_H264, MFVideoFormat_HEVC,
    MFVideoFormat_NV12, MFVideoInterlace_Progressive, eAVEncCommonRateControlMode_CBR,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4};
use windows::core::{Interface, PWSTR};

use crate::args::Args;
use crate::d3d11::{self, Gpu};
use crate::gpu_wait::gpu_flush_and_wait;
use crate::synth;

/// Adapter enumeration works through `MFTEnum2` with the
/// `MFT_ENUM_ADAPTER_LUID` attribute: the OS only returns MFTs registered for
/// that adapter, which is exactly the same-GPU guarantee `list_hardware`
/// needs. (`MFTEnumEx`'s `MFT_ENUM_FLAG_ENUM_ADAPTERS` was tried first; on
/// this OS build it attaches no adapter attribute to the activations, so it
/// cannot be used to verify the adapter.)
static MF_STARTUP: Once = Once::new();

/// COM (multithreaded apartment) on the calling thread plus Media Foundation
/// for the process. `CoInitializeEx` returning S_FALSE or RPC_E_CHANGED_MODE
/// means COM is already up, which is fine here.
fn init_thread() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    MF_STARTUP.call_once(|| unsafe {
        if let Err(err) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
            eprintln!("encode: MFStartup failed: {err}");
        }
    });
}

fn err_string(context: &str) -> impl Fn(windows::core::Error) -> String + '_ {
    move |err| format!("{context}: {err}")
}

/// `windows` 0.101 exposes `ICodecAPI::SetValue` with a `VARIANT`, so the
/// classic `PROPVARIANT` helpers do not apply; these helpers build the
/// scalar `VARIANT`s the codec API expects.
fn codec_set_ui4(api: &ICodecAPI, guid: &windows::core::GUID, value: u32, what: &str) {
    let mut var = VARIANT::default();
    var.Anonymous.Anonymous = core::mem::ManuallyDrop::new(VARIANT_0_0 {
        vt: VT_UI4,
        wReserved1: 0,
        wReserved2: 0,
        wReserved3: 0,
        Anonymous: VARIANT_0_0_0 { ulVal: value },
    });
    unsafe {
        if let Err(err) = api.SetValue(guid, &var) {
            eprintln!("encode: codec API {what} not accepted: {err}");
        }
    }
}

fn codec_set_bool(api: &ICodecAPI, guid: &windows::core::GUID, value: bool, what: &str) {
    let mut var = VARIANT::default();
    var.Anonymous.Anonymous = core::mem::ManuallyDrop::new(VARIANT_0_0 {
        vt: VT_BOOL,
        wReserved1: 0,
        wReserved2: 0,
        wReserved3: 0,
        Anonymous: VARIANT_0_0_0 {
            boolVal: VARIANT_BOOL(if value { -1 } else { 0 }),
        },
    });
    unsafe {
        if let Err(err) = api.SetValue(guid, &var) {
            eprintln!("encode: codec API {what} not accepted: {err}");
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
    Av1,
}

impl Codec {
    fn parse(s: &str) -> Option<Codec> {
        match s.to_ascii_lowercase().as_str() {
            "h264" | "h.264" | "avc" => Some(Codec::H264),
            "hevc" | "h.265" | "h265" => Some(Codec::Hevc),
            "av1" => Some(Codec::Av1),
            _ => None,
        }
    }

    fn output_subtype(self) -> windows::core::GUID {
        match self {
            Codec::H264 => MFVideoFormat_H264,
            Codec::Hevc => MFVideoFormat_HEVC,
            Codec::Av1 => MFVideoFormat_AV1,
        }
    }
}

#[derive(Clone, Copy)]
pub struct EncoderConfig {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub gop: u32,
}

pub struct EncoderInfo {
    pub name: String,
    pub codec: Codec,
    pub adapter_luid: LUID,
}

pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
    /// Input frame number as the MFT echoed it back through the output
    /// sample's timestamp (`sample_time / frame_ticks`); falls back to the
    /// sequential output count when the MFT provides no usable timestamp.
    /// Lets callers prove that outputs kept submission order.
    pub frame_no: u64,
    pub submitted_at: Instant,
    pub ready_at: Instant,
}

pub struct MfEncoder {
    transform: IMFTransform,
    events: IMFMediaEventGenerator,
    cfg: EncoderConfig,
    // Held (not read) to keep the D3D device manager and the negotiated
    // output media type alive for the encoder's lifetime.
    #[allow(dead_code)]
    device_manager: IMFDXGIDeviceManager,
    #[allow(dead_code)]
    output_type: IMFMediaType,
    codec_api: Option<ICodecAPI>,
    frame_ticks: i64,
    sample_time: i64,
    /// Count of outputs produced so far; the fallback identity for
    /// `EncodedFrame::frame_no` when the MFT echoes no timestamp.
    output_seq: u64,
    submitted: VecDeque<Instant>,
    /// Frames already pulled out of the MFT but not yet returned to the
    /// caller; served before new output so none is ever lost.
    pending: VecDeque<EncodedFrame>,
    need_input: bool,
    have_output: bool,
    drain_complete: bool,
    drain_started: bool,
    mft_provides_output_samples: bool,
    output_cb_size: u32,
    /// Wall time of the last `IMFTransform::ProcessInput` call, in
    /// milliseconds (the `encode_submit_ms` measurement).
    pub last_process_input_ms: f64,
}

impl MfEncoder {
    /// Lists hardware encoder MFTs that live on the same adapter as `gpu`.
    /// Encoders on other adapters are excluded: feeding them the render GPU's
    /// textures would break zero-copy later.
    pub fn list_hardware(gpu: &Gpu) -> Result<Vec<EncoderInfo>, String> {
        init_thread();
        let mut out = Vec::new();
        for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
            for (info, _activate) in encoders_on_adapter(gpu, codec)? {
                out.push(info);
            }
        }
        Ok(out)
    }

    /// Activates the first hardware encoder of `cfg.codec` on the render
    /// GPU's adapter and configures it: D3D11-aware, async-unlocked, CBR at
    /// the requested bitrate, no B-frames, low-latency, GOP as requested.
    pub fn new(gpu: &Gpu, cfg: &EncoderConfig) -> Result<Self, String> {
        init_thread();
        let mut matches = encoders_on_adapter(gpu, cfg.codec)?;
        let Some((_info, activate)) = matches.pop() else {
            return Err(format!(
                "no hardware {:?} encoder on the render GPU's adapter",
                cfg.codec
            ));
        };
        drop(matches);
        unsafe {
            let transform: IMFTransform = activate
                .ActivateObject()
                .map_err(err_string("ActivateObject"))?;
            // Async MFTs stay locked until the caller sets the unlock flag;
            // D3D11-awareness is advertised by the MFT, set here defensively.
            let attrs = transform
                .GetAttributes()
                .map_err(err_string("GetAttributes"))?;
            attrs
                .SetUINT32(&MF_SA_D3D11_AWARE, 1)
                .map_err(err_string("set MF_SA_D3D11_AWARE"))?;
            attrs
                .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                .map_err(err_string("set MF_TRANSFORM_ASYNC_UNLOCK"))?;
            let events: IMFMediaEventGenerator = transform
                .cast()
                .map_err(err_string("cast to IMFMediaEventGenerator"))?;

            // Device manager bound to the render GPU's D3D11 device; the MFT
            // allocates its internal surfaces there (zero-copy input).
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

            // Output first, then input: the Intel hardware encoder MFTs
            // reject SetInputType with MF_E_TRANSFORM_TYPE_NOT_SET until a
            // matching output type exists.
            let mut output_type = None;
            for index in 0..64u32 {
                match transform.GetOutputAvailableType(0, index) {
                    Ok(t) => {
                        let subtype = t
                            .GetGUID(&MF_MT_SUBTYPE)
                            .map_err(err_string("read output MF_MT_SUBTYPE"))?;
                        if subtype == cfg.codec.output_subtype() {
                            output_type = Some(t);
                            break;
                        }
                    }
                    Err(err) if err.code() == MF_E_NO_MORE_TYPES => break,
                    Err(err) => return Err(format!("GetOutputAvailableType: {err}")),
                }
            }
            let output_type =
                output_type.ok_or_else(|| format!("encoder offers no {:?} output", cfg.codec))?;
            output_type
                .SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate_kbps * 1000)
                .map_err(err_string("set MF_MT_AVG_BITRATE"))?;
            output_type
                .SetUINT64(&MF_MT_FRAME_SIZE, pack_two32(cfg.width, cfg.height))
                .map_err(err_string("set output MF_MT_FRAME_SIZE"))?;
            output_type
                .SetUINT64(&MF_MT_FRAME_RATE, pack_two32(cfg.fps, 1))
                .map_err(err_string("set output MF_MT_FRAME_RATE"))?;
            transform
                .SetOutputType(0, &output_type, 0)
                .map_err(err_string("SetOutputType"))?;

            // Input: NV12, progressive, frame size and cadence as requested.
            let input_type = MFCreateMediaType().map_err(err_string("MFCreateMediaType"))?;
            input_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(err_string("set MF_MT_MAJOR_TYPE"))?;
            input_type
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
                .map_err(err_string("set input MF_MT_SUBTYPE"))?;
            input_type
                .SetUINT64(&MF_MT_FRAME_SIZE, pack_two32(cfg.width, cfg.height))
                .map_err(err_string("set input MF_MT_FRAME_SIZE"))?;
            input_type
                .SetUINT64(&MF_MT_FRAME_RATE, pack_two32(cfg.fps, 1))
                .map_err(err_string("set input MF_MT_FRAME_RATE"))?;
            input_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(err_string("set MF_MT_INTERLACE_MODE"))?;
            input_type
                .SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)
                .map_err(err_string("set MF_MT_ALL_SAMPLES_INDEPENDENT"))?;
            transform
                .SetInputType(0, &input_type, 0)
                .map_err(err_string("SetInputType"))?;

            // Rate control and latency knobs. Best effort: unsupported knobs
            // print a warning instead of failing the run.
            let codec_api = transform.cast::<ICodecAPI>().ok();
            if let Some(api) = &codec_api {
                codec_set_ui4(
                    api,
                    &CODECAPI_AVEncCommonRateControlMode,
                    eAVEncCommonRateControlMode_CBR.0 as u32,
                    "CBR rate control",
                );
                codec_set_ui4(
                    api,
                    &CODECAPI_AVEncCommonMeanBitRate,
                    cfg.bitrate_kbps * 1000,
                    "mean bitrate",
                );
                codec_set_ui4(api, &CODECAPI_AVEncMPVGOPSize, cfg.gop, "GOP size");
                codec_set_ui4(
                    api,
                    &CODECAPI_AVEncMPVDefaultBPictureCount,
                    0,
                    "no B-frames",
                );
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
                cfg: *cfg,
                device_manager,
                codec_api,
                transform,
                output_type,
                frame_ticks: (10_000_000i64 / cfg.fps.max(1) as i64),
                sample_time: 0,
                output_seq: 0,
                submitted: VecDeque::new(),
                pending: VecDeque::new(),
                need_input: false,
                have_output: false,
                drain_complete: false,
                drain_started: false,
                mft_provides_output_samples,
                output_cb_size: stream_info.cbSize,
                last_process_input_ms: 0.0,
            })
        }
    }

    /// Submits one NV12 texture as input and returns an encoded frame when
    /// one is already ready. `force_keyframe` asks the codec API for an IDR
    /// on this frame (best effort; the GOP setting also produces keyframes).
    pub fn encode(
        &mut self,
        nv12: &ID3D11Texture2D,
        force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>, String> {
        if force_keyframe {
            if let Some(api) = &self.codec_api {
                codec_set_ui4(api, &CODECAPI_AVEncVideoForceKeyFrame, 1, "force keyframe");
            }
        }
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
                if let Some(frame) = self.take_output()? {
                    self.pending.push_back(frame);
                }
                continue;
            }
            if Instant::now() >= deadline {
                return Err("timed out waiting for METransformNeedInput".to_string());
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        self.need_input = false;

        unsafe {
            // Wrap the GPU texture; no pixel ever crosses to the CPU here.
            let buffer =
                MFCreateDXGISurfaceBuffer(&<ID3D11Texture2D as Interface>::IID, nv12, 0, false)
                    .map_err(err_string("MFCreateDXGISurfaceBuffer"))?;
            let sample = MFCreateSample().map_err(err_string("MFCreateSample"))?;
            sample
                .AddBuffer(&buffer)
                .map_err(err_string("IMFSample::AddBuffer"))?;
            sample
                .SetSampleTime(self.sample_time)
                .map_err(err_string("SetSampleTime"))?;
            sample
                .SetSampleDuration(self.frame_ticks)
                .map_err(err_string("SetSampleDuration"))?;
            self.sample_time += self.frame_ticks;

            let submitted_at = Instant::now();
            self.transform
                .ProcessInput(0, &sample, 0)
                .map_err(err_string("ProcessInput"))?;
            self.last_process_input_ms = now_ms(submitted_at);
            self.submitted.push_back(submitted_at);
        }

        // Grab output that has become ready in the meantime.
        self.pump_events()?;
        if self.have_output {
            self.have_output = false;
            if let Some(frame) = self.take_output()? {
                self.pending.push_back(frame);
            }
        }
        if let Some(frame) = self.pending.pop_front() {
            return Ok(Some(frame));
        }
        Ok(None)
    }

    /// Waits up to `timeout` for pending output after a drain command.
    /// Returns `None` once the encoder reports `METransformDrainComplete`
    /// with no more output pending, or on timeout.
    pub fn drain(&mut self, timeout: Duration) -> Result<Option<EncodedFrame>, String> {
        let deadline = Instant::now() + timeout;
        if !self.drain_started {
            self.drain_started = true;
            unsafe {
                self.transform
                    .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
                    .map_err(err_string("MFT_MESSAGE_COMMAND_DRAIN"))?;
            }
        }
        loop {
            if let Some(frame) = self.pending.pop_front() {
                return Ok(Some(frame));
            }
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

    /// Pipelined submission: waits (pumping events and taking every output
    /// that becomes ready while waiting, so the MFT is never blocked on us)
    /// until the MFT posts `METransformNeedInput`, then runs one
    /// `ProcessInput`. Returns every output completed during the call —
    /// frames already pulled into the pending queue first, then anything
    /// that became ready alongside or right after this submission. The
    /// caller stays responsible for pulling the remaining outstanding
    /// outputs with `wait_output`. Unlike `encode`, this never stops to
    /// deliver one output per submission, which is what lets several frames
    /// be in flight at once.
    pub fn submit(
        &mut self,
        nv12: &ID3D11Texture2D,
        force_keyframe: bool,
    ) -> Result<Vec<EncodedFrame>, String> {
        if force_keyframe {
            if let Some(api) = &self.codec_api {
                codec_set_ui4(api, &CODECAPI_AVEncVideoForceKeyFrame, 1, "force keyframe");
            }
        }
        let mut ready: Vec<EncodedFrame> = self.pending.drain(..).collect();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.pump_events()?;
            if self.need_input {
                break;
            }
            // The MFT will not post METransformNeedInput while output is
            // pending, so take output while waiting or we deadlock.
            if self.have_output {
                self.have_output = false;
                if let Some(frame) = self.take_output()? {
                    ready.push(frame);
                }
                continue;
            }
            if Instant::now() >= deadline {
                return Err("timed out waiting for METransformNeedInput".to_string());
            }
            std::thread::sleep(PIPELINE_POLL);
        }
        self.need_input = false;

        unsafe {
            // Wrap the GPU texture; no pixel ever crosses to the CPU here.
            let buffer =
                MFCreateDXGISurfaceBuffer(&<ID3D11Texture2D as Interface>::IID, nv12, 0, false)
                    .map_err(err_string("MFCreateDXGISurfaceBuffer"))?;
            let sample = MFCreateSample().map_err(err_string("MFCreateSample"))?;
            sample
                .AddBuffer(&buffer)
                .map_err(err_string("IMFSample::AddBuffer"))?;
            sample
                .SetSampleTime(self.sample_time)
                .map_err(err_string("SetSampleTime"))?;
            sample
                .SetSampleDuration(self.frame_ticks)
                .map_err(err_string("SetSampleDuration"))?;
            self.sample_time += self.frame_ticks;

            let submitted_at = Instant::now();
            self.transform
                .ProcessInput(0, &sample, 0)
                .map_err(err_string("ProcessInput"))?;
            self.last_process_input_ms = now_ms(submitted_at);
            self.submitted.push_back(submitted_at);
        }

        // Deliver whatever completed in the meantime immediately: latency is
        // ready_at - submitted_at, so parking outputs in the MFT would
        // inflate it and stall the MFT's output queue.
        self.pump_events()?;
        if self.have_output {
            self.have_output = false;
            if let Some(frame) = self.take_output()? {
                ready.push(frame);
            }
        }
        Ok(ready)
    }

    /// Blocks until one output is ready (or the timeout expires): pumps
    /// events and pulls the output as soon as `METransformHaveOutput`
    /// arrives. Serves frames already pulled into the pending queue first.
    /// Returns `None` on timeout or once the MFT reports
    /// `METransformDrainComplete` with nothing left to pull.
    pub fn wait_output(&mut self, timeout: Duration) -> Result<Option<EncodedFrame>, String> {
        if let Some(frame) = self.pending.pop_front() {
            return Ok(Some(frame));
        }
        let deadline = Instant::now() + timeout;
        loop {
            self.pump_events()?;
            if self.have_output {
                self.have_output = false;
                match self.take_output()? {
                    Some(frame) => return Ok(Some(frame)),
                    // The type-change renegotiation path can eat the event;
                    // keep waiting, the MFT will post the output again.
                    None => continue,
                }
            }
            if self.drain_complete && self.pending.is_empty() {
                return Ok(None);
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(PIPELINE_POLL);
        }
    }

    /// Consumes all currently queued media events, setting the per-event
    /// readiness flags the submit/drain loops act on. Every `GetEvent` error
    /// except `MF_E_NO_EVENTS_AVAILABLE` (the empty queue) propagates: a real
    /// event-generator error must surface to the caller instead of burning
    /// its timeout and surfacing as a bogus "timed out waiting for NeedInput".
    fn pump_events(&mut self) -> Result<(), String> {
        unsafe {
            loop {
                match self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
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
                    Err(err) => return Err(format!("GetEvent: {err}")),
                }
            }
        }
        Ok(())
    }

    /// Runs one `ProcessOutput` and copies the coded bytes out of the output
    /// sample (the single CPU readback the design allows). The encoder MFTs
    /// renegotiate their output type once at stream start
    /// (`MF_E_TRANSFORM_STREAM_CHANGE` on the first `ProcessOutput`); that is
    /// handled here by re-applying the requested settings and retrying.
    fn take_output(&mut self) -> Result<Option<EncodedFrame>, String> {
        unsafe {
            let mut retries = 0u32;
            loop {
                let mut buffers = [MFT_OUTPUT_DATA_BUFFER::default()];
                if !self.mft_provides_output_samples {
                    buffers[0].pSample =
                        core::mem::ManuallyDrop::new(Some(self.make_output_sample()?));
                }
                let mut status = 0u32;
                let result = self.transform.ProcessOutput(0, &mut buffers, &mut status);
                // Whatever ProcessOutput returned, take the sample back out of
                // the ManuallyDrop first: the client-provided sample (or the
                // MFT-provided one, if the MFT filled it in before failing)
                // must be released on every error path too, not only on
                // success. Dropping it at the end of an arm releases it.
                let sample = core::mem::ManuallyDrop::take(&mut buffers[0].pSample);
                match result {
                    Ok(()) => {
                        if buffers[0].dwStatus & MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE.0 as u32 != 0
                        {
                            return Err("encoder changed its output type mid-stream".to_string());
                        }
                        let sample: IMFSample =
                            sample.ok_or("ProcessOutput returned no output sample")?;
                        let keyframe = sample
                            .GetUINT32(&MFSampleExtension_CleanPoint)
                            .map(|v| v != 0)
                            .unwrap_or(false);
                        // The input frame number this output answers: the MFT
                        // echoes the input sample's timestamp, which we set to
                        // frame_no * frame_ticks per submitted frame. When the
                        // MFT gives no usable timestamp, fall back to the
                        // sequential output count (order then trivially holds).
                        let seq = self.output_seq;
                        self.output_seq += 1;
                        let frame_no = sample
                            .GetSampleTime()
                            .ok()
                            .filter(|t| *t >= 0 && self.frame_ticks > 0)
                            .map(|t| (t / self.frame_ticks) as u64)
                            .unwrap_or(seq);
                        let contiguous = sample
                            .ConvertToContiguousBuffer()
                            .map_err(err_string("ConvertToContiguousBuffer"))?;
                        let mut ptr = std::ptr::null_mut::<u8>();
                        let mut max_len = 0u32;
                        let mut cur_len = 0u32;
                        contiguous
                            .Lock(&mut ptr, Some(&mut max_len), Some(&mut cur_len))
                            .map_err(err_string("IMFMediaBuffer::Lock"))?;
                        let mut data = vec![0u8; cur_len as usize];
                        data.copy_from_slice(std::slice::from_raw_parts(ptr, cur_len as usize));
                        contiguous
                            .Unlock()
                            .map_err(err_string("IMFMediaBuffer::Unlock"))?;
                        let ready_at = Instant::now();
                        let submitted_at = self.submitted.pop_front().unwrap_or(ready_at);
                        return Ok(Some(EncodedFrame {
                            data,
                            keyframe,
                            frame_no,
                            submitted_at,
                            ready_at,
                        }));
                    }
                    Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                    Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE && retries < 4 => {
                        retries += 1;
                        self.renegotiate_output_type()?;
                        self.pump_events()?;
                        if !self.have_output {
                            return Ok(None);
                        }
                        self.have_output = false;
                    }
                    Err(err) => return Err(format!("ProcessOutput: {err}")),
                }
            }
        }
    }

    /// Re-applies the requested output settings after the MFT signals a
    /// stream change: take its offered output type (it carries the real
    /// stream parameters) and re-set the bitrate and cadence on it.
    fn renegotiate_output_type(&self) -> Result<(), String> {
        unsafe {
            let new_type = self
                .transform
                .GetOutputAvailableType(0, 0)
                .map_err(err_string("GetOutputAvailableType (renegotiate)"))?;
            new_type
                .SetUINT32(&MF_MT_AVG_BITRATE, self.cfg.bitrate_kbps * 1000)
                .map_err(err_string("set MF_MT_AVG_BITRATE (renegotiate)"))?;
            new_type
                .SetUINT64(
                    &MF_MT_FRAME_SIZE,
                    pack_two32(self.cfg.width, self.cfg.height),
                )
                .map_err(err_string("set MF_MT_FRAME_SIZE (renegotiate)"))?;
            new_type
                .SetUINT64(&MF_MT_FRAME_RATE, pack_two32(self.cfg.fps, 1))
                .map_err(err_string("set MF_MT_FRAME_RATE (renegotiate)"))?;
            self.transform
                .SetOutputType(0, &new_type, 0)
                .map_err(err_string("SetOutputType (renegotiate)"))
        }
    }

    /// Output sample for MFTs that expect the client to allocate one.
    fn make_output_sample(&self) -> Result<IMFSample, String> {
        unsafe {
            let buffer = MFCreateMemoryBuffer(self.output_cb_size)
                .map_err(err_string("MFCreateMemoryBuffer"))?;
            let sample = MFCreateSample().map_err(err_string("MFCreateSample"))?;
            sample.AddBuffer(&buffer).map_err(err_string("AddBuffer"))?;
            Ok(sample)
        }
    }
}

fn pack_two32(high: u32, low: u32) -> u64 {
    ((high as u64) << 32) | low as u64
}

/// Enumerates hardware encoder MFTs of one codec on the render GPU's adapter
/// (the OS filters by the `MFT_ENUM_ADAPTER_LUID` blob attribute handed to
/// `MFTEnum2`). Returns the info plus the still-deactivated activation
/// object, deduplicated by friendly name (the driver registers each encoder
/// MFT more than once).
fn encoders_on_adapter(gpu: &Gpu, codec: Codec) -> Result<Vec<(EncoderInfo, IMFActivate)>, String> {
    let mut out = Vec::new();
    let mut seen_names = std::collections::HashSet::new();
    for activate in enumerate_hardware_encoders(gpu, codec)? {
        let name = friendly_name(&activate);
        if seen_names.insert(name.clone()) {
            out.push((
                EncoderInfo {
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

/// `MFTEnum2` for one encoder category: hardware MFTs only, sorted and
/// deduplicated, restricted to the adapter carrying `gpu`'s LUID, producing
/// NV12 in and `codec` out. The adapter attribute blob is exactly 8 bytes
/// (the LUID) on current Windows builds; anything else fails with
/// ERROR_INSUFFICIENT_BUFFER.
fn enumerate_hardware_encoders(gpu: &Gpu, codec: Codec) -> Result<Vec<IMFActivate>, String> {
    let input_type = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output_type = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: codec.output_subtype(),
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
            MFT_CATEGORY_VIDEO_ENCODER,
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
        // MFTEnum2 hands out each IMFActivate already AddRef'd for the caller:
        // transfer that reference out of the array (ptr::read) instead of
        // cloning it, which would leak the reference held by the array slot
        // (CoTaskMemFree below frees only the array memory, not the COM refs).
        let out: Vec<IMFActivate> = slice
            .iter()
            .filter_map(|slot| std::ptr::read(slot))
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
            return "unknown hardware encoder".to_string();
        }
        let chars = (len as usize).saturating_sub(1).min(512);
        let name = String::from_utf16_lossy(std::slice::from_raw_parts(pwstr.0, chars));
        CoTaskMemFree(Some(pwstr.0.cast()));
        name
    }
}

// ---------------------------------------------------------------------------
// `--mode encode`: measurement driver.
// ---------------------------------------------------------------------------

struct DumpFile {
    file: std::fs::File,
}

impl DumpFile {
    /// Opens the dump in append mode, writing the self-describing ASCII
    /// header when the file is new/empty.
    fn open(
        path: &Path,
        codec: Codec,
        width: u32,
        height: u32,
        fps: u32,
    ) -> std::io::Result<DumpFile> {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)?;
        if file.metadata()?.len() == 0 {
            writeln!(file, "YQMF1\t{codec:?}\t{width}x{height}\t{fps}")?;
        }
        Ok(DumpFile { file })
    }

    fn write(&mut self, frame_no: u64, frame: &EncodedFrame) -> std::io::Result<()> {
        use std::io::Write;
        let mut record = Vec::with_capacity(17 + frame.data.len());
        record.extend_from_slice(&0x5945_4E43u32.to_le_bytes());
        record.extend_from_slice(&frame_no.to_le_bytes());
        record.push(frame.keyframe as u8);
        record.extend_from_slice(&(frame.data.len() as u32).to_le_bytes());
        record.extend_from_slice(&frame.data);
        self.file.write_all(&record)
    }
}

/// `--mode encode`: encode `--frames` synthetic NV12 frames on the render GPU
/// and report submit cost, end-to-end encode latency, and frame sizes.
pub fn run_encode(args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    let codec = Codec::parse(&args.codec)
        .ok_or_else(|| format!("unknown codec {:?} (expected h264|hevc|av1)", args.codec))?;
    let (w, h) = (args.width, args.height);
    let fps = 60u32;
    let gop = args.gop.max(1);

    let gpu = d3d11::pick_render_gpu()?;
    let adapter = d3d11::adapter_name(&gpu.adapter);
    println!("render gpu: {adapter}");

    let available = MfEncoder::list_hardware(&gpu)?;
    if available.is_empty() {
        return Err("no hardware encoder found on the render GPU".into());
    }
    for info in &available {
        println!("  hardware encoder: {} ({:?})", info.name, info.codec);
    }
    let Some(chosen) = available.iter().find(|e| e.codec == codec) else {
        return Err(format!("no hardware {codec:?} encoder on the render GPU").into());
    };
    println!("using: {} ({codec:?})", chosen.name);

    let mut encoder = MfEncoder::new(
        &gpu,
        &EncoderConfig {
            codec,
            width: w,
            height: h,
            fps,
            bitrate_kbps: args.bitrate_kbps,
            gop,
        },
    )?;

    // Three rotating input textures so the upload of frame n+1 does not
    // overwrite the texture the MFT is still reading for frame n.
    let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
    let input_textures: Vec<_> = (0..3)
        .map(|_| d3d11::create_nv12_texture(&gpu.device, w, h, none, misc))
        .collect::<Result<_, _>>()?;

    let mut dump = match &args.dump {
        Some(path) => Some(DumpFile::open(path, codec, w, h, fps)?),
        None => None,
    };

    let mut submit = Samples::new();
    let mut latency = Samples::new();
    let mut frame_bytes = Samples::new();
    let mut total_bytes: u64 = 0;
    let mut output_count = 0usize;
    let mut first_frame_keyframe: Option<bool> = None;
    let record = |frame: EncodedFrame,
                  dump: &mut Option<DumpFile>,
                  output_count: &mut usize,
                  total_bytes: &mut u64,
                  first_frame_keyframe: &mut Option<bool>,
                  latency: &mut Samples,
                  frame_bytes: &mut Samples|
     -> Result<(), Box<dyn std::error::Error>> {
        if first_frame_keyframe.is_none() {
            *first_frame_keyframe = Some(frame.keyframe);
        }
        let ms = (frame.ready_at - frame.submitted_at).as_secs_f64() * 1000.0;
        latency.push(ms);
        frame_bytes.push(frame.data.len() as f64);
        *total_bytes += frame.data.len() as u64;
        if let Some(d) = dump {
            d.write(*output_count as u64, &frame)?;
        }
        *output_count += 1;
        Ok(())
    };

    for frame_no in 0..args.frames {
        let texture = &input_textures[(frame_no % 3) as usize];
        let pattern = synth::make_nv12_pattern(w, h, frame_no);
        d3d11::upload_bytes(&gpu.context, texture, &pattern, w)?;
        if let Some(frame) = encoder.encode(texture, frame_no % gop == 0)? {
            record(
                frame,
                &mut dump,
                &mut output_count,
                &mut total_bytes,
                &mut first_frame_keyframe,
                &mut latency,
                &mut frame_bytes,
            )?;
        }
        submit.push(encoder.last_process_input_ms);
    }
    while let Some(frame) = encoder.drain(Duration::from_secs(2))? {
        record(
            frame,
            &mut dump,
            &mut output_count,
            &mut total_bytes,
            &mut first_frame_keyframe,
            &mut latency,
            &mut frame_bytes,
        )?;
    }

    if output_count != args.frames as usize {
        eprintln!(
            "encode: warning: {output_count} encoded frames for {} submitted (drain timed out?)",
            args.frames
        );
    }
    if first_frame_keyframe != Some(true) {
        eprintln!("encode: warning: first output frame was not a keyframe");
    }

    let env = collect_env();
    let on_ac = env.get("on_ac").and_then(|v| v.as_bool()).unwrap_or(false);
    let bitrate_kbps_actual =
        total_bytes as f64 * 8.0 / 1000.0 / (args.frames.max(1) as f64 / fps as f64);
    let mut notes = vec![
        format!(
            "resolution: {w}x{h}, frames: {}, codec: {codec:?}, fps: {fps}, target bitrate: {} kbit/s CBR, gop: {gop}",
            args.frames, args.bitrate_kbps
        ),
        format!("encoder: {} ({codec:?})", chosen.name),
        format!(
            "hardware encoders on render GPU: {}",
            available
                .iter()
                .map(|e| format!("{} ({:?})", e.name, e.codec))
                .collect::<Vec<_>>()
                .join("; ")
        ),
        format!("bitrate_kbps_actual: {bitrate_kbps_actual:.1}"),
        format!(
            "encode_submit_ms measures only the IMFTransform::ProcessInput call; \
             encode_latency_ms spans submitted_at (before ProcessInput) to ready_at \
             (after the coded bytes are copied out)"
        ),
        format!(
            "frames output: {output_count}, first frame keyframe: {}",
            first_frame_keyframe
                .map(|b| b.to_string())
                .unwrap_or_else(|| "none".into())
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
        "synthetic NV12 content changes every frame (media_loop::synth::make_nv12_pattern)"
            .to_string(),
    ];
    if let Some(path) = &args.dump {
        notes.push(format!(
            "dump: {} records in YQMF1 format (see spikes/media-loop/src/encoder.rs header)",
            path.display()
        ));
    }

    let report = Report {
        title: format!("media-loop encode {codec:?} {w}x{h}"),
        env,
        network_label: "none".to_string(),
        stages: vec![
            StageStat::new("encode_submit_ms", "ms", &submit),
            StageStat::new("encode_latency_ms", "ms", &latency),
            StageStat::new("frame_bytes", "bytes", &frame_bytes),
        ],
        notes,
    };
    if let Some(parent) = args.out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_json(&args.out, &report)?;

    for stage in &report.stages {
        println!(
            "{:<20} n={} p50={:.3}{} p95={:.3}{} mean={:.3}{}",
            stage.name,
            stage.count,
            stage.p50.unwrap_or(0.0),
            stage.unit,
            stage.p95.unwrap_or(0.0),
            stage.unit,
            stage.mean.unwrap_or(0.0),
            stage.unit
        );
    }
    println!("bitrate_kbps_actual: {bitrate_kbps_actual:.1}");
    println!("report: {}", args.out.display());
    Ok(())
}

// ---------------------------------------------------------------------------
// `--mode encode-pipeline`: pipelined throughput/latency driver.
// ---------------------------------------------------------------------------

/// Poll interval for the event-driven waits of the pipelined driver. Short
/// enough to add at most a fraction of a millisecond of artificial delay to a
/// frame's measured latency, long enough to keep the CPU mostly idle while
/// the MFT works.
const PIPELINE_POLL: Duration = Duration::from_micros(200);

/// Statistics of one pipelined pass at a fixed app-side depth.
pub struct PipelinePass {
    /// Coded frames handed to the sink (== `frames` on success).
    pub outputs: usize,
    /// High-water mark of frames submitted but not yet delivered: how many
    /// the MFT actually accepted at once, bounded by the app-side cap.
    pub max_inflight: usize,
    /// Just before the first `submit()` of the pass.
    pub first_submit_at: Instant,
    /// `ready_at` of the last frame delivered by the pass.
    pub last_output_at: Instant,
    /// Per output: `ready_at - submitted_at`, in milliseconds.
    pub latency_ms: Samples,
    /// Per submit: the `IMFTransform::ProcessInput` call cost, in ms.
    pub submit_ms: Samples,
    /// Outputs whose echoed frame number went backwards versus the previous
    /// output (order violations; 0 means outputs kept submission order).
    pub out_of_order: usize,
    /// True when the tail had to be force-flushed with an explicit MFT drain
    /// command because `wait_output` timed out with frames outstanding.
    pub tail_drained: bool,
}

/// Hands one delivered output to the caller's sink and books it into the
/// pass's statistics.
fn deliver_output(
    frame: EncodedFrame,
    sink: &mut dyn FnMut(usize, &EncodedFrame),
    pass: &mut PipelinePass,
    returned: &mut usize,
    prev_frame_no: &mut Option<u64>,
) {
    let ms = (frame.ready_at - frame.submitted_at).as_secs_f64() * 1000.0;
    pass.latency_ms.push(ms);
    if let Some(prev) = *prev_frame_no {
        if frame.frame_no < prev {
            pass.out_of_order += 1;
        }
    }
    *prev_frame_no = Some(frame.frame_no);
    pass.last_output_at = frame.ready_at;
    sink(*returned, &frame);
    *returned += 1;
    pass.outputs += 1;
}

/// Waits for exactly one output of a frame known to be outstanding. If the
/// MFT stops posting `METransformHaveOutput` while frames are still in
/// flight, force-flushes the tail with the drain command (recorded in
/// `pass.tail_drained`, so the throughput window stays honest).
fn take_one_output(
    encoder: &mut MfEncoder,
    sink: &mut dyn FnMut(usize, &EncodedFrame),
    pass: &mut PipelinePass,
    returned: &mut usize,
    prev_frame_no: &mut Option<u64>,
) -> Result<(), String> {
    match encoder.wait_output(Duration::from_secs(5))? {
        Some(frame) => {
            deliver_output(frame, sink, pass, returned, prev_frame_no);
            Ok(())
        }
        None => {
            pass.tail_drained = true;
            let frame = encoder.drain(Duration::from_secs(5))?.ok_or_else(|| {
                "encoder stalled: fewer outputs than frames submitted".to_string()
            })?;
            deliver_output(frame, sink, pass, returned, prev_frame_no);
            Ok(())
        }
    }
}

/// Runs `frames` frames through `encoder` with an app-side pipeline cap of
/// `depth`: submit the next frame whenever fewer than `depth` frames are
/// outstanding, and take an output first once the cap is reached. The MFT's
/// own `NeedInput` gating decides how many it really accepts; `depth` is only
/// the app-side cap, and the high-water mark of frames actually in flight is
/// reported in `PipelinePass::max_inflight`.
///
/// Textures are consumed round-robin (frame `i` takes
/// `textures[i % textures.len()]`); the caller must have uploaded every
/// texture before calling and must provide at least `depth + 3` so a texture
/// is never resubmitted while the MFT may still hold it.
///
/// `force_keyframe_every` mirrors GOP keyframes: frame `i` asks for an IDR
/// when `i % force_keyframe_every == 0` (0 or 1 disables forcing). Every
/// delivered output goes to `sink` with its 0-based delivery index.
pub fn encode_pipelined(
    encoder: &mut MfEncoder,
    textures: &[ID3D11Texture2D],
    frames: usize,
    depth: usize,
    force_keyframe_every: u32,
    sink: &mut dyn FnMut(usize, &EncodedFrame),
) -> Result<PipelinePass, String> {
    assert!(depth >= 1, "pipeline depth must be at least 1");
    assert!(
        textures.len() >= depth + 3,
        "texture pool must hold at least depth + 3 textures (got {}, depth {depth})",
        textures.len()
    );

    let mut pass = PipelinePass {
        outputs: 0,
        max_inflight: 0,
        first_submit_at: Instant::now(),
        last_output_at: Instant::now(),
        latency_ms: Samples::new(),
        submit_ms: Samples::new(),
        out_of_order: 0,
        tail_drained: false,
    };
    let mut prev_frame_no: Option<u64> = None;
    let mut submitted = 0usize;
    let mut returned = 0usize;

    for i in 0..frames {
        // Submission rule: submit whenever fewer than `depth` frames are
        // outstanding. `submit` itself pumps events and delivers any output
        // that becomes ready while waiting, so the MFT is never blocked on us.
        if submitted - returned < depth {
            if i == 0 {
                pass.first_submit_at = Instant::now();
            }
            let force_keyframe = force_keyframe_every > 1 && (i as u32) % force_keyframe_every == 0;
            for frame in encoder.submit(&textures[i % textures.len()], force_keyframe)? {
                deliver_output(frame, sink, &mut pass, &mut returned, &mut prev_frame_no);
            }
            pass.submit_ms.push(encoder.last_process_input_ms);
            submitted += 1;
            pass.max_inflight = pass.max_inflight.max(submitted - returned);
        }
        // Cap reached: take an output before submitting anything else.
        if submitted - returned >= depth {
            take_one_output(encoder, sink, &mut pass, &mut returned, &mut prev_frame_no)?;
        }
    }
    // Deliver the outstanding tail so `outputs` covers every submitted frame,
    // still inside the throughput window (its end is the last output).
    while returned < submitted {
        take_one_output(encoder, sink, &mut pass, &mut returned, &mut prev_frame_no)?;
    }
    Ok(pass)
}

/// `--mode encode-pipeline`: hardware encoder throughput and latency with the
/// pipeline full. One run measures the four pipeline depths 1, 2, 4 and 8 as
/// separate stages of one report; each depth gets a fresh `MfEncoder` (MFT
/// internal state reset), 30 untimed warm-up frames, then `--frames` timed
/// frames fed exclusively from a pool of 11 pre-uploaded NV12 textures, so
/// the timed region contains no pattern generation and no upload.
pub fn run_encode_pipeline(args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    let codec = Codec::parse(&args.codec)
        .ok_or_else(|| format!("unknown codec {:?} (expected h264|hevc|av1)", args.codec))?;
    let (w, h) = (args.width, args.height);
    let fps = 60u32;
    let gop = args.gop.max(1);
    let warmup_frames = 30usize;
    let depths = [1usize, 2, 4, 8];
    let pool_size = 11usize; // depth 8 + 3 spare

    let gpu = d3d11::pick_render_gpu()?;
    let adapter = d3d11::adapter_name(&gpu.adapter);
    println!("render gpu: {adapter}");

    let available = MfEncoder::list_hardware(&gpu)?;
    if available.is_empty() {
        return Err("no hardware encoder found on the render GPU".into());
    }
    for info in &available {
        println!("  hardware encoder: {} ({:?})", info.name, info.codec);
    }
    let Some(chosen) = available.iter().find(|e| e.codec == codec) else {
        return Err(format!("no hardware {codec:?} encoder on the render GPU").into());
    };
    println!("using: {} ({codec:?})", chosen.name);

    // Build and upload the texture pool before any timing. The timed loops
    // below only feed pool textures, frame `i` taking texture `i % pool_size`;
    // consecutive frames always differ because the moving block jumps, and
    // with at most 8 frames in flight a texture is never resubmitted while
    // the MFT may still hold it (11 = depth 8 + 3 spare).
    let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
    let pool: Vec<_> = (0..pool_size)
        .map(|_| d3d11::create_nv12_texture(&gpu.device, w, h, none, misc))
        .collect::<Result<_, _>>()?;
    for (i, tex) in pool.iter().enumerate() {
        let pattern = synth::make_nv12_pattern(w, h, i as u32);
        d3d11::upload_bytes(&gpu.context, tex, &pattern, w)?;
    }
    gpu_flush_and_wait(&gpu.context)?;

    let mut stages = Vec::new();
    let mut notes = vec![
        format!(
            "command: {}",
            std::env::args().collect::<Vec<_>>().join(" ")
        ),
        format!(
            "resolution: {w}x{h}, timed frames per depth: {}, codec: {codec:?}, fps: {fps},              target bitrate: {} kbit/s CBR, gop: {gop}",
            args.frames, args.bitrate_kbps
        ),
        format!("encoder: {} ({codec:?})", chosen.name),
        format!(
            "synthetic NV12 content cycles every {pool_size} frames              (media_loop::synth::make_nv12_pattern, i = 0..{pool_size}): the {pool_size} pool              textures are built and uploaded once before any timing, so the timed region              contains no pattern generation and no upload; pool = depth 8 + 3 spare so a              texture is never resubmitted while the MFT may still hold it"
        ),
        format!(
            "per depth: fresh MfEncoder (MFT internal state reset), {warmup_frames} untimed              warm-up frames, then {} timed frames; submission rule: submit the next frame              whenever fewer than d frames are outstanding, take an output first once d are              outstanding; d is only the app-side cap, the MFT's own NeedInput gating decides              how many it really accepts (recorded as max_inflight_d{{d}})",
            args.frames
        ),
        format!(
            "encode_submit_ms_d{{d}} measures only the IMFTransform::ProcessInput call;              encode_latency_ms_d{{d}} spans submitted_at (just before ProcessInput) to              ready_at (after the coded bytes are copied out); throughput_fps_d{{d}} = timed              frames / wall time from the first submission to the last output"
        ),
    ];

    for &d in &depths {
        let mut encoder = MfEncoder::new(
            &gpu,
            &EncoderConfig {
                codec,
                width: w,
                height: h,
                fps,
                bitrate_kbps: args.bitrate_kbps,
                gop,
            },
        )?;

        // Warm-up: same pipelined submission rule, untimed, samples discarded.
        encode_pipelined(&mut encoder, &pool, warmup_frames, d, gop, &mut |_, _| {})?;

        // Timed pass.
        let mut frame_bytes = Samples::new();
        let mut total_bytes = 0u64;
        let mut echo_mismatch = 0usize;
        let mut first_keyframe: Option<bool> = None;
        let pass = encode_pipelined(
            &mut encoder,
            &pool,
            args.frames as usize,
            d,
            gop,
            &mut |idx, frame| {
                if first_keyframe.is_none() {
                    first_keyframe = Some(frame.keyframe);
                }
                if frame.frame_no != warmup_frames as u64 + idx as u64 {
                    echo_mismatch += 1;
                }
                frame_bytes.push(frame.data.len() as f64);
                total_bytes += frame.data.len() as u64;
            },
        )?;
        drop(encoder);

        let wall_s = (pass.last_output_at - pass.first_submit_at).as_secs_f64();
        let throughput = pass.outputs as f64 / wall_s;
        let bitrate_kbps_actual = total_bytes as f64 * 8.0 / 1000.0 / wall_s;
        notes.push(format!(
            "throughput_fps_d{d}: {throughput:.2} ({} frames / {wall_s:.3} s),              max_inflight_d{d}: {} (app-side cap {d}){}",
            pass.outputs,
            pass.max_inflight,
            if pass.tail_drained {
                ", tail flushed via MFT drain command"
            } else {
                ""
            }
        ));
        notes.push(format!(
            "depth {d}: latency p50 {:.3} ms / p95 {:.3} ms, submit p50 {:.3} ms, outputs {},              first frame keyframe {}, timestamp echo mismatches {}, actual bitrate              {bitrate_kbps_actual:.0} kbit/s over the throughput window",
            pass.latency_ms.percentile(50.0).unwrap_or(0.0),
            pass.latency_ms.percentile(95.0).unwrap_or(0.0),
            pass.submit_ms.percentile(50.0).unwrap_or(0.0),
            pass.outputs,
            first_keyframe
                .map(|b| b.to_string())
                .unwrap_or_else(|| "none".into()),
            echo_mismatch,
        ));
        stages.push(StageStat::new(
            &format!("encode_latency_ms_d{d}"),
            "ms",
            &pass.latency_ms,
        ));
        stages.push(StageStat::new(
            &format!("encode_submit_ms_d{d}"),
            "ms",
            &pass.submit_ms,
        ));
        stages.push(StageStat::new(
            &format!("frame_bytes_d{d}"),
            "bytes",
            &frame_bytes,
        ));

        println!(
            "depth {d}: {throughput:.2} fps sustained, max_inflight {}, latency p50 {:.3} /              p95 {:.3} ms, submit p50 {:.3} ms",
            pass.max_inflight,
            pass.latency_ms.percentile(50.0).unwrap_or(0.0),
            pass.latency_ms.percentile(95.0).unwrap_or(0.0),
            pass.submit_ms.percentile(50.0).unwrap_or(0.0),
        );
    }

    let env = collect_env();
    let on_ac = env.get("on_ac").and_then(|v| v.as_bool()).unwrap_or(false);
    notes.push(format!(
        "power: {}",
        if on_ac { "AC" } else { "battery or unknown" }
    ));
    notes.push(format!(
        "build profile: {}",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }
    ));

    let report = Report {
        title: format!("media-loop encode-pipeline {codec:?} {w}x{h} (depths 1/2/4/8)"),
        env,
        network_label: "none".to_string(),
        stages,
        notes,
    };
    if let Some(parent) = args.out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_json(&args.out, &report)?;

    for stage in &report.stages {
        println!(
            "{:<24} n={} p50={:.3}{} p95={:.3}{} mean={:.3}{}",
            stage.name,
            stage.count,
            stage.p50.unwrap_or(0.0),
            stage.unit,
            stage.p95.unwrap_or(0.0),
            stage.unit,
            stage.mean.unwrap_or(0.0),
            stage.unit
        );
    }
    println!("report: {}", args.out.display());
    Ok(())
}
