//! The audio pipeline: the codec abstraction, the decoded frame, and the
//! playout buffer now; the sender and the receiver land in their own tasks.
//! Each task adds its module declaration and the merge keeps the sorted
//! union.

pub mod codec;
#[cfg(feature = "testutil")]
pub mod fakes;
pub mod playout;

/// One decoded audio frame as it moves through the pipeline: the sender's
/// sequence number, its capture timestamp (on the controlled side's
/// monotonic timeline — the playout buffer converts it with the session's
/// clock offset), and the interleaved linear samples. The wire carries the
/// *encoded* payload; by the time a frame reaches the playout buffer the
/// codec has already been applied to it.
///
/// (Typed here from the plan's codec task so this lane compiles standalone;
/// the merge keeps one copy, exactly the Task-3 precedent with
/// [`crate::audio::codec::AudioCodec`].)
pub struct AudioFrame {
    pub seq: u32,
    pub t_ns: u64,
    pub pcm: Vec<i16>,
}

/// Every audio frame spans this many milliseconds: the capture side gathers
/// exactly one frame per datagram and the receiver's PLC fills exactly one
/// frame per missing slot.
pub const AUDIO_FRAME_MS: u8 = 20;
