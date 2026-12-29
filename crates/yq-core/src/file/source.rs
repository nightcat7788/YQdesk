//! The sending half of a file transfer: the whole-file hash an offer
//! carries, the transfer plan built from the local file, and the
//! per-stream stride walk that reads the chunks out again under pause and
//! cancellation. Nothing here knows a network exists — the caller hands
//! every chunk to its own sink.

use std::fs::{self, File};
use std::io::{self, Read, SeekFrom};
use std::path::Path;

use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::watch;

use super::sink::OfferMeta;
use crate::protocol::{
    FILE_CHUNK_LEN, FILE_CHUNK_MAX_LEN, FILE_MAX_SIZE, FILE_STREAMS, TransferId,
};

/// Upper bound on the streaming hash buffer.
const HASH_BUF_LEN: usize = 8 * 1024 * 1024;

/// The message of the [`io::Error`] the stride walk returns when the
/// transfer was cancelled; stable [`io::ErrorKind`] has no dedicated
/// variant for cancellation, so the fixed message is the marker (and the
/// engine knows it armed the cancel flag itself).
const CANCELLED_MSG: &str = "transfer cancelled";

/// Streams `path` through SHA-256 with an at-most-8 MiB buffer and returns the
/// digest. A file that changes size while being hashed, disappears or
/// cannot be opened surfaces here as an error — the digest and the
/// offered size must describe the same bytes.
pub fn hash_file(path: &Path) -> io::Result<[u8; 32]> {
    hash_sized_file(path, fs::metadata(path)?.len())
}

/// Size the scratch buffer to the entry, keeping one byte for the EOF probe
/// even when the file was reported empty.
fn hash_buffer(expected: u64) -> Vec<u8> {
    vec![0u8; expected.clamp(1, HASH_BUF_LEN as u64) as usize]
}

/// Reuse the length obtained while planning or reconciling a manifest.
pub(super) fn hash_sized_file(path: &Path, expected: u64) -> io::Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = hash_buffer(expected);
    let mut hashed = 0u64;
    while hashed <= expected {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
        hashed += read as u64;
    }
    if hashed != expected {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "file changed size while it was being hashed",
        ));
    }
    let digest: [u8; 32] = hasher.finalize().into();
    Ok(digest)
}

/// Builds the offer for a local file: metadata for the size, one
/// whole-file hash, and the plan's chunk shape. Above [`FILE_MAX_SIZE`]
/// the error kind is `InvalidData` (what `ErrorKind::FileTooLarge` maps
/// to; the mapping is what the plan pins), a directory is refused
/// outright (folders are never transfers), and the name is the local file
/// name as the file system gave it — it is ours, so unlike a peer's name
/// it gets no safety screening.
pub fn plan_transfer(path: &Path, id: TransferId) -> io::Result<OfferMeta> {
    let md = fs::metadata(path)?;
    if md.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot send a directory",
        ));
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no file name"))?;
    let size = md.len();
    refuse_over_cap(size)?;
    let sha256 = hash_sized_file(path, size)?;
    Ok(OfferMeta {
        id,
        name,
        size,
        sha256,
        chunk_len: FILE_CHUNK_LEN,
        streams: FILE_STREAMS,
    })
}

/// The plan's size cap: above [`FILE_MAX_SIZE`] is `InvalidData`.
fn refuse_over_cap(size: u64) -> io::Result<()> {
    if size > FILE_MAX_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("file size {size} is above FILE_MAX_SIZE ({FILE_MAX_SIZE})"),
        ));
    }
    Ok(())
}

