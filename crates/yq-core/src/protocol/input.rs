//! Input and clipboard frames, and the mouse-move datagram.
//!
//! Layout conventions, frozen like every wire byte: input and clipboard
//! frames are both `[u32 little-endian length][bincode body]`, the same
//! framing as control messages. The mouse-move datagram is 17 fixed bytes,
//! `[MOVE_MARKER][seq u32 little-endian][t_ns u64 little-endian][x u16
//! little-endian][y u16 little-endian]`; it never goes through bincode, and
//! a datagram whose marker byte is not [`MOVE_MARKER`] is always dropped.

use iroh::endpoint::{RecvStream, SendStream};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::control::{ControlReadError, read_exact_or_closed};
use super::wire::{WireError, decode, encode};

/// Upper bound for one input frame's body. Checked before any allocation.
pub const INPUT_MAX_LEN: usize = 4096;

/// Upper bound for one clipboard frame's body. Checked before any allocation.
pub const CLIPBOARD_MAX_LEN: usize = 1024 * 1024;

/// Maximum PNG payload bytes carried in a single [`ClipboardMessage::ImageChunk`].
pub const CLIPBOARD_IMAGE_CHUNK_MAX: usize = 512 * 1024;

/// Maximum total encoded PNG size synced over the clipboard (`16 MiB`).
pub const CLIPBOARD_IMAGE_MAX_LEN: usize = 16 * 1024 * 1024;

/// Maximum width or height (in pixels) accepted for a synced clipboard image.
pub const CLIPBOARD_IMAGE_MAX_DIM: u32 = 8192;

/// Maximum number of regular files carried in a single [`ClipboardMessage::Files`] batch.
pub const CLIPBOARD_FILES_MAX_ITEMS: usize = 128;

/// Maximum flattened file + directory entries carried in [`ClipboardMessage::VirtualEntriesOffer`].
pub const CLIPBOARD_VIRTUAL_MAX_ENTRIES: usize = 2048;

/// Maximum payload bytes carried in one [`ClipboardMessage::VirtualStreamChunk`] (`256 KiB`).
pub const CLIPBOARD_VIRTUAL_CHUNK_MAX: usize = 256 * 1024;

/// Maximum in-flight credit window (`16 * 256 KiB = 4 MiB`) per virtual file stream.
pub const CLIPBOARD_VIRTUAL_WINDOW_CHUNKS: u32 = 16;

/// First byte of every mouse-move datagram; any other first byte means the
/// datagram is dropped.
pub const MOVE_MARKER: u8 = 1;

/// Fixed on-the-wire size of a mouse-move datagram.
pub const MOVE_DATAGRAM_LEN: usize = 17;

/// Append-only: never renumber, only add at the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Left = 0,
    Right = 1,
    Middle = 2,
    X1 = 3,
    X2 = 4,
}

/// Append-only: never renumber, only add at the end.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputKind {
    KeyDown {
        scan: u16,
        extended: bool,
    },
    KeyUp {
        scan: u16,
        extended: bool,
    },
    MouseMove {
        x: u16,
        y: u16,
    },
    MouseButton {
        button: MouseButton,
        down: bool,
        x: u16,
        y: u16,
    },
    Wheel {
        dx: i16,
        dy: i16,
        x: u16,
        y: u16,
    },
    Text(String),
    ReleaseAll,
    /// Relative pointer mode on or off ("locked pointer", for games).
    PointerMode {
        relative: bool,
    },
    /// A relative move, in logical pixels of the controller's window.
    MouseRel {
        dx: i16,
        dy: i16,
    },
    /// XInput-compatible standard gamepad state snapshot (controller -> controlled).
    GamepadState {
        pad_index: u8,
        buttons: u16,
        left_trigger: u8,
        right_trigger: u8,
        thumb_lx: i16,
        thumb_ly: i16,
        thumb_rx: i16,
        thumb_ry: i16,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputEvent {
    pub seq: u32,
    pub t_ns: u64,
    pub kind: InputKind,
}

/// Metadata for one regular file copied into the remote clipboard (`CF_HDROP`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardFileItem {
    pub path: String,
    pub name: String,
    pub size: u64,
}

