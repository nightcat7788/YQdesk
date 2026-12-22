//! The `opus`-backed [`AudioCodec`], compiled only behind the `opus`
//! feature (libopus is built from source by CMake; gates on other targets
//! never build this file).
//!
//! The encoder runs `Application::Audio` at the announced format's rate and
//! channel count, at a hard constant bitrate capped at
//! [`AUDIO_BITRATE_MAX_BPS`] so a 20 ms frame cannot outgrow the datagram
//! packaging (variable bitrate overshoots — this crate's own cap run measured
//! 362 B on a first 20 ms frame at 96 kbps — and only CBR keeps the cap's
//! arithmetic true packet by packet). The decoder treats
//! three things as loss, per ruling R-2C-4: an empty payload (the caller's
//! "this datagram was lost"), a payload that fails to decode (corrupt or
//! lying bytes), and a payload whose frame does not fit the announced
//! format's buffer. All three come back as Opus's own packet-loss
//! concealment — a full frame synthesized from the decoder's state — never
//! as an `Err` that would end the audio stream.

use opus::{Application, Bitrate, Channels, Decoder, Encoder};

use crate::protocol::{AUDIO_CODEC_OPUS, AudioFormat};

use super::codec::{AudioCodec, AudioError};

/// The session's starting Opus bitrate: 64 kbps is about 160 B per 20 ms
/// stereo frame (the probe measured a 164 B mean), comfortably inside the
/// wire format's 255-byte payload bound.
pub const AUDIO_BITRATE_BPS: u32 = 64_000;

/// The codec configuration's bitrate cap: 96 kbps over a 20 ms frame is at
/// most 240 B — the reason [`crate::protocol::AUDIO_MAX_PAYLOAD`]'s 255 B
/// is enough and a datagram with both payloads stays under 525 B.
pub const AUDIO_BITRATE_MAX_BPS: u32 = 96_000;

/// The Opus codec: one encoder and one decoder for one announced format.
pub struct OpusCodec {
    enc: Encoder,
    dec: Decoder,
    format: AudioFormat,
    /// Scratch buffer for the encoder's packet, sized once: an Opus packet
    /// never exceeds 1275 bytes per 20 ms of audio, and a longer announced
    /// frame packs that many frames' worth.
    packet: Vec<u8>,
}

impl OpusCodec {
    /// Builds the codec for `format` at `bitrate_bps`.
    ///
    /// Rejects, as [`AudioError::Unsupported`], anything that would make
    /// the packaging lie: a format that is not Opus, a channel count Opus
    /// does not carry, a frame length that is not one of Opus's whole-ms
    /// frame durations (5/10/20/40/60 ms — the 2.5 ms frame is not
    /// representable in `frame_ms`), and a bitrate above
    /// [`AUDIO_BITRATE_MAX_BPS`] — the cap is what keeps a 20 ms packet at
    /// or under 240 B, inside the wire format's 255-byte payload bound.
    /// Sample rates Opus itself rejects come back as `Unsupported` through
    /// libopus's own error.
    pub fn new(format: AudioFormat, bitrate_bps: u32) -> Result<Self, AudioError> {
        if format.codec != AUDIO_CODEC_OPUS {
            return Err(AudioError::Unsupported(format!(
                "codec {} is not Opus (codec {})",
                format.codec, AUDIO_CODEC_OPUS
            )));
        }
        let channels = match format.channels {
            1 => Channels::Mono,
            2 => Channels::Stereo,
            other => {
                return Err(AudioError::Unsupported(format!(
                    "{other} channels is not an Opus stream"
                )));
            }
        };
        if !matches!(format.frame_ms, 5 | 10 | 20 | 40 | 60) {
            return Err(AudioError::Unsupported(format!(
                "{} ms is not one of Opus's whole-millisecond frame lengths (5/10/20/40/60)",
                format.frame_ms
            )));
        }
        if bitrate_bps == 0 || bitrate_bps > AUDIO_BITRATE_MAX_BPS {
            return Err(AudioError::Unsupported(format!(
                "bitrate {bitrate_bps} bps is outside 1..={AUDIO_BITRATE_MAX_BPS}: the cap is what \
                 keeps a 20 ms packet at or under 240 B, inside the wire format's 255 B payload bound"
            )));
        }
        let mut enc = Encoder::new(format.sample_rate, channels, Application::Audio)
            .map_err(|e| AudioError::Unsupported(format!("encoder for this format: {e}")))?;
        enc.set_bitrate(Bitrate::Bits(bitrate_bps as i32))
            .map_err(|e| AudioError::Unsupported(format!("bitrate {bitrate_bps}: {e}")))?;
        // Hard CBR: the payload bound is a property of the bitrate, not an
        // average. Variable bitrate overshoots on hard frames — this crate's
        // own cap run at 96 kbps produced 362 B on a first 20 ms frame, and
        // the plan's probe at 64 kbps peaked at 248 B the same way — and only
        // CBR keeps every packet at the cap's arithmetic (96 kbps ⇒ 240 B
        // per 20 ms).
        enc.set_vbr(false)
            .map_err(|e| AudioError::Unsupported(format!("constant bitrate: {e}")))?;
        let dec = Decoder::new(format.sample_rate, channels)
            .map_err(|e| AudioError::Unsupported(format!("decoder for this format: {e}")))?;
        let packet = vec![0u8; 1275 * format.frame_ms.div_ceil(20) as usize + 32];
        Ok(Self {
            enc,
            dec,
            format,
            packet,
        })
    }
}

