//! Ultra-large (`<= 1 TiB`) file instant-start fingerprinting (`YQFAST01`),
//! `16 MiB` streamed segment SHA-256 verification, pause-aware stream I/O
//! helpers, and sequential-read parallel-stream fanout for ultra offers.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use iroh::endpoint::{ReadError, ReadExactError, RecvStream};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinSet;
use tracing::debug;

use super::engine::FileTransport;
use super::sink::OfferMeta;
use super::source::wait_while_paused;
use crate::protocol::{
    ControlMessage, FILE_CHUNK_HEADER_LEN, FILE_CHUNK_LEN, FILE_CHUNK_MAX_LEN, FILE_MAX_SIZE,
    FILE_STREAMS, TransferId, encode_chunk_header,
};
use crate::transport::priority;

/// Frozen 8-byte domain separator for [`compute_fast_file_id`].
pub const FAST_ID_MAGIC: &[u8; 8] = b"YQFAST01";

/// Size of each of the 3 sampled windows (head, mid, tail) in `compute_fast_file_id`.
pub const FAST_ID_SAMPLE_BYTES: usize = 1024 * 1024;

/// Default minimum single-file byte size (`64 MiB`) that switches from
/// whole-file SHA-256 `FileOffer` to instant-start `FileUltraOffer`.
pub const ULTRA_FAST_THRESHOLD: u64 = 64 * 1024 * 1024;

/// Default segment verification stride (`16 MiB`) for `FileUltraOffer` and
/// large files inside `tree_sync`.
pub const ULTRA_SEGMENT_BYTES: u64 = 16 * 1024 * 1024;

/// Maximum in-flight unverified `FileSegmentVerify` digests buffered ahead of
/// disk on the receiver.
pub const MAX_PENDING_SEGMENT_HASHES: usize = 1024;

const SAMPLE_READ_BUF: usize = 256 * 1024;

static ULTRA_FAST_THRESHOLD_OVERRIDE: AtomicU64 = AtomicU64::new(ULTRA_FAST_THRESHOLD);
static ULTRA_SEGMENT_BYTES_OVERRIDE: AtomicU64 = AtomicU64::new(ULTRA_SEGMENT_BYTES);

/// Returns the active process-default threshold for `FileUltraOffer`.
pub fn ultra_fast_threshold() -> u64 {
    ULTRA_FAST_THRESHOLD_OVERRIDE.load(Ordering::Relaxed)
}

/// Overrides the default `FileUltraOffer` threshold (intended for fast tests
/// exercising the ultra path on e.g. `4 MiB` files). Returns the previous value.
pub fn set_ultra_fast_threshold_for_test(bytes: u64) -> u64 {
    ULTRA_FAST_THRESHOLD_OVERRIDE.swap(bytes, Ordering::Relaxed)
}

/// Returns the active process-default segment verification size.
pub fn ultra_segment_bytes() -> u64 {
    ULTRA_SEGMENT_BYTES_OVERRIDE.load(Ordering::Relaxed).max(1)
}

/// Overrides the default segment verification size (intended for fast tests).
/// Returns the previous value.
pub fn set_ultra_segment_bytes_for_test(bytes: u64) -> u64 {
    ULTRA_SEGMENT_BYTES_OVERRIDE.swap(bytes.max(1), Ordering::Relaxed)
}

/// Computes the `< 5 ms` O(1) sampled fingerprint:
/// `SHA256(b"YQFAST01" || size_le64 || head_1MiB || mid_1MiB || tail_1MiB)`.
///
/// Works deterministically for any file size `0..=FILE_MAX_SIZE`: files
/// smaller than `1 MiB` hash their full content in each window so the layout
/// has no special-case branch. Verifies file length did not change while
/// sampling.
pub fn compute_fast_file_id(path: &Path) -> io::Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut hasher = Sha256::new();
    hasher.update(FAST_ID_MAGIC);
    hasher.update(size.to_le_bytes());

    if size > 0 {
        let sample_len = size.min(FAST_ID_SAMPLE_BYTES as u64);
        let head_off = 0u64;
        let mid_off = (size - sample_len) / 2;
        let tail_off = size - sample_len;
        let mut buf = vec![0u8; SAMPLE_READ_BUF];
        for off in [head_off, mid_off, tail_off] {
            hash_range_into(&mut file, off, sample_len, &mut buf, &mut hasher)?;
        }
    }

    if file.metadata()?.len() != size {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "file changed size while computing fast_id",
        ));
    }
    Ok(hasher.finalize().into())
}

/// Computes the SHA-256 of `[offset, offset + len)` from an open file handle.
pub fn hash_file_range(file: &mut File, offset: u64, len: u64) -> io::Result<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; SAMPLE_READ_BUF];
    hash_range_into(file, offset, len, &mut buf, &mut hasher)?;
    Ok(hasher.finalize().into())
}