/// Metadata for one regular file or directory copied into the remote clipboard (`CF_HDROP`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardFsEntry {
    pub path: String,
    pub name: String,
    pub size: u64,
    pub is_dir: bool,
}

/// Flattened relative file or directory entry advertised in
/// [`ClipboardMessage::VirtualEntriesOffer`] (`FEATURE_VIRTUAL_CLIPBOARD`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardVirtualEntry {
    /// Forward-slash relative path inside the copied selection (e.g. `"Docs"` or `"Docs/a.txt"`).
    pub rel_path: String,
    /// Uncompressed file byte size (`0` for directories).
    pub size: u64,
    /// `true` for a directory item, `false` for a regular file item.
    pub is_dir: bool,
}

/// Append-only: never renumber, only add at the end.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipboardMessage {
    Text(String),
    /// One slice (`<= 512 KiB`) of an encoded PNG clipboard image (`<= 16 MiB`, `<= 8192x8192`).
    ImageChunk {
        image_id: u64,
        width: u32,
        height: u32,
        total_len: u32,
        offset: u32,
        data: Vec<u8>,
    },
    /// Regular file metadata copied on the sender (`<= 128` items); actual bytes
    /// travel through [`crate::file::FileEngine`] over low-priority file streams.
    Files {
        batch_id: u64,
        files: Vec<ClipboardFileItem>,
    },
    /// Mixed file and directory metadata copied on the sender (`<= 128` items);
    /// gated on [`super::FEATURE_FOLDER_TRANSFER`] while [`Self::Files`] stays
    /// for older peers.
    Entries {
        batch_id: u64,
        entries: Vec<ClipboardFsEntry>,
    },
    /// Zero-prestage flattened virtual clipboard offer (`<= 2,048` entries),
    /// gated on [`super::FEATURE_VIRTUAL_CLIPBOARD`].
    VirtualEntriesOffer {
        batch_id: u64,
        entries: Vec<ClipboardVirtualEntry>,
    },
    /// Opens an on-demand byte stream for `entry_index` in active `batch_id`
    /// with initial flow-control `credits` (`<= 16` chunks).
    VirtualStreamRequest {
        stream_id: u64,
        batch_id: u64,
        entry_index: u32,
        credits: u32,
    },
    /// Replenishes flow-control `credits` as the receiver drains chunks.
    VirtualStreamCredit {
        stream_id: u64,
        credits: u32,
    },
    /// One streamed file slice (`<= 256 KiB`) for `stream_id`.
    VirtualStreamChunk {
        stream_id: u64,
        data: Vec<u8>,
        eof: bool,
    },
    /// Receiver cancelled or dropped `IStream` for `stream_id`.
    VirtualStreamCancel {
        stream_id: u64,
    },
    /// Sender refused or aborted `stream_id` (stale batch, reparse point, I/O error).
    VirtualStreamError {
        stream_id: u64,
        message: String,
    },
    /// Sender → receiver (`FEATURE_ULTRA_FILE_TRANSFER`): hint accompanying a
    /// large (`> 2 GiB`) or truncated (`> 2,048`-entry) virtual clipboard copy
    /// so the receiver can offer one-click resumable `FileEngine` pull.
    VirtualResumableHint {
        batch_id: u64,
        total_entries: u64,
        total_bytes: u64,
        truncated: bool,
    },
}

/// Everything that can go wrong while reading one input or clipboard frame.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("unknown message")]
    Unknown,
    #[error("frame too large")]
    TooLarge,
    #[error("the stream is closed")]
    Closed,
    #[error("read failed: {0}")]
    Read(#[source] iroh::endpoint::ReadError),
}

/// One mouse-move datagram: fixed-size, decodable without allocation, and
/// lossy by design — a dropped datagram is superseded by the next one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MoveDatagram {
    pub seq: u32,
    pub t_ns: u64,
    pub x: u16,
    pub y: u16,
}

pub fn encode_input(event: &InputEvent) -> Result<Vec<u8>, WireError> {
    Ok(framed(&encode(event)?))
}