/// Walks one stream's stride of the file and emits each chunk as
/// `(offset, bytes)` through `emit` — the caller puts the chunk frame on
/// its own wire. Offsets are `stream_index*chunk_len` first, then every
/// `streams*chunk_len` after, up to the offered size. Before every emitted
/// chunk the walk honors cancellation (a fixed-message io error,
/// immediately) and pausing (it waits for the release, cancellation
/// included).
///
/// `start_offset` resumes: chunks lying entirely inside the part the
/// receiver already has (its covered prefix) are skipped without being
/// read or emitted. The first emitted chunk is the stream's own stride
/// boundary at or below `start_offset` — the offset is rounded DOWN onto
/// the existing stride grid, and a boundary inside a chunk is never
/// invented — so the chunk straddling `start_offset` is re-sent whole and
/// the receiver's in-place sink dedupes the overlap. A `start_offset` at
/// the offered size emits nothing and returns `Ok(0)`; one above it is an
/// `InvalidData` error. The count returned still counts only the emitted
/// bytes.
///
/// Every bound is checked before the file is opened or the chunk buffer
/// is allocated: an offer whose `chunk_len` is zero or above
/// [`FILE_CHUNK_MAX_LEN`], whose size is above [`FILE_MAX_SIZE`], a
/// `stream_index` outside `0..streams`, or a `start_offset` above the
/// offered size, is rejected up front. `read_exact` turns a file that
/// shrank, vanished or is unreadable into an error — a short read is
/// never mistaken for a complete chunk.
///
/// This form is the plan's sending primitive; the count-only
/// [`send_stream`] is its shape as written in the plan.
pub async fn send_stream_into<E>(
    path: &Path,
    meta: &OfferMeta,
    stream_index: u8,
    start_offset: u64,
    paused: watch::Receiver<bool>,
    cancelled: watch::Receiver<bool>,
    emit: E,
) -> io::Result<u64>
where
    E: AsyncFnMut(u64, &[u8]) -> io::Result<()>,
{
    send_stream_from(
        tokio::fs::File::open(path),
        meta,
        stream_index,
        start_offset,
        paused,
        cancelled,
        emit,
    )
    .await
}

/// The engine supplies a guarded open. Defer polling until the offer has
/// been validated, then keep using that handle across all async reads.
pub(super) async fn send_stream_from<E>(
    open: impl std::future::Future<Output = io::Result<tokio::fs::File>>,
    meta: &OfferMeta,
    stream_index: u8,
    start_offset: u64,
    mut paused: watch::Receiver<bool>,
    mut cancelled: watch::Receiver<bool>,
    mut emit: E,
) -> io::Result<u64>
where
    E: AsyncFnMut(u64, &[u8]) -> io::Result<()>,
{
    if meta.chunk_len == 0 || meta.chunk_len > FILE_CHUNK_MAX_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "offer chunk_len {} is outside 1..={FILE_CHUNK_MAX_LEN}",
                meta.chunk_len
            ),
        ));
    }
    if stream_index >= meta.streams {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("stream_index {stream_index} is outside 0..{}", meta.streams),
        ));
    }
    if meta.size > FILE_MAX_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "offer size {} is above FILE_MAX_SIZE ({FILE_MAX_SIZE})",
                meta.size
            ),
        ));
    }
    if start_offset > meta.size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "start_offset {start_offset} is above the offered size {}",
                meta.size
            ),
        ));
    }
    if is_cancelled(&cancelled) {
        return Err(cancelled_error());
    }

    let chunk = meta.chunk_len as usize;
    let stride = u64::from(meta.streams) * u64::from(meta.chunk_len);
    let mut buf = vec![0u8; chunk];
    let mut file = open.await?;
    let mut sent = 0u64;
    let mut offset = u64::from(stream_index) * u64::from(meta.chunk_len);
    while offset < meta.size {
        let len = (meta.size - offset).min(u64::from(meta.chunk_len));
        if offset + len <= start_offset {
            // Entirely inside the part the receiver already has: skip
            // without reading or emitting.
            offset += stride;
            continue;
        }
        wait_while_paused(&mut paused, &mut cancelled).await?;
        let want = len as usize;
        file.seek(SeekFrom::Start(offset)).await?;
        file.read_exact(&mut buf[..want]).await?;
        emit(offset, &buf[..want]).await?;
        sent += want as u64;
        offset += stride;
    }
    Ok(sent)
}

/// The plan's counting form of [`send_stream_into`]: the same bounded,
/// pause- and cancellation-aware walk from `start_offset`, with the chunk
/// bytes discarded — useful to validate that a file is readable end to
/// end. The engine emits onto the wire through [`send_stream_into`].
pub async fn send_stream(
    path: &Path,
    meta: &OfferMeta,
    stream_index: u8,
    start_offset: u64,
    paused: watch::Receiver<bool>,
    cancelled: watch::Receiver<bool>,
) -> io::Result<u64> {
    send_stream_into(
        path,
        meta,
        stream_index,
        start_offset,
        paused,
        cancelled,
        async |_, _| Ok(()),
    )
    .await
}

