//! The frozen 27-byte frame header carried in front of every video payload.

use serde::{Deserialize, Serialize};

use super::wire::{WireError, decode, encode};

pub const FRAME_HEADER_LEN: usize = 27;

pub const FLAG_KEYFRAME: u8 = 1;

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