impl AudioCodec for OpusCodec {
    fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>, AudioError> {
        let frame_samples = self.format.samples_per_frame() * self.format.channels as usize;
        if pcm.len() != frame_samples {
            return Err(AudioError::Encode(format!(
                "frame is {} samples, the format wants {frame_samples} ({ms} ms at {rate} Hz, \
                 {channels} channels)",
                pcm.len(),
                ms = self.format.frame_ms,
                rate = self.format.sample_rate,
                channels = self.format.channels,
            )));
        }
        let len = self
            .enc
            .encode(pcm, &mut self.packet)
            .map_err(|e| AudioError::Encode(e.to_string()))?;
        Ok(self.packet[..len].to_vec())
    }

    /// An empty payload is a lost datagram: Opus generates its own loss
    /// concealment from the decoder's state. A payload that fails to decode
    /// (corrupt bytes, or a frame that does not fit the announced format's
    /// buffer) conceals the same way instead of returning an `Err` that
    /// would end the audio stream — only a concealment that fails outright,
    /// which Opus does not do for a live decoder, is an error here.
    fn decode(&mut self, payload: &[u8]) -> Result<Vec<i16>, AudioError> {
        let frame_samples = self.format.samples_per_frame() * self.format.channels as usize;
        let mut out = vec![0i16; frame_samples];
        if self.dec.decode(payload, &mut out, false).is_err() {
            self.dec
                .decode(&[], &mut out, false)
                .map_err(|e| AudioError::Decode(e.to_string()))?;
        }
        // Whatever Opus left undecoded stays zero: the pipeline's frames
        // stay full-length so the sink's beat never shifts.
        Ok(out)
    }

    fn format(&self) -> AudioFormat {
        self.format
    }
}

#[cfg(all(test, feature = "opus"))]
mod tests {
    use super::*;

    /// The product wire format: 48 kHz, stereo, 20 ms, Opus.
    const FORMAT: AudioFormat = AudioFormat {
        sample_rate: 48_000,
        channels: 2,
        frame_ms: 20,
        codec: AUDIO_CODEC_OPUS,
    };

