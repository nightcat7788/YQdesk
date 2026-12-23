//! In-process audio test fakes (`testutil`): a capture that delivers
//! synthetic frames on a nominal timeline, a sink that only records, and a
//! codec whose payload is a content digest. The audio chain's in-process
//! tests (sender, receiver, bench) run against these without a real device:
//! no window, no WASAPI, no hardware.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::audio::codec::{AudioCodec, AudioError};
use crate::clock::monotonic_ns;
use crate::platform::{AudioCapture, AudioChunk, AudioSink, PlatformError};
use crate::protocol::{AUDIO_CODEC_OPUS, AudioFormat};

/// Delivers `frames` chunks of `amplitude` samples in the constructed
/// format. The first [`AudioCapture::next_chunk`] call stamps the timeline
/// from [`monotonic_ns`] — so the setup time before the capture starts does
/// not shift the chain's latency numbers — and every chunk advances `t_ns`
/// by `frame_ms`. Constructed chunks return immediately; the fake never
/// sleeps while it still has data, and tests that want pacing pace their
/// own loop. An `amplitude` of 0 marks every chunk `silent` (the sender's
/// silent-chunk path needs exactly this); once the constructed frames are
/// used up, `next_chunk` waits out the caller's timeout before answering
/// `Ok(None)` — the trait's "waits at most `timeout`" contract, which is
/// what lets the sender's capture loop poll again at once after a quiet
/// answer instead of stacking a sleep of its own.
pub struct FakeAudioCapture {
    format: AudioFormat,
    total_frames: u32,
    delivered: u32,
    amplitude: i16,
    start_ns: Option<u64>,
}

impl FakeAudioCapture {
    pub fn new(format: AudioFormat, frames: u32, amplitude: i16) -> Self {
        Self {
            format,
            total_frames: frames,
            delivered: 0,
            amplitude,
            start_ns: None,
        }
    }
}

impl AudioCapture for FakeAudioCapture {
    fn next_chunk(&mut self, timeout: Duration) -> Result<Option<AudioChunk>, PlatformError> {
        if self.delivered >= self.total_frames {
            // The data ran out: honor the trait's wait — a real capture
            // spends its timeout listening for the device's event before
            // answering None, and the sender's loop relies on it (a None
            // that returns instantly would have to be paced by the loop,
            // doubling the wait on the silence→sound edge).
            std::thread::sleep(timeout);
            return Ok(None);
        }
        let frame_ns = u64::from(self.format.frame_ms) * 1_000_000;
        let start = *self.start_ns.get_or_insert_with(monotonic_ns);
        let t_ns = start + u64::from(self.delivered) * frame_ns;
        self.delivered += 1;
        let count = self.format.samples_per_frame() * usize::from(self.format.channels);
        Ok(Some(AudioChunk {
            samples: Arc::new(vec![self.amplitude; count]),
            sample_rate: self.format.sample_rate,
            channels: self.format.channels,
            t_ns,
            silent: self.amplitude == 0,
        }))
    }
}

/// A sink that accepts a frame and returns immediately, recording for every
/// write the `(due_ns, written_ns, sample_len)` triple — when the write was
/// entered and when it returned (near-equal here) plus the interleaved
/// sample count. `latency_ns` reports the construction value, so budget and
/// end-to-end tests can price a real sink's buffering without running one.
pub struct FakeAudioSink {
    latency_ns: u64,
    writes: Mutex<Vec<(u64, u64, usize)>>,
}

impl FakeAudioSink {
    pub fn new(latency_ns: u64) -> Self {
        Self {
            latency_ns,
            writes: Mutex::new(Vec::new()),
        }
    }

    /// The recorded writes, oldest first.
    pub fn written(&self) -> Vec<(u64, u64, usize)> {
        self.writes
            .lock()
            .expect("FakeAudioSink write log poisoned")
            .clone()
    }
}

impl AudioSink for FakeAudioSink {
    fn write(&mut self, samples: &[i16], _format: AudioFormat) -> Result<(), PlatformError> {
        let due_ns = monotonic_ns();
        let record = (due_ns, monotonic_ns(), samples.len());
        self.writes
            .lock()
            .expect("FakeAudioSink write log poisoned")
            .push(record);
        Ok(())
    }

