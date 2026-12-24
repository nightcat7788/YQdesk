//! Shared-mode WASAPI playback on the [`AudioSink`] trait: the controller's
//! received audio stream, written onto the default render endpoint.
//!
//! Conversion: callers deal in s16 linear PCM on the wire's operating
//! format (48 kHz stereo, [`AudioFormat`]); the sink converts to the
//! device's float32 mix format itself - resampling any other input rate
//! linearly (the same conversion discipline the capture side uses), folding
//! or expanding the channel count, and scaling s16 to float32.
//!
//! Render buffer budget: the client is event-driven with a one-cycle beat -
//! each [`AudioSink::write`] call carries one 20 ms frame and loops on
//! `GetCurrentPadding`, waiting on the device event with a 20 ms timeout
//! until the buffer has room for the frame; a write that has not been
//! accepted within one second is a typed error, never an unbounded wait
//! (audio never stalls the pipeline it feeds). The client's buffer holds
//! two 20 ms cycles so a scheduling hiccup between writes never underflows
//! the device; the depth actually buffered oscillates between one and two
//! cycles as each write lands and the device drains it, so
//! [`AudioSink::latency_ns`] - which reads the real `GetCurrentPadding`
//! depth, not the nominal buffer size - reports roughly 20 to 40 ms.
//!
//! Threading: the `write` calls block on the device's beat by contract
//! (about one frame per call); the caller runs the sink on its own thread
//! like every blocking device work in this crate. The COM calls check every
//! `HRESULT`: a device lost under the client is
//! [`PlatformError::DeviceLost`], anything else [`PlatformError::Other`].