/// Decodes one in-hand input frame.
///
/// Errors: a frame shorter than the length prefix, or a body whose size
/// differs from the prefix in either direction, is [`FrameError::Closed`]; a
/// prefix above [`INPUT_MAX_LEN`] is [`FrameError::TooLarge`]; a right-sized
/// body that does not decode is [`FrameError::Unknown`].
pub fn decode_input(frame: &[u8]) -> Result<InputEvent, FrameError> {
    unframe::<INPUT_MAX_LEN, _>(frame)
}

pub fn encode_clipboard(msg: &ClipboardMessage) -> Result<Vec<u8>, WireError> {
    Ok(framed(&encode(msg)?))
}

/// Decodes one in-hand clipboard frame, with the same error mapping as
/// [`decode_input`] against [`CLIPBOARD_MAX_LEN`].
pub fn decode_clipboard(frame: &[u8]) -> Result<ClipboardMessage, FrameError> {
    unframe::<CLIPBOARD_MAX_LEN, _>(frame)
}

/// Prepends the `[u32 little-endian length]` prefix to a bincode body.
fn framed(body: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(4 + body.len());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(body);
    frame
}

/// Splits one in-hand `[u32 little-endian length][bincode body]` frame and
/// decodes its body. Shared by [`decode_input`] and [`decode_clipboard`];
/// see [`decode_input`] for the error mapping.
fn unframe<const MAX_LEN: usize, T: DeserializeOwned>(frame: &[u8]) -> Result<T, FrameError> {
    let Some((len_bytes, body)) = frame.split_first_chunk::<4>() else {
        return Err(FrameError::Closed);
    };
    let len = u32::from_le_bytes(*len_bytes) as usize;
    if len > MAX_LEN {
        return Err(FrameError::TooLarge);
    }
    if body.len() != len {
        return Err(FrameError::Closed);
    }
    // The full body is in hand; a decode failure means an unknown message.
    decode::<MAX_LEN, _>(body).map_err(|_| FrameError::Unknown)
}

/// Upper bound for waiting on an input frame's body once its length prefix
/// has arrived: input frames are at most [`INPUT_MAX_LEN`] (4 KiB), so a
/// sender that stalls mid-frame is treated as closing the channel.
pub const INPUT_BODY_READ_BOUND: std::time::Duration = std::time::Duration::from_secs(5);

/// Reads one length-prefixed body of at most `max_len` bytes. Shared by
/// [`read_input`] and [`read_clipboard`]: the 4-byte prefix is read without
/// a bound (idle waits are normal); once the prefix arrives, `body_bound`
/// bounds the body read so a frame that starts and stalls closes the
/// channel instead of parking the reader forever.
pub(crate) async fn read_bounded_frame(
    recv: &mut RecvStream,
    max_len: usize,
    body_bound: Option<std::time::Duration>,
) -> Result<Vec<u8>, FrameError> {
    let mut len_bytes = [0u8; 4];
    read_exact_or_closed(recv, &mut len_bytes)
        .await
        .map_err(read_error)?;
    let len = u32::from_le_bytes(len_bytes) as usize;
    if len > max_len {
        return Err(FrameError::TooLarge);
    }
    let mut body = vec![0u8; len];
    match body_bound {
        Some(bound) => {
            match tokio::time::timeout(bound, read_exact_or_closed(recv, &mut body)).await {
                Ok(res) => res.map_err(read_error)?,
                Err(_) => {
                    warn!(
                        len,
                        bound_ms = bound.as_millis() as u64,
                        "input frame body stalled; closing stream"
                    );
                    return Err(FrameError::Closed);
                }
            }
        }
        None => read_exact_or_closed(recv, &mut body)
            .await
            .map_err(read_error)?,
    }
    Ok(body)
}

/// `read_exact_or_closed` reports in `ControlReadError`; `Closed` and `Read`
/// map one to one, `TooLarge` keeps its meaning, and `Unknown` (which a
/// plain read never produces) maps to `Closed`.
fn read_error(e: ControlReadError) -> FrameError {
    match e {
        ControlReadError::Unknown | ControlReadError::Closed => FrameError::Closed,
        ControlReadError::TooLarge => FrameError::TooLarge,
        ControlReadError::Read(e) => FrameError::Read(e),
    }
}

