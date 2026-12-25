//! Application-level protocol identity and stream/codec kinds.

use serde::{Deserialize, Serialize};

pub const ALPN: &[u8] = b"yqdesk/1";

pub const PROTOCOL_VERSION: u16 = 2;

/// Append-only: never renumber, only add at the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StreamKind {
    Video = 1,
    Input = 2,
    Clipboard = 3,
    /// File-transfer chunks: four one-way streams per transfer, at the
    /// lowest priority, each chunk prefixed by the frozen header in
    /// [`super::file`].
    File = 4,
    /// Video frame shards (plan 3B): one frame spread over several
    /// interleaved streams at the lowest priority, each shard prefixed by the
    /// frozen [`ShardHeader`](super::shard::ShardHeader). Sent by the
    /// controlled side only, on the first number free after `File` (audio
    /// carries no kind byte). The controller assembles them behind the FEC
    /// feature bit; the controlled side never opens one, and stops a stream
    /// of this kind coming from a controller as a stream of an unknown
    /// kind — which is exactly what a build from before plan 3B does with it.
    VideoShard = 5,
    /// Bidirectional TCP-over-QUIC port-forwarding tunnel opened by the
    /// controller (`[StreamKind::PortForward][remote_port u16 LE][host_len u16 LE][host]`).
    PortForward = 6,
}

/// Append-only: never renumber, only add at the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Codec {
    H264 = 0,
    Hevc = 1,
    Av1 = 2,
    Yuv444 = 3,
}

impl Codec {
    pub fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(v: u8) -> Option<Codec> {
        match v {
            0 => Some(Codec::H264),
            1 => Some(Codec::Hevc),
            2 => Some(Codec::Av1),
            3 => Some(Codec::Yuv444),
            _ => None,
        }
    }
}

pub mod permission {
    pub const VIEW: u8 = 0;
    pub const CONTROL: u8 = 1;
}