/// Opens `path` read-only without following symlinks/reparse points and
/// computes the SHA-256 of `[offset, offset + len)`.
pub fn hash_path_range(path: &Path, offset: u64, len: u64) -> io::Result<[u8; 32]> {
    let mut file = super::sink::open_artifact_readonly(path)?;
    hash_file_range(&mut file, offset, len)
}

fn hash_range_into(
    file: &mut File,
    offset: u64,
    len: u64,
    buf: &mut [u8],
    hasher: &mut Sha256,
) -> io::Result<()> {
    file.seek(SeekFrom::Start(offset))?;
    let mut remaining = len;
    while remaining > 0 {
        let want = remaining.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..want])?;
        hasher.update(&buf[..want]);
        remaining -= want as u64;
    }
    Ok(())
}

/// Total number of `segment_bytes` verification segments in a file of `file_size`.
pub fn segment_count(file_size: u64, segment_bytes: u64) -> u32 {
    if file_size == 0 {
        return 0;
    }
    let seg = segment_bytes.max(1);
    let count = file_size.div_ceil(seg);
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// Byte range `[start, end)` covered by `segment_index`, or `None` if out of range.
pub fn segment_range(segment_index: u32, file_size: u64, segment_bytes: u64) -> Option<(u64, u64)> {
    let seg = segment_bytes.max(1);
    let start = u64::from(segment_index).checked_mul(seg)?;
    if start >= file_size {
        return None;
    }
    let end = start.saturating_add(seg).min(file_size);
    Some((start, end))
}

/// Normalizes half-open `[start, end)` verified segment ranges to sorted,
/// non-overlapping, coalesced ranges clamped to `total_segments`.
pub fn normalize_segment_ranges(
    mut ranges: Vec<(u32, u32)>,
    total_segments: u32,
) -> Vec<(u32, u32)> {
    for r in &mut ranges {
        r.1 = r.1.min(total_segments);
    }
    ranges.retain(|&(s, e)| e > s);
    ranges.sort_unstable();
    let mut out: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
    for (s, e) in ranges {
        match out.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => out.push((s, e)),
        }
    }
    out
}

/// Inserts `[seg_idx, seg_idx + 1)` into sorted, merged `ranges`.
pub fn merge_segment_range(ranges: &mut Vec<(u32, u32)>, seg_idx: u32) {
    let mut start = seg_idx;
    let mut end = seg_idx.saturating_add(1);
    let mut merged = Vec::with_capacity(ranges.len() + 1);
    for &(s, e) in ranges.iter() {
        if e < start || s > end {
            merged.push((s, e));
        } else {
            start = start.min(s);
            end = end.max(e);
        }
    }
    merged.push((start, end));
    merged.sort_unstable();
    *ranges = merged;
}

/// Returns `true` if `seg_idx` is already present in `ranges`.
pub fn is_segment_verified(ranges: &[(u32, u32)], seg_idx: u32) -> bool {
    ranges.iter().any(|&(s, e)| seg_idx >= s && seg_idx < e)
}

/// Returns `true` when every segment `0..total_segments` has been verified.
pub fn all_segments_verified(ranges: &[(u32, u32)], total_segments: u32) -> bool {
    total_segments == 0
        || ranges
            .first()
            .is_some_and(|&(s, e)| s == 0 && e >= total_segments)
}

/// Number of contiguous verified segments starting from segment 0.
pub fn verified_prefix_segments(ranges: &[(u32, u32)]) -> u32 {
    match ranges.first() {
        Some(&(0, end)) => end,
        _ => 0,
    }
}

/// Builds an instant-start [`OfferMeta`] for a local file (`< 5 ms` O(1)
/// `fast_id`, no whole-file SHA-256 scan).
pub fn plan_ultra_transfer(path: &Path, id: TransferId) -> io::Result<OfferMeta> {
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
    if size > FILE_MAX_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("file size {size} is above FILE_MAX_SIZE ({FILE_MAX_SIZE})"),
        ));
    }
    let fast_id = compute_fast_file_id(path)?;
    Ok(OfferMeta {
        id,
        name,
        size,
        sha256: fast_id,
        chunk_len: FILE_CHUNK_LEN,
        streams: FILE_STREAMS,
    })
}

