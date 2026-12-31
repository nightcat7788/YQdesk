//! Media Foundation hardware video encoder (H.264 / HEVC / AV1) fed with
//! NV12 textures straight from GPU memory, implemented behind the
//! [`Encoder`] trait. The encoder MFT is driven through its
//! `IMFMediaEventGenerator` (`METransformNeedInput` / `METransformHaveOutput`,
//! delivered by one outstanding `BeginGetEvent`), input textures are wrapped
//! with `MFCreateDXGISurfaceBuffer` on the render GPU's D3D11 device, so no
//! CPU round trip touches the pixels until the coded bytes are copied out of
//! the output sample.
//!
//! Ported from the phase 0 `media-loop` spike (`encoder.rs`), with errors
//! mapped onto [`PlatformError`]. The spike's measurement harness
//! (`EncoderConfig`, `encode_pipelined`, dump files, report stages) is not
//! part of the product; what remains is the MFT setup, the single-frame
//! encode path behind [`Encoder::encode`], and the pipelined
//! [`MfEncoder::submit`]/[`MfEncoder::wait_output`]/[`MfEncoder::drain`]
//! primitives the order/count test drives.
//!
//! The bitrate is read once by the MFT at construction
//! (`CODECAPI_AVEncCommonMeanBitRate` in [`MfEncoder::new`]). At runtime the
//! [`Encoder`] trait can *ask* for a new target
//! ([`Encoder::set_bitrate_kbps`], which this MFT accepts and silently
//! ignores - measured) or rebuild the encoder in place at the new target
//! ([`Encoder::rebuild_at`]); the rate-control mode is a construction-time
//! choice ([`MfEncoder::with_rate_control`]).
//!
//! Poisoning: the MFT pairs one output to one input, in order. If the
//! single-frame path ever times out waiting for an output (the `OUTPUT_WAIT`
//! bound in [`Encoder::encode`]), the stale output would answer every later
//! call one frame late — bytes, keyframe flags and latency stats all shift by
//! one frame while every call "succeeds", so a downstream consecutive-failure
//! stop would never fire. [`MfEncoder`] therefore poisons itself on that
//! timeout: every entry point (`encode`/`encode_nv12`/`submit`/
//! `wait_output`/`drain`) then fails with an "encoder poisoned: …"
//! [`PlatformError::Other`] naming the cause, and the stream must be
//! restarted.

use std::cell::Cell;
use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, Weak, mpsc};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_NOTIMPL, LUID, RPC_E_CHANGED_MODE, VARIANT_BOOL};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_FLAG, ID3D11Texture2D,
};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVEncVideoGradualIntraRefresh,
    CODECAPI_AVLowLatencyMode, ICodecAPI, IMFActivate, IMFAsyncCallback, IMFAsyncCallback_Impl,
    IMFAsyncResult, IMFDXGIDeviceManager, IMFMediaEventGenerator, IMFSample, IMFTransform,
    METransformDrainComplete, METransformHaveOutput, METransformNeedInput,
    MF_E_NO_EVENTS_AVAILABLE, MF_E_NO_MORE_TYPES, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_EVENT_FLAG_NO_WAIT, MF_MT_ALL_SAMPLES_INDEPENDENT,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_SUBTYPE, MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
    MFCreateDXGIDeviceManager, MFCreateDXGISurfaceBuffer, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFMediaType_Video, MFSTARTUP_LITE, MFSampleExtension_CleanPoint, MFStartup,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
    eAVEncCommonRateControlMode_CBR, eAVEncCommonRateControlMode_UnconstrainedVBR,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4};
use windows::core::Interface;
use windows_core::{AgileReference, IUnknownImpl, Ref, implement};

use crate::color::{EncoderConverter, Nv12Target};
use crate::gpu::{Gpu, create_nv12_texture};
use crate::gpu_wait::GpuSync;
use crate::mf_common::{
    coded_subtype, enumerate_hardware_mfts_on_adapter, friendly_name, map_mf_err, pack_two32,
    sample_is_keyframe,
};
use crate::texture::WinTexture;
use yq_core::clock::monotonic_ns;
use yq_core::platform::{
    CapturedFrame, EncodedBytes, Encoder, EncoderCapabilities, PlatformError, RateControl,
    ScaleTier,
};
use yq_core::protocol::Codec;

/// Adapter enumeration works through `MFTEnum2` with the
/// `MFT_ENUM_ADAPTER_LUID` attribute: the OS only returns MFTs registered for
/// that adapter, which is exactly the same-GPU guarantee
/// [`list_hardware_encoders`] needs. (`MFTEnumEx`'s
/// `MFT_ENUM_FLAG_ENUM_ADAPTERS` was tried first; on this OS build it
/// attaches no adapter attribute to the activations, so it cannot be used to
/// verify the adapter.)
static MF_STARTUP: Once = Once::new();

thread_local! {
    /// Set once this thread has an apartment (joined the MTA, or was found
    /// already in one): [`ensure_mta`] then returns without touching COM.
    static MTA_JOINED: Cell<bool> = const { Cell::new(false) };
}

/// Joins the calling thread to the multithreaded apartment (MTA), so it may
/// use the COM interface pointers stored in [`MfEncoder`] and
/// [`crate::decoder::MfDecoder`] directly. Idempotent and cheap: a
/// thread-local flag keeps every call after the first from touching COM at
/// all. Best effort: S_OK and S_FALSE mean the thread just joined, and
/// `RPC_E_CHANGED_MODE` means the thread already has *an* apartment -
/// possibly an STA, not necessarily the MTA - and that is still treated as
/// success: the code relies on the hardware MFTs and D3D11/MF interfaces it
/// drives being free-threaded (agile, with the free-threaded marshaler
/// registered), so direct calls are correct from any apartment. Anything
/// else is logged and reported as `false`.
/// Never balances with `CoUninitialize`: the thread stays in the MTA for
/// its whole lifetime, which is what the SAFETY contracts on
/// [`MfEncoder`]/[`crate::decoder::MfDecoder`] rely on.
pub(crate) fn ensure_mta() -> bool {
    if MTA_JOINED.with(Cell::get) {
        return true;
    }
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let joined = hr.is_ok() || hr == RPC_E_CHANGED_MODE;
    if joined {
        MTA_JOINED.with(|flag| flag.set(true));
    } else {
        tracing::warn!("CoInitializeEx(COINIT_MULTITHREADED) failed: {hr}");
    }
    joined
}

/// Media Foundation for the process (exactly once), with the calling thread
/// joined to the MTA first. Construction-time helper, shared with
/// [`crate::decoder`]; the per-call entry points additionally run
/// [`ensure_mta`] so they are safe on any thread.
pub(crate) fn init_mf() {
    ensure_mta();
    MF_STARTUP.call_once(|| unsafe {
        if let Err(err) = MFStartup(MF_VERSION, MFSTARTUP_LITE) {
            tracing::warn!("MFStartup failed: {err}");
        }
    });
}

/// `windows` 0.101 exposes `ICodecAPI::SetValue` with a `VARIANT`, so the
/// classic `PROPVARIANT` helpers do not apply; these helpers build the
/// scalar `VARIANT`s the codec API expects. The knobs are best effort: an
/// unsupported knob logs a warning instead of failing the stream.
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
            tracing::warn!("codec API {what} not accepted: {err}");
        }
    }
}

/// [`codec_set_ui4`]'s fallible sibling for the one knob whose failure the
/// caller must see: `Encoder::set_bitrate_kbps`'s contract promises `Err`
/// for "a hard failure of the request itself". Every other knob call keeps
/// its best-effort logging.
fn codec_set_ui4_checked(
    api: &ICodecAPI,
    guid: &windows::core::GUID,
    value: u32,
    what: &str,
) -> Result<(), PlatformError> {
    let mut var = VARIANT::default();
    var.Anonymous.Anonymous = core::mem::ManuallyDrop::new(VARIANT_0_0 {
        vt: VT_UI4,
        wReserved1: 0,
        wReserved2: 0,
        wReserved3: 0,
        Anonymous: VARIANT_0_0_0 { ulVal: value },
    });
    unsafe {
        api.SetValue(guid, &var)
            .map_err(|err| map_mf_err(what, err))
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
            tracing::warn!("codec API {what} not accepted: {err}");
        }
    }
}