    fn latency_ns(&mut self) -> u64 {
        self.latency_ns
    }
}

/// Lets a test keep a reading handle (`Arc<Mutex<FakeAudioSink>>`) while the
/// audio receiver owns the sink as a `Box<dyn AudioSink>` — the same house
/// pattern as [`crate::platform::Clipboard`]'s `Arc` impl.
impl AudioSink for Arc<Mutex<FakeAudioSink>> {
    fn write(&mut self, samples: &[i16], format: AudioFormat) -> Result<(), PlatformError> {
        let mut sink = self.lock().expect("FakeAudioSink lock poisoned");
        sink.write(samples, format)
    }

    fn latency_ns(&mut self) -> u64 {
        self.lock()
            .expect("FakeAudioSink lock poisoned")
            .latency_ns()
    }
}

/// A codec that never fails and carries no waveform: [`AudioCodec::encode`]
/// returns a 16-byte digest header (sample count plus an FNV-1a of the
/// samples) so tests can tell payloads apart, and [`AudioCodec::decode`]
/// fills an all-zero frame of the format's full length — the PLC call with
/// an empty payload decodes the same silence. Timing and counting tests do
/// not depend on the waveform.
pub struct FakeCodec;

impl AudioCodec for FakeCodec {
    fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>, AudioError> {
        // FNV-1a over the raw sample words; the digest only has to separate
        // payloads, not to be a real checksum.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for &sample in pcm {
            hash ^= u64::from(sample as u16);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        let mut out = Vec::with_capacity(16);
        out.extend_from_slice(&(pcm.len() as u64).to_le_bytes());
        out.extend_from_slice(&hash.to_le_bytes());
        Ok(out)
    }

    fn decode(&mut self, _payload: &[u8]) -> Result<Vec<i16>, AudioError> {
        let format = self.format();
        let count = format.samples_per_frame() * usize::from(format.channels);
        Ok(vec![0i16; count])
    }

