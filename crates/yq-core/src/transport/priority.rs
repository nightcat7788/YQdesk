//! Send-stream priority levels for one connection's streams.
//!
//! Only three levels exist — iroh warns that many distinct levels hurt
//! performance. Bigger numbers go out first, and a level only reorders this
//! side's own sending (facts-iroh.md Q2): input streams, the control stream
//! and video keyframes go ahead of the remaining video frames, which go
//! ahead of the clipboard.

use iroh::endpoint::SendStream;
use tracing::debug;

/// Input streams, the control stream and video keyframes.
pub const HIGH: i32 = 1;

/// iroh's default level: the remaining video frames.
pub const VIDEO: i32 = 0;

/// Clipboard streams.
pub const LOW: i32 = -1;

/// The priority for one video frame: a keyframe goes at [`HIGH`] so the
/// frame that restarts decoding on its own goes out ahead of the small
/// P-frames around it; every other frame stays at iroh's default [`VIDEO`].
pub fn for_frame(keyframe: bool) -> i32 {
    if keyframe { HIGH } else { VIDEO }
}

/// Sets the send priority of a freshly opened stream. A stream that is
/// already closed cannot be reprioritised, and that is fine — the level only
/// affects sending order — so it is logged and otherwise ignored.
pub fn apply(send: &SendStream, level: i32) {
    if let Err(e) = send.set_priority(level) {
        debug!(error = %e, level, "setting the stream priority failed; the stream is closed");
    }
}

#[test]
// The relation between the three constants is a compile-time fact; the
// assertion pins the rule this module exists for, so it stays.
#[allow(clippy::assertions_on_constants)]
fn keyframes_go_ahead_of_the_other_frames_and_clipboard_goes_last() {
    assert_eq!(for_frame(true), HIGH);
    assert_eq!(for_frame(false), VIDEO);
    assert!(HIGH > VIDEO && VIDEO > LOW);
}
