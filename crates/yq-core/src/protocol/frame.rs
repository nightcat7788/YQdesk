//! The frozen 27-byte frame header carried in front of every video payload.

use serde::{Deserialize, Serialize};

use super::wire::{WireError, decode, encode};

pub const FRAME_HEADER_LEN: usize = 27;

pub const FLAG_KEYFRAME: u8 = 1;
/// Cached pixels re-encoded for quality or recovery, even when sent as a keyframe.
pub const FLAG_STATIC_REFINE: u8 = 1 << 1;

/// Maximum allowed video frame payload size on the wire (16 MiB).
pub const MAX_VIDEO_FRAME_BYTES: u32 = 16 * 1024 * 1024;

/// Maximum allowed video frame width or height in pixels.
pub const MAX_VIDEO_FRAME_DIM: u16 = 8192;

/// Initial streaming buffer reservation cap (64 KiB) before bytes arrive.
pub const VIDEO_PAYLOAD_STREAM_INIT_CAP: usize = 64 * 1024;

/// Layout on the wire (little endian, fixed width, field order is declaration order):
/// `seq:u64 | capture_ns:u64 | codec:u8 | flags:u8 | display_id:u8 | width:u16 | height:u16 | payload_len:u32`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameHeader {
    pub seq: u64,
    pub capture_ns: u64,
    pub codec: u8,
    pub flags: u8,
    pub display_id: u8,
    pub width: u16,
    pub height: u16,
    pub payload_len: u32,
}

impl FrameHeader {
    pub fn is_keyframe(&self) -> bool {
        self.flags & FLAG_KEYFRAME != 0
    }

    /// Validates untrusted video header bounds before accepting or allocating
    /// payload buffers (`payload_len <= 16 MiB` and `1..=8192` dimensions).
    pub fn validate_video_bounds(&self) -> Result<(), &'static str> {
        if self.payload_len > MAX_VIDEO_FRAME_BYTES {
            return Err("frame payload_len exceeds MAX_VIDEO_FRAME_BYTES (16 MiB)");
        }
        if self.width == 0
            || self.height == 0
            || self.width > MAX_VIDEO_FRAME_DIM
            || self.height > MAX_VIDEO_FRAME_DIM
        {
            return Err("frame dimensions out of bounds (1..=8192)");
        }
        Ok(())
    }

    /// Encodes to exactly [`FRAME_HEADER_LEN`] bytes. The layout is frozen;
    /// changing it is a protocol change.
    pub fn encode(&self) -> [u8; FRAME_HEADER_LEN] {
        // FrameHeader is fixed-width primitives only; keep the frozen-layout
        // guard without panicking on a wire path (layout drift is pinned by
        // `frame_header_layout_is_frozen` and extreme-value tests).
        let mut out = [0u8; FRAME_HEADER_LEN];
        match encode(self) {
            Ok(bytes) if bytes.len() == FRAME_HEADER_LEN => out.copy_from_slice(&bytes),
            other => tracing::warn!(
                encoded = other.is_ok(),
                "FrameHeader encode fell off the frozen layout; writing a zeroed header"
            ),
        }
        out
    }

    /// Decodes exactly [`FRAME_HEADER_LEN`] bytes; nothing more, nothing less.
    pub fn decode(bytes: &[u8; FRAME_HEADER_LEN]) -> Result<FrameHeader, WireError> {
        // `decode` rejects trailing bytes, so a shorter header left inside the
        // 27-byte slice is reported as a decode error, not silently accepted.
        decode::<FRAME_HEADER_LEN, _>(bytes)
    }
}