    fn format(&self) -> AudioFormat {
        // The chain's operating format: 48 kHz stereo, 20 ms frames, Opus.
        AudioFormat {
            sample_rate: 48_000,
            channels: 2,
            frame_ms: 20,
            codec: AUDIO_CODEC_OPUS,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORMAT: AudioFormat = AudioFormat {
        sample_rate: 48_000,
        channels: 2,
        frame_ms: 20,
        codec: AUDIO_CODEC_OPUS,
    };

    #[test]
    fn fake_capture_delivers_the_expected_frames() {
        let mut capture = FakeAudioCapture::new(FORMAT, 5, 1_000);
        let timeout = Duration::from_secs(1);
        let frame_samples = FORMAT.samples_per_frame() * usize::from(FORMAT.channels);
        // The first chunk stamps the real monotonic timeline: its stamp must
        // sit on that timeline, contained between two reads of the same
        // clock. ("Non-zero" is not the property: `monotonic_ns()` can read
        // exactly 0 on its first call in a fresh process — the clock
        // origin's granularity — which flaked this test once under machine
        // load; being on the clock's own timeline is the property, and it
        // holds at zero too.)
        let clock_before = monotonic_ns();
        let first = capture
            .next_chunk(timeout)
            .expect("the fake capture never fails")
            .expect("the constructed frame must arrive");
        let clock_after = monotonic_ns();
        let first_t_ns = first.t_ns;
        assert!(
            clock_before <= first_t_ns && first_t_ns <= clock_after,
            "the first chunk stamps the real monotonic timeline \
             (clock {clock_before}..{clock_after}, stamp {first_t_ns})"
        );
        assert_eq!(
            first.samples.len(),
            frame_samples,
            "every chunk carries one full frame of interleaved samples"
        );
        assert_eq!(first.sample_rate, 48_000);
        assert_eq!(first.channels, 2);
        assert!(!first.silent, "a non-zero amplitude is not a silent chunk");
        assert!(first.samples.iter().all(|&s| s == 1_000));
        for i in 1..5u64 {
            let chunk = capture
                .next_chunk(timeout)
                .expect("the fake capture never fails")
                .expect("the constructed frame must arrive");
            assert_eq!(
                chunk.samples.len(),
                frame_samples,
                "every chunk carries one full frame of interleaved samples"
            );
            assert_eq!(chunk.sample_rate, 48_000);
            assert_eq!(chunk.channels, 2);
            assert!(!chunk.silent, "a non-zero amplitude is not a silent chunk");
            assert!(chunk.samples.iter().all(|&s| s == 1_000));
            assert_eq!(
                chunk.t_ns,
                first_t_ns + i * 20_000_000,
                "t_ns must advance by exactly frame_ms per chunk"
            );
        }
        assert!(
            capture
                .next_chunk(timeout)
                .expect("the fake capture never fails")
                .is_none(),
            "after the constructed frames the capture reports None"
        );
        assert_eq!(
            capture.device_changes(),
            0,
            "the fake never rebuilds for a device change"
        );
    }

    #[test]
    fn fake_sink_records_write_order() {
        let mut sink = FakeAudioSink::new(25_000_000);
        assert_eq!(
            sink.latency_ns(),
            25_000_000,
            "latency_ns reports the construction value"
        );
        let frame_samples = FORMAT.samples_per_frame() * usize::from(FORMAT.channels);
        let full_frame = vec![0i16; frame_samples];
        let half_frame = vec![0i16; FORMAT.samples_per_frame()];
        sink.write(&full_frame, FORMAT)
            .expect("the fake sink never fails");
        sink.write(&half_frame, FORMAT)
            .expect("the fake sink never fails");
        let writes = sink.written();
        assert_eq!(writes.len(), 2, "every write is recorded");
        assert_eq!(
            writes[0].2, frame_samples,
            "the interleaved sample count is recorded"
        );
        assert_eq!(writes[1].2, FORMAT.samples_per_frame());
        assert!(
            writes[0].0 <= writes[0].1,
            "written_ns is at or after due_ns"
        );
        assert!(writes[0].1 <= writes[1].0, "the records follow call order");
    }

    #[test]
    fn fake_codec_encodes_a_digest_and_decodes_silence() {
        let mut codec = FakeCodec;
        assert_eq!(
            codec.format(),
            FORMAT,
            "the fake codec speaks the chain's default format"
        );
        let frame_samples = FORMAT.samples_per_frame() * usize::from(FORMAT.channels);
        let loud = vec![100i16; frame_samples];
        let louder = vec![200i16; frame_samples];
        let payload = codec.encode(&loud).expect("the fake codec never fails");
        assert_eq!(payload.len(), 16, "encode returns a 16-byte digest header");
        let other = codec.encode(&louder).expect("the fake codec never fails");
        assert_ne!(payload, other, "the digest separates payloads");
        let frame = codec.decode(&payload).expect("the fake codec never fails");
        assert_eq!(frame.len(), frame_samples, "decode fills one full frame");
        assert!(frame.iter().all(|&s| s == 0), "decode is all-zero silence");
        assert_eq!(
            codec.decode(&[]).expect("the fake codec never fails"),
            frame,
            "an empty payload (PLC) decodes the same silent frame"
        );
    }

    /// The exhausted fake honors the caller's timeout — the trait contract
    /// ("waits at most `timeout`") is what lets the sender's capture loop
    /// poll again at once after a quiet answer without an extra sleep of
    /// its own (Task 5's review, SF-1).
    #[test]
    fn the_exhausted_fake_waits_out_its_timeout() {
        let mut capture = FakeAudioCapture::new(FORMAT, 1, 1_000);
        assert!(
            capture
                .next_chunk(Duration::from_secs(1))
                .expect("the fake capture never fails")
                .is_some(),
            "the constructed frame must arrive"
        );
        let started = std::time::Instant::now();
        assert!(
            capture
                .next_chunk(Duration::from_millis(40))
                .expect("the fake capture never fails")
                .is_none(),
            "after the constructed frames the capture reports None"
        );
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_millis(40),
            "the exhausted fake must wait out the caller's timeout, not answer instantly (waited {waited:?})"
        );
        assert!(
            waited < Duration::from_secs(2),
            "the exhausted fake must not wait beyond the timeout (waited {waited:?})"
        );
    }
}
