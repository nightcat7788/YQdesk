//! WASAPI loopback capture: what the controlled machine is playing, as s16
//! chunks on the [`AudioCapture`] trait.
//!
//! Silent periods: a loopback capture produces no events while nothing
//! plays. The worker therefore never trusts the event alone - the wait on
//! the capture event carries a 20 ms timeout as a fallback poll, and when
//! that poll finds no packet the chunk channel simply stays empty, so
//! [`AudioCapture::next_chunk`] answers `Ok(None)` on the caller's timeout.
//! Silence is never a report: the receiver plays concealment against an
//! underflow instead.
//!
//! Device changes: on every pump iteration the worker compares the default
//! render endpoint's id against the one the current client was built on. A
//! different id (or a client that died with `AUDCLNT_E_DEVICE_INVALIDATED`)
//! marks the engine dead; the whole COM object set is rebuilt before the
//! next packet is read, [`AudioCapture::device_changes`] counts the rebuild
//! and one `PlatformError::DeviceLost` reaches the caller so the session can
//! log the change.
//!
//! Resampling: the device's mix format is whatever the endpoint runs at.
//! More than two channels are downmixed by averaging the channel pairs
//! (even channels left, odd channels right), mono is duplicated to stereo,
//! float32 converts to s16, and a mix rate other than 48 kHz is resampled
//! linearly - statefully across packets, so a device period whose sample
//! count does not divide into whole chunks carries its sub-frame remainder
//! into the next packet instead of truncating it (which would compress
//! time cumulatively). Every chunk leaves this module at 48 kHz stereo,
//! the chain's operating format.
//!
//! Threading: WASAPI's event wait and buffer calls block, so they live on a
//! dedicated worker thread; `next_chunk` only receives from a bounded
//! channel and answers within the caller's timeout no matter what the
//! device is doing. Dropping the capture sets the stop flag; the worker
//! notices within one 20 ms wait, releases its COM objects and exits
//! unjoined (drop never blocks on hardware). A chunk the consumer lets pile
//! up past the channel bound is dropped (newest first) rather than turning
//! the capture into an unbounded queue; the first such drop is logged.

use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK, IAudioCaptureClient,
    IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
    eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use yq_core::clock::monotonic_ns;
use yq_core::platform::{AudioCapture, AudioChunk, PlatformError};

