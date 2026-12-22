//! The audio wire: fixed-layout datagrams and the display list's entry.
//!
//! An audio datagram is explicit bytes, never bincode. Its layout is frozen
//! at `[AUDIO_MARKER][seq u32 little-endian][t_ns u64 little-endian][len u8]
//! [dup_len u8][payload][dup]`: the current frame's payload first, the
//! previous frame's repeated behind it, so one lost datagram is recovered by
//! the next. Nothing here trusts a length the peer declared: both length
//! bytes must add up to the datagram's real size exactly, a datagram above
//! [`AUDIO_DATAGRAM_MAX`] bytes is dropped unread, and a marker that is not
//! [`AUDIO_MARKER`] is a datagram of another kind — dropped, never a
//! connection error. The same discipline as the mouse-move datagram beside
//! it, which shares the datagram path and owns marker byte 1.

use serde::{Deserialize, Serialize};

use super::control::DisplayInfo;
use super::wire::WireError;

/// First byte of every audio datagram; any other first byte means the
/// datagram is dropped. (`MOVE_MARKER` is 1: the two datagram kinds never
/// share a marker byte.)
pub const AUDIO_MARKER: u8 = 2;

/// One payload per datagram is at most 255 bytes: the length field is one
/// byte. The codec's own bitrate cap (96 kbps ⇒ 20 ms ≤ 240 B) stays below
/// it; [`encode_audio_datagram`] enforces the bound regardless.
pub const AUDIO_MAX_PAYLOAD: usize = 255;

/// Fixed on-the-wire size of an audio datagram with both payloads empty:
/// marker + seq + t_ns + the two length bytes.
pub const AUDIO_DATAGRAM_MIN: usize = 15; // 1+4+8+1+1

/// The largest audio datagram ever: both payloads full.
pub const AUDIO_DATAGRAM_MAX: usize = 525; // 15 + 255 + 255

/// [`AudioFormat::codec`] value for Opus.
pub const AUDIO_CODEC_OPUS: u8 = 0;

/// The audio format the session's codec runs at, carried in
/// [`ControlMessage::AudioStarted`](super::ControlMessage::AudioStarted).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u8,
    pub frame_ms: u8,
    pub codec: u8,
}

impl AudioFormat {
    /// Samples per channel in one frame: `48_000 * 20 / 1000 = 960` —
    /// independent of the channel count.
    pub fn samples_per_frame(&self) -> usize {
        self.sample_rate as usize * self.frame_ms as usize / 1000
    }
}

/// One audio datagram, decoded: the frame's capture timestamp and payload,
/// plus the previous frame's payload when the sender carried it along.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDatagram {
    pub seq: u32,
    pub t_ns: u64,
    pub payload: Vec<u8>,
    pub prev: Option<Vec<u8>>,
}

/// Encodes one audio datagram: `payload` first, `prev` (the previous frame's
/// payload) repeated behind it for loss recovery.
///
/// Errors: either payload above [`AUDIO_MAX_PAYLOAD`] is
/// `WireError::Encode("payload too large")` — a payload is never silently
/// truncated; the sender sheds the copy instead.
pub fn encode_audio_datagram(
    seq: u32,
    t_ns: u64,
    payload: &[u8],
    prev: Option<&[u8]>,
) -> Result<Vec<u8>, WireError> {
    if payload.len() > AUDIO_MAX_PAYLOAD {
        return Err(WireError::Encode(bincode::error::EncodeError::OtherString(
            "payload too large".into(),
        )));
    }
    if let Some(prev) = prev
        && prev.len() > AUDIO_MAX_PAYLOAD
    {
        return Err(WireError::Encode(bincode::error::EncodeError::OtherString(
            "payload too large".into(),
        )));
    }
    let dup_len = prev.map_or(0, |p| p.len() as u8);
    let mut bytes = Vec::with_capacity(AUDIO_DATAGRAM_MIN + payload.len() + dup_len as usize);
    bytes.push(AUDIO_MARKER);
    bytes.extend_from_slice(&seq.to_le_bytes());
    bytes.extend_from_slice(&t_ns.to_le_bytes());
    bytes.push(payload.len() as u8);
    bytes.push(dup_len);
    bytes.extend_from_slice(payload);
    if let Some(prev) = prev {
        bytes.extend_from_slice(prev);
    }
    Ok(bytes)
}

/// Decodes one audio datagram. `None` — drop it and keep the session — for a
/// marker that is not [`AUDIO_MARKER`], a total length that does not equal
/// `15 + len + dup_len` exactly, or a datagram above [`AUDIO_DATAGRAM_MAX`]
/// bytes. Copies only what the real, verified length proved to be there:
/// nothing is ever allocated on the peer's say-so.
pub fn decode_audio_datagram(bytes: &[u8]) -> Option<AudioDatagram> {
    if bytes.len() < AUDIO_DATAGRAM_MIN
        || bytes.len() > AUDIO_DATAGRAM_MAX
        || bytes[0] != AUDIO_MARKER
    {
        return None;
    }
    let len = bytes[13] as usize;
    let dup_len = bytes[14] as usize;
    if bytes.len() != AUDIO_DATAGRAM_MIN + len + dup_len {
        return None;
    }
    let payload = bytes[15..15 + len].to_vec();
    let prev = if dup_len == 0 {
        None
    } else {
        Some(bytes[15 + len..].to_vec())
    };
    Some(AudioDatagram {
        seq: u32::from_le_bytes(bytes[1..5].try_into().ok()?),
        t_ns: u64::from_le_bytes(bytes[5..13].try_into().ok()?),
        payload,
        prev,
    })
}

/// One display as the controlled side describes it: enough to pick a target
/// and to rebuild both pipelines on a switch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayEntry {
    /// The display's id and the physical size of its current mode.
    pub info: DisplayInfo,
    /// Friendly name, cut to ≤ 32 characters on the encoding side
    /// ([`DisplayEntry::new`]); the decoder's only bound is
    /// [`CONTROL_MAX_LEN`](super::CONTROL_MAX_LEN)'s bincode limit, never
    /// the peer's restraint.
    pub name: String,
    /// Top-left corner in the virtual desktop's physical coordinates.
    pub x: i32,
    pub y: i32,
    /// Refresh rate in millihertz: 60 Hz → 60_000.
    pub refresh_mhz: u32,
    /// DPI scale in permille: 150 % → 1500. UI display only — never an input
    /// to coordinate math.
    pub scale_permille: u16,
}

impl DisplayEntry {
    /// Builds one entry, cutting `name` to 32 characters — the encoding
    /// side's bound, applied where the inventory is assembled. The decoder
    /// never relies on it: a decoded `String` is bounded like every control
    /// body by [`CONTROL_MAX_LEN`](super::CONTROL_MAX_LEN)'s bincode limit.
    /// The fields are public because the wire type needs them to be; every
    /// builder goes through this constructor — a struct literal could put a
    /// longer name on the wire, since the encoder does not cut it.
    pub fn new(
        info: DisplayInfo,
        name: String,
        x: i32,
        y: i32,
        refresh_mhz: u32,
        scale_permille: u16,
    ) -> Self {
        Self {
            info,
            name: name.chars().take(32).collect(),
            x,
            y,
            refresh_mhz,
            scale_permille,
        }
    }
}