use std::ptr;
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{
    AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use yq_core::platform::{AudioSink, PlatformError};
use yq_core::protocol::AudioFormat;

use crate::audio_capture::{EventHandle, MixFormat, mix_to_stereo, wasapi_error};

/// How often [`WasapiSink`] checks whether Windows' default render endpoint
/// changed (e.g. headphones plugged in or switched in Sound settings).
const DEVICE_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// The render client's buffer, in hundred-nanosecond units (the i64
/// `REFERENCE_TIME` `Initialize` takes): two 20 ms cycles, so a scheduling
/// hiccup between beats never underflows the device.
const SINK_BUFFER_HNS: i64 = 400_000;

/// The fallback poll: the plan's 20 ms event-wait timeout - the device
/// event fires per period while it drains, the timeout keeps a stalled
/// event from hanging a write past its deadline check.
const EVENT_WAIT_MS: u32 = 20;

/// How long a single `write` may wait for the buffer to accept its frame
/// before it is a typed error: fifty beats' worth, far above anything a
/// healthy device beat produces.
const WRITE_DEADLINE: Duration = Duration::from_secs(1);

/// s16 to float32, the exact inverse of the capture side's conversion: the
/// 32767 scale keeps the mapping symmetric and lossless within the range.
fn s16_to_float(samples: &[i16]) -> Vec<f32> {
    samples.iter().map(|&s| f32::from(s) / 32_767.0).collect()
}

/// Input samples at `in_channels` (one, two or the mix format's count) to
/// `out_channels`: channel counts above two are folded to a stereo pair
/// first (the capture side's pair averaging), then the pair is spread onto
/// the mix layout - even channels carry the left sample, odd ones the
/// right. Same-count input passes through untouched.
fn convert_channels(input: &[f32], in_channels: usize, out_channels: usize) -> Vec<f32> {
    if in_channels == out_channels || in_channels == 0 || out_channels == 0 {
        return input.to_vec();
    }
    let stereo = match in_channels {
        1 => {
            let mut out = Vec::with_capacity(input.len() * 2);
            for &sample in input {
                out.push(sample);
                out.push(sample);
            }
            out
        }
        2 => input.to_vec(),
        _ => mix_to_stereo(input, in_channels),
    };
    let frames = stereo.len() / 2;
    let mut out = Vec::with_capacity(frames * out_channels);
    let pairs = stereo.as_chunks::<2>().0;
    match out_channels {
        1 => {
            for frame in pairs {
                out.push((frame[0] + frame[1]) / 2.0);
            }
        }
        2 => out = stereo,
        _ => {
            for frame in pairs {
                for c in 0..out_channels {
                    out.push(if c % 2 == 0 { frame[0] } else { frame[1] });
                }
            }
        }
    }
    out
}

/// Stateful linear resampler that carries a 1-frame tail across `write()`
/// boundaries so non-matching sample rates (e.g. 48 kHz wire -> 44.1/96 kHz
/// endpoint) interpolate seamlessly with zero boundary clicks or drift.
struct SinkResampler {
    in_rate: u32,
    out_rate: u32,
    channels: usize,
    buf: Vec<i16>,
    base_in: u64,
    out_index: u64,
}

impl SinkResampler {
    fn new(in_rate: u32, out_rate: u32, channels: usize) -> Self {
        Self {
            in_rate: in_rate.max(1),
            out_rate: out_rate.max(1),
            channels: channels.max(1),
            buf: Vec::new(),
            base_in: 0,
            out_index: 0,
        }
    }

    fn matches(&self, in_rate: u32, out_rate: u32, channels: usize) -> bool {
        self.in_rate == in_rate.max(1)
            && self.out_rate == out_rate.max(1)
            && self.channels == channels.max(1)
    }

    fn push(&mut self, samples: &[i16]) -> Vec<i16> {
        let ch = self.channels;
        let usable = (samples.len() / ch) * ch;
        if usable == 0 {
            return Vec::new();
        }
        self.buf.extend_from_slice(&samples[..usable]);
        let in_frames = (self.buf.len() / ch) as u64;
        if in_frames < 2 {
            return Vec::new();
        }
        let est_out = ((usable / ch) as u128 * u128::from(self.out_rate) / u128::from(self.in_rate))
            as usize
            + 2;
        let mut out = Vec::with_capacity(est_out * ch);
        loop {
            let num = u128::from(self.out_index) * u128::from(self.in_rate);
            let k = (num / u128::from(self.out_rate)) as u64;
            if k < self.base_in {
                self.out_index += 1;
                continue;
            }
            let rel = k - self.base_in;
            if rel + 1 >= in_frames {
                break;
            }
            let frac = (num % u128::from(self.out_rate)) as f32 / u128::from(self.out_rate) as f32;
            let i0 = rel as usize * ch;
            let i1 = (rel as usize + 1) * ch;
            for c in 0..ch {
                let x0 = f32::from(self.buf[i0 + c]);
                let x1 = f32::from(self.buf[i1 + c]);
                out.push((x0 + (x1 - x0) * frac).round() as i16);
            }
            self.out_index += 1;
        }
        let next_pos = (u128::from(self.out_index) * u128::from(self.in_rate)
            / u128::from(self.out_rate)) as u64;
        let drop_frames = next_pos.saturating_sub(self.base_in).min(in_frames) as usize;
        if drop_frames > 0 {
            self.buf.drain(..drop_frames * ch);
            self.base_in += drop_frames as u64;
        }
        out
    }
}

struct OpenedEndpoint {
    client: IAudioClient,
    render: IAudioRenderClient,
    event: EventHandle,
    mix_rate: u32,
    mix_channels: usize,
    buffer_frames: u32,
    device_id: String,
}

fn default_render_endpoint_id(enumerator: &IMMDeviceEnumerator) -> Result<String, PlatformError> {
    // SAFETY: reads default render endpoint id and frees the CoTaskMem string
    // unconditionally before returning.
    unsafe {
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|err| wasapi_error("sink default endpoint", err))?;
        let id = device
            .GetId()
            .map_err(|err| wasapi_error("sink device id", err))?;
        let id_str = id.to_string();
        CoTaskMemFree(Some(id.0.cast()));
        id_str.map_err(|err| PlatformError::Other(format!("sink device id: {err}")))
    }
}

fn open_render_endpoint(enumerator: &IMMDeviceEnumerator) -> Result<OpenedEndpoint, PlatformError> {
    // SAFETY: plain COM construction and allocation handoffs; every HRESULT is
    // checked and mapped onto a typed error, the format allocation is freed on
    // every path by `MixFormat`, the endpoint id string by `CoTaskMemFree`, the
    // event handle by `EventHandle`, and COM interfaces by their RAII wrappers.
    unsafe {
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|err| wasapi_error("sink default endpoint", err))?;
        let id = device
            .GetId()
            .map_err(|err| wasapi_error("sink device id", err))?;
        let id_str = id.to_string();
        CoTaskMemFree(Some(id.0.cast()));
        let device_id =
            id_str.map_err(|err| PlatformError::Other(format!("sink device id: {err}")))?;
        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, Some(ptr::null()))
            .map_err(|err| wasapi_error("sink activate", err))?;
        let fmt = MixFormat::new(
            client
                .GetMixFormat()
                .map_err(|err| wasapi_error("sink mix format", err))?,
        );
        let Some((mix_rate, mix_channels)) = fmt.info() else {
            return Err(PlatformError::Unsupported(
                "sink: the mix format is not IEEE float32".into(),
            ));
        };
        let event = EventHandle::new_auto_reset().map_err(|err| wasapi_error("sink event", err))?;
        // Initialize MUST precede SetEventHandle per WASAPI specification.
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                SINK_BUFFER_HNS,
                0,
                fmt.as_ptr(),
                None,
            )
            .map_err(|err| wasapi_error("sink initialize", err))?;
        client
            .SetEventHandle(event.raw())
            .map_err(|err| wasapi_error("sink event handle", err))?;
        let render: IAudioRenderClient = client
            .GetService()
            .map_err(|err| wasapi_error("sink render service", err))?;
        let buffer_frames = client
            .GetBufferSize()
            .map_err(|err| wasapi_error("sink buffer size", err))?;
        client
            .Start()
            .map_err(|err| wasapi_error("sink start", err))?;
        Ok(OpenedEndpoint {
            client,
            render,
            event,
            mix_rate,
            mix_channels,
            buffer_frames,
            device_id,
        })
    }
}

