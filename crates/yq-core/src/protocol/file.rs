//! File-transfer wire types: the caps, the chunk frame, and the data types
//! the file control messages carry.
//!
//! File bytes travel as chunks over one-way [`StreamKind::File`] streams —
//! four per transfer, at the lowest priority — and every chunk is prefixed
//! by the frozen 12-byte header written by hand below, the same style as
//! the video frame header. Everything else (offers, answers, browse)
//! rides the session's control stream. Every cap here is checked before
//! any allocation: the chunk header is a fixed-size slice, and the control
//! bodies go through `wire::decode`'s byte limit.

use serde::{Deserialize, Serialize};

/// Identifies one transfer within its session; the file control messages
/// route by it. It means nothing outside the session that created it:
/// resumption matches a part-file by `(sha256, size)`, not by this id.
pub type TransferId = [u8; 16];

/// The chunk size the probe measured as optimal.
pub const FILE_CHUNK_LEN: u32 = 256 * 1024;

/// Parallel one-way streams per transfer.
pub const FILE_STREAMS: u8 = 4;

/// The largest file a transfer may carry (`1 TiB`); an offer above it is
/// refused with [`FileReject::TooLarge`] before any stream opens.
pub const FILE_MAX_SIZE: u64 = 1024 * 1024 * 1024 * 1024;

/// Maximum number of entries (subdirectories + regular files) permitted in one
/// zero-temp-disk resumable folder tree sync (`FEATURE_ULTRA_FILE_TRANSFER`).
pub const FOLDER_ULTRA_MAX_ENTRIES: usize = 250_000;

/// Maximum `(entry_index, resume_offset)` pairs carried in a single
/// [`super::ControlMessage::FileTreeNeedBatch`] frame so the wire payload
/// stays well within `CONTROL_MAX_LEN` (`64 KiB`).
pub const FILE_TREE_NEED_BATCH_MAX_ITEMS: usize = 2_048;

/// A peer-provided name is accepted only as a single path component of at
/// most this many bytes; anything else is refused `NameRejected`, never
/// rewritten.
pub const FILE_NAME_MAX: usize = 255;

/// The most entries one `FileListing` may hold. 233 is the measured cap
/// inside the 64 KiB control frame; 224 leaves room for a non-empty
/// `path`/`error`.
pub const FILE_LIST_MAX_ENTRIES: usize = 224;

/// The chunk frame's header: `offset: u64 little-endian | len: u32
/// little-endian`.
pub const FILE_CHUNK_HEADER_LEN: usize = 12;

/// The upper bound one chunk's `len` may take — the semantic cap, checked
/// before the receiver allocates. Its value is the chunk size itself.
pub const FILE_CHUNK_MAX_LEN: u32 = FILE_CHUNK_LEN;

/// Why a transfer was refused at the offer or failed mid-flight: the first
/// three answer an offer, the rest report a transfer that did not finish.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileReject {
    /// The receiver cannot take another transfer right now.
    Busy,
    /// The offered size is above [`FILE_MAX_SIZE`].
    TooLarge,
    /// The offered name is not a single safe path component (see
    /// [`FILE_NAME_MAX`]); refused, never rewritten.
    NameRejected,
    /// Reading or writing the disk failed.
    IoFailed,
    /// The streams ended before the file was complete.
    Incomplete,
    /// The finished file's hash does not match the offer's.
    HashMismatch,
    /// A side cancelled the transfer.
    Cancelled,
}

/// One row of a directory listing: the peer-side name to display, never a
/// local path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    /// Modification time in milliseconds since the Unix epoch.
    pub modified_ms: u64,
}

/// The reply to a `FileBrowse`: when the directory itself fails, `error` is
/// non-empty and `entries` is empty; above [`FILE_LIST_MAX_ENTRIES`]
/// `truncated` is true.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileListing {
    pub path: String,
    pub error: String,
    pub truncated: bool,
    pub entries: Vec<FileEntry>,
}

/// The chunk header's only failure: a length above the cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("chunk length above FILE_CHUNK_MAX_LEN")]
pub enum ChunkHeaderError {
    TooLarge,
}

/// Encodes the frozen [`FILE_CHUNK_HEADER_LEN`]-byte chunk header: `offset`
/// then `len`, both little-endian. The layout is frozen; changing it is a
/// protocol change.
pub fn encode_chunk_header(offset: u64, len: u32) -> [u8; FILE_CHUNK_HEADER_LEN] {
    let mut out = [0u8; FILE_CHUNK_HEADER_LEN];
    out[..8].copy_from_slice(&offset.to_le_bytes());
    out[8..].copy_from_slice(&len.to_le_bytes());
    out
}

/// Decodes the frozen [`FILE_CHUNK_HEADER_LEN`]-byte chunk header. A `len`
/// above [`FILE_CHUNK_MAX_LEN`] is [`ChunkHeaderError::TooLarge`] — the
/// receiver sizes its write buffer from the header, so the cap is checked
/// here, before any caller allocates.
pub fn decode_chunk_header(
    bytes: &[u8; FILE_CHUNK_HEADER_LEN],
) -> Result<(u64, u32), ChunkHeaderError> {
    let mut offset_bytes = [0u8; 8];
    offset_bytes.copy_from_slice(&bytes[..8]);
    let mut len_bytes = [0u8; 4];
    len_bytes.copy_from_slice(&bytes[8..]);
    let len = u32::from_le_bytes(len_bytes);
    if len > FILE_CHUNK_MAX_LEN {
        return Err(ChunkHeaderError::TooLarge);
    }
    Ok((u64::from_le_bytes(offset_bytes), len))
}
