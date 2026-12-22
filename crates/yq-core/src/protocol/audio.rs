//! Audio types on the wire.
//!
//! This file grows with the protocol lane's audio task (fixed-layout audio
//! datagrams, display entries, the seven control variants); it currently
//! carries only the format descriptor every audio task shares.

use serde::{Deserialize, Serialize};

/// The codec id [`AudioFormat::codec`] carries when the payload is Opus.
pub const AUDIO_CODEC_OPUS: u8 = 0;

/// The format a capture produces, a codec consumes and a sink accepts:
/// `sample_rate` Hz, `channels` interleaved channels, `frame_ms` per frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u8,
    pub frame_ms: u8,
    pub codec: u8,
}

impl AudioFormat {
    /// Samples per channel in one frame: 48000 * 20 / 1000 = 960; the
    /// channel count never enters it.
    pub fn samples_per_frame(&self) -> usize {
        self.sample_rate as usize * self.frame_ms as usize / 1000
    }
}