/// The sink: the WASAPI client set plus the mix format it converts into.
pub struct WasapiSink {
    enumerator: IMMDeviceEnumerator,
    client: IAudioClient,
    render: IAudioRenderClient,
    event: EventHandle,
    /// The mix format's rate and channel count every write converts into.
    mix_rate: u32,
    mix_channels: usize,
    /// The client buffer's total size, in frames.
    buffer_frames: u32,
    /// Endpoint id of the active render client; compared every 1 s so
    /// headphone plug/unplug switches endpoints seamlessly.
    device_id: String,
    last_device_poll: Instant,
    /// Stateful cross-frame resampler used when wire rate != `mix_rate`.
    resampler: Option<SinkResampler>,
}

// SAFETY: the WASAPI enumerator, render client and its render child are agile
// (free-threaded) COM objects created in the MTA, and the event is a
// kernel HANDLE valid process-wide: no field is bound to a thread or
// apartment, so moving the sink between threads is sound (the receiver
// task owns it on one thread; `ensure_mta` re-joins any caller).
unsafe impl Send for WasapiSink {}

impl WasapiSink {
    /// Opens the default render endpoint in shared mode, event-driven, and
    /// starts it (the device beat begins at once; an idle sink simply plays
    /// out its buffer and then silence, exactly like any idle player).
    pub fn new() -> Result<Self, PlatformError> {
        crate::encoder::ensure_mta();
        let enumerator: IMMDeviceEnumerator = unsafe {
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|err| wasapi_error("sink enumerator", err))?
        };
        let ep = open_render_endpoint(&enumerator)?;
        Ok(Self {
            enumerator,
            client: ep.client,
            render: ep.render,
            event: ep.event,
            mix_rate: ep.mix_rate,
            mix_channels: ep.mix_channels,
            buffer_frames: ep.buffer_frames,
            device_id: ep.device_id,
            last_device_poll: Instant::now(),
            resampler: None,
        })
    }

    fn reopen_endpoint(&mut self) -> Result<(), PlatformError> {
        let ep = open_render_endpoint(&self.enumerator)?;
        // Stop the old client cleanly before releasing it.
        unsafe {
            let _ = self.client.Stop();
        }
        self.client = ep.client;
        self.render = ep.render;
        self.event = ep.event;
        self.mix_rate = ep.mix_rate;
        self.mix_channels = ep.mix_channels;
        self.buffer_frames = ep.buffer_frames;
        self.device_id = ep.device_id;
        self.last_device_poll = Instant::now();
        self.resampler = None;
        Ok(())
    }

    fn maybe_switch_default_endpoint(&mut self) {
        if self.last_device_poll.elapsed() < DEVICE_POLL_INTERVAL {
            return;
        }
        self.last_device_poll = Instant::now();
        match default_render_endpoint_id(&self.enumerator) {
            Ok(current_id) if current_id != self.device_id => {
                tracing::info!(
                    old = %self.device_id,
                    new = %current_id,
                    "sink: default render endpoint changed; switching seamlessly"
                );
                if let Err(err) = self.reopen_endpoint() {
                    tracing::warn!(error = %err, "sink: failed to switch to new default endpoint");
                }
            }
            Ok(_) => {}
            Err(err) => {
                tracing::debug!(error = %err, "sink: default endpoint poll failed");
            }
        }
    }

    /// Converts one wire frame to the mix format: resample to the mix rate
    /// first (statefully carrying 1 tail frame across calls), then channel
    /// layout, then s16 to float32.
    fn convert_to_mix(&mut self, samples: &[i16], format: AudioFormat) -> Vec<f32> {
        let in_channels = usize::from(format.channels).max(1);
        let resampled;
        let at_rate: &[i16] = if format.sample_rate == self.mix_rate {
            self.resampler = None;
            samples
        } else {
            let needs_new = !self
                .resampler
                .as_ref()
                .is_some_and(|r| r.matches(format.sample_rate, self.mix_rate, in_channels));
            if needs_new {
                self.resampler = Some(SinkResampler::new(
                    format.sample_rate,
                    self.mix_rate,
                    in_channels,
                ));
            }
            resampled = self
                .resampler
                .as_mut()
                .expect("resampler initialized above")
                .push(samples);
            &resampled
        };
        let floats = s16_to_float(at_rate);
        if in_channels == self.mix_channels {
            floats
        } else {
            convert_channels(&floats, in_channels, self.mix_channels)
        }
    }

    fn write_converted(&self, mix: &[f32]) -> Result<(), windows::core::Error> {
        let channels = self.mix_channels.max(1);
        let total_frames = mix.len() / channels;
        if total_frames == 0 || self.buffer_frames == 0 {
            return Ok(());
        }
        let started = Instant::now();
        let mut written_frames = 0usize;
        while written_frames < total_frames {
            // SAFETY: a WASAPI buffer call with no raw pointer in or out.
            let padding = unsafe { self.client.GetCurrentPadding() }?;
            let avail = self.buffer_frames.saturating_sub(padding) as usize;
            let remaining = total_frames - written_frames;
            let chunk_frames = remaining.min(avail);
            if chunk_frames > 0 {
                let chunk_u32 = chunk_frames as u32;
                let sample_offset = written_frames * channels;
                let copy_bytes = chunk_frames * channels * std::mem::size_of::<f32>();
                // SAFETY: `GetBuffer(chunk_u32)` hands over `chunk_frames * channels`
                // float32 samples (`copy_bytes` bytes); `sample_offset + chunk_frames * channels <= mix.len()`.
                unsafe {
                    let buf = self.render.GetBuffer(chunk_u32)?;
                    if buf.is_null() {
                        return Err(windows::core::Error::from(
                            windows::Win32::Foundation::E_POINTER,
                        ));
                    }
                    ptr::copy_nonoverlapping(
                        mix.as_ptr().add(sample_offset).cast::<u8>(),
                        buf,
                        copy_bytes,
                    );
                    self.render.ReleaseBuffer(chunk_u32, 0)?;
                }
                written_frames += chunk_frames;
                continue;
            }
            if started.elapsed() > WRITE_DEADLINE {
                return Err(windows::core::Error::from(
                    windows::Win32::Foundation::E_ABORT,
                ));
            }
            self.event.wait(EVENT_WAIT_MS);
        }
        Ok(())
    }
}