/// A hardware encoder MFT found on the render GPU's adapter.
pub struct EncoderInfo {
    pub name: String,
    pub codec: Codec,
    pub adapter_luid: LUID,
}

/// Lists hardware encoder MFTs that live on the same adapter as `gpu`.
/// Encoders on other adapters are excluded: feeding them the render GPU's
/// textures would break zero-copy later.
pub fn list_hardware_encoders(gpu: &Gpu) -> Result<Vec<EncoderInfo>, PlatformError> {
    init_mf();
    let mut out = Vec::new();
    for codec in [Codec::H264, Codec::Hevc, Codec::Av1] {
        for (info, _activate) in encoders_on_adapter(gpu, codec)? {
            out.push(info);
        }
    }
    Ok(out)
}

/// Returns video codecs supported by hardware encoders on `gpu`, ordered by
/// efficiency (`HEVC > AV1 > H.264`), always keeping `Codec::H264` as the
/// guaranteed software-capable fallback.
pub fn list_preferred_encoder_codecs(gpu: &Gpu) -> Vec<Codec> {
    let mut out = Vec::with_capacity(3);
    if let Ok(infos) = list_hardware_encoders(gpu) {
        for codec in [Codec::Hevc, Codec::Av1, Codec::H264] {
            if infos.iter().any(|info| info.codec == codec) && !out.contains(&codec) {
                out.push(codec);
            }
        }
    }
    if !out.contains(&Codec::H264) {
        out.push(Codec::H264);
    }
    out
}

/// One encoded output as the MFT delivered it. `frame_no` is the input frame
/// number the output answers (the MFT echoes the input sample's timestamp
/// back; when it provides no usable timestamp, the sequential output count
/// is used, which trivially keeps order). [`Encoder::encode`] wraps it into
/// [`EncodedBytes`]; the pipelined [`MfEncoder::submit`],
/// [`MfEncoder::wait_output`] and [`MfEncoder::drain`] primitives hand these
/// out so a caller can prove outputs kept submission order.
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub frame_no: u64,
}

impl EncodedFrame {
    /// Some constant-rate MFTs append many kilobytes of Annex B
    /// trailing_zero_8bits after a tiny desktop update. Keep the raw MFT
    /// sample for diagnostics, but don't spend transport or FEC on that tail.
    pub fn into_stream_bytes(mut self, codec: Codec) -> Vec<u8> {
        let data = &mut self.data;
        if !matches!(codec, Codec::H264 | Codec::Hevc)
            || !data.starts_with(&[0, 0, 0, 1])
            || !data.ends_with(&[0; 64])
        {
            return self.data;
        }

        // Media Foundation byte streams only. Require a recognized opening
        // unit and an actual picture slice at the end. Keep every delimiter,
        // emulation-prevention byte and non-zero byte, plus two zero bytes.
        let end = data.iter().rposition(|&b| b != 0).unwrap() + 1;
        let start = data[..end]
            .windows(3)
            .rposition(|w| w == [0, 0, 1])
            .unwrap()
            + 3;
        let last = &data[start..end];
        let picture = match codec {
            Codec::H264 => {
                matches!(data[4], 9 | 0x67 | 0x68)
                    && last.len() >= 2
                    && last[0] & 0x80 == 0
                    && matches!(last[0] & 31, 1 | 5)
            }
            Codec::Hevc => {
                // Delta access units may be a single first slice without
                // another parameter set. Require layer 0 and a first-slice bit.
                (matches!(data[4], 0x40 | 0x42 | 0x44 | 0x46)
                    // Layer-zero prefix SEI before the first picture slice.
                    || (data[4..6] == [0x4e, 1] && start > 6)
                    || (start == 4
                        && data[4] & 1 == 0
                        && data[5] & 0xf8 == 0
                        && data[6] & 0x80 != 0))
                    && last.len() >= 3
                    && last[0] < 0x40
                    && last[1] & 7 != 0
            }
            _ => false,
        };
        if picture {
            data.truncate(end + 2);
        }
        self.data
    }
}

/// Compatibility path for drivers without async event subscriptions.
const PIPELINE_POLL: Duration = Duration::from_micros(200);

enum EventDelivery {
    /// The callback owns the next BeginGetEvent, even if the consumer
    /// receives this input grant before that call returns.
    InputWithLookahead,
    Completed(windows_core::Result<u32>),
    /// A driver rejected the callback-thread subscription. Retry from
    /// the usual encoder thread without consuming another input grant.
    RetryOnEncoder,
}

/// A driver may keep a pending callback until shutdown. It holds no encoder
/// pointer and no strong reference back to the MFT. Only the event type or
/// error crosses threads. Codec input/output stays on the calling thread.
#[implement(IMFAsyncCallback)]
struct EncoderWake {
    source: Weak<AgileReference<IMFMediaEventGenerator>>,
    completed: mpsc::SyncSender<EventDelivery>,
    lookahead: AtomicBool,
}

impl EncoderWake {
    fn deliver(&self, kind: u32, rearm: impl FnOnce() -> windows_core::Result<()>) {
        // A prefetched event never chains, even for consecutive input
        // requests. Never block the driver on an encoder that was dropped.
        if self.lookahead.swap(false, Ordering::AcqRel) || kind != METransformNeedInput.0 as u32 {
            let _ = self.completed.try_send(EventDelivery::Completed(Ok(kind)));
            return;
        }

        // HaveOutput can already be queued behind NeedInput. Let MF dispatch
        // it without waiting for a round trip through a busy encoder thread.
        // Publish input first so a reentrant callback preserves event order.
        if self
            .completed
            .try_send(EventDelivery::InputWithLookahead)
            .is_ok()
        {
            self.lookahead.store(true, Ordering::Release);
            if rearm().is_err() {
                self.lookahead.store(false, Ordering::Release);
                let _ = self.completed.try_send(EventDelivery::RetryOnEncoder);
            }
        }
    }
}

impl IMFAsyncCallback_Impl for EncoderWake_Impl {
    fn GetParameters(&self, _: *mut u32, _: *mut u32) -> windows_core::Result<()> {
        // One outstanding subscription. Let MF dispatch it on its default
        // queue without competing for the shared multithreaded pool.
        Err(E_NOTIMPL.into())
    }

    fn Invoke(&self, result: Ref<IMFAsyncResult>) -> windows_core::Result<()> {
        if let Some(source) = self.source.upgrade() {
            let generator = source.resolve();
            drop(source);
            let event = generator.and_then(|generator| {
                let kind = unsafe { generator.EndGetEvent(result.ok()?)?.GetType()? };
                self.deliver(kind, || unsafe {
                    generator.BeginGetEvent(&self.to_interface::<IMFAsyncCallback>(), None)
                });
                Ok(())
            });
            if let Err(error) = event {
                self.lookahead.store(false, Ordering::Release);
                let _ = self
                    .completed
                    .try_send(EventDelivery::Completed(Err(error)));
            }
        }
        Ok(())
    }
}

struct EventSubscription {
    _source: Arc<AgileReference<IMFMediaEventGenerator>>,
    callback: IMFAsyncCallback,
    completed: mpsc::Receiver<EventDelivery>,
}

impl EventSubscription {
    fn start(events: &IMFMediaEventGenerator) -> windows_core::Result<Self> {
        let source = Arc::new(AgileReference::new(events)?);
        // One input grant and at most one event prefetched behind it.
        let (tx, completed) = mpsc::sync_channel(2);
        let callback: IMFAsyncCallback = EncoderWake {
            source: Arc::downgrade(&source),
            completed: tx,
            lookahead: AtomicBool::new(false),
        }
        .into();
        unsafe { events.BeginGetEvent(&callback, None)? };
        Ok(Self {
            _source: source,
            callback,
            completed,
        })
    }