/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`
/// (00000003-0000-0010-8000-00AA00389B71): the `windows` crate does not
/// generate this ksmedia constant, so it is spelled out here - the mix
/// format must carry it (or the plain `WAVE_FORMAT_IEEE_FLOAT` tag) for the
/// float32 reading below to be honest.
pub(crate) const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: windows::core::GUID =
    windows::core::GUID::from_u128(0x0000_0003_0000_0010_8000_00aa_0038_9b71);

/// The chain's operating rate: the codec runs at 48 kHz, so the capture
/// resamples any other mix rate onto it.
const TARGET_SAMPLE_RATE: u32 = 48_000;

/// The chain's operating channel count: stereo interleaved.
const TARGET_CHANNELS: u8 = 2;

/// The chunk period: 20 ms per [`AudioChunk`], the codec frame the sender
/// encodes one datagram pair from.
const FRAME_MS: u32 = 20;

/// Interleaved s16 samples per chunk: 960 per channel times two channels.
const FRAME_SAMPLES: usize =
    TARGET_SAMPLE_RATE as usize / 1000 * FRAME_MS as usize * TARGET_CHANNELS as usize;

/// The fallback poll: the plan's 20 ms event-wait timeout. A loopback
/// capture raises no event while nothing plays, so without this the worker
/// would sleep forever on a silent machine and a stopping worker would
/// never wake.
const EVENT_WAIT_MS: u32 = 20;

/// The loopback client's buffer, in hundred-nanosecond units (the i64
/// `REFERENCE_TIME` `Initialize` takes): 200 ms, well above the pump
/// period so a scheduling hiccup never overruns the device buffer.
const CAPTURE_BUFFER_HNS: i64 = 2_000_000;

/// The chunk channel's bound: 8 chunks = 160 ms of audio. A bounded handoff
/// is the point - a stalled consumer must not turn the capture thread into
/// an unbounded queue.
const CHANNEL_BOUND: usize = 8;

/// How long the worker waits before retrying a rebuild after the audio
/// device vanished (the same backoff `capture_dxgi.rs` uses for a dead
/// duplication): five hundred milliseconds.
const REBUILD_BACKOFF: Duration = Duration::from_millis(500);

/// Maps a WASAPI failure onto the trait's typed errors: a device that died
/// under the client is [`PlatformError::DeviceLost`], everything else
/// [`PlatformError::Other`]. Never a panic: every `HRESULT` the audio calls
/// return goes through here.
pub(crate) fn wasapi_error(context: &str, err: windows::core::Error) -> PlatformError {
    if err.code() == AUDCLNT_E_DEVICE_INVALIDATED {
        PlatformError::DeviceLost(format!("{context}: {err}"))
    } else {
        PlatformError::Other(format!("{context}: {err}"))
    }
}

/// An auto-reset event the audio clients wait on, closed on drop: a capture
/// rebuild makes a new one per cycle and a sink per construction, so the
/// kernel handle must not outlive its owner.
pub(crate) struct EventHandle(HANDLE);

impl EventHandle {
    /// Creates the auto-reset event: one wait-release per signal.
    pub(crate) fn new_auto_reset() -> windows::core::Result<Self> {
        // SAFETY: plain event creation, no pointers in.
        Ok(Self(unsafe { CreateEventW(None, false, false, None)? }))
    }

    /// The raw handle for the client's `SetEventHandle`.
    pub(crate) fn raw(&self) -> HANDLE {
        self.0
    }

    /// Waits up to `ms`; both the signal and the timeout continue into the
    /// caller's pump, so the wake reason is ignored.
    pub(crate) fn wait(&self, ms: u32) {
        // SAFETY: a plain wait on the auto-reset event this type owns.
        unsafe {
            WaitForSingleObject(self.0, ms);
        }
    }
}

impl Drop for EventHandle {
    fn drop(&mut self) {
        // Best effort: a once-closed handle has nothing left to close.
        // SAFETY: closes the event this type created and owns, once.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// A mix format WASAPI allocated with `GetMixFormat`, freed with
/// `CoTaskMemFree` on drop: the setup calls after it
/// (`SetEventHandle`/`Initialize`/`GetService`/...) have their own failure
/// paths, and a leak there would repeat once per rebuild under the device
/// backoff.
pub(crate) struct MixFormat(*mut WAVEFORMATEX);

impl MixFormat {
    /// Wraps the pointer `GetMixFormat` handed over.
    pub(crate) fn new(fmt: *mut WAVEFORMATEX) -> Self {
        Self(fmt)
    }

    /// The mix format's rate and channel count, or `None` when it is not
    /// IEEE float32 (see [`mix_format_info`]).
    pub(crate) fn info(&self) -> Option<(u32, usize)> {
        mix_format_info(self.0)
    }

    /// The raw pointer for the client's `Initialize` (it copies what it
    /// needs; the allocation stays owned here and is freed when the guard
    /// leaves scope).
    pub(crate) fn as_ptr(&self) -> *mut WAVEFORMATEX {
        self.0
    }
}

impl Drop for MixFormat {
    fn drop(&mut self) {
        // SAFETY: frees the CoTaskMem allocation `GetMixFormat` handed
        // over, exactly once.
        unsafe {
            CoTaskMemFree(Some(self.0.cast()));
        }
    }
}

/// float32 (WASAPI's mix format) to s16: in-range values map onto the full
/// scale, out-of-range values saturate instead of wrapping into the
/// opposite polarity, and a NaN becomes silence.
fn float_to_s16(sample: f32) -> i16 {
    (sample * 32_767.0).round() as i16 // `as` saturates; NaN casts to 0
}

/// WASAPI's interleaved float mix format to stereo: more than two channels
/// are downmixed by averaging the pairs (even channels left, odd channels
/// right), two channels pass through, mono is duplicated to both sides.
pub(crate) fn mix_to_stereo(input: &[f32], channels: usize) -> Vec<f32> {
    match channels {
        0 => Vec::new(),
        1 => {
            let mut out = Vec::with_capacity(input.len() * 2);
            for &sample in input {
                out.push(sample);
                out.push(sample);
            }
            out
        }
        2 => input.to_vec(),
        _ => {
            let frames = input.len() / channels;
            let mut out = Vec::with_capacity(frames * 2);
            for frame in input.chunks_exact(channels) {
                let mut left = 0.0f32;
                let mut right = 0.0f32;
                for (c, &sample) in frame.iter().enumerate() {
                    if c % 2 == 0 {
                        left += sample;
                    } else {
                        right += sample;
                    }
                }
                let pairs = channels.div_ceil(2) as f32;
                out.push(left / pairs);
                out.push(right / pairs);
            }
            out
        }
    }
}

/// Linear resampling of interleaved s16 samples: output frame `i` sits at
/// input position `i * from_rate / to_rate` and interpolates linearly
/// between its neighbours, per channel. The output carries
/// `in_frames * to_rate / from_rate` frames (floor), the same conversion
/// discipline the receiver side uses.
#[cfg(test)]
pub(crate) fn resample_linear(
    input: &[i16],
    channels: usize,
    from_rate: u32,
    to_rate: u32,
) -> Vec<i16> {
    if channels == 0 || from_rate == to_rate || input.is_empty() {
        return input.to_vec();
    }
    let in_frames = input.len() / channels;
    // The rate ratio runs the other way for the count than for the
    // position: upsampling 44.1k -> 48k produces *more* frames
    // (`in * to / from`), while each output's input position advances by
    // `from / to`.
    let out_frames = in_frames as u128 * u128::from(to_rate) / u128::from(from_rate);
    let mut out = Vec::with_capacity(out_frames as usize * channels);
    for i in 0..out_frames {
        // Exact rational position `i * from / to`: the integer part picks
        // the neighbours, the remainder (kept before the division) is the
        // interpolation fraction.
        let num = i * u128::from(from_rate);
        let k = (num / u128::from(to_rate)) as usize;
        let frac = (num % u128::from(to_rate)) as f32 / u128::from(to_rate) as f32;
        let k0 = k.min(in_frames - 1);
        let k1 = (k + 1).min(in_frames - 1);
        for c in 0..channels {
            let x0 = f32::from(input[k0 * channels + c]);
            let x1 = f32::from(input[k1 * channels + c]);
            out.push((x0 + (x1 - x0) * frac).round() as i16);
        }
    }
    out
}

/// Reads the mix format's rate and channel count, accepting only IEEE
/// float32 (WASAPI's shared-mode mix format): the `WAVE_FORMAT_IEEE_FLOAT`
/// tag or a `WAVEFORMATEXTENSIBLE` carrying the IEEE float subtype. `None`
/// for anything else - the caller reports it as `Unsupported` instead of
/// reading garbage samples.
pub(crate) fn mix_format_info(fmt: *mut WAVEFORMATEX) -> Option<(u32, usize)> {
    if fmt.is_null() {
        return None;
    }
    // SAFETY: WASAPI allocated the format in GetMixFormat; it stays valid
    // until the CoTaskMemFree the caller runs right after this function,
    // and only scalar fields and the SubFormat GUID are read.
    let wfx = unsafe { &*fmt };
    let is_float = if wfx.wFormatTag == 3u16 {
        // WAVE_FORMAT_IEEE_FLOAT.
        true
    } else if wfx.wFormatTag == 0xFFFEu16 {
        // WAVE_FORMAT_EXTENSIBLE: the subtype GUID rides behind the base
        // struct, present only when cbSize carries the extra bytes.
        let has_guid = wfx.cbSize as usize
            >= std::mem::size_of::<WAVEFORMATEXTENSIBLE>() - std::mem::size_of::<WAVEFORMATEX>();
        has_guid
            // SAFETY: same allocation as above; the cast only widens the
            // view after `has_guid` proved the extra bytes are there.
            && unsafe { (*(fmt.cast::<WAVEFORMATEXTENSIBLE>())).SubFormat }
                == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
    } else {
        false
    };
    if is_float && wfx.wBitsPerSample == 32 && wfx.nChannels >= 1 && wfx.nSamplesPerSec > 0 {
        Some((wfx.nSamplesPerSec, wfx.nChannels as usize))
    } else {
        None
    }
}

/// One live capture client: everything WASAPI the pump touches. Created on
/// the thread that runs it (the first instance on `LoopbackCapture::new`'s
/// thread - both are MTA, which is what `ensure_mta` gives every thread
/// here) and dropped on whichever thread last owns it.
struct CaptureEngine {
    enumerator: windows::Win32::Media::Audio::IMMDeviceEnumerator,
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: EventHandle,
    /// The mix format's rate and channel count the engine was built on.
    mix_rate: u32,
    mix_channels: usize,
    /// The id of the default render endpoint the engine is bound to; the
    /// per-iteration poll compares against it to notice a device change.
    device_id: String,
}

// SAFETY: the WASAPI audio client and its capture child are agile
// (free-threaded) COM objects created in the MTA, the enumerator likewise,
// and the event is a kernel HANDLE valid process-wide: no field is bound
// to a thread or apartment, so moving the engine to the worker thread
// (also joined to the MTA by `ensure_mta`) is sound.
unsafe impl Send for CaptureEngine {}

impl Drop for CaptureEngine {
    fn drop(&mut self) {
        // Stops the loopback client before the interfaces are released:
        // a replaced engine must not keep the old device client running.
        // Best effort - an already-dead client has nothing left to stop.
        // SAFETY: called once, on whichever thread owns the engine last.
        unsafe {
            if let Err(err) = self.client.Stop() {
                tracing::debug!("loopback capture stop: {err}");
            }
        }
    }
}

impl CaptureEngine {
    /// Builds the full COM set on the default render endpoint: enumerator,
    /// device, event-driven shared-mode loopback client, capture client.
    fn build() -> Result<CaptureEngine, PlatformError> {
        crate::encoder::ensure_mta();
        // SAFETY: plain COM construction of the enumerator, no pointers in.
        let enumerator: IMMDeviceEnumerator = unsafe {
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|err| wasapi_error("loopback capture enumerator", err))?
        };
        // SAFETY: a read on the enumerator; the device interface arrives
        // as an owned wrapper.
        let device = unsafe {
            enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|err| wasapi_error("loopback capture default endpoint", err))?
        };
        // SAFETY: a read on the device; the id string is a CoTaskMem
        // allocation freed right below - on the UTF-16 failure path too,
        // so a rebuild loop cannot leak it.
        let id = unsafe {
            device
                .GetId()
                .map_err(|err| wasapi_error("loopback capture device id", err))?
        };
        // SAFETY: reads the NUL-terminated wide id WASAPI just handed over.
        let id_string = unsafe { id.to_string() };
        // SAFETY: frees the same CoTaskMem allocation.
        unsafe {
            CoTaskMemFree(Some(id.0.cast()));
        }
        let device_id = id_string
            .map_err(|err| PlatformError::Other(format!("loopback capture device id: {err}")))?;
        // SAFETY: activates the client interface on the device; the
        // activation parameters are null (defaults).
        let client: IAudioClient = unsafe {
            device
                .Activate(CLSCTX_ALL, Some(ptr::null()))
                .map_err(|err| wasapi_error("loopback capture activate", err))?
        };
        // SAFETY: the client owns the mix-format allocation; the pointer is
        // handed to the owning guard, which frees it on every path below -
        // the setup calls' failure modes would otherwise leak it once per
        // rebuild.
        let fmt = MixFormat::new(unsafe {
            client
                .GetMixFormat()
                .map_err(|err| wasapi_error("loopback capture mix format", err))?
        });
        let Some((mix_rate, mix_channels)) = fmt.info() else {
            return Err(PlatformError::Unsupported(
                "loopback capture: the mix format is not IEEE float32".into(),
            ));
        };
        // Auto-reset event: one pump per signal (owned, closed on drop).
        let event = EventHandle::new_auto_reset()
            .map_err(|err| wasapi_error("loopback capture event", err))?;
        // SAFETY: Initialize MUST run before SetEventHandle (WASAPI fails
        // SetEventHandle with AUDCLNT_E_NOT_INITIALIZED otherwise).
        unsafe {
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                    CAPTURE_BUFFER_HNS,
                    0,
                    fmt.as_ptr(),
                    None,
                )
                .map_err(|err| wasapi_error("loopback capture initialize", err))?;
        }
        unsafe {
            client
                .SetEventHandle(event.raw())
                .map_err(|err| wasapi_error("loopback capture event handle", err))?;
        }
        // SAFETY: fetches the capture client service of the initialized
        // client.
        let capture: IAudioCaptureClient = unsafe {
            client
                .GetService()
                .map_err(|err| wasapi_error("loopback capture client service", err))?
        };
        // SAFETY: starts the initialized loopback client.
        unsafe {
            client
                .Start()
                .map_err(|err| wasapi_error("loopback capture start", err))?;
        }
        Ok(CaptureEngine {
            enumerator,
            client,
            capture,
            event,
            mix_rate,
            mix_channels,
            device_id,
        })
    }

    /// Whether the default render endpoint has changed since the engine was
    /// built (a cheap two-call poll, run once per pump iteration).
    fn default_device_changed(&self) -> Result<bool, PlatformError> {
        // SAFETY: reads on the enumerator; the id string is a CoTaskMem
        // allocation freed right below - on the UTF-16 failure path too
        // (`PWSTR::to_string` is itself unsafe, but the nested call needs
        // no extra block here).
        unsafe {
            let device = self
                .enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|err| wasapi_error("loopback capture device poll", err))?;
            let id = device
                .GetId()
                .map_err(|err| wasapi_error("loopback capture device poll", err))?;
            let id_string = id.to_string();
            CoTaskMemFree(Some(id.0.cast()));
            let current = id_string.map_err(|err| {
                PlatformError::Other(format!("loopback capture device poll: {err}"))
            })?;
            Ok(current != self.device_id)
        }
    }

    /// Drains every packet the capture buffer holds into the accumulator
    /// and the chunk channel. On a silent machine the buffer holds no
    /// packets and this is a no-op: nothing enters the channel, and the
    /// caller's `next_chunk` times out into `Ok(None)`.
    fn pump(
        &self,
        acc: &mut FrameAccumulator,
        tx: &SyncSender<AudioChunk>,
        warned_full: &AtomicBool,
    ) -> windows::core::Result<()> {
        loop {
            // SAFETY: a WASAPI buffer call with no raw pointer in or out.
            let packet = unsafe { self.capture.GetNextPacketSize()? };
            if packet == 0 {
                return Ok(());
            }
            // SAFETY: `GetBuffer` hands over a pointer to exactly `frames`
            // packets of `mix_channels` interleaved f32 samples (WASAPI
            // promises the length against the mix format we initialized
            // with); the slice reads exactly that many floats and
            // `ReleaseBuffer` hands the packet straight back.
            let (data, frames, flags) = unsafe {
                let mut data: *mut u8 = ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                self.capture
                    .GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                (data, frames, flags)
            };
            let packet_stamp = monotonic_ns();
            let silent_packet = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
            let stereo: Vec<f32> = if silent_packet || data.is_null() {
                // A SILENT packet's content must be treated as zeros.
                vec![0.0; frames as usize * 2]
            } else {
                // SAFETY: the pointer and length contract proved above.
                let floats: &[f32] = unsafe {
                    slice::from_raw_parts(data.cast::<f32>(), frames as usize * self.mix_channels)
                };
                mix_to_stereo(floats, self.mix_channels)
            };
            // SAFETY: releases the packet read above, `frames` exactly.
            unsafe {
                self.capture.ReleaseBuffer(frames)?;
            }
            // The packet arrives at the mix rate; the accumulator resamples
            // across packets so a sub-frame remainder is never lost.
            let s16: Vec<i16> = stereo.iter().map(|&f| float_to_s16(f)).collect();
            acc.offer(&s16, silent_packet, packet_stamp);
            while let Some(chunk) = acc.take_frame(packet_stamp) {
                match tx.try_send(chunk) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        if !warned_full.swap(true, Ordering::Relaxed) {
                            tracing::warn!("loopback capture: chunk channel full, dropping audio");
                        }
                        break;
                    }
                    Err(TrySendError::Disconnected(_)) => return Ok(()),
                }
            }
        }
    }
}

/// Collects converted stereo s16 samples at the mix rate and turns them
/// into exact [`FRAME_SAMPLES`] chunks at 48 kHz. Each chunk is stamped
/// with the `GetBuffer` moment of the packet that carried its first
/// sample; its `silent` flag is the AND of every packet that contributed,
/// starting from set (only silence heard so far means a silent chunk) -
/// one audible packet makes the chunk audible.
///
/// The resampler is stateful across packets: output frame `out_index`
/// sits at global input position `out_index * mix_rate / 48_000`, with the
/// integer part picking buffered neighbours and the remainder (kept
/// before the division) as the interpolation fraction. A device period
/// whose sample count does not divide into whole 20 ms chunks therefore
/// carries its sub-frame remainder into the next packet instead of being
/// truncated per packet - which would compress time cumulatively on a
/// non-48 kHz device. Consumed input frames are trimmed behind the next
/// output's position, so the buffer stays bounded at a few hundred
/// samples.
struct FrameAccumulator {
    mix_rate: u32,
    /// Stereo s16 samples at the mix rate, oldest first.
    pending_mix: Vec<i16>,
    /// The global input frame index of `pending_mix[0]`.
    base_in: u64,
    /// The global output frame index (at 48 kHz) of the next sample.
    out_index: u64,
    /// Stereo s16 samples at 48 kHz, awaiting a full chunk.
    pending_48k: Vec<i16>,
    stamp_ns: Option<u64>,
    silent: bool,
}

impl FrameAccumulator {
    fn new(mix_rate: u32) -> Self {
        Self {
            mix_rate: mix_rate.max(1),
            pending_mix: Vec::new(),
            base_in: 0,
            out_index: 0,
            pending_48k: Vec::new(),
            stamp_ns: None,
            silent: true,
        }
    }

    fn offer(&mut self, samples: &[i16], silent_packet: bool, packet_stamp: u64) {
        if self.stamp_ns.is_none() {
            self.stamp_ns = Some(packet_stamp);
        }
        self.silent &= silent_packet;
        self.pending_mix.extend_from_slice(samples);
        // Drain while both neighbours of the next output position are
        // buffered; the tail frame stays for the next packet.
        let in_frames = (self.pending_mix.len() / 2) as u64;
        loop {
            let num = self.out_index * u64::from(self.mix_rate);
            let k = num / u64::from(TARGET_SAMPLE_RATE);
            if k - self.base_in + 1 >= in_frames {
                break;
            }
            let frac =
                (num % u64::from(TARGET_SAMPLE_RATE)) as f32 / u64::from(TARGET_SAMPLE_RATE) as f32;
            for c in 0..2 {
                let x0 = f32::from(self.pending_mix[(k - self.base_in) as usize * 2 + c]);
                let x1 = f32::from(self.pending_mix[(k - self.base_in + 1) as usize * 2 + c]);
                self.pending_48k
                    .push((x0 + (x1 - x0) * frac).round() as i16);
            }
            self.out_index += 1;
        }
        // Trim consumed input: frames strictly before the next output's
        // position can never be read again (clamped to what is buffered,
        // so the `as usize` casts below are always in range).
        let next_pos = self.out_index * u64::from(self.mix_rate) / u64::from(TARGET_SAMPLE_RATE);
        let keep_frames =
            (next_pos - self.base_in).min((self.pending_mix.len() / 2) as u64) as usize;
        self.pending_mix.drain(..keep_frames * 2);
        self.base_in += keep_frames as u64;
    }

    /// The next complete chunk, or `None` while less than one chunk is
    /// pending. A partial chunk left over at shutdown is dropped.
    fn take_frame(&mut self, fallback_stamp: u64) -> Option<AudioChunk> {
        if self.pending_48k.len() < FRAME_SAMPLES {
            return None;
        }
        let samples = self
            .pending_48k
            .drain(..FRAME_SAMPLES)
            .collect::<Vec<i16>>();
        let t_ns = self.stamp_ns.take().unwrap_or(fallback_stamp);
        let silent = std::mem::replace(&mut self.silent, true);
        Some(AudioChunk {
            samples: Arc::new(samples),
            sample_rate: TARGET_SAMPLE_RATE,
            channels: TARGET_CHANNELS,
            t_ns,
            silent,
        })
    }
}

/// The capture's public half: a handle to the worker's bounded chunk
/// channel plus the shared counters the trait reads.
pub struct LoopbackCapture {
    rx: Receiver<AudioChunk>,
    stop: Arc<AtomicBool>,
    device_changes: Arc<AtomicU64>,
    last_error: Arc<Mutex<Option<PlatformError>>>,
}

impl LoopbackCapture {
    /// Captures the machine's mix on the default render endpoint. Fails
    /// with the real error when no usable audio device is there.
    pub fn new() -> Result<Self, PlatformError> {
        let engine = CaptureEngine::build()?;
        let (tx, rx) = sync_channel(CHANNEL_BOUND);
        let stop = Arc::new(AtomicBool::new(false));
        let device_changes = Arc::new(AtomicU64::new(0));
        let last_error = Arc::new(Mutex::new(None));
        let warned_full = Arc::new(AtomicBool::new(false));
        // The worker owns the engine from here on; the join handle is
        // dropped at once (the thread is detached - drop must never block
        // on hardware) and the stop flag ends it within one pump cycle.
        {
            let stop = Arc::clone(&stop);
            let device_changes = Arc::clone(&device_changes);
            let last_error = Arc::clone(&last_error);
            let warned_full = Arc::clone(&warned_full);
            thread::Builder::new()
                .name("audio-loopback".into())
                .spawn(move || {
                    worker_loop(engine, tx, stop, device_changes, last_error, warned_full)
                })
                .map_err(|err| PlatformError::Other(format!("loopback capture thread: {err}")))?;
        }
        Ok(Self {
            rx,
            stop,
            device_changes,
            last_error,
        })
    }
}

/// The worker's pump cycle: rebuild when dead, wait for the event with the
/// 20 ms fallback poll, rebuild when the default endpoint changed, drain
/// the packets. Exits within one cycle once `stop` is set.
fn worker_loop(
    initial: CaptureEngine,
    tx: SyncSender<AudioChunk>,
    stop: Arc<AtomicBool>,
    device_changes: Arc<AtomicU64>,
    last_error: Arc<Mutex<Option<PlatformError>>>,
    warned_full: Arc<AtomicBool>,
) {
    crate::encoder::ensure_mta();
    let mut engine = Some(initial);
    // Built from the engine's mix rate; rebuilt with every engine so a
    // device change re-rates the resampler (a partial chunk from the old
    // device is dropped with it).
    let mut acc = FrameAccumulator::new(engine.as_ref().map_or(TARGET_SAMPLE_RATE, |e| e.mix_rate));
    let mut next_retry: Option<Instant> = None;
    let mut last_device_poll = Instant::now();
    const DEVICE_POLL_INTERVAL: Duration = Duration::from_secs(1);
    while !stop.load(Ordering::Relaxed) {
        if engine.is_none() {
            if next_retry.is_none_or(|t| Instant::now() >= t) {
                match CaptureEngine::build() {
                    Ok(built) => {
                        acc = FrameAccumulator::new(built.mix_rate);
                        engine = Some(built);
                        next_retry = None;
                    }
                    Err(err) => {
                        *last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(err);
                        next_retry = Some(Instant::now() + REBUILD_BACKOFF);
                    }
                }
            }
            if engine.is_none() {
                thread::sleep(Duration::from_millis(u64::from(EVENT_WAIT_MS)));
                continue;
            }
        }
        let Some(current) = engine.as_ref() else {
            continue;
        };
        // The event fires per device period while audio plays; on a silent
        // machine the timeout is the fallback poll that also serves as the
        // stop check's cadence. Either wake continues into the pump.
        current.event.wait(EVENT_WAIT_MS);
        // Poll the default render endpoint once per second instead of 50-100 Hz
        // COM allocations on every audio packet.
        if last_device_poll.elapsed() >= DEVICE_POLL_INTERVAL {
            last_device_poll = Instant::now();
            match current.default_device_changed() {
                Ok(true) => {
                    // The whole COM set is rebuilt before the next packet.
                    engine = None;
                    device_changes.fetch_add(1, Ordering::Relaxed);
                    *last_error.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(PlatformError::DeviceLost(
                            "loopback capture: the default audio endpoint changed".into(),
                        ));
                    continue;
                }
                Ok(false) => {}
                Err(err) => {
                    engine = None;
                    device_changes.fetch_add(1, Ordering::Relaxed);
                    *last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(err);
                    next_retry = Some(Instant::now() + REBUILD_BACKOFF);
                    continue;
                }
            }
        }
        match current.pump(&mut acc, &tx, &warned_full) {
            Ok(()) => {}
            Err(err) if err.code() == AUDCLNT_E_DEVICE_INVALIDATED => {
                engine = None;
                device_changes.fetch_add(1, Ordering::Relaxed);
                *last_error.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(wasapi_error("loopback capture", err));
                next_retry = Some(Instant::now() + REBUILD_BACKOFF);
            }
            Err(err) => {
                // Transient buffer error: report once, keep the engine.
                *last_error.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some(wasapi_error("loopback capture", err));
            }
        }
    }
    // Dropping `engine` releases the COM objects on this thread.
}

impl AudioCapture for LoopbackCapture {
    fn next_chunk(&mut self, timeout: Duration) -> Result<Option<AudioChunk>, PlatformError> {
        // A stored device error surfaces once, then the capture keeps
        // rebuilding in the background and the caller sees quiet time.
        if let Some(err) = self
            .last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            return Err(err);
        }
        match self.rx.recv_timeout(timeout) {
            Ok(chunk) => Ok(Some(chunk)),
            // The trait's contract: a timeout is silence, not an error.
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(PlatformError::Other(
                "loopback capture worker exited unexpectedly".into(),
            )),
        }
    }

    fn device_changes(&self) -> u64 {
        self.device_changes.load(Ordering::Relaxed)
    }
}

impl Drop for LoopbackCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // The worker notices within one 20 ms wait and exits on its own;
        // drop never joins it (never blocks on hardware). The channel
        // disconnects when the worker's sender dies, so a racing
        // `next_chunk` fails cleanly instead of hanging.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_mix_format_converts_to_s16_without_clipping() {
        assert_eq!(float_to_s16(0.0), 0);
        // Full scale maps onto full scale; the 32767 scale keeps the range
        // symmetric around zero.
        assert_eq!(float_to_s16(1.0), i16::MAX);
        assert_eq!(float_to_s16(-1.0), -i16::MAX);
        assert_eq!(
            float_to_s16(0.5),
            16_384,
            "0.5 * 32767 = 16383.5 rounds half away"
        );
        assert_eq!(
            float_to_s16(-0.25),
            -8_192,
            "-0.25 * 32767 = -8191.75 rounds away"
        );
        // WASAPI only promises [-1, 1], but a misbehaving source must
        // saturate instead of wrapping into the opposite polarity, and a
        // NaN must become silence instead of a loud glitch.
        assert_eq!(float_to_s16(4.0), i16::MAX);
        assert_eq!(float_to_s16(-4.0), i16::MIN);
        assert_eq!(float_to_s16(f32::NAN), 0);
    }

    #[test]
    fn channel_downmix_averages_pairs() {
        // Stereo passes through unchanged.
        assert_eq!(
            mix_to_stereo(&[0.1, 0.2, 0.3, 0.4], 2),
            vec![0.1, 0.2, 0.3, 0.4]
        );
        // Mono is duplicated to stereo.
        assert_eq!(mix_to_stereo(&[0.5, 0.25], 1), vec![0.5, 0.5, 0.25, 0.25]);
        // Four channels: the left pair (channels 0 and 2) and the right
        // pair (channels 1 and 3) are averaged per frame.
        assert_eq!(mix_to_stereo(&[1.0, 0.0, 0.5, 0.5], 4), vec![0.75, 0.25]);
        assert_eq!(
            mix_to_stereo(&[1.0, 0.0, 0.5, 0.5, 0.0, 1.0, 0.5, 0.5], 4),
            vec![0.75, 0.25, 0.25, 0.75]
        );
        // Six channels (5.1): even channels left, odd channels right.
        assert_eq!(
            mix_to_stereo(&[1.0, 0.0, 0.5, 0.5, 0.0, 0.0], 6),
            vec![0.5, 1.0 / 6.0]
        );
    }

    #[test]
    fn resample_linear_maps_the_rate() {
        // 44.1k -> 48k: 4410 frames become exactly 4800, the first samples
        // map onto the input's first samples, and a strictly increasing
        // ramp stays strictly increasing on both channels (no repeated or
        // folded samples).
        let frames_in = 4410;
        let mut input = Vec::with_capacity(frames_in * 2);
        for i in 0..frames_in as i16 {
            let s = i * 7; // 4409 * 7 = 30863: an in-range ramp for i16
            input.push(s);
            input.push(s);
        }
        let out = resample_linear(&input, 2, 44_100, 48_000);
        assert_eq!(out.len() / 2, input.len() / 2 * 48_000 / 44_100);
        assert_eq!(
            out.len() / 2,
            4800,
            "44.1k input must land on 4800 frames at 48k"
        );
        assert_eq!(
            &out[..2],
            &input[..2],
            "position 0 maps onto the first input samples"
        );
        for i in 1..out.len() / 2 {
            assert!(
                out[2 * i] > out[2 * i - 2],
                "left channel strictly monotonic"
            );
            assert!(
                out[2 * i + 1] > out[2 * i - 1],
                "right channel strictly monotonic"
            );
        }
        // Identity: 48k -> 48k returns the input untouched.
        let same = resample_linear(&input, 2, 48_000, 48_000);
        assert_eq!(same, input);
    }

    #[test]
    fn the_accumulator_resampler_carries_the_remainder_without_drift() {
        // A 44.1 kHz device feeding 10 ms periods (441 frames per packet):
        // per-packet truncation would lose a growing fraction of every
        // packet (up to a whole frame per packet - cumulative time
        // compression). The stateful resampler instead carries the
        // remainder, so the deficit against the exact output count stays
        // at exactly ONE output frame forever - linear interpolation needs
        // the frame after the last captured one, a constant one-frame
        // lookahead that never accumulates - and a strictly increasing
        // ramp stays a strictly increasing ramp across packet boundaries.
        let mut acc = FrameAccumulator::new(44_100);
        let packets = 10;
        let frames_per_packet = 441u64;
        let mut taken: Vec<i16> = Vec::new();
        for p in 0..packets {
            let mut packet = Vec::with_capacity((frames_per_packet * 2) as usize);
            for j in 0..frames_per_packet {
                let s = ((p * frames_per_packet + j) * 7) as i16; // in range
                packet.push(s);
                packet.push(s);
            }
            acc.offer(&packet, false, p + 1);
            while let Some(chunk) = acc.take_frame(0) {
                taken.extend_from_slice(&chunk.samples);
            }
            let produced = taken.len() / 2 + acc.pending_48k.len() / 2;
            assert_eq!(
                produced as u64,
                480 * (p + 1) - 1,
                "one output frame of lookahead at any boundary, never cumulative drift"
            );
        }
        // 10 * 441 = 4410 frames in: 4800 frames' worth of time, minus the
        // constant one-frame lookahead tail that shutdown drops.
        assert_eq!(
            taken.len() / 2 + acc.pending_48k.len() / 2,
            4799,
            "the shortfall stays at one frame across the whole stream"
        );
        for i in 1..taken.len() / 2 {
            assert!(
                taken[2 * i] > taken[2 * i - 2],
                "the left channel stays strictly monotonic across packets"
            );
        }
    }

    #[test]
    fn the_first_chunk_reports_silence_when_only_silence_arrived() {
        // The AND-accumulation starts from set: a capture that has only
        // heard silence reports its first chunk silent (the sender can
        // then skip the datagram instead of sending zeros).
        let mut acc = FrameAccumulator::new(48_000);
        acc.offer(&vec![0i16; 2 * 960 + 4], true, 1);
        let chunk = acc
            .take_frame(0)
            .expect("a full chunk after one silent packet");
        assert!(chunk.silent, "silence accumulates from a set start");
        assert!(
            chunk.samples.iter().all(|&s| s == 0),
            "the samples are zeros"
        );
        // One audible packet makes every chunk it contributed audible.
        acc.offer(&vec![5_000i16; 2 * 960], false, 2);
        let mut audible_chunks = 0;
        while let Some(chunk) = acc.take_frame(0) {
            assert!(!chunk.silent, "an audible packet makes its chunk audible");
            audible_chunks += 1;
        }
        assert!(audible_chunks >= 1, "the audible packet produced a chunk");
    }
}