    /// One interleaved frame of 440 Hz sine at amplitude 8000 — the probe's
    /// signal, written into every channel.
    fn sine_frame(format: AudioFormat, frame_index: usize) -> Vec<i16> {
        let channels = format.channels as usize;
        let per_channel = format.samples_per_frame();
        let mut pcm = vec![0i16; per_channel * channels];
        for n in 0..per_channel {
            let t = (frame_index * per_channel + n) as f32 / format.sample_rate as f32;
            let s = ((t * 440.0 * std::f32::consts::TAU).sin() * 8000.0) as i16;
            for c in 0..channels {
                pcm[n * channels + c] = s;
            }
        }
        pcm
    }

    /// One second of 440 Hz sine, encoded and decoded frame by frame. Opus
    /// carries about 6.5 ms of algorithmic lookahead, so decoded samples
    /// lag the input and a sample-for-sample comparison is meaningless —
    /// the probe's criteria are the encoded size (mean ≤ 200 B at 64 kbps)
    /// and the decoded frame's energy above silence.
    #[test]
    fn round_trip_of_a_20ms_frame_keeps_energy() {
        let mut codec = OpusCodec::new(FORMAT, AUDIO_BITRATE_BPS).unwrap();
        let samples = FORMAT.samples_per_frame() * FORMAT.channels as usize;
        let mut total = 0usize;
        let mut loud = 0usize;
        for i in 0..50 {
            let pcm = sine_frame(FORMAT, i);
            let payload = codec.encode(&pcm).unwrap();
            total += payload.len();
            let out = codec.decode(&payload).unwrap();
            assert_eq!(out.len(), samples, "frame {i}: decoded a full frame");
            let rms = (out
                .iter()
                .map(|s| f64::from(*s) * f64::from(*s))
                .sum::<f64>()
                / out.len() as f64)
                .sqrt();
            if rms > 100.0 {
                loud += 1;
            }
        }
        assert!(
            total / 50 <= 200,
            "mean encoded size {} B exceeds the 200 B the probe measured",
            total / 50
        );
        assert!(
            loud >= 45,
            "decoded audio lost the sine: only {loud}/50 frames above the RMS threshold"
        );
    }

    /// R-2C-4's decoder side: a lost datagram is concealed by Opus's own
    /// PLC — `decode(&[])` answers a full frame, never an error — and a
    /// payload that will not decode conceals the same way instead of
    /// ending the stream.
    #[test]
    fn plc_fills_a_full_frame_after_a_loss() {
        let format = AudioFormat {
            sample_rate: 48_000,
            channels: 1,
            frame_ms: 20,
            codec: AUDIO_CODEC_OPUS,
        };
        let mut codec = OpusCodec::new(format, AUDIO_BITRATE_BPS).unwrap();
        let payload = codec
            .encode(&vec![1000i16; format.samples_per_frame()])
            .unwrap();
        let out = codec.decode(&payload).unwrap();
        assert_eq!(out.len(), format.samples_per_frame());
        let plc = codec.decode(&[]).unwrap();
        assert_eq!(plc.len(), format.samples_per_frame(), "PLC fills the frame");
        let concealed = codec.decode(&[0xff; 3]).unwrap();
        assert_eq!(
            concealed.len(),
            format.samples_per_frame(),
            "a corrupt payload conceals, not errors"
        );
    }

    /// 96 kbps is the configuration cap because a 20 ms frame at that rate
    /// stays inside the wire format's payload bound. Two hundred frames of
    /// sine — nothing oversized ever comes out.
    #[test]
    fn bitrate_cap_keeps_payloads_within_the_datagram_bound() {
        let mut codec = OpusCodec::new(FORMAT, AUDIO_BITRATE_MAX_BPS).unwrap();
        let mut max = 0usize;
        for i in 0..200 {
            let payload = codec.encode(&sine_frame(FORMAT, i)).unwrap();
            max = max.max(payload.len());
        }
        assert!(
            max <= crate::protocol::AUDIO_MAX_PAYLOAD,
            "largest 96 kbps payload {max} B exceeds the datagram payload bound"
        );
    }
}