/// Cancellation-safe `read_exact` that suspends its active timeout whenever
/// `*paused` is `true` so a paused transfer never trips
/// `INBOUND_CHUNK_READ_TIMEOUT`. Evaluates `timeout_fn()` dynamically every
/// time an unpaused read window starts (including right after resuming).
pub(crate) async fn read_exact_pause_aware(
    recv: &mut RecvStream,
    buf: &mut [u8],
    timeout_fn: impl Fn() -> Duration,
    paused: &mut watch::Receiver<bool>,
) -> Result<(), ReadExactError> {
    let read_fut = recv.read_exact(buf);
    tokio::pin!(read_fut);
    loop {
        if *paused.borrow_and_update() {
            tokio::select! {
                res = &mut read_fut => return res,
                changed = paused.changed() => {
                    if changed.is_err() {
                        return Err(ReadExactError::ReadError(ReadError::ClosedStream));
                    }
                }
            }
        } else {
            let sleep = tokio::time::sleep(timeout_fn());
            tokio::pin!(sleep);
            tokio::select! {
                res = &mut read_fut => return res,
                _ = &mut sleep => {
                    return Err(ReadExactError::ReadError(ReadError::ClosedStream));
                }
                changed = paused.changed() => {
                    if changed.is_err() {
                        return Err(ReadExactError::ReadError(ReadError::ClosedStream));
                    }
                }
            }
        }
    }
}

/// Waits for `notify` up to `timeout` active (unpaused) duration. Returns
/// `Ok(true)` if notified, `Ok(false)` on timeout, or `Err(())` if cancelled.
pub(crate) async fn wait_notified_pause_aware(
    notify: &Notify,
    timeout: Duration,
    paused: &mut watch::Receiver<bool>,
    cancelled: &mut watch::Receiver<bool>,
) -> Result<bool, ()> {
    let notified = notify.notified();
    tokio::pin!(notified);
    loop {
        if *cancelled.borrow() {
            return Err(());
        }
        if *paused.borrow_and_update() {
            tokio::select! {
                _ = &mut notified => return Ok(true),
                changed = paused.changed() => {
                    if changed.is_err() {
                        return Err(());
                    }
                }
                changed = cancelled.changed() => {
                    if changed.is_err() || *cancelled.borrow() {
                        return Err(());
                    }
                }
            }
        } else {
            let sleep = tokio::time::sleep(timeout);
            tokio::pin!(sleep);
            tokio::select! {
                _ = &mut notified => return Ok(true),
                _ = &mut sleep => return Ok(false),
                changed = paused.changed() => {
                    if changed.is_err() {
                        return Err(());
                    }
                }
                changed = cancelled.changed() => {
                    if changed.is_err() || *cancelled.borrow() {
                        return Err(());
                    }
                }
            }
        }
    }
}