    fn next(
        &self,
        events: &IMFMediaEventGenerator,
        timeout: Duration,
    ) -> Result<Option<u32>, PlatformError> {
        let event = if timeout.is_zero() {
            self.completed.try_recv().ok()
        } else {
            self.completed.recv_timeout(timeout).ok()
        };
        let Some(event) = event else {
            // Still armed. Retrying a timed-out wait must not subscribe twice.
            return Ok(None);
        };
        match event {
            EventDelivery::InputWithLookahead => Ok(Some(METransformNeedInput.0 as u32)),
            completion => {
                unsafe { events.BeginGetEvent(&self.callback, None) }
                    .map_err(|e| map_mf_err("BeginGetEvent", e))?;
                if let EventDelivery::Completed(event) = completion {
                    event.map(Some).map_err(|e| map_mf_err("EndGetEvent", e))
                } else {
                    Ok(None)
                }
            }
        }
    }
}

/// How long [`Encoder::encode`] waits for an output the single-frame path
/// did not deliver yet (the hardware emits its first output ~1-2 ms after
/// the input, never anywhere near this bound unless it truly stalled).
const OUTPUT_WAIT: Duration = Duration::from_secs(2);

/// Rotating encode-input textures, so the BGRA -> NV12 conversion of frame
/// n+1 does not overwrite the texture the MFT may still be reading for
/// frame n (the spike's measurement driver used the same rotation).
const NV12_POOL_SIZE: usize = 3;

pub struct MfEncoder {
    transform: IMFTransform,
    subscription: Option<EventSubscription>,
    events: IMFMediaEventGenerator,
    codec: Codec,
    /// Negotiated source size; [`Encoder::rebuild_scaled`] always computes
    /// scaled sizes from these values so successive rebuilds cannot drift.
    source_width: u16,
    source_height: u16,
    width: u16,
    height: u16,
    bitrate_kbps: u32,
    /// Capability declaration read once at construction.
    caps: EncoderCapabilities,
    /// Last period accepted by [`Encoder::set_intra_refresh`].
    intra_refresh_period: Option<u32>,
    /// GOP size the encoder was constructed with; kept so [`Encoder::rebuild_at`]
    /// can reconstruct an identical encoder at a new bitrate.
    gop: u32,
    /// Rate-control mode the encoder was constructed with; kept for
    /// [`Encoder::rebuild_at`].
    rate_control: RateControl,
    /// Target frame rate (fps) configured at construction; kept for
    /// [`Encoder::rebuild_at`] and stream renegotiation.
    frame_rate: u32,
    /// The render GPU this encoder runs on; kept for [`Encoder::rebuild_at`]
    /// (a rebuild constructs a fresh MFT on the same device).
    gpu: Gpu,
    converter: EncoderConverter,
    sync: GpuSync,
    nv12_pool: [Nv12Target; NV12_POOL_SIZE],
    nv12_slot: usize,
    // Held (not read) to keep the D3D device manager alive for the encoder's lifetime.
    #[allow(dead_code)]
    device_manager: IMFDXGIDeviceManager,
    codec_api: Option<ICodecAPI>,
    frame_ticks: i64,
    sample_time: i64,
    /// Count of outputs produced so far; the fallback identity for
    /// [`EncodedFrame::frame_no`] when the MFT echoes no timestamp.
    output_seq: u64,
    /// Frames already pulled out of the MFT but not yet returned to the
    /// caller; served before new output so none is ever lost.
    pending: VecDeque<EncodedFrame>,
    // A completion can arrive between a wake and the next nonblocking poll.
    // Count both grants, including back-to-back events of the same type.
    input_requests: usize,
    ready_outputs: usize,
    drain_complete: bool,
    drain_started: bool,
    mft_provides_output_samples: bool,
    output_cb_size: u32,
    /// Set once the input/output pairing broke (see the module header's
    /// poisoning paragraph): the reason is named in every later error. Never
    /// cleared — the misalignment is not recoverable mid-stream.
    poisoned: Option<String>,
    /// Set by [`Encoder::rebuild_at`]: the first submission of the fresh
    /// stream forces a keyframe so the receiver can resynchronize.
    force_next_keyframe: bool,
}

/// The typed error every entry point returns once the encoder is poisoned.
/// A free function of the reason, so tests can assert its shape without
/// hardware.
fn poisoned_error(reason: Option<&str>) -> PlatformError {
    PlatformError::Other(format!(
        "encoder poisoned: {} — the input/output pairing is broken, every later \
         call fails and the stream must be restarted",
        reason.unwrap_or("unknown reason")
    ))
}

impl MfEncoder {
    /// Activates the first hardware encoder of `codec` on the render GPU's
    /// adapter and configures it: D3D11-aware, async-unlocked, CBR at
    /// `bitrate_kbps`, no B-frames, low-latency, GOP as requested. The
    /// bitrate is read by the MFT at construction only; mid-stream, callers
    /// can ask through [`Encoder::set_bitrate_kbps`] (this MFT ignores the
    /// request - measured) or rebuild through [`Encoder::rebuild_at`]. The
    /// nominal cadence is 60 fps (the MFT only needs monotonic timestamps).
    pub fn new(
        gpu: &Gpu,
        codec: Codec,
        width: u16,
        height: u16,
        bitrate_kbps: u32,
        gop: u32,
    ) -> Result<Self, PlatformError> {
        Self::with_rate_control(
            gpu,
            codec,
            width,
            height,
            bitrate_kbps,
            gop,
            RateControl::Cbr,
        )
    }

    /// Like [`MfEncoder::new`], but picks the rate-control mode; see
    /// [`RateControl`] for what each mode does on this hardware (padding
    /// budget vs no padding, and neither holds rich content to the
    /// bitrate). Everything else - the knobs, their order, low latency,
    /// the 60 fps cadence - is identical, and [`MfEncoder::new`] is exactly
    /// this function with `RateControl::Cbr`.
    pub fn with_rate_control(
        gpu: &Gpu,
        codec: Codec,
        width: u16,
        height: u16,
        bitrate_kbps: u32,
        gop: u32,
        rate_control: RateControl,
    ) -> Result<Self, PlatformError> {
        Self::with_options(
            gpu,
            codec,
            width,
            height,
            bitrate_kbps,
            gop,
            rate_control,
            60,
        )
    }