impl AudioSink for WasapiSink {
    /// Writes one frame: a blocking write on the device's beat, about
    /// `frame_ms` long while the device keeps up.
    fn write(&mut self, samples: &[i16], format: AudioFormat) -> Result<(), PlatformError> {
        crate::encoder::ensure_mta();
        if samples.is_empty() {
            return Ok(());
        }
        self.maybe_switch_default_endpoint();

        let mix = self.convert_to_mix(samples, format);
        match self.write_converted(&mix) {
            Ok(()) => Ok(()),
            Err(err) if err.code() == AUDCLNT_E_DEVICE_INVALIDATED => {
                tracing::info!("sink: active render endpoint invalidated; switching to default");
                if self.reopen_endpoint().is_ok() {
                    let retry_mix = self.convert_to_mix(samples, format);
                    self.write_converted(&retry_mix)
                        .map_err(|retry_err| wasapi_error("sink write retry", retry_err))
                } else {
                    Err(wasapi_error("sink write", err))
                }
            }
            Err(err) if err.code() == windows::Win32::Foundation::E_ABORT => Err(
                PlatformError::Other("sink: the render buffer did not drain within 1 s".into()),
            ),
            Err(err) => Err(wasapi_error("sink write", err)),
        }
    }

    /// The sink's real buffered depth, ns: what the device still holds to
    /// play, read from `GetCurrentPadding`. The depth oscillates between
    /// one and two 20 ms cycles as each write lands and the device drains
    /// it, so expect roughly 20 to 40 ms here; the nominal buffer size is
    /// two cycles.
    fn latency_ns(&mut self) -> u64 {
        crate::encoder::ensure_mta();
        match unsafe { self.client.GetCurrentPadding() } {
            Ok(padding) => u64::from(padding) * 1_000_000_000 / u64::from(self.mix_rate.max(1)),
            Err(err) => {
                tracing::warn!("sink padding: {err}");
                0
            }
        }
    }
}