pub async fn read_input(recv: &mut RecvStream) -> Result<InputEvent, FrameError> {
    let body = read_bounded_frame(recv, INPUT_MAX_LEN, Some(INPUT_BODY_READ_BOUND)).await?;
    // The body was read to its declared length; a decode failure means an
    // unknown event.
    decode::<INPUT_MAX_LEN, _>(&body).map_err(|_| FrameError::Unknown)
}

pub async fn write_input(
    send: &mut SendStream,
    event: &InputEvent,
) -> Result<(), iroh::endpoint::WriteError> {
    write_input_batch(send, event, &[]).await
}

pub(crate) async fn write_input_batch(
    send: &mut SendStream,
    event: &InputEvent,
    following: &[InputEvent],
) -> Result<(), iroh::endpoint::WriteError> {
    // Encoding a plain enum without a size limit is statically infallible,
    // but an input event is droppable and a panic is not: on the (theoretical)
    // encode error, warn and go on without writing, matching the fallible
    // handling `clipboard.rs` gives the same encoder.
    let mut frame = Vec::new();
    for input in std::iter::once(event).chain(following) {
        match encode_input(input) {
            Ok(bytes) if frame.is_empty() => frame = bytes,
            Ok(bytes) => frame.extend_from_slice(&bytes),
            Err(e) => warn!(error = %e, "encoding an input event failed; dropping it"),
        }
    }
    if frame.is_empty() {
        return Ok(());
    }
    send.write_all(&frame).await
}

/// Default upper bound on reading a clipboard frame body after its length prefix.
pub const CLIPBOARD_BODY_READ_BOUND: std::time::Duration = std::time::Duration::from_secs(60);

pub async fn read_clipboard(recv: &mut RecvStream) -> Result<ClipboardMessage, FrameError> {
    read_clipboard_within(recv, Some(CLIPBOARD_BODY_READ_BOUND)).await
}

pub async fn read_clipboard_within(
    recv: &mut RecvStream,
    body_bound: Option<std::time::Duration>,
) -> Result<ClipboardMessage, FrameError> {
    let body = read_bounded_frame(recv, CLIPBOARD_MAX_LEN, body_bound).await?;
    decode::<CLIPBOARD_MAX_LEN, _>(&body).map_err(|_| FrameError::Unknown)
}

pub async fn write_clipboard(
    send: &mut SendStream,
    msg: &ClipboardMessage,
) -> Result<(), iroh::endpoint::WriteError> {
    // Same stance as `write_input`: the encode is statically infallible, the
    // event is droppable, a panic is not.
    let frame = match encode_clipboard(msg) {
        Ok(frame) => frame,
        Err(e) => {
            warn!(error = %e, "encoding a clipboard message failed; dropping it");
            return Ok(());
        }
    };
    send.write_all(&frame).await
}

pub fn encode_move_datagram(seq: u32, t_ns: u64, x: u16, y: u16) -> [u8; MOVE_DATAGRAM_LEN] {
    let mut bytes = [0u8; MOVE_DATAGRAM_LEN];
    bytes[0] = MOVE_MARKER;
    bytes[1..5].copy_from_slice(&seq.to_le_bytes());
    bytes[5..13].copy_from_slice(&t_ns.to_le_bytes());
    bytes[13..15].copy_from_slice(&x.to_le_bytes());
    bytes[15..17].copy_from_slice(&y.to_le_bytes());
    bytes
}

/// Decodes one mouse-move datagram. `None` for any other length or any other
/// marker byte: an unknown datagram is dropped, never a connection error.
pub fn decode_move_datagram(bytes: &[u8]) -> Option<MoveDatagram> {
    if bytes.len() != MOVE_DATAGRAM_LEN || bytes[0] != MOVE_MARKER {
        return None;
    }
    Some(MoveDatagram {
        seq: u32::from_le_bytes(bytes[1..5].try_into().ok()?),
        t_ns: u64::from_le_bytes(bytes[5..13].try_into().ok()?),
        x: u16::from_le_bytes(bytes[13..15].try_into().ok()?),
        y: u16::from_le_bytes(bytes[15..17].try_into().ok()?),
    })
}