    /// Full constructor for [`MfEncoder`] allowing explicit `rate_control` and
    /// target `frame_rate` (fps, e.g. `60`, `120`, `144`; `0` falls back to
    /// `60`).
    #[allow(clippy::too_many_arguments)]
    pub fn with_options(
        gpu: &Gpu,
        codec: Codec,
        width: u16,
        height: u16,
        bitrate_kbps: u32,
        gop: u32,
        rate_control: RateControl,
        frame_rate: u32,
    ) -> Result<Self, PlatformError> {
        init_mf();
        let target_subtype = coded_subtype(codec)?;
        let fps = if frame_rate == 0 { 60 } else { frame_rate };
        let matches = encoders_on_adapter(gpu, codec)?;
        if matches.is_empty() {
            return Err(PlatformError::Unsupported(format!(
                "no hardware {codec:?} encoder on the render GPU's adapter"
            )));
        }
        let mut last_err: Option<PlatformError> = None;
        for (info, activate) in matches {
            match Self::init_from_activate(
                gpu,
                codec,
                target_subtype,
                &activate,
                width,
                height,
                bitrate_kbps,
                gop,
                rate_control,
                fps,
            ) {
                Ok(enc) => return Ok(enc),
                Err(err) => {
                    tracing::warn!(
                        encoder = %info.name,
                        ?codec,
                        error = %err,
                        "硬件编码器 MFT 初始化失败，尝试下一候选"
                    );
                    last_err = Some(err);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| {
            PlatformError::Unsupported(format!(
                "all hardware {codec:?} encoder candidates failed on the render GPU"
            ))
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn init_from_activate(
        gpu: &Gpu,
        codec: Codec,
        target_subtype: windows::core::GUID,
        activate: &IMFActivate,
        width: u16,
        height: u16,
        bitrate_kbps: u32,
        gop: u32,
        rate_control: RateControl,
        fps: u32,
    ) -> Result<Self, PlatformError> {
        let (w, h) = (u32::from(width), u32::from(height));
        unsafe {
            let transform: IMFTransform = activate
                .ActivateObject()
                .map_err(|e| map_mf_err("ActivateObject", e))?;
            // `MF_SA_D3D11_AWARE` is a read-only capability flag on AMD AMF
            // MFTs; writing it must stay best-effort rather than aborting init.
            let attrs = transform
                .GetAttributes()
                .map_err(|e| map_mf_err("GetAttributes", e))?;
            if let Err(err) = attrs.SetUINT32(&MF_SA_D3D11_AWARE, 1) {
                tracing::debug!("encoder MFT MF_SA_D3D11_AWARE is read-only ({err}); continuing");
            }
            let async_mft = attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(1) != 0;
            if async_mft {
                attrs
                    .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                    .map_err(|e| map_mf_err("set MF_TRANSFORM_ASYNC_UNLOCK", e))?;
            }
            let events: IMFMediaEventGenerator = transform
                .cast()
                .map_err(|e| map_mf_err("cast to IMFMediaEventGenerator", e))?;

            // Device manager bound to the render GPU's D3D11 device; the MFT
            // allocates its internal surfaces there (zero-copy input).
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

            // Hint zero-B-frame low-latency mode before `SetOutputType` too:
            // some NVIDIA/AMD MFTs lock internal frame-buffering depth during
            // media-type negotiation rather than after `SetInputType`.
            if let Ok(early_api) = transform.cast::<ICodecAPI>() {
                codec_set_ui4(
                    &early_api,
                    &CODECAPI_AVEncMPVDefaultBPictureCount,
                    0,
                    "early no B-frames",
                );
                codec_set_bool(
                    &early_api,
                    &CODECAPI_AVLowLatencyMode,
                    true,
                    "early low latency",
                );
            }

            // Output first, then input: Intel & AMD hardware encoder MFTs
            // require an output type before accepting SetInputType. Fall back
            // to a fresh IMFMediaType when GetOutputAvailableType yields none.
            let mut output_type = None;
            for index in 0..64u32 {
                match transform.GetOutputAvailableType(0, index) {
                    Ok(t) => {
                        if let Ok(subtype) = t.GetGUID(&MF_MT_SUBTYPE)
                            && subtype == target_subtype
                        {
                            output_type = Some(t);
                            break;
                        }
                    }
                    Err(err) if err.code() == MF_E_NO_MORE_TYPES => break,
                    Err(_) => break,
                }
            }
            let output_type = match output_type {
                Some(t) => t,
                None => {
                    let t = MFCreateMediaType().map_err(|e| map_mf_err("MFCreateMediaType", e))?;
                    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                        .map_err(|e| map_mf_err("set output MF_MT_MAJOR_TYPE", e))?;
                    t.SetGUID(&MF_MT_SUBTYPE, &target_subtype)
                        .map_err(|e| map_mf_err("set output MF_MT_SUBTYPE", e))?;
                    t
                }
            };
            let _ =
                output_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32);
            output_type
                .SetUINT32(&MF_MT_AVG_BITRATE, bitrate_kbps.saturating_mul(1000))
                .map_err(|e| map_mf_err("set MF_MT_AVG_BITRATE", e))?;
            output_type
                .SetUINT64(&MF_MT_FRAME_SIZE, pack_two32(w, h))
                .map_err(|e| map_mf_err("set output MF_MT_FRAME_SIZE", e))?;
            output_type
                .SetUINT64(&MF_MT_FRAME_RATE, pack_two32(fps, 1))
                .map_err(|e| map_mf_err("set output MF_MT_FRAME_RATE", e))?;
            transform
                .SetOutputType(0, &output_type, 0)
                .map_err(|e| map_mf_err("SetOutputType", e))?;

            // Input: NV12, progressive, frame size and cadence as requested.
            let input_type = MFCreateMediaType().map_err(|e| map_mf_err("MFCreateMediaType", e))?;
            input_type
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| map_mf_err("set MF_MT_MAJOR_TYPE", e))?;
            input_type
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
                .map_err(|e| map_mf_err("set input MF_MT_SUBTYPE", e))?;
            input_type
                .SetUINT64(&MF_MT_FRAME_SIZE, pack_two32(w, h))
                .map_err(|e| map_mf_err("set input MF_MT_FRAME_SIZE", e))?;
            input_type
                .SetUINT64(&MF_MT_FRAME_RATE, pack_two32(fps, 1))
                .map_err(|e| map_mf_err("set input MF_MT_FRAME_RATE", e))?;
            input_type
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|e| map_mf_err("set MF_MT_INTERLACE_MODE", e))?;
            input_type
                .SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)
                .map_err(|e| map_mf_err("set MF_MT_ALL_SAMPLES_INDEPENDENT", e))?;
            transform
                .SetInputType(0, &input_type, 0)
                .map_err(|e| map_mf_err("SetInputType", e))?;

            // Rate control and latency knobs. The MFT reads the bitrate and
            // the rate-control mode once, here, before streaming starts;
            // runtime SetValue calls on the same knobs are accepted but
            // ignored (measured), which is why [`Encoder::rebuild_at`]
            // constructs a fresh MFT instead.
            let codec_api = transform.cast::<ICodecAPI>().ok();
            if let Some(api) = &codec_api {
                let (rc_mode, rc_mode_what) = match rate_control {
                    RateControl::Cbr => (eAVEncCommonRateControlMode_CBR, "CBR rate control"),
                    RateControl::UnconstrainedVbr => (
                        eAVEncCommonRateControlMode_UnconstrainedVBR,
                        "UnconstrainedVBR rate control",
                    ),
                };
                codec_set_ui4(
                    api,
                    &CODECAPI_AVEncCommonRateControlMode,
                    rc_mode.0 as u32,
                    rc_mode_what,
                );
                codec_set_ui4(
                    api,
                    &CODECAPI_AVEncCommonMeanBitRate,
                    bitrate_kbps.saturating_mul(1000),
                    "mean bitrate",
                );
                codec_set_ui4(api, &CODECAPI_AVEncMPVGOPSize, gop, "GOP size");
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

            // The BGRA -> NV12 converter plus the rotating encode-input
            // textures. The video processor's output view requires the
            // render-target bind flag on its NV12 destination.
            let converter = EncoderConverter::new(gpu)?;
            let (render, misc) = (D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_FLAG(0));
            let target =
                || converter.nv12_target(create_nv12_texture(&gpu.device, w, h, render, misc)?);
            let nv12_pool = [target()?, target()?, target()?];

            // Probe gradual intra-refresh once at construction; only a claim
            // (`IsSupported == S_OK`) — real MFT behaviour stays on the debt list.
            let intra_refresh = codec_api.as_ref().is_some_and(|api| {
                api.IsSupported(&CODECAPI_AVEncVideoGradualIntraRefresh)
                    .is_ok()
            });
            let caps = EncoderCapabilities {
                // Measured: SetValue is accepted and ignored on this MFT.
                bitrate_honoured: false,
                scaled_rebuild: true,
                intra_refresh,
            };

            // Use synchronous polling only if no async subscription was
            // ever accepted. Never mix the two on a live event generator.
            let subscription = EventSubscription::start(&events)
                .inspect_err(|err| {
                    tracing::debug!(%err, "MFT event subscription unavailable; polling");
                })
                .ok();
            Ok(Self {
                transform,
                subscription,
                events,
                codec,
                source_width: width,
                source_height: height,
                width,
                height,
                bitrate_kbps,
                caps,
                intra_refresh_period: None,
                gop,
                rate_control,
                frame_rate: fps,
                gpu: gpu.clone(),
                converter,
                sync: GpuSync::new(&gpu.device)?,
                nv12_pool,
                nv12_slot: 0,
                device_manager,
                codec_api,
                frame_ticks: 10_000_000i64 / i64::from(fps),
                sample_time: 0,
                output_seq: 0,
                pending: VecDeque::new(),
                input_requests: 0,
                ready_outputs: 0,
                drain_complete: false,
                drain_started: false,
                mft_provides_output_samples,
                output_cb_size: stream_info.cbSize,
                poisoned: None,
                force_next_keyframe: false,
            })
        }
    }

    /// Marks the encoder poisoned (`reason` names the first cause) and
    /// returns the error every later call gets.
    fn poison(&mut self, reason: String) -> PlatformError {
        if self.poisoned.is_none() {
            tracing::warn!(reason = %reason, "encoder poisoned; every later call will fail");
            self.poisoned = Some(reason);
        }
        poisoned_error(self.poisoned.as_deref())
    }

    /// Poisoned on every later call through this `#[cfg(test)]` helper, so
    /// the entry points' guard can be asserted without manufacturing a
    /// genuine output timeout.
    #[cfg(test)]
    fn poison_for_test(&mut self) {
        if self.poisoned.is_none() {
            self.poisoned = Some("test injection".into());
        }
    }

    /// The codec this encoder produces.
    pub fn codec(&self) -> Codec {
        self.codec
    }

    fn input_sample(&self, nv12: &ID3D11Texture2D) -> Result<IMFSample, PlatformError> {
        unsafe {
            // Wrap the GPU texture; no pixel ever crosses to the CPU here.
            let buffer =
                MFCreateDXGISurfaceBuffer(&<ID3D11Texture2D as Interface>::IID, nv12, 0, false)
                    .map_err(|e| map_mf_err("MFCreateDXGISurfaceBuffer", e))?;
            let sample = MFCreateSample().map_err(|e| map_mf_err("MFCreateSample", e))?;
            sample
                .AddBuffer(&buffer)
                .map_err(|e| map_mf_err("IMFSample::AddBuffer", e))?;
            sample
                .SetSampleTime(self.sample_time)
                .map_err(|e| map_mf_err("SetSampleTime", e))?;
            sample
                .SetSampleDuration(self.frame_ticks)
                .map_err(|e| map_mf_err("SetSampleDuration", e))?;
            Ok(sample)
        }
    }

    /// Submits one NV12 texture as input and returns an encoded frame when
    /// one is already ready (possibly from an earlier submission). This is
    /// the spike's single-frame encode path; [`Encoder::encode`] layers the
    /// BGRA -> NV12 conversion and the one-output-per-input contract on top.
    /// A poisoned encoder (see the module header) fails here like everywhere
    /// else instead of handing out a stale frame.
    pub fn encode_nv12(
        &mut self,
        nv12: &ID3D11Texture2D,
        force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>, PlatformError> {
        if self.poisoned.is_some() {
            return Err(poisoned_error(self.poisoned.as_deref()));
        }
        // This is a public entry point too: it must work on a pipeline thread
        // that never ran init_mf, so join the MTA before touching COM.
        ensure_mta();
        let sample = self.input_sample(nv12)?;
        self.encode_sample(sample, force_keyframe)
    }

    fn encode_sample(
        &mut self,
        sample: IMFSample,
        force_keyframe: bool,
    ) -> Result<Option<EncodedFrame>, PlatformError> {
        let force = force_keyframe || self.force_next_keyframe;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            self.pump_events()?;
            if self.input_requests != 0 {
                break;
            }
            // The MFT will not post METransformNeedInput while output is
            // pending, so take output while waiting or we deadlock.
            if self.ready_outputs != 0 {
                self.ready_outputs -= 1;
                if let Some(frame) = self.take_output()? {
                    self.pending.push_back(frame);
                }
                continue;
            }
            if Instant::now() >= deadline {
                return Err(PlatformError::Other(
                    "timed out waiting for METransformNeedInput".into(),
                ));
            }
            self.wait_for_event(deadline)?;
        }
        self.input_requests -= 1;
        self.force_next_keyframe = false;
        if force && let Some(api) = &self.codec_api {
            codec_set_ui4(api, &CODECAPI_AVEncVideoForceKeyFrame, 1, "force keyframe");
        } else if force {
            // 没有 codec API 就拧不上关键帧旋钮：重建换来的“下一帧是关键帧”
            // 的保证丢了，这里必须留一条日志（真实 MFT 上到不了这里）。
            tracing::warn!("codec_api is None: the requested keyframe cannot be forced");
        }

        unsafe {
            self.sample_time += self.frame_ticks;

            self.transform
                .ProcessInput(0, &sample, 0)
                .map_err(|e| map_mf_err("ProcessInput", e))?;
        }

        // Grab output that has become ready in the meantime.
        self.pump_events()?;
        if self.ready_outputs != 0 {
            self.ready_outputs -= 1;
            if let Some(frame) = self.take_output()? {
                self.pending.push_back(frame);
            }
        }
        Ok(self.pending.pop_front())
    }

    /// Pipelined submission: waits (pumping events and taking every output
    /// that becomes ready while waiting, so the MFT is never blocked on us)
    /// until the MFT posts `METransformNeedInput`, then runs one
    /// `ProcessInput`. Returns every output completed during the call —
    /// frames already pulled into the pending queue first, then anything
    /// that became ready alongside or right after this submission. The
    /// caller stays responsible for pulling the remaining outstanding
    /// outputs with [`MfEncoder::wait_output`]. Unlike [`MfEncoder::encode_nv12`],
    /// this never stops to deliver one output per submission, which is what
    /// lets several frames be in flight at once. A poisoned encoder (see the
    /// module header) fails here instead of submitting into a broken pairing.
    pub fn submit(
        &mut self,
        nv12: &ID3D11Texture2D,
        force_keyframe: bool,
    ) -> Result<Vec<EncodedFrame>, PlatformError> {
        if self.poisoned.is_some() {
            return Err(poisoned_error(self.poisoned.as_deref()));
        }
        ensure_mta();
        let sample = self.input_sample(nv12)?;
        let force = force_keyframe || self.force_next_keyframe;
        let mut ready: Vec<EncodedFrame> = self.pending.drain(..).collect();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            self.pump_events()?;
            if self.input_requests != 0 {
                break;
            }
            // The MFT will not post METransformNeedInput while output is
            // pending, so take output while waiting or we deadlock.
            if self.ready_outputs != 0 {
                self.ready_outputs -= 1;
                if let Some(frame) = self.take_output()? {
                    ready.push(frame);
                }
                continue;
            }
            if Instant::now() >= deadline {
                return Err(PlatformError::Other(
                    "timed out waiting for METransformNeedInput".into(),
                ));
            }
            self.wait_for_event(deadline)?;
        }
        self.input_requests -= 1;
        self.force_next_keyframe = false;
        if force && let Some(api) = &self.codec_api {
            codec_set_ui4(api, &CODECAPI_AVEncVideoForceKeyFrame, 1, "force keyframe");
        } else if force {
            // 没有 codec API 就拧不上关键帧旋钮：重建换来的“下一帧是关键帧”
            // 的保证丢了，这里必须留一条日志（真实 MFT 上到不了这里）。
            tracing::warn!("codec_api is None: the requested keyframe cannot be forced");
        }

        unsafe {
            self.sample_time += self.frame_ticks;

            self.transform
                .ProcessInput(0, &sample, 0)
                .map_err(|e| map_mf_err("ProcessInput", e))?;
        }

        // Deliver whatever completed in the meantime immediately, so the
        // MFT's output queue never stalls on us.
        self.pump_events()?;
        if self.ready_outputs != 0 {
            self.ready_outputs -= 1;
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
    /// `METransformDrainComplete` with nothing left to pull. A poisoned
    /// encoder (see the module header) fails here like everywhere else.
    pub fn wait_output(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<EncodedFrame>, PlatformError> {
        if self.poisoned.is_some() {
            return Err(poisoned_error(self.poisoned.as_deref()));
        }
        ensure_mta();
        if let Some(frame) = self.pending.pop_front() {
            return Ok(Some(frame));
        }
        let deadline = Instant::now() + timeout;
        loop {
            self.pump_events()?;
            if self.ready_outputs != 0 {
                self.ready_outputs -= 1;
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
            self.wait_for_event(deadline)?;
        }
    }

    /// Waits up to `timeout` for pending output after a drain command.
    /// Returns `None` once the encoder reports `METransformDrainComplete`
    /// with no more output pending, or on timeout. A poisoned encoder (see
    /// the module header) fails here like everywhere else.
    pub fn drain(&mut self, timeout: Duration) -> Result<Option<EncodedFrame>, PlatformError> {
        if self.poisoned.is_some() {
            return Err(poisoned_error(self.poisoned.as_deref()));
        }
        ensure_mta();
        let deadline = Instant::now() + timeout;
        if !self.drain_started {
            self.drain_started = true;
            unsafe {
                self.transform
                    .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
                    .map_err(|e| map_mf_err("MFT_MESSAGE_COMMAND_DRAIN", e))?;
            }
        }
        loop {
            if let Some(frame) = self.pending.pop_front() {
                return Ok(Some(frame));
            }
            self.pump_events()?;
            if self.ready_outputs != 0 {
                self.ready_outputs -= 1;
                return self.take_output();
            }
            if self.drain_complete {
                return Ok(None);
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            self.wait_for_event(deadline)?;
        }
    }

    fn record_event(&mut self, kind: u32) {
        if kind == METransformNeedInput.0 as u32 {
            self.input_requests += 1;
        } else if kind == METransformHaveOutput.0 as u32 {
            self.ready_outputs += 1;
        } else if kind == METransformDrainComplete.0 as u32 {
            self.drain_complete = true;
        }
    }

    fn wait_for_event(&mut self, deadline: Instant) -> Result<(), PlatformError> {
        let left = deadline.saturating_duration_since(Instant::now());
        if let Some(subscription) = &self.subscription {
            if let Some(kind) = subscription.next(&self.events, left)? {
                self.record_event(kind);
            }
        } else {
            std::thread::sleep(PIPELINE_POLL.min(left));
        }
        Ok(())
    }

    /// Consumes all currently queued media events, counting the per-event
    /// requests the submit/drain loops act on. Every `GetEvent` error
    /// except `MF_E_NO_EVENTS_AVAILABLE` (the empty queue) propagates: a real
    /// event-generator error must surface to the caller instead of burning
    /// its timeout and surfacing as a bogus "timed out waiting for NeedInput".
    fn pump_events(&mut self) -> Result<(), PlatformError> {
        if let Some(subscription) = &self.subscription {
            // Each event grants exactly one operation. Leave any
            // further completion queued for the next turn.
            if let Some(kind) = subscription.next(&self.events, Duration::ZERO)? {
                self.record_event(kind);
            }
            return Ok(());
        }
        unsafe {
            loop {
                match self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    Ok(event) => self.record_event(event.GetType().unwrap_or(0)),
                    Err(err) if err.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                    Err(err) => return Err(map_mf_err("GetEvent", err)),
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
    fn take_output(&mut self) -> Result<Option<EncodedFrame>, PlatformError> {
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
                let _ = core::mem::ManuallyDrop::take(&mut buffers[0].pEvents);
                let sample = core::mem::ManuallyDrop::take(&mut buffers[0].pSample);
                match result {
                    Ok(()) => {
                        if buffers[0].dwStatus & MFT_OUTPUT_DATA_BUFFER_FORMAT_CHANGE.0 as u32 != 0
                        {
                            return Err(PlatformError::Other(
                                "encoder changed its output type mid-stream".into(),
                            ));
                        }
                        let sample: IMFSample = sample.ok_or_else(|| {
                            PlatformError::Other("ProcessOutput returned no output sample".into())
                        })?;
                        let clean_point = sample.GetUINT32(&MFSampleExtension_CleanPoint).ok();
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
                            .map_err(|e| map_mf_err("ConvertToContiguousBuffer", e))?;
                        let mut ptr = std::ptr::null_mut::<u8>();
                        let mut max_len = 0u32;
                        let mut cur_len = 0u32;
                        contiguous
                            .Lock(&mut ptr, Some(&mut max_len), Some(&mut cur_len))
                            .map_err(|e| map_mf_err("IMFMediaBuffer::Lock", e))?;
                        let len = usize::try_from(cur_len).map_err(|_| {
                            let _ = contiguous.Unlock();
                            PlatformError::Other(format!(
                                "encoded output buffer length {cur_len} exceeds usize"
                            ))
                        })?;
                        let copy_res = if len == 0 {
                            Ok(Vec::new())
                        } else if ptr.is_null() || (max_len as usize) < len {
                            Err(PlatformError::Other(format!(
                                "IMFMediaBuffer::Lock returned invalid buffer \
                                 (ptr_null={}, max_len={max_len}, cur_len={cur_len})",
                                ptr.is_null()
                            )))
                        } else {
                            Ok(std::slice::from_raw_parts(ptr, len).to_vec())
                        };
                        let unlock_res = contiguous
                            .Unlock()
                            .map_err(|e| map_mf_err("IMFMediaBuffer::Unlock", e));
                        let data = copy_res?;
                        unlock_res?;
                        let keyframe = sample_is_keyframe(self.codec, &data, clean_point);
                        return Ok(Some(EncodedFrame {
                            data,
                            keyframe,
                            frame_no,
                        }));
                    }
                    Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                    Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE && retries < 4 => {
                        retries += 1;
                        self.renegotiate_output_type()?;
                        self.pump_events()?;
                        if self.ready_outputs == 0 {
                            return Ok(None);
                        }
                        self.ready_outputs -= 1;
                    }
                    Err(err) => return Err(map_mf_err("ProcessOutput", err)),
                }
            }
        }
    }

    /// Re-applies the requested output settings after the MFT signals a
    /// stream change: find the offered output type matching `self.codec` (it
    /// carries the real stream parameters) and re-set bitrate, size and cadence.
    fn renegotiate_output_type(&self) -> Result<(), PlatformError> {
        let target_subtype = coded_subtype(self.codec)?;
        unsafe {
            let mut new_type = None;
            for index in 0..64u32 {
                match self.transform.GetOutputAvailableType(0, index) {
                    Ok(t) => {
                        let subtype = t.GetGUID(&MF_MT_SUBTYPE).map_err(|e| {
                            map_mf_err("read output MF_MT_SUBTYPE (renegotiate)", e)
                        })?;
                        if subtype == target_subtype {
                            new_type = Some(t);
                            break;
                        }
                    }
                    Err(err) if err.code() == MF_E_NO_MORE_TYPES => break,
                    Err(err) => {
                        return Err(map_mf_err("GetOutputAvailableType (renegotiate)", err));
                    }
                }
            }
            let new_type = new_type.ok_or_else(|| {
                PlatformError::Unsupported(format!(
                    "encoder offers no {:?} output after stream change",
                    self.codec
                ))
            })?;
            new_type
                .SetUINT32(&MF_MT_AVG_BITRATE, self.bitrate_kbps.saturating_mul(1000))
                .map_err(|e| map_mf_err("set MF_MT_AVG_BITRATE (renegotiate)", e))?;
            new_type
                .SetUINT64(
                    &MF_MT_FRAME_SIZE,
                    pack_two32(u32::from(self.width), u32::from(self.height)),
                )
                .map_err(|e| map_mf_err("set MF_MT_FRAME_SIZE (renegotiate)", e))?;
            new_type
                .SetUINT64(&MF_MT_FRAME_RATE, pack_two32(self.frame_rate, 1))
                .map_err(|e| map_mf_err("set MF_MT_FRAME_RATE (renegotiate)", e))?;
            self.transform
                .SetOutputType(0, &new_type, 0)
                .map_err(|e| map_mf_err("SetOutputType (renegotiate)", e))
        }
    }

    /// Output sample for MFTs that expect the client to allocate one.
    fn make_output_sample(&self) -> Result<IMFSample, PlatformError> {
        unsafe {
            let buffer = MFCreateMemoryBuffer(self.output_cb_size)
                .map_err(|e| map_mf_err("MFCreateMemoryBuffer", e))?;
            let sample = MFCreateSample().map_err(|e| map_mf_err("MFCreateSample", e))?;
            sample
                .AddBuffer(&buffer)
                .map_err(|e| map_mf_err("IMFSample::AddBuffer", e))?;
            Ok(sample)
        }
    }
}

// SAFETY: `MfEncoder` holds only COM interface pointers obtained while the
// constructing thread was in the multithreaded apartment (`init_mf` runs
// before any MFT is activated). In the MTA such pointers may be used
// directly from any thread that has joined that apartment - and every
// public entry point (`encode`/`encode_nv12`/`submit`/`wait_output`/`drain`)
// runs [`ensure_mta`] first, so whichever thread the `Send` moves the
// encoder to is in the MTA before any COM call happens. All MFT calls are
// additionally serialized through `&mut self`, so `Send` introduces no
// shared access. The `windows` crate grants exactly this `Send` (even
// `Sync`) to the D3D11 interface types stored alongside; the Media
// Foundation interfaces merely ship without the generated impls.
unsafe impl Send for MfEncoder {}

impl Encoder for MfEncoder {
    fn encode(
        &mut self,
        frame: CapturedFrame,
        force_keyframe: bool,
    ) -> Result<EncodedBytes, PlatformError> {
        if self.poisoned.is_some() {
            return Err(poisoned_error(self.poisoned.as_deref()));
        }
        ensure_mta();
        // Keep conversion, hardware completion and readback on the same
        // short-lived scheduling boost. No priority remains between frames.
        let _priority = yq_core::thread_priority::PriorityGuard::video();
        let bgra = WinTexture::from_video(&frame.texture)?;
        let (w, h) = (u32::from(self.width), u32::from(self.height));
        // Rotating input textures: frame n+1's conversion must not overwrite
        // the texture the MFT may still be reading for frame n.
        let target = &self.nv12_pool[self.nv12_slot % NV12_POOL_SIZE];
        self.nv12_slot += 1;
        // Capture delivers BGRA: convert to the encoder's NV12 (scaling the
        // full source onto the encode resolution on the way).
        self.converter.bgra_to_target(bgra, target, w, h)?;
        // Wrap the texture and set timestamps while the video processor is
        // converting it. This only retains the surface, never maps it. The
        // MFT cannot read the pixels until the completion barrier succeeds.
        let sample = self
            .sync
            .flush_and_wait_with(&self.gpu.context, || self.input_sample(&target.texture))??;
        let ready = match self.encode_sample(sample, force_keyframe)? {
            Some(out) => Some(out),
            // The single-frame path can beat the hardware: the first output
            // (and any output trailing its input by ~2 ms) arrives a moment
            // after ProcessInput, so wait for it instead of dropping the
            // one-output-per-input contract.
            None => self.wait_output(OUTPUT_WAIT)?,
        };
        let Some(out) = ready else {
            // The output for this input did not arrive within the bound. It
            // will surface later and answer the *next* call one frame late
            // (bytes, keyframe flag and latency stats all shifted) while
            // appearing to succeed — poison the encoder instead, so the
            // sender's stop rule ends the stream with a named reason.
            return Err(self.poison(
                "no output within 2 s of ProcessInput; the stale output would \
                 answer every later call one frame late"
                    .into(),
            ));
        };
        Ok(EncodedBytes {
            width: self.width,
            height: self.height,
            keyframe: out.keyframe,
            codec: self.codec,
            data: out.into_stream_bytes(self.codec),
            encode_done_ns: monotonic_ns(),
        })
    }

    /// Asks the running MFT for a new target bitrate. A hard failure of the
    /// `SetValue` is an `Err` — a lost GPU device comes back as
    /// [`PlatformError::DeviceLost`], a locked device as
    /// [`PlatformError::SessionUnavailable`] — and `Ok(false)` is answered only after the
    /// write succeeded: the write goes through the same
    /// `CODECAPI_AVEncCommonMeanBitRate` SetValue the construction uses and
    /// is *accepted but ignored* on the reference machine's Intel MFTs -
    /// measured (plan C probe) at 16-20 µs per call, returning Ok, readable
    /// back, with the output byte-identical in every order, rate-control
    /// mode and with/without an IDR in between, on H.264 ("Intel® Quick
    /// Sync Video H.264 Encoder MF") and HEVC ("Intel® Hardware H265
    /// Encoder MF") alike. `self.bitrate_kbps` therefore keeps the
    /// construction value (the MFT still honours it on output-type
    /// renegotiation), and the `false` return tells the caller to fall back
    /// to [`Encoder::rebuild_at`].
    fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) -> Result<bool, PlatformError> {
        ensure_mta();
        let Some(api) = &self.codec_api else {
            return Err(PlatformError::Other(
                "encoder has no codec API: the bitrate cannot be changed".into(),
            ));
        };
        codec_set_ui4_checked(
            api,
            &CODECAPI_AVEncCommonMeanBitRate,
            bitrate_kbps.saturating_mul(1000),
            "mean bitrate (runtime request, expected to be ignored)",
        )?;
        Ok(false)
    }

    /// Drops the MFT and constructs a fresh one at `bitrate_kbps`, keeping
    /// codec, resolution, GOP and rate-control mode, on the same GPU device
    /// (measured cost on the reference machine: ~210 ms cold, ~102-114 ms
    /// warm). The first frame of the fresh stream is a keyframe (measured,
    /// and additionally forced here through
    /// `CODECAPI_AVEncVideoForceKeyFrame` so the contract holds without
    /// relying on the MFT's stream-start behaviour). Frames the old MFT
    /// still had queued are dropped with it, and a poisoned encoder is
    /// replaced like any other - nothing touches the broken MFT on the way,
    /// so this is also the "restart the stream" recovery path the poisoning
    /// contract names.
    fn rebuild_at(&mut self, bitrate_kbps: u32) -> Result<(), PlatformError> {
        let (source_width, source_height) = (self.source_width, self.source_height);
        let intra_refresh_period = self.intra_refresh_period;
        let mut rebuilt = Self::with_options(
            &self.gpu,
            self.codec,
            self.width,
            self.height,
            bitrate_kbps,
            self.gop,
            self.rate_control,
            self.frame_rate,
        )?;
        rebuilt.source_width = source_width;
        rebuilt.source_height = source_height;
        rebuilt.force_next_keyframe = true;
        if let Some(period) = intra_refresh_period {
            let _ = rebuilt.set_intra_refresh(Some(period));
        }
        *self = rebuilt;
        Ok(())
    }

    fn rebuild_scaled(&mut self, bitrate_kbps: u32, scale: ScaleTier) -> Result<(), PlatformError> {
        let (source_width, source_height) = (self.source_width, self.source_height);
        let intra_refresh_period = self.intra_refresh_period;
        let (w, h) = scale.scaled(source_width, source_height);
        let mut rebuilt = Self::with_options(
            &self.gpu,
            self.codec,
            w,
            h,
            bitrate_kbps,
            self.gop,
            self.rate_control,
            self.frame_rate,
        )?;
        rebuilt.source_width = source_width;
        rebuilt.source_height = source_height;
        rebuilt.force_next_keyframe = true;
        if let Some(period) = intra_refresh_period {
            let _ = rebuilt.set_intra_refresh(Some(period));
        }
        *self = rebuilt;
        Ok(())
    }

    fn set_intra_refresh(&mut self, period: Option<u32>) -> Result<bool, PlatformError> {
        ensure_mta();
        let Some(api) = &self.codec_api else {
            return Ok(false);
        };
        let value = period.unwrap_or(0);
        match codec_set_ui4_checked(
            api,
            &CODECAPI_AVEncVideoGradualIntraRefresh,
            value,
            "gradual intra refresh",
        ) {
            Ok(()) => {
                self.intra_refresh_period = period;
                Ok(true)
            }
            Err(err) => {
                tracing::warn!(error = %err, period = ?period, "gradual intra refresh refused; degrading");
                Ok(false)
            }
        }
    }

    fn capabilities(&self) -> EncoderCapabilities {
        self.caps
    }
}

fn encoders_on_adapter(
    gpu: &Gpu,
    codec: Codec,
) -> Result<Vec<(EncoderInfo, IMFActivate)>, PlatformError> {
    let mut out = Vec::new();
    let mut seen_names = HashSet::new();
    for activate in enumerate_hardware_encoders(gpu, codec)? {
        let name = friendly_name(&activate, "unknown hardware encoder");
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
/// NV12 in and `codec` out.
fn enumerate_hardware_encoders(gpu: &Gpu, codec: Codec) -> Result<Vec<IMFActivate>, PlatformError> {
    let subtype = coded_subtype(codec)?;
    enumerate_hardware_mfts_on_adapter(gpu, MFT_CATEGORY_VIDEO_ENCODER, MFVideoFormat_NV12, subtype)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::ensure_mta;
    use super::poisoned_error;
    use crate::gpu::{create_bgra_texture, create_nv12_texture, pick_render_gpu};
    use crate::texture::WinTexture;
    use yq_core::platform::{CapturedFrame, Encoder};
    use yq_core::protocol::{Codec, DisplayInfo};

    #[test]
    fn only_long_zero_tails_after_annex_b_picture_slices_are_compacted() {
        fn stream(codec: Codec, data: Vec<u8>) -> Vec<u8> {
            super::EncodedFrame {
                data,
                keyframe: false,
                frame_no: 3,
            }
            .into_stream_bytes(codec)
        }
        for (codec, bytes) in [
            (Codec::Hevc, vec![0, 0, 0, 1, 2, 1, 0x91, 0x80]),
            (
                Codec::Hevc,
                vec![0, 0, 0, 1, 0x4e, 1, 1, 1, 0x80, 0, 0, 1, 2, 1, 0xe1],
            ),
            (
                Codec::H264,
                vec![0, 0, 0, 1, 9, 0x10, 0, 0, 1, 0x41, 0, 0, 3, 0, 0x80],
            ),
            (
                Codec::Hevc,
                vec![0, 0, 0, 1, 0x40, 1, 1, 0, 0, 0, 1, 0x26, 1, 0x84],
            ),
        ] {
            let padded = [bytes.as_slice(), &[0; 8192]].concat();
            let small = [bytes.as_slice(), &[0; 16]].concat();
            assert_eq!(
                stream(codec, padded.clone()),
                [bytes.as_slice(), &[0, 0]].concat()
            );
            assert_eq!(stream(codec, small.clone()), small);
            assert_eq!(stream(Codec::Av1, padded.clone()), padded);
            assert_eq!(stream(Codec::Yuv444, padded.clone()), padded);
        }
        for prefix in [
            vec![],
            vec![0, 0, 0, 1],
            vec![0, 0, 0, 7, 9, 1],
            vec![0, 0, 0, 1, 0x67, 1, 0, 0, 1, 6, 1],
        ] {
            let data = [prefix.as_slice(), &[0; 128]].concat();
            assert_eq!(stream(Codec::H264, data.clone()), data);
        }
    }

    #[test]
    fn encoder_input_prefetch_is_bounded_ordered_and_recovers_from_rejected_rearm() {
        use super::{EncoderWake, EventDelivery, METransformHaveOutput, METransformNeedInput};

        let (completed, rx) = std::sync::mpsc::sync_channel(2);
        let wake = EncoderWake {
            source: std::sync::Weak::new(),
            completed,
            lookahead: std::sync::atomic::AtomicBool::new(false),
        };
        let input = METransformNeedInput.0 as u32;
        for next in [input, METransformHaveOutput.0 as u32] {
            // Model the next callback running *before* BeginGetEvent
            // returns while the encoder thread is still descheduled.
            wake.deliver(input, || {
                wake.deliver(next, || panic!("prefetch must not chain"));
                Ok(())
            });
            assert!(matches!(
                rx.try_recv(),
                Ok(EventDelivery::InputWithLookahead)
            ));
            assert!(
                matches!(rx.try_recv(), Ok(EventDelivery::Completed(Ok(kind))) if kind == next)
            );
            assert!(rx.try_recv().is_err());
        }
        wake.deliver(input, || Err(super::E_NOTIMPL.into()));
        assert!(matches!(
            rx.try_recv(),
            Ok(EventDelivery::InputWithLookahead)
        ));
        assert!(matches!(rx.try_recv(), Ok(EventDelivery::RetryOnEncoder)));
        drop(rx);
        wake.deliver(input, || panic!("must not rearm after receiver drop"));
    }

    #[test]
    fn encoder_event_wait_survives_timeouts_and_drops_an_armed_subscription() {
        use windows::Win32::Media::MediaFoundation::{
            IMFMediaEventGenerator, MESessionClosed, MFCreateMediaSession,
        };
        use windows::core::Interface;

        // A real MF event generator with no camera, display or GPU required.
        super::init_mf();
        let session = unsafe { MFCreateMediaSession(None) }.unwrap();
        let events: IMFMediaEventGenerator = session.cast().unwrap();
        let subscription = super::EventSubscription::start(&events).unwrap();
        let (mut flags, mut queue) = (u32::MAX, 0);
        let policy = unsafe { subscription.callback.GetParameters(&mut flags, &mut queue) };
        assert_eq!(policy.unwrap_err().code(), super::E_NOTIMPL);
        let weak = std::sync::Arc::downgrade(&subscription._source);
        for timeout in [Duration::ZERO, Duration::from_millis(1)] {
            assert_eq!(subscription.next(&events, timeout).unwrap(), None);
        }
        unsafe { session.Close().unwrap() };
        assert_eq!(
            subscription.next(&events, Duration::from_secs(2)).unwrap(),
            Some(MESessionClosed.0 as u32)
        );
        // The next request is outstanding. The callback must not keep the
        // event source alive after an encoder rebuild or a session drop.
        drop(subscription);
        unsafe { session.Shutdown().unwrap() };
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn fresh_thread_joins_mta_and_helper_reports_success() {
        // The pipeline threads are plain std::threads that never ran
        // init_mf: the helper must be able to join them to the MTA on its
        // own, and the second call must succeed without touching COM again.
        std::thread::spawn(|| {
            assert!(ensure_mta(), "a fresh thread must be able to join the MTA");
            assert!(
                ensure_mta(),
                "the idempotent second call must stay cheap and succeed"
            );
        })
        .join()
        .expect("test thread must not panic");
    }

    #[test]
    fn poisoned_error_carries_the_prefix_and_the_reason() {
        let err = poisoned_error(Some("no output within 2 s"));
        assert!(
            err.to_string()
                .starts_with("encoder poisoned: no output within 2 s"),
            "the typed error must carry the prefix and the reason, got: {err}"
        );
        let err = poisoned_error(None);
        assert!(
            err.to_string().contains("encoder poisoned: unknown reason"),
            "a missing reason must still carry the prefix, got: {err}"
        );
    }

    /// 入口点守卫：毒化之后 `encode`/`encode_nv12`/`submit`/`wait_output`/
    /// `drain` 每一个都必须立刻报带 "encoder poisoned" 前缀的类型化错误，
    /// 而不是把过期输出当成功交出去。需要真实硬件编码器（守卫本身在任何
    /// COM 调用之前，所以毒化后调用安全）。
    #[test]
    #[ignore = "需要桌面会话和显卡"]
    fn poisoned_encoder_fails_every_entry_point() {
        let gpu = pick_render_gpu().unwrap();
        let (w, h) = (320u32, 240u32);
        let mut enc =
            super::MfEncoder::new(&gpu, Codec::H264, w as u16, h as u16, 1000, 30).unwrap();
        enc.poison_for_test();

        let (none, misc) = (
            windows::Win32::Graphics::Direct3D11::D3D11_BIND_FLAG(0),
            windows::Win32::Graphics::Direct3D11::D3D11_RESOURCE_MISC_FLAG(0),
        );
        let bgra = create_bgra_texture(&gpu.device, w, h, none, misc).unwrap();
        let nv12 = create_nv12_texture(
            &gpu.device,
            w,
            h,
            windows::Win32::Graphics::Direct3D11::D3D11_BIND_RENDER_TARGET,
            misc,
        )
        .unwrap();
        let frame = CapturedFrame {
            texture: WinTexture::new(bgra).as_video_texture(),
            capture_ns: yq_core::clock::monotonic_ns(),
            display: DisplayInfo {
                display_id: 0,
                width: w as u16,
                height: h as u16,
            },
        };

        // `Result::unwrap_err` needs `T: Debug`, which the encoded types do
        // not implement - pattern-match instead of deriving Debug.
        fn assert_poisoned<T>(what: &str, res: Result<T, yq_core::platform::PlatformError>) {
            let Err(err) = res else {
                panic!("{what} must fail on a poisoned encoder")
            };
            assert!(
                err.to_string().contains("encoder poisoned"),
                "{what} must report the typed poisoned error, got: {err}"
            );
        }
        assert_poisoned("encode", Encoder::encode(&mut enc, frame, false));
        assert_poisoned("encode_nv12", enc.encode_nv12(&nv12, false));
        assert_poisoned("submit", enc.submit(&nv12, false));
        assert_poisoned("wait_output", enc.wait_output(Duration::from_millis(1)));
        assert_poisoned("drain", enc.drain(Duration::from_millis(1)));
    }
}
