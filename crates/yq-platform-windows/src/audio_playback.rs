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
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, IAudioClient, IAudioRenderClient,
    IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use yq_core::platform::{AudioSink, PlatformError};
use yq_core::protocol::AudioFormat;

use crate::audio_capture::{EventHandle, MixFormat, mix_to_stereo, resample_linear, wasapi_error};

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

/// The sink: the WASAPI client set plus the mix format it converts into.
pub struct WasapiSink {
    client: IAudioClient,
    render: IAudioRenderClient,
    event: EventHandle,
    /// The mix format's rate and channel count every write converts into.
    mix_rate: u32,
    mix_channels: usize,
    /// The client buffer's total size, in frames.
    buffer_frames: u32,
}

// SAFETY: the WASAPI render client and its render child are agile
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
        // SAFETY: plain COM construction and allocation handoffs; every
        // HRESULT is checked and mapped onto a typed error, the format
        // allocation is freed on every path by its guard, the event handle
        // by its owner type, and the interfaces are released by their RAII
        // wrappers on drop.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                    .map_err(|err| wasapi_error("sink enumerator", err))?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|err| wasapi_error("sink default endpoint", err))?;
            let client: IAudioClient = device
                .Activate(CLSCTX_ALL, Some(ptr::null()))
                .map_err(|err| wasapi_error("sink activate", err))?;
            // The guard frees the format on every path below - the setup
            // calls' failure modes would otherwise leak it.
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
            // Auto-reset event: one beat per signal (owned, closed on drop).
            let event =
                EventHandle::new_auto_reset().map_err(|err| wasapi_error("sink event", err))?;
            // EVENTCALLBACK demands the handle before Initialize.
            client
                .SetEventHandle(event.raw())
                .map_err(|err| wasapi_error("sink event handle", err))?;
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
            let render: IAudioRenderClient = client
                .GetService()
                .map_err(|err| wasapi_error("sink render service", err))?;
            let buffer_frames = client
                .GetBufferSize()
                .map_err(|err| wasapi_error("sink buffer size", err))?;
            client
                .Start()
                .map_err(|err| wasapi_error("sink start", err))?;
            Ok(Self {
                client,
                render,
                event,
                mix_rate,
                mix_channels,
                buffer_frames,
            })
        }
    }

    /// Converts one wire frame to the mix format: resample to the mix rate
    /// first (the resampler works in s16), then channel layout, then s16
    /// to float32.
    fn convert_to_mix(&self, samples: &[i16], format: AudioFormat) -> Vec<f32> {
        let in_channels = usize::from(format.channels).max(1);
        let at_rate = if format.sample_rate == self.mix_rate {
            samples.to_vec()
        } else {
            resample_linear(samples, in_channels, format.sample_rate, self.mix_rate)
        };
        let floats = s16_to_float(&at_rate);
        convert_channels(&floats, in_channels, self.mix_channels)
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
        let mix = self.convert_to_mix(samples, format);
        let out_frames = (mix.len() / self.mix_channels.max(1)) as u32;
        if out_frames == 0 {
            return Ok(());
        }
        let started = Instant::now();
        loop {
            // SAFETY: a WASAPI buffer call with no raw pointer in or out.
            let padding = unsafe { self.client.GetCurrentPadding() }
                .map_err(|err| wasapi_error("sink padding", err))?;
            if self.buffer_frames.saturating_sub(padding) >= out_frames {
                // SAFETY: `GetBuffer` hands over `out_frames` frames of
                // float32 (the mix format we initialized with promises
                // four bytes per sample); the copy writes exactly that many
                // bytes and `ReleaseBuffer` commits them.
                unsafe {
                    let buf = self
                        .render
                        .GetBuffer(out_frames)
                        .map_err(|err| wasapi_error("sink get buffer", err))?;
                    if buf.is_null() {
                        return Err(PlatformError::Other("sink: null render buffer".into()));
                    }
                    ptr::copy_nonoverlapping(
                        mix.as_ptr().cast::<u8>(),
                        buf,
                        mix.len() * std::mem::size_of::<f32>(),
                    );
                    self.render
                        .ReleaseBuffer(out_frames, 0)
                        .map_err(|err| wasapi_error("sink release buffer", err))?;
                }
                return Ok(());
            }
            if started.elapsed() > WRITE_DEADLINE {
                return Err(PlatformError::Other(
                    "sink: the render buffer did not drain within 1 s".into(),
                ));
            }
            // The device event fires per period while the buffer drains;
            // the 20 ms timeout keeps the deadline check honest even when
            // it does not.
            self.event.wait(EVENT_WAIT_MS);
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
        // 48 kHz wire frames onto a 44.1 kHz mix: the interleaved length
        // scales by the rate ratio, floor per call, and the sink keeps
        // exact frame counts in its own buffer loop.
        let input = vec![100i16; 960 * 2]; // one 20 ms stereo frame at 48 kHz
        let out = resample_linear(&input, 2, 48_000, 44_100);
        assert_eq!(out.len() / 2, 960 * 44_100 / 48_000, "882 frames at 44.1k");
        // Identity: a 48 kHz mix rate hands the samples through.
        let same = resample_linear(&input, 2, 48_000, 48_000);
        assert_eq!(same, input);
    }
}