impl Drop for WasapiSink {
    fn drop(&mut self) {
        // Best effort: an already-dead client has nothing left to stop.
        // SAFETY: called once, on whichever thread owns the sink last.
        unsafe {
            if let Err(err) = self.client.Stop() {
                tracing::debug!("sink stop: {err}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s16_converts_losslessly_to_float_and_back() {
        assert_eq!(s16_to_float(&[0])[0], 0.0);
        assert_eq!(s16_to_float(&[32_767])[0], 1.0);
        assert_eq!(s16_to_float(&[-32_767])[0], -1.0);
        assert_eq!(s16_to_float(&[-32_768])[0], -32_768.0 / 32_767.0);
        // The capture side's scale (32767) maps the float back onto the
        // same sample word: the pair is a round trip within rounding.
        for s in [-32_768i16, -1000, 0, 1000, 32_767] {
            let f = s16_to_float(&[s])[0];
            assert_eq!((f * 32_767.0).round() as i16, s, "round trip on {s}");
        }
    }

    #[test]
    fn channel_conversion_maps_stereo_onto_the_mix_layout() {
        // Same count: passthrough.
        assert_eq!(
            convert_channels(&[0.1, 0.2, 0.3, 0.4], 2, 2),
            vec![0.1, 0.2, 0.3, 0.4]
        );
        // Mono input onto stereo: duplicated to both sides.
        assert_eq!(
            convert_channels(&[0.5, 0.25], 1, 2),
            vec![0.5, 0.5, 0.25, 0.25]
        );
        // Stereo onto mono: the pair averages into one sample per frame
        // (0.25/0.75 keep the arithmetic exact in f32).
        assert_eq!(
            convert_channels(&[0.25, 0.75, 0.0, 0.5], 2, 1),
            vec![0.5, 0.25]
        );
        // Stereo onto a six-channel mix: even channels carry the left
        // sample, odd ones the right.
        assert_eq!(
            convert_channels(&[1.0, 0.0, 0.5, 0.25], 2, 6),
            vec![
                1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.5, 0.25, 0.5, 0.25, 0.5, 0.25
            ]
        );
        // A four-channel input folds through the capture side's pair
        // averaging before landing on stereo.
        assert_eq!(
            convert_channels(&[1.0, 0.0, 0.5, 0.5], 4, 2),
            vec![0.75, 0.25]
        );
    }

    #[test]
    fn wire_frames_resample_onto_a_non_48k_mix_rate() {
        // 48 kHz wire frames onto a 44.1 kHz mix: 960 frames at 48k is exactly
        // 882 frames at 44.1k.
        let input = vec![100i16; 960 * 2]; // one 20 ms stereo frame at 48 kHz
        let mut r = SinkResampler::new(48_000, 44_100, 2);
        let out = r.push(&input);
        assert_eq!(out.len() / 2, 960 * 44_100 / 48_000, "882 frames at 44.1k");
    }

    #[test]
    fn stateful_resampler_is_seamless_across_20ms_boundaries() {
        // Feed a 48 kHz stereo ramp as two 20 ms chunks vs one 40 ms chunk into
        // a 96 kHz resampler (and a 44.1 kHz -> 48 kHz resampler): carrying the
        // 1-frame tail across write() calls must produce bit-identical output.
        for (from, to, chunk_frames) in [(48_000u32, 96_000u32, 960usize), (44_100, 48_000, 882)] {
            let mut full = Vec::with_capacity(chunk_frames * 2 * 2);
            for i in 0..(chunk_frames * 2) {
                let l = ((i as f32 * 0.05).sin() * 12_000.0) as i16;
                let r = ((i as f32 * 0.07).cos() * 12_000.0) as i16;
                full.push(l);
                full.push(r);
            }
            let mut one_shot = SinkResampler::new(from, to, 2);
            let expected = one_shot.push(&full);

            let mut chunked = SinkResampler::new(from, to, 2);
            let split = chunk_frames * 2;
            let mut actual = chunked.push(&full[..split]);
            actual.extend_from_slice(&chunked.push(&full[split..]));

            assert_eq!(
                actual, expected,
                "chunked resampling {from}->{to} must match continuous stream seamlessly"
            );
        }
    }
}
