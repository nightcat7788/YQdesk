//! The audio codec abstraction: linear PCM frames in, wire payloads out.
//!
//! `yq-core` ships no codec of its own; the Opus implementation lives behind
//! the `opus` feature in the protocol lane's task. Tests and the bench use
//! [`crate::audio::fakes::FakeCodec`], whose payloads are content digests so
//! timing and counting never depend on a waveform.

use crate::protocol::AudioFormat;

/// Everything that can go wrong in the audio codec.
#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("encode failed: {0}")]
    Encode(String),
    #[error("decode failed: {0}")]
    Decode(String),
    #[error("codec configuration rejected: {0}")]
    Unsupported(String),
}

/// Turns linear PCM frames into wire payloads and back.
pub trait AudioCodec: Send {
    fn encode(&mut self, pcm: &[i16]) -> Result<Vec<u8>, AudioError>;
    /// An empty payload asks for packet loss concealment (Opus PLC); a
    /// failed decode also returns the previous frame's concealment instead
    /// of an `Err` that would end the audio stream.
    fn decode(&mut self, payload: &[u8]) -> Result<Vec<i16>, AudioError>;
    /// Decodes a forward-redundant (`FEATURE_AUDIO_RED`) copy of the previous
    /// Opus frame (`seq - 1`) to heal a single-packet drop before decoding the
    /// current frame.
    fn decode_redundant(&mut self, redundant_payload: &[u8]) -> Result<Vec<i16>, AudioError> {
        self.decode(redundant_payload)
    }
    fn format(&self) -> AudioFormat;
}
