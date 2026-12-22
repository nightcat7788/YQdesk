//! The audio pipeline's shared pieces: the frame type every stage passes
//! around, the codec trait every implementation answers to, the Opus
//! implementation behind the `opus` feature, the test fakes behind
//! `testutil`, and the playout buffer. The sender and the receiver land in
//! their own tasks; each task adds its module declaration and the merge
//! keeps the sorted union.
//!
//! The session's audio format is fixed by the plan: Opus at 48 kHz in
//! [`AUDIO_FRAME_MS`] (20 ms) frames, 64 kbps to start, 96 kbps at most.
//! 20 ms is one of Opus's native frame lengths (2.5/5/10/20/40/60 ms) and
//! the compromise between latency and per-datagram overhead: 10 ms doubles
//! the header share at 100 datagrams a second, while 40/60 ms makes one
//! loss cost two or three syllables. 96 kbps is the cap because a 20 ms
//! frame at that rate stays within the wire format's 255-byte payload bound
//! ([`crate::protocol::AUDIO_MAX_PAYLOAD`]), keeping a datagram with both
//! payloads under its 525-byte cap. Redundancy is a property of the
//! packaging, not the codec: each datagram repeats the previous frame's
//! payload (ruling R-2C-4), and whatever a loss still takes is concealed by
//! Opus's own PLC — [`AudioCodec::decode`] with an empty payload.

pub mod codec;
#[cfg(feature = "testutil")]
pub mod fakes;
#[cfg(feature = "opus")]
pub mod opus;
pub mod playout;
pub mod recv;
pub mod sender;

/// One linear-PCM audio frame: interleaved samples, the frame's sequence
/// number, and its capture timestamp on the controlled side's
/// `monotonic_ns` timeline.
pub struct AudioFrame {
    pub seq: u32,
    pub t_ns: u64,
    pub pcm: Vec<i16>,
}

/// The frame length every pipeline stage agrees on, in milliseconds.
pub const AUDIO_FRAME_MS: u8 = 20;

pub use codec::{AudioCodec, AudioError};
#[cfg(feature = "opus")]
pub use opus::{AUDIO_BITRATE_BPS, AUDIO_BITRATE_MAX_BPS, OpusCodec};