/// Waits until the pause is lifted. Cancellation is checked before and
/// during the wait; a dropped pause sender (the engine went away) is
/// treated like a cancellation rather than an unbounded stall.
pub(crate) async fn wait_while_paused(
    paused: &mut watch::Receiver<bool>,
    cancelled: &mut watch::Receiver<bool>,
) -> io::Result<()> {
    loop {
        if is_cancelled(cancelled) {
            return Err(cancelled_error());
        }
        if !*paused.borrow_and_update() {
            return Ok(());
        }
        tokio::select! {
            changed = paused.changed() => {
                if changed.is_err() {
                    return Err(cancelled_error());
                }
            }
            changed = cancelled.changed() => {
                if changed.is_err() || is_cancelled(cancelled) {
                    return Err(cancelled_error());
                }
            }
        }
    }
}

fn is_cancelled(cancelled: &watch::Receiver<bool>) -> bool {
    *cancelled.borrow()
}

fn cancelled_error() -> io::Error {
    io::Error::other(CANCELLED_MSG)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::ErrorKind;

    #[test]
    fn hashing_uses_the_planned_size_and_still_probes_for_growth() {
        assert_eq!(hash_buffer(0).len(), 1);
        assert_eq!(hash_buffer(27).len(), 27);
        assert_eq!(hash_buffer(FILE_MAX_SIZE).len(), HASH_BUF_LEN);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("entry");
        fs::write(&path, b"abc").unwrap();
        let expected: [u8; 32] = Sha256::digest(b"abc").into();
        assert_eq!(hash_sized_file(&path, 3).unwrap(), expected);
        for stale_size in [0, 2, 4] {
            assert_eq!(
                hash_sized_file(&path, stale_size).unwrap_err().kind(),
                ErrorKind::UnexpectedEof
            );
        }
        fs::write(&path, []).unwrap();
        let empty: [u8; 32] = Sha256::digest([]).into();
        assert_eq!(hash_sized_file(&path, 0).unwrap(), empty);
    }

    #[test]
    fn a_transfer_above_the_size_cap_is_not_planned() {
        // Creating the real 16 GiB + 1 B file would pin 16 GiB of disk on
        // the user's machine, so the boundary is pinned at the private
        // check `plan_transfer` itself uses: the cap is allowed, one byte
        // above it is `InvalidData`.
        assert!(
            refuse_over_cap(FILE_MAX_SIZE).is_ok(),
            "the cap itself is allowed"
        );
        let err = refuse_over_cap(FILE_MAX_SIZE + 1).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);
    }

    #[tokio::test]
    async fn send_stream_rejects_a_bad_offer_before_any_io() {
        // A chunk_len above the cap, a zero chunk_len, an out-of-range
        // stream index, an offer size above FILE_MAX_SIZE and a
        // start_offset above the offered size are refused before the file
        // is opened or the chunk buffer is allocated — the path below does
        // not exist, so any other behavior would surface as `NotFound`
        // instead.
        let path = Path::new("Z:\\definitely\\missing");
        let (_paused_tx, paused) = watch::channel(false);
        let (_cancelled_tx, cancelled) = watch::channel(false);
        let over = OfferMeta {
            id: [0; 16],
            name: "f".into(),
            size: 0,
            sha256: [0; 32],
            chunk_len: FILE_CHUNK_MAX_LEN + 1,
            streams: FILE_STREAMS,
        };
        let err = send_stream(path, &over, 0, 0, paused.clone(), cancelled.clone())
            .await
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);

        let zero = OfferMeta {
            chunk_len: 0,
            ..over
        };
        let err = send_stream(path, &zero, 0, 0, paused.clone(), cancelled.clone())
            .await
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);

        // A valid chunk shape but a stream index outside 0..streams (the
        // stride would double-cover another stream's offsets).
        let bad_index = OfferMeta {
            chunk_len: FILE_CHUNK_LEN,
            streams: 1,
            ..zero
        };
        let err = send_stream(path, &bad_index, 1, 0, paused.clone(), cancelled.clone())
            .await
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);

        // The offer's size itself above the protocol cap (SF-3).
        let oversize = OfferMeta {
            size: FILE_MAX_SIZE + 1,
            ..bad_index
        };
        let err = send_stream(path, &oversize, 0, 0, paused.clone(), cancelled.clone())
            .await
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);

        // A start_offset above the offered size would wrap the stride
        // arithmetic into garbage; it is a typed error instead.
        let ok = OfferMeta {
            size: 0,
            ..oversize
        };
        let err = send_stream(path, &ok, 0, 1, paused, cancelled)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);
    }
}