/// Streams an ultra single-file transfer in a single sequential pass from disk
/// while hashing every `meta.segment_bytes` segment in memory (zero second
/// disk read!), fanning chunks round-robin across `meta.streams` `LOW`-priority
/// QUIC uni streams, and emitting `ControlMessage::FileSegmentVerify` at each
/// segment boundary.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_ultra_outbound(
    transport: Arc<dyn FileTransport>,
    file_io: &super::engine::FileIo,
    id: TransferId,
    path: &Path,
    meta: &OfferMeta,
    segment_bytes: u64,
    start_offset: u64,
    mut paused: watch::Receiver<bool>,
    mut cancelled: watch::Receiver<bool>,
    done: Arc<AtomicU64>,
) -> io::Result<()> {
    if meta.chunk_len == 0 || meta.chunk_len > FILE_CHUNK_MAX_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid chunk_len",
        ));
    }
    if meta.size > FILE_MAX_SIZE || start_offset > meta.size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid offer size or start_offset",
        ));
    }
    let stream_count = usize::from(meta.streams.clamp(1, FILE_STREAMS));
    let mut txs = Vec::with_capacity(stream_count);
    let mut writers: JoinSet<io::Result<()>> = JoinSet::new();

    for _ in 0..stream_count {
        let mut send = transport
            .open_stream()
            .await
            .map_err(|e| io::Error::other(e.to_string()))?;
        priority::apply(&send, priority::LOW);
        send.write_all(&id)
            .await
            .map_err(|e| io::Error::other(e.to_string()))?;
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(4);
        txs.push(tx);
        let counter = Arc::clone(&done);
        let mut cancel_rx = cancelled.clone();
        writers.spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    changed = cancel_rx.changed() => {
                        if changed.is_err() || *cancel_rx.borrow() {
                            return Err(io::Error::other("transfer cancelled"));
                        }
                    }
                    item = rx.recv() => {
                        let Some(frame) = item else {
                            break;
                        };
                        let payload_len = frame.len() - FILE_CHUNK_HEADER_LEN;
                        send.write_chunk(frame.into())
                            .await
                            .map_err(|e| io::Error::other(e.to_string()))?;
                        counter.fetch_add(payload_len as u64, Ordering::Relaxed);
                    }
                }
            }
            if let Err(e) = send.finish() {
                debug!(error = %e, "finishing ultra file stream failed");
            }
            Ok(())
        });
    }

    let seg_bytes = segment_bytes.max(1);
    let total_segments = segment_count(meta.size, seg_bytes);
    let start_seg = u32::try_from(start_offset / seg_bytes).unwrap_or(total_segments);
    let aligned_start = u64::from(start_seg)
        .saturating_mul(seg_bytes)
        .min(meta.size);
    if aligned_start > 0 {
        done.fetch_add(aligned_start, Ordering::Relaxed);
    }

    let mut file = file_io.open_read(path).await?;
    // Segments are contiguous. Only a resumed transfer needs a seek.
    if aligned_start > 0 {
        file.seek(SeekFrom::Start(aligned_start)).await?;
    }
    let chunk_len = u64::from(meta.chunk_len);
    let mut stream_cursor = 0usize;
    let mut read_err: Option<io::Error> = None;

    'segments: for seg_idx in start_seg..total_segments {
        let Some((seg_start, seg_end)) = segment_range(seg_idx, meta.size, seg_bytes) else {
            break;
        };
        let mut hasher = Sha256::new();
        let mut offset = seg_start;
        while offset < seg_end {
            if let Err(e) = wait_while_paused(&mut paused, &mut cancelled).await {
                read_err = Some(e);
                break 'segments;
            }
            let want = (seg_end - offset).min(chunk_len) as usize;
            // Hand QUIC the owned frame without copying the payload into a
            // second send buffer. Only file bytes enter the segment digest.
            let mut frame = vec![0u8; FILE_CHUNK_HEADER_LEN + want];
            let (header, payload) = frame.split_at_mut(FILE_CHUNK_HEADER_LEN);
            header.copy_from_slice(&encode_chunk_header(offset, want as u32));
            if let Err(e) = file.read_exact(payload).await {
                read_err = Some(e);
                break 'segments;
            }
            hasher.update(payload);
            let tx = &txs[stream_cursor % stream_count];
            stream_cursor = stream_cursor.wrapping_add(1);
            if tx.send(frame).await.is_err() {
                read_err = Some(io::Error::other("ultra writer stream closed"));
                break 'segments;
            }
            offset += want as u64;
        }
        let digest: [u8; 32] = hasher.finalize().into();
        if let Err(e) = transport
            .send_control(ControlMessage::FileSegmentVerify {
                transfer_id: id,
                segment_index: seg_idx,
                sha256: digest,
            })
            .await
        {
            read_err = Some(io::Error::other(e.to_string()));
            break;
        }
    }

    drop(txs);
    if let Some(err) = read_err {
        writers.abort_all();
        return Err(err);
    }
    while let Some(res) = writers.join_next().await {
        match res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                writers.abort_all();
                return Err(e);
            }
            Err(e) => {
                writers.abort_all();
                return Err(io::Error::other(format!("ultra writer task failed: {e}")));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_id_is_deterministic_and_sensitive_to_head_mid_tail_and_size() {
        let dir = tempfile::tempdir().unwrap();
        let p1 = dir.path().join("a.bin");
        let mut data = vec![0x33u8; 4 * 1024 * 1024];
        std::fs::write(&p1, &data).unwrap();
        let id1 = compute_fast_file_id(&p1).unwrap();
        let id1_again = compute_fast_file_id(&p1).unwrap();
        assert_eq!(id1, id1_again);

        // Flip 1 byte in head, mid, and tail -> each must change fast_id.
        for pos in [10usize, 2 * 1024 * 1024, 4 * 1024 * 1024 - 10] {
            data[pos] ^= 0xFF;
            std::fs::write(&p1, &data).unwrap();
            let id_mod = compute_fast_file_id(&p1).unwrap();
            assert_ne!(id_mod, id1, "byte flip at {pos} must change fast_id");
            data[pos] ^= 0xFF;
        }
    }

    #[test]
    fn segment_range_and_verified_set_helpers() {
        assert_eq!(segment_count(0, 1024), 0);
        assert_eq!(segment_count(1024, 1024), 1);
        assert_eq!(segment_count(1025, 1024), 2);
        assert_eq!(segment_range(0, 1025, 1024), Some((0, 1024)));
        assert_eq!(segment_range(1, 1025, 1024), Some((1024, 1025)));
        assert_eq!(segment_range(2, 1025, 1024), None);

        let mut verified = Vec::new();
        merge_segment_range(&mut verified, 1);
        assert_eq!(verified, vec![(1, 2)]);
        assert_eq!(verified_prefix_segments(&verified), 0);
        assert!(!all_segments_verified(&verified, 2));
        merge_segment_range(&mut verified, 0);
        assert_eq!(verified, vec![(0, 2)]);
        assert_eq!(verified_prefix_segments(&verified), 2);
        assert!(all_segments_verified(&verified, 2));
    }
}
