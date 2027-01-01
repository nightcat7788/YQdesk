//! Zero-temp-disk resumable folder tree synchronization (`FEATURE_ULTRA_FILE_TRANSFER`).
//!
//! Replaces `.yqdir` staging bundles for peers announcing
//! [`crate::protocol::FEATURE_ULTRA_FILE_TRANSFER`]:
//! - Supports up to [`FOLDER_ULTRA_MAX_ENTRIES`] (`250,000`) entries and
//!   [`FILE_MAX_SIZE`] (`1 TiB`) total bytes with zero temporary disk usage on
//!   the sender.
//! - Uses iterative `std::fs::symlink_metadata` traversal on both ends,
//!   skipping/refusing symlinks and Windows reparse points.
//! - Reuses `<receive_dir>/<root_name>` in-place for resumability:
//!   - Already-complete matching files are skipped immediately (`O(1)`
//!     `fast_id` for `>= 1 MiB`, SHA-256 for `< 1 MiB`) and credited to `done`.
//!   - Partial large files (`>= 1 MiB`) resume from their verified
//!     `<rel_path>.part.yq` + `.part.yq.json` segment boundary.
//!   - Small files (`< 1 MiB`) stream packed back-to-back without per-file RTT.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use iroh::endpoint::{ReadExactError, RecvStream};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::sync::{Notify, watch};
use tokio::task::JoinSet;
use tracing::debug;

use super::archive::{
    ArchiveError, is_symlink_or_reparse, validate_archive_component, validate_archive_rel_path,
};
use super::engine::{FileIo, FileTransport};
use super::fast_hash::{
    all_segments_verified, compute_fast_file_id, hash_file_range, merge_segment_range,
    normalize_segment_ranges, read_exact_pause_aware, segment_count, segment_range,
    verified_prefix_segments, wait_notified_pause_aware,
};
use super::source::{hash_sized_file, wait_while_paused};
use crate::protocol::{
    ControlMessage, FILE_CHUNK_LEN, FILE_CHUNK_MAX_LEN, FILE_MAX_SIZE, FILE_STREAMS,
    FILE_TREE_NEED_BATCH_MAX_ITEMS, FOLDER_ULTRA_MAX_ENTRIES, FileReject, TransferId,
};
use crate::transport::priority;

/// Frozen 8-byte magic header on `TREE_STREAM_MANIFEST`.
pub const TREE_MANIFEST_MAGIC: &[u8; 8] = b"YQTREE01";

/// Files `>= 1 MiB` inside a folder use `.part.yq` + segment verification and
/// resume; files `< 1 MiB` stream packed back-to-back without per-file RTT.
pub const TREE_LARGE_FILE_THRESHOLD: u64 = 1024 * 1024;

/// Lightweight marker written inside `<receive_dir>/<root_name>` while a tree
/// sync is in progress; removed on completion or explicit `cancel()`.
pub const TREE_STATE_FILE: &str = ".yqtree.part.json";

pub(crate) const TREE_STREAM_MANIFEST: u8 = 0x01;
pub(crate) const TREE_STREAM_DATA: u8 = 0x02;

const DATA_FRAME_SMALL_FILE: u8 = 0x10;
const DATA_FRAME_LARGE_CHUNK: u8 = 0x11;
const DATA_FRAME_LARGE_SEG_VERIFY: u8 = 0x12;
const DATA_FRAME_END: u8 = 0xFF;

const FLAG_IS_DIR: u8 = 1 << 0;
const FLAG_FAST_FP: u8 = 1 << 1;

const MAX_REL_PATH_BYTES: usize = 4096;
const PART_SUFFIX: &str = ".part.yq";
const SIDECAR_SUFFIX: &str = ".part.yq.json";
const SIDECAR_FLUSH_STRIDE: u32 = 16;
const SIDECAR_FLUSH_INTERVAL: Duration = Duration::from_millis(50);

/// One entry in a folder tree sync manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeManifestEntry {
    pub rel_path: String,
    pub is_dir: bool,
    pub size: u64,
    pub fingerprint: [u8; 32],
    pub fast_fingerprint: bool,
}

/// Complete sender-side scan of a local directory (zero temporary disk files).
#[derive(Clone, Debug)]
pub struct TreeScan {
    pub root_name: String,
    pub entries: Vec<TreeManifestEntry>,
    pub total_bytes: u64,
}

#[derive(Serialize, Deserialize)]
struct TreeStateMarker {
    transfer_id: TransferId,
    root_name: String,
    total_entries: u32,
    total_bytes: u64,
}

#[derive(Serialize, Deserialize)]
struct TreePartSidecar {
    size: u64,
    fast_id: [u8; 32],
    ranges: Vec<(u64, u64)>,
    #[serde(default)]
    verified_segments: Vec<(u32, u32)>,
}

/// Accumulates receiver `FileTreeNeedBatch` frames on the sender side.
pub(crate) struct NeedAccumulator {
    items: Vec<(u32, u64)>,
    seen: HashSet<u32>,
    eof: bool,
    invalid: bool,
}

impl NeedAccumulator {
    pub(crate) fn new() -> Self {
        Self {
            items: Vec::new(),
            seen: HashSet::new(),
            eof: false,
            invalid: false,
        }
    }
}

/// Sender-side state for one active `FileTreeOffer` transfer.
pub(crate) struct TreeOutboundState {
    pub root_dir: PathBuf,
    pub scan: Arc<TreeScan>,
    pub segment_bytes: u64,
    pub need: Arc<Mutex<NeedAccumulator>>,
    pub need_notify: Arc<Notify>,
}

impl TreeOutboundState {
    pub(crate) fn new(root_dir: PathBuf, scan: TreeScan, segment_bytes: u64) -> Self {
        Self {
            root_dir,
            scan: Arc::new(scan),
            segment_bytes: segment_bytes.max(1),
            need: Arc::new(Mutex::new(NeedAccumulator::new())),
            need_notify: Arc::new(Notify::new()),
        }
    }

    /// Feeds one inbound `FileTreeNeedBatch` frame from the receiver.
    pub(crate) fn push_need_batch(&self, batch: &[(u32, u64)], eof: bool) -> bool {
        let mut acc = self.need.lock().unwrap_or_else(PoisonError::into_inner);
        if acc.eof || acc.invalid {
            return false;
        }
        if batch.len() > FILE_TREE_NEED_BATCH_MAX_ITEMS {
            acc.invalid = true;
            self.need_notify.notify_waiters();
            return false;
        }
        let max_entries = self.scan.entries.len();
        for &(idx, resume_offset) in batch {
            let Some(entry) = self.scan.entries.get(idx as usize) else {
                acc.invalid = true;
                self.need_notify.notify_waiters();
                return false;
            };
            if entry.is_dir || resume_offset > entry.size || !acc.seen.insert(idx) {
                acc.invalid = true;
                self.need_notify.notify_waiters();
                return false;
            }
            if acc.items.len() >= max_entries {
                acc.invalid = true;
                self.need_notify.notify_waiters();
                return false;
            }
            acc.items.push((idx, resume_offset));
        }
        if eof {
            acc.eof = true;
            self.need_notify.notify_waiters();
        }
        true
    }
}

/// Receiver-side state for one active `FileTreeOffer` transfer.
pub(crate) struct TreeInboundState {
    file_io: FileIo,
    pub root_dir: PathBuf,
    pub marker_path: PathBuf,
    pub total_entries: u32,
    pub total_bytes: u64,
    pub segment_bytes: u64,
    pub manifest: Arc<Mutex<Vec<TreeManifestEntry>>>,
    pub remaining_needed: Arc<Mutex<HashSet<u32>>>,
    pub active_parts: Arc<Mutex<HashMap<u32, (PathBuf, PathBuf)>>>,
    pub done_bytes: Arc<AtomicU64>,
    pub manifest_attached: Arc<AtomicBool>,
    pub data_streams_attached: Arc<AtomicU32>,
    pub data_streams_finished: Arc<AtomicU32>,
    pub expected_data_streams: Arc<AtomicU32>,
    pub finalized: Arc<AtomicBool>,
}

impl TreeInboundState {
    pub(crate) fn open(
        file_io: FileIo,
        receive_dir: &Path,
        transfer_id: TransferId,
        root_name: &str,
        total_entries: u32,
        total_bytes: u64,
        segment_bytes: u64,
    ) -> Result<Arc<Self>, FileReject> {
        validate_archive_component(root_name).map_err(|_| FileReject::NameRejected)?;
        if total_entries as usize > FOLDER_ULTRA_MAX_ENTRIES || total_bytes > FILE_MAX_SIZE {
            return Err(FileReject::TooLarge);
        }
        fs::create_dir_all(receive_dir).map_err(|_| FileReject::IoFailed)?;
        ensure_not_reparse_dir(receive_dir)?;
        let root_dir = receive_dir.join(root_name);
        match fs::symlink_metadata(&root_dir) {
            Ok(md) => {
                if is_symlink_or_reparse(&md) || !md.is_dir() {
                    return Err(FileReject::NameRejected);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&root_dir).map_err(|_| FileReject::IoFailed)?;
            }
            Err(_) => return Err(FileReject::IoFailed),
        }
        let marker_path = root_dir.join(TREE_STATE_FILE);
        if let Ok(md) = fs::symlink_metadata(&marker_path)
            && (is_symlink_or_reparse(&md) || md.is_dir())
        {
            return Err(FileReject::NameRejected);
        }
        let marker = TreeStateMarker {
            transfer_id,
            root_name: root_name.to_string(),
            total_entries,
            total_bytes,
        };
        if let Ok(bytes) = serde_json::to_vec(&marker) {
            let _ = fs::write(&marker_path, bytes);
        }
        Ok(Arc::new(Self {
            file_io,
            root_dir,
            marker_path,
            total_entries,
            total_bytes,
            segment_bytes: segment_bytes.max(1),
            manifest: Arc::new(Mutex::new(Vec::new())),
            remaining_needed: Arc::new(Mutex::new(HashSet::new())),
            active_parts: Arc::new(Mutex::new(HashMap::new())),
            done_bytes: Arc::new(AtomicU64::new(0)),
            manifest_attached: Arc::new(AtomicBool::new(false)),
            data_streams_attached: Arc::new(AtomicU32::new(0)),
            data_streams_finished: Arc::new(AtomicU32::new(0)),
            expected_data_streams: Arc::new(AtomicU32::new(0)),
            finalized: Arc::new(AtomicBool::new(false)),
        }))
    }

    /// Acquire the token inside the blocking worker, never on the runtime
    /// thread that schedules it.
    fn spawn_io<T: Send + 'static>(
        &self,
        operation: impl FnOnce() -> Result<T, FileReject> + Send + 'static,
    ) -> tokio::task::JoinHandle<Result<T, FileReject>> {
        let file_io = self.file_io.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = file_io.enter().map_err(|_| FileReject::IoFailed)?;
            operation()
        })
    }

    fn complete(&self) -> TreeStreamOutcome {
        if self.finalized.swap(true, Ordering::AcqRel) {
            return TreeStreamOutcome::Continue;
        }
        let Ok(_guard) = self.file_io.enter() else {
            return TreeStreamOutcome::Failed(FileReject::IoFailed, "IoFailed".into());
        };
        let _ = fs::remove_file(&self.marker_path);
        TreeStreamOutcome::Completed(self.root_dir.clone())
    }

    /// Removes `.yqtree.part.json` and any active `.part.yq` / `.part.yq.json`
    /// artifacts created during this tree sync (called on explicit `cancel()`).
    pub(crate) fn cleanup_on_cancel(&self) {
        let _ = fs::remove_file(&self.marker_path);
        let parts: Vec<(PathBuf, PathBuf)> = {
            let mut guard = self
                .active_parts
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.drain().map(|(_, paths)| paths).collect()
        };
        for (part, sidecar) in parts {
            let _ = fs::remove_file(part);
            let _ = fs::remove_file(sidecar);
        }
    }
}

/// Iteratively scans `root_dir` using `symlink_metadata`, skipping symlinks and
/// Windows reparse points, enforcing `<= FOLDER_ULTRA_MAX_ENTRIES` (`250,000`)
/// and `<= FILE_MAX_SIZE` (`1 TiB`) with ZERO temporary disk usage.
pub fn scan_tree_manifest(root_dir: &Path) -> Result<TreeScan, ArchiveError> {
    scan_tree_manifest_with_limits(root_dir, FOLDER_ULTRA_MAX_ENTRIES, FILE_MAX_SIZE)
}

/// Limit-parameterized variant of [`scan_tree_manifest`] for deterministic tests.
pub fn scan_tree_manifest_with_limits(
    root_dir: &Path,
    max_entries: usize,
    max_bytes: u64,
) -> Result<TreeScan, ArchiveError> {
    let root_md = fs::symlink_metadata(root_dir)?;
    if is_symlink_or_reparse(&root_md) {
        return Err(ArchiveError::SymlinkRefused);
    }
    if !root_md.is_dir() {
        return Err(ArchiveError::NotADirectory);
    }
    let root_name = root_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| ArchiveError::UnsafePath("directory has no name".into()))?;
    validate_archive_component(&root_name)?;

    let mut entries = Vec::new();
    let mut total_bytes = 0u64;
    let mut stack: Vec<(PathBuf, String)> = vec![(root_dir.to_path_buf(), String::new())];

    while let Some((cur_dir, rel_prefix)) = stack.pop() {
        let mut children: Vec<(String, PathBuf)> = Vec::new();
        for item in fs::read_dir(&cur_dir)? {
            let item = item?;
            let name = item.file_name().to_string_lossy().into_owned();
            children.push((name, item.path()));
        }
        // Sort ascending so entry_index is deterministic across reconnects.
        children.sort_by(|a, b| a.0.cmp(&b.0));

        let mut subdirs = Vec::new();
        for (name, path) in children {
            let md = fs::symlink_metadata(&path)?;
            if is_symlink_or_reparse(&md) {
                continue;
            }
            validate_archive_component(&name)?;
            let rel_path = if rel_prefix.is_empty() {
                name
            } else {
                format!("{rel_prefix}/{name}")
            };
            if rel_path.len() > MAX_REL_PATH_BYTES {
                return Err(ArchiveError::UnsafePath("relative path too long".into()));
            }
            if entries.len() >= max_entries {
                return Err(ArchiveError::TooManyEntries(max_entries));
            }
            if md.is_dir() {
                entries.push(TreeManifestEntry {
                    rel_path: rel_path.clone(),
                    is_dir: true,
                    size: 0,
                    fingerprint: [0u8; 32],
                    fast_fingerprint: false,
                });
                subdirs.push((path, rel_path));
            } else if md.is_file() {
                let size = md.len();
                total_bytes = total_bytes
                    .checked_add(size)
                    .ok_or(ArchiveError::TooLarge(max_bytes))?;
                if total_bytes > max_bytes {
                    return Err(ArchiveError::TooLarge(max_bytes));
                }
                let (fingerprint, fast_fingerprint) = if size == 0 {
                    ([0u8; 32], false)
                } else if size >= TREE_LARGE_FILE_THRESHOLD {
                    (compute_fast_file_id(&path)?, true)
                } else {
                    (hash_sized_file(&path, size)?, false)
                };
                entries.push(TreeManifestEntry {
                    rel_path,
                    is_dir: false,
                    size,
                    fingerprint,
                    fast_fingerprint,
                });
            }
        }
        // Push in reverse so DFS pops in sorted order.
        for subdir in subdirs.into_iter().rev() {
            stack.push(subdir);
        }
    }

    Ok(TreeScan {
        root_name,
        entries,
        total_bytes,
    })
}

/// Keep a stream for each active large-file worker, up to the existing
/// transfer limit. Each spare stream can read and publish packed small
/// files independently. Reserve at least one slot for each nonempty class.
fn packed_streams(indices: Vec<u32>, large_files: usize) -> Vec<Vec<u32>> {
    if indices.is_empty() {
        return Vec::new();
    }
    let count = usize::from(FILE_STREAMS)
        .saturating_sub(large_files)
        .max(1)
        .min(indices.len());
    if count == 1 {
        return vec![indices];
    }
    let mut streams: Vec<Vec<_>> = (0..count)
        .map(|_| Vec::with_capacity(indices.len().div_ceil(count)))
        .collect();
    for (position, idx) in indices.into_iter().enumerate() {
        streams[position % count].push(idx);
    }
    streams
}

/// Runs the sender side of a `FileTreeOffer` transfer after `FileAnswer(accepted=true)`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_tree_outbound(
    transport: Arc<dyn FileTransport>,
    file_io: FileIo,
    id: TransferId,
    state: Arc<TreeOutboundState>,
    mut paused: watch::Receiver<bool>,
    mut cancelled: watch::Receiver<bool>,
    done: Arc<AtomicU64>,
    need_timeout: Duration,
    on_progress: impl Fn() + Send + Sync + 'static,
) -> io::Result<()> {
    // 1. Stream the manifest over a single LOW-priority uni stream.
    let mut m_stream = transport
        .open_stream()
        .await
        .map_err(|e| io::Error::other(e.to_string()))?;
    priority::apply(&m_stream, priority::LOW);
    let mut header = Vec::with_capacity(16 + 1 + 8 + 4);
    header.extend_from_slice(&id);
    header.push(TREE_STREAM_MANIFEST);
    header.extend_from_slice(TREE_MANIFEST_MAGIC);
    header.extend_from_slice(&(state.scan.entries.len() as u32).to_le_bytes());
    m_stream
        .write_all(&header)
        .await
        .map_err(|e| io::Error::other(e.to_string()))?;

    let mut batch_buf = Vec::with_capacity(64 * 1024);
    for entry in &state.scan.entries {
        wait_while_paused(&mut paused, &mut cancelled).await?;
        let flags = (u8::from(entry.is_dir) * FLAG_IS_DIR)
            | (u8::from(entry.fast_fingerprint) * FLAG_FAST_FP);
        let path_bytes = entry.rel_path.as_bytes();
        batch_buf.push(flags);
        batch_buf.extend_from_slice(&(path_bytes.len() as u16).to_le_bytes());
        batch_buf.extend_from_slice(path_bytes);
        batch_buf.extend_from_slice(&entry.size.to_le_bytes());
        batch_buf.extend_from_slice(&entry.fingerprint);
        if batch_buf.len() >= 64 * 1024 {
            m_stream
                .write_all(&batch_buf)
                .await
                .map_err(|e| io::Error::other(e.to_string()))?;
            batch_buf.clear();
        }
    }
    if !batch_buf.is_empty() {
        m_stream
            .write_all(&batch_buf)
            .await
            .map_err(|e| io::Error::other(e.to_string()))?;
    }
    if let Err(e) = m_stream.finish() {
        debug!(error = %e, "finishing tree manifest stream failed");
    }

    // 2. Wait for the receiver's `FileTreeNeedBatch` frames up to `eof: true`.
    loop {
        {
            let acc = state.need.lock().unwrap_or_else(PoisonError::into_inner);
            if acc.invalid {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid FileTreeNeedBatch from receiver",
                ));
            }
            if acc.eof {
                break;
            }
        }
        match wait_notified_pause_aware(
            &state.need_notify,
            need_timeout,
            &mut paused,
            &mut cancelled,
        )
        .await
        {
            Ok(true) => continue,
            Ok(false) => return Err(io::Error::other("Incomplete")),
            Err(()) => return Err(io::Error::other("transfer cancelled")),
        }
    }

    let needed: Vec<(u32, u64)> = {
        let acc = state.need.lock().unwrap_or_else(PoisonError::into_inner);
        acc.items.clone()
    };

    // Credit already-complete / resumed bytes on the sender immediately.
    let remaining_wire_bytes: u64 = needed
        .iter()
        .map(|&(idx, off)| {
            state
                .scan
                .entries
                .get(idx as usize)
                .map_or(0, |e| e.size.saturating_sub(off))
        })
        .sum();
    let skipped = state.scan.total_bytes.saturating_sub(remaining_wire_bytes);
    if skipped > 0 {
        done.fetch_add(skipped, Ordering::Relaxed);
        on_progress();
    }

    if needed.is_empty() {
        return Ok(());
    }

    // 3. Partition needed entries: packed streams for small files (< 1 MiB) +
    //    parallel work-queue streams for large files (>= 1 MiB).
    let mut small_files = Vec::new();
    let mut large_files = VecDeque::new();
    for (idx, off) in needed {
        let entry = &state.scan.entries[idx as usize];
        if entry.size < TREE_LARGE_FILE_THRESHOLD {
            small_files.push(idx);
        } else {
            large_files.push_back((idx, off));
        }
    }

    let small_streams = packed_streams(small_files, large_files.len());
    let max_large = usize::from(FILE_STREAMS) - small_streams.len();
    let large_streams = large_files.len().min(max_large);
    let total_data_streams = (small_streams.len() + large_streams) as u8;

    let on_progress = Arc::new(on_progress);
    let mut tasks: JoinSet<io::Result<()>> = JoinSet::new();

    for small_files in small_streams {
        let transport = Arc::clone(&transport);
        let file_io = file_io.clone();
        let state = Arc::clone(&state);
        let mut paused = paused.clone();
        let mut cancelled = cancelled.clone();
        let done = Arc::clone(&done);
        let on_progress = Arc::clone(&on_progress);
        tasks.spawn(async move {
            let mut send = transport
                .open_stream()
                .await
                .map_err(|e| io::Error::other(e.to_string()))?;
            priority::apply(&send, priority::LOW);
            let mut hdr = [0u8; 18];
            hdr[..16].copy_from_slice(&id);
            hdr[16] = TREE_STREAM_DATA;
            hdr[17] = total_data_streams;
            send.write_all(&hdr)
                .await
                .map_err(|e| io::Error::other(e.to_string()))?;

            let mut last_emit = Instant::now();
            for idx in small_files {
                wait_while_paused(&mut paused, &mut cancelled).await?;
                let entry = &state.scan.entries[idx as usize];
                let abs_path = join_rel_path(&state.root_dir, &entry.rel_path);
                let expected_size = entry.size;
                let file_io = file_io.clone();
                let data = tokio::task::spawn_blocking(move || -> io::Result<Vec<u8>> {
                    let _guard = file_io.enter()?;
                    check_tree_source(&abs_path)?;
                    let bytes = fs::read(&abs_path)?;
                    if bytes.len() as u64 != expected_size {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "file size changed during tree send",
                        ));
                    }
                    Ok(bytes)
                })
                .await
                .map_err(|e| io::Error::other(e.to_string()))??;

                let mut fhdr = [0u8; 9];
                fhdr[0] = DATA_FRAME_SMALL_FILE;
                fhdr[1..5].copy_from_slice(&idx.to_le_bytes());
                fhdr[5..9].copy_from_slice(&(data.len() as u32).to_le_bytes());
                send.write_all(&fhdr)
                    .await
                    .map_err(|e| io::Error::other(e.to_string()))?;
                if !data.is_empty() {
                    send.write_chunk(data.into())
                        .await
                        .map_err(|e| io::Error::other(e.to_string()))?;
                    done.fetch_add(expected_size, Ordering::Relaxed);
                }
                if last_emit.elapsed() >= Duration::from_millis(50) {
                    on_progress();
                    last_emit = Instant::now();
                }
            }
            send.write_all(&[DATA_FRAME_END])
                .await
                .map_err(|e| io::Error::other(e.to_string()))?;
            let _ = send.finish();
            on_progress();
            Ok(())
        });
    }

    if large_streams > 0 {
        let queue = Arc::new(Mutex::new(large_files));
        for _ in 0..large_streams {
            let transport = Arc::clone(&transport);
            let file_io = file_io.clone();
            let state = Arc::clone(&state);
            let queue = Arc::clone(&queue);
            let mut paused = paused.clone();
            let mut cancelled = cancelled.clone();
            let done = Arc::clone(&done);
            let on_progress = Arc::clone(&on_progress);
            tasks.spawn(async move {
                let mut send = transport
                    .open_stream()
                    .await
                    .map_err(|e| io::Error::other(e.to_string()))?;
                priority::apply(&send, priority::LOW);
                let mut hdr = [0u8; 18];
                hdr[..16].copy_from_slice(&id);
                hdr[16] = TREE_STREAM_DATA;
                hdr[17] = total_data_streams;
                send.write_all(&hdr)
                    .await
                    .map_err(|e| io::Error::other(e.to_string()))?;

                let seg_bytes = state.segment_bytes.max(1);
                let mut buf = vec![0u8; FILE_CHUNK_LEN as usize];
                let mut last_emit = Instant::now();

                loop {
                    let next = queue
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .pop_front();
                    let Some((idx, resume_offset)) = next else {
                        break;
                    };
                    let entry = &state.scan.entries[idx as usize];
                    let abs_path = join_rel_path(&state.root_dir, &entry.rel_path);
                    let file_io = file_io.clone();
                    let file = tokio::task::spawn_blocking(move || {
                        let _guard = file_io.enter()?;
                        check_tree_source(&abs_path)?;
                        File::open(abs_path)
                    })
                    .await
                    .map_err(io::Error::other)??;
                    let mut file = tokio::fs::File::from_std(file);
                    let total_segs = segment_count(entry.size, seg_bytes);
                    let start_seg = u32::try_from(resume_offset / seg_bytes).unwrap_or(total_segs);

                    for seg_idx in start_seg..total_segs {
                        let Some((seg_start, seg_end)) =
                            segment_range(seg_idx, entry.size, seg_bytes)
                        else {
                            break;
                        };
                        file.seek(SeekFrom::Start(seg_start)).await?;
                        let mut hasher = Sha256::new();
                        let mut offset = seg_start;
                        while offset < seg_end {
                            wait_while_paused(&mut paused, &mut cancelled).await?;
                            let want = (seg_end - offset).min(buf.len() as u64) as usize;
                            file.read_exact(&mut buf[..want]).await?;
                            hasher.update(&buf[..want]);
                            let mut fhdr = [0u8; 17];
                            fhdr[0] = DATA_FRAME_LARGE_CHUNK;
                            fhdr[1..5].copy_from_slice(&idx.to_le_bytes());
                            fhdr[5..13].copy_from_slice(&offset.to_le_bytes());
                            fhdr[13..17].copy_from_slice(&(want as u32).to_le_bytes());
                            send.write_all(&fhdr)
                                .await
                                .map_err(|e| io::Error::other(e.to_string()))?;
                            send.write_all(&buf[..want])
                                .await
                                .map_err(|e| io::Error::other(e.to_string()))?;
                            done.fetch_add(want as u64, Ordering::Relaxed);
                            if last_emit.elapsed() >= Duration::from_millis(50) {
                                on_progress();
                                last_emit = Instant::now();
                            }
                            offset += want as u64;
                        }
                        let digest: [u8; 32] = hasher.finalize().into();
                        let mut vhdr = [0u8; 41];
                        vhdr[0] = DATA_FRAME_LARGE_SEG_VERIFY;
                        vhdr[1..5].copy_from_slice(&idx.to_le_bytes());
                        vhdr[5..9].copy_from_slice(&seg_idx.to_le_bytes());
                        vhdr[9..41].copy_from_slice(&digest);
                        send.write_all(&vhdr)
                            .await
                            .map_err(|e| io::Error::other(e.to_string()))?;
                    }
                }
                send.write_all(&[DATA_FRAME_END])
                    .await
                    .map_err(|e| io::Error::other(e.to_string()))?;
                let _ = send.finish();
                on_progress();
                Ok(())
            });
        }
    }

    let mut first_err = None;
    while let Some(res) = tasks.join_next().await {
        match res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                if first_err.is_none() {
                    first_err = Some(e);
                    tasks.abort_all();
                }
            }
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(io::Error::other(format!("tree data task failed: {e}")));
                    tasks.abort_all();
                }
            }
        }
    }
    if let Some(err) = first_err {
        return Err(err);
    }
    Ok(())
}

/// Outcomes of reading one inbound `tree_sync` stream.
pub(crate) enum TreeStreamOutcome {
    /// Stream finished cleanly; more streams may still be in flight.
    Continue,
    /// All needed files landed and verified; transfer is complete.
    Completed(PathBuf),
    /// Fatal protocol, integrity, or I/O failure.
    Failed(FileReject, String),
}

/// Processes one inbound `StreamKind::File` uni stream belonging to a
/// `FileTreeOffer` transfer (after the 16-byte `transfer_id` was read).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_tree_incoming_stream(
    transport: Arc<dyn FileTransport>,
    id: TransferId,
    tree: Arc<TreeInboundState>,
    mut recv: RecvStream,
    timeout_fn: impl Fn() -> Duration,
    mut paused: watch::Receiver<bool>,
    on_progress: impl Fn(u64) + Send + Sync + 'static,
) -> TreeStreamOutcome {
    let mut role = [0u8; 1];
    if read_exact_pause_aware(&mut recv, &mut role, &timeout_fn, &mut paused)
        .await
        .is_err()
    {
        let _ = recv.stop(0u32.into());
        return TreeStreamOutcome::Failed(FileReject::Incomplete, "Incomplete".into());
    }
    match role[0] {
        TREE_STREAM_MANIFEST => {
            if tree.manifest_attached.swap(true, Ordering::AcqRel) {
                let _ = recv.stop(0u32.into());
                return TreeStreamOutcome::Continue;
            }
            run_manifest_recv(transport, id, tree, recv, timeout_fn, paused, on_progress).await
        }
        TREE_STREAM_DATA => run_data_recv(tree, recv, timeout_fn, paused, on_progress).await,
        _ => {
            let _ = recv.stop(0u32.into());
            TreeStreamOutcome::Failed(FileReject::Incomplete, "invalid tree stream role".into())
        }
    }
}

async fn run_manifest_recv(
    transport: Arc<dyn FileTransport>,
    id: TransferId,
    tree: Arc<TreeInboundState>,
    mut recv: RecvStream,
    timeout_fn: impl Fn() -> Duration,
    mut paused: watch::Receiver<bool>,
    on_progress: impl Fn(u64) + Send + Sync + 'static,
) -> TreeStreamOutcome {
    let mut mhdr = [0u8; 12];
    if read_exact_pause_aware(&mut recv, &mut mhdr, &timeout_fn, &mut paused)
        .await
        .is_err()
    {
        return TreeStreamOutcome::Failed(FileReject::Incomplete, "Incomplete".into());
    }
    if &mhdr[..8] != TREE_MANIFEST_MAGIC {
        return TreeStreamOutcome::Failed(FileReject::Incomplete, "bad tree manifest magic".into());
    }
    let count = u32::from_le_bytes([mhdr[8], mhdr[9], mhdr[10], mhdr[11]]);
    if count != tree.total_entries || count as usize > FOLDER_ULTRA_MAX_ENTRIES {
        return TreeStreamOutcome::Failed(FileReject::TooLarge, "TooLarge".into());
    }

    let mut manifest = Vec::with_capacity((count as usize).min(4096));
    let mut need_items: Vec<(u32, u64)> = Vec::new();
    let mut running_bytes = 0u64;
    let mut manifest_bytes = 0usize;
    const MAX_MANIFEST_TOTAL_BYTES: usize = 32 * 1024 * 1024;
    let mut batch: Vec<(u32, TreeManifestEntry)> = Vec::with_capacity(256);

    for idx in 0..count {
        let mut ehdr = [0u8; 3];
        if read_exact_pause_aware(&mut recv, &mut ehdr, &timeout_fn, &mut paused)
            .await
            .is_err()
        {
            return TreeStreamOutcome::Failed(FileReject::Incomplete, "Incomplete".into());
        }
        let flags = ehdr[0];
        let path_len = u16::from_le_bytes([ehdr[1], ehdr[2]]) as usize;
        if path_len == 0 || path_len > MAX_REL_PATH_BYTES {
            return TreeStreamOutcome::Failed(FileReject::NameRejected, "NameRejected".into());
        }
        manifest_bytes = manifest_bytes.saturating_add(path_len).saturating_add(43);
        if manifest_bytes > MAX_MANIFEST_TOTAL_BYTES {
            return TreeStreamOutcome::Failed(FileReject::TooLarge, "TooLarge".into());
        }
        let mut path_buf = vec![0u8; path_len];
        if read_exact_pause_aware(&mut recv, &mut path_buf, &timeout_fn, &mut paused)
            .await
            .is_err()
        {
            return TreeStreamOutcome::Failed(FileReject::Incomplete, "Incomplete".into());
        }
        let Ok(rel_path) = String::from_utf8(path_buf) else {
            return TreeStreamOutcome::Failed(FileReject::NameRejected, "NameRejected".into());
        };
        if validate_archive_rel_path(&rel_path).is_err() {
            return TreeStreamOutcome::Failed(FileReject::NameRejected, "NameRejected".into());
        }
        let mut tail = [0u8; 40];
        if read_exact_pause_aware(&mut recv, &mut tail, &timeout_fn, &mut paused)
            .await
            .is_err()
        {
            return TreeStreamOutcome::Failed(FileReject::Incomplete, "Incomplete".into());
        }
        let size = u64::from_le_bytes(tail[0..8].try_into().unwrap());
        let mut fingerprint = [0u8; 32];
        fingerprint.copy_from_slice(&tail[8..40]);
        let is_dir = (flags & FLAG_IS_DIR) != 0;
        let fast_fingerprint = (flags & FLAG_FAST_FP) != 0;
        if !is_dir {
            let Some(next_total) = running_bytes.checked_add(size) else {
                return TreeStreamOutcome::Failed(FileReject::TooLarge, "TooLarge".into());
            };
            if next_total > FILE_MAX_SIZE || next_total > tree.total_bytes {
                return TreeStreamOutcome::Failed(FileReject::TooLarge, "TooLarge".into());
            }
            running_bytes = next_total;
        }
        let entry = TreeManifestEntry {
            rel_path,
            is_dir,
            size,
            fingerprint,
            fast_fingerprint,
        };
        manifest.push(entry.clone());
        batch.push((idx, entry));

        if batch.len() >= 256 || idx + 1 == count {
            let chunk = std::mem::take(&mut batch);
            let root = tree.root_dir.clone();
            let seg_bytes = tree.segment_bytes;
            let checked = tree
                .spawn_io(move || reconcile_manifest_batch(&root, &chunk, seg_bytes))
                .await;
            match checked {
                Ok(Ok((batch_need, credited))) => {
                    need_items.extend(batch_need);
                    if credited > 0 {
                        let new_done =
                            tree.done_bytes.fetch_add(credited, Ordering::Relaxed) + credited;
                        on_progress(new_done);
                    }
                }
                Ok(Err(reject)) => {
                    return TreeStreamOutcome::Failed(reject.clone(), format!("{reject:?}"));
                }
                Err(e) => {
                    return TreeStreamOutcome::Failed(FileReject::IoFailed, e.to_string());
                }
            }
        }
    }

    {
        *tree.manifest.lock().unwrap_or_else(PoisonError::into_inner) = manifest;
        let mut rem = tree
            .remaining_needed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for &(idx, _) in &need_items {
            rem.insert(idx);
        }
    }

    // Send bounded `FileTreeNeedBatch` frames (`<= 2,048` items each).
    if need_items.is_empty() {
        if transport
            .send_control(ControlMessage::FileTreeNeedBatch {
                transfer_id: id,
                items: Vec::new(),
                eof: true,
            })
            .await
            .is_err()
        {
            return TreeStreamOutcome::Failed(FileReject::Incomplete, "Incomplete".into());
        }
        return tree.complete();
    }

    let chunks: Vec<&[(u32, u64)]> = need_items.chunks(FILE_TREE_NEED_BATCH_MAX_ITEMS).collect();
    let total_chunks = chunks.len();
    for (i, slice) in chunks.into_iter().enumerate() {
        let eof = i + 1 == total_chunks;
        if transport
            .send_control(ControlMessage::FileTreeNeedBatch {
                transfer_id: id,
                items: slice.to_vec(),
                eof,
            })
            .await
            .is_err()
        {
            return TreeStreamOutcome::Failed(FileReject::Incomplete, "Incomplete".into());
        }
    }
    TreeStreamOutcome::Continue
}

/// Checks a batch of manifest entries against `<root>` in-place:
/// creates directories, skips matching files, creates `0 B` files, and returns
/// `(needed_entries, credited_bytes)`.
fn reconcile_manifest_batch(
    root: &Path,
    batch: &[(u32, TreeManifestEntry)],
    segment_bytes: u64,
) -> Result<(Vec<(u32, u64)>, u64), FileReject> {
    let mut need = Vec::new();
    let mut credited = 0u64;

    for (idx, entry) in batch {
        if entry.is_dir {
            let comps: Vec<&str> = entry.rel_path.split('/').collect();
            ensure_safe_dir_chain(root, &comps)?;
            continue;
        }
        let target = ensure_safe_target_file(root, &entry.rel_path)?;
        if entry.size == 0 {
            match fs::symlink_metadata(&target) {
                Ok(md) if !is_symlink_or_reparse(&md) && md.is_file() && md.len() == 0 => {}
                Ok(md) if !is_symlink_or_reparse(&md) && md.is_file() => {
                    fs::write(&target, []).map_err(|_| FileReject::IoFailed)?;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    File::create(&target).map_err(|_| FileReject::IoFailed)?;
                }
                _ => return Err(FileReject::NameRejected),
            }
            continue;
        }

        // Check if target already exists and matches size + fingerprint!
        if let Ok(md) = fs::symlink_metadata(&target)
            && !is_symlink_or_reparse(&md)
            && md.is_file()
            && md.len() == entry.size
        {
            let matched = if entry.fast_fingerprint {
                compute_fast_file_id(&target).is_ok_and(|fp| fp == entry.fingerprint)
            } else {
                hash_sized_file(&target, entry.size).is_ok_and(|fp| fp == entry.fingerprint)
            };
            if matched {
                credited = credited.saturating_add(entry.size);
                // Clean any stale .part.yq left from an older run.
                let (part, sidecar) = part_and_sidecar_paths(&target);
                let _ = fs::remove_file(part);
                let _ = fs::remove_file(sidecar);
                continue;
            }
        }

        // For large files (>= 1 MiB), inspect `.part.yq` + `.part.yq.json` for
        // a verified segment resume offset!
        if entry.size >= TREE_LARGE_FILE_THRESHOLD {
            let (part_path, sidecar_path) = part_and_sidecar_paths(&target);
            let resume_off =
                inspect_tree_part_resume(&part_path, &sidecar_path, entry, segment_bytes);
            if resume_off >= entry.size {
                // Every segment was already hash-verified before a prior crash right
                // before `publish`; promote `.part.yq` directly instead of requesting
                // `start_seg == total_segs` (which would send 0 segments and stall).
                if publish_tree_file_inplace(&part_path, &target).is_ok() {
                    let _ = fs::remove_file(&sidecar_path);
                    credited = credited.saturating_add(entry.size);
                    continue;
                }
                let _ = fs::remove_file(&part_path);
                let _ = fs::remove_file(&sidecar_path);
                need.push((*idx, 0));
            } else {
                if resume_off > 0 {
                    credited = credited.saturating_add(resume_off);
                }
                need.push((*idx, resume_off));
            }
        } else {
            need.push((*idx, 0));
        }
    }
    Ok((need, credited))
}

fn inspect_tree_part_resume(
    part_path: &Path,
    sidecar_path: &Path,
    entry: &TreeManifestEntry,
    segment_bytes: u64,
) -> u64 {
    let Ok(part_md) = fs::symlink_metadata(part_path) else {
        return 0;
    };
    if is_symlink_or_reparse(&part_md) || !part_md.is_file() {
        return 0;
    }
    let Ok(sc_md) = fs::symlink_metadata(sidecar_path) else {
        return 0;
    };
    if is_symlink_or_reparse(&sc_md) || !sc_md.is_file() {
        return 0;
    }
    let Ok(bytes) = fs::read(sidecar_path) else {
        return 0;
    };
    let Ok(sc) = serde_json::from_slice::<TreePartSidecar>(&bytes) else {
        return 0;
    };
    if sc.size != entry.size || sc.fast_id != entry.fingerprint {
        return 0;
    }
    let ceiling = part_md.len().min(entry.size);
    let total_segs = segment_count(entry.size, segment_bytes);
    let max_phys_segs = if ceiling == entry.size {
        total_segs
    } else {
        u32::try_from(ceiling / segment_bytes.max(1)).unwrap_or(0)
    };
    let verified = normalize_segment_ranges(sc.verified_segments, max_phys_segs);
    let prefix_segs = verified_prefix_segments(&verified);
    u64::from(prefix_segs)
        .saturating_mul(segment_bytes.max(1))
        .min(ceiling)
}

/// Maximum concurrently open large-file receivers per inbound tree data stream.
const MAX_ACTIVE_LARGE_PER_STREAM: usize = 4;
/// Maximum discrete out-of-order ranges tracked inside one `LargeFileReceiver`.
const MAX_LARGE_DISCRETE_RANGES: usize = 64;

struct LargeFileReceiver {
    target_path: PathBuf,
    part_path: PathBuf,
    sidecar_path: PathBuf,
    size: u64,
    fast_id: [u8; 32],
    segment_bytes: u64,
    file: Option<File>,
    sidecar_file: Option<File>,
    ranges: Vec<(u64, u64)>,
    verified_segments: Vec<(u32, u32)>,
    dirty_chunks: u32,
    dirty: bool,
    last_flush: Instant,
}

impl LargeFileReceiver {
    fn open(
        root: &Path,
        entry: &TreeManifestEntry,
        segment_bytes: u64,
    ) -> Result<Self, FileReject> {
        let target_path = ensure_safe_target_file(root, &entry.rel_path)?;
        let (part_path, sidecar_path) = part_and_sidecar_paths(&target_path);
        let resume_off = inspect_tree_part_resume(&part_path, &sidecar_path, entry, segment_bytes);
        let total_segs = segment_count(entry.size, segment_bytes);
        let kept_segs = if resume_off == entry.size {
            total_segs
        } else {
            u32::try_from(resume_off / segment_bytes.max(1)).unwrap_or(0)
        };
        let file = super::sink::open_artifact(&part_path).map_err(|_| FileReject::IoFailed)?;
        if resume_off == 0 {
            let _ = file.set_len(0);
        } else if file.metadata().is_ok_and(|m| m.len() > entry.size) {
            let _ = file.set_len(entry.size);
        }
        let ranges = if resume_off > 0 {
            vec![(0, resume_off)]
        } else {
            Vec::new()
        };
        let verified_segments = if kept_segs > 0 {
            vec![(0, kept_segs)]
        } else {
            Vec::new()
        };
        let sidecar_file =
            super::sink::open_artifact(&sidecar_path).map_err(|_| FileReject::IoFailed)?;
        let mut rec = Self {
            target_path,
            part_path,
            sidecar_path,
            size: entry.size,
            fast_id: entry.fingerprint,
            segment_bytes: segment_bytes.max(1),
            file: Some(file),
            sidecar_file: Some(sidecar_file),
            ranges,
            verified_segments,
            dirty_chunks: 0,
            dirty: false,
            last_flush: Instant::now(),
        };
        rec.flush_sidecar().map_err(|_| FileReject::IoFailed)?;
        Ok(rec)
    }

    fn write_chunk(&mut self, offset: u64, data: &[u8]) -> Result<u64, FileReject> {
        let Some(end) = offset.checked_add(data.len() as u64) else {
            return Err(FileReject::TooLarge);
        };
        if end > self.size {
            return Err(FileReject::TooLarge);
        }
        if data.is_empty() {
            return Ok(0);
        }
        let mut next_ranges = self.ranges.clone();
        merge_u64_range(&mut next_ranges, offset, end);
        if next_ranges.len() > MAX_LARGE_DISCRETE_RANGES {
            return Err(FileReject::IoFailed);
        }
        let overlap: u64 = self
            .ranges
            .iter()
            .map(|&(s, e)| e.min(end).saturating_sub(s.max(offset)))
            .sum();
        let file = self.file.as_mut().ok_or(FileReject::IoFailed)?;
        file.seek(SeekFrom::Start(offset))
            .map_err(|_| FileReject::IoFailed)?;
        file.write_all(data).map_err(|_| FileReject::IoFailed)?;
        self.ranges = next_ranges;
        let added = (end - offset).saturating_sub(overlap);
        self.dirty_chunks += 1;
        self.dirty = true;
        if self.dirty_chunks >= SIDECAR_FLUSH_STRIDE
            || self.last_flush.elapsed() >= SIDECAR_FLUSH_INTERVAL
        {
            self.flush_sidecar().map_err(|_| FileReject::IoFailed)?;
        }
        Ok(added)
    }

    fn verify_segment(&mut self, seg_idx: u32, expected: &[u8; 32]) -> Result<bool, FileReject> {
        let Some((seg_start, seg_end)) = segment_range(seg_idx, self.size, self.segment_bytes)
        else {
            return Err(FileReject::Incomplete);
        };
        if !self
            .ranges
            .iter()
            .any(|&(s, e)| s <= seg_start && e >= seg_end)
        {
            return Err(FileReject::Incomplete);
        }
        let file = self.file.as_mut().ok_or(FileReject::IoFailed)?;
        let actual = hash_file_range(file, seg_start, seg_end - seg_start)
            .map_err(|_| FileReject::IoFailed)?;
        if actual != *expected {
            self.discard();
            return Err(FileReject::HashMismatch);
        }
        merge_segment_range(&mut self.verified_segments, seg_idx);
        self.flush_sidecar().map_err(|_| FileReject::IoFailed)?;
        let complete = self
            .ranges
            .first()
            .is_some_and(|&(s, e)| s == 0 && e == self.size);
        let total_segs = segment_count(self.size, self.segment_bytes);
        Ok(complete && all_segments_verified(&self.verified_segments, total_segs))
    }

    fn publish(mut self) -> Result<(), FileReject> {
        self.dirty = false;
        let file = self.file.take().ok_or(FileReject::IoFailed)?;
        let len = file.metadata().map_err(|_| FileReject::IoFailed)?.len();
        drop(file);
        drop(self.sidecar_file.take());
        if len != self.size {
            let _ = fs::remove_file(&self.part_path);
            let _ = fs::remove_file(&self.sidecar_path);
            return Err(FileReject::HashMismatch);
        }
        publish_tree_file_inplace(&self.part_path, &self.target_path)
            .map_err(|_| FileReject::IoFailed)?;
        let _ = fs::remove_file(&self.sidecar_path);
        Ok(())
    }

    fn discard(&mut self) {
        self.dirty = false;
        drop(self.file.take());
        drop(self.sidecar_file.take());
        let _ = fs::remove_file(&self.part_path);
        let _ = fs::remove_file(&self.sidecar_path);
    }

    fn flush_sidecar(&mut self) -> io::Result<()> {
        let sc = TreePartSidecar {
            size: self.size,
            fast_id: self.fast_id,
            ranges: self.ranges.clone(),
            verified_segments: self.verified_segments.clone(),
        };
        let bytes = serde_json::to_vec(&sc).map_err(io::Error::other)?;
        // Handle-only, including when Drop flushes progress after disconnect.
        let f = self
            .sidecar_file
            .as_mut()
            .ok_or_else(|| io::Error::other("tree sidecar already closed"))?;
        f.seek(SeekFrom::Start(0))?;
        f.write_all(&bytes)?;
        f.set_len(bytes.len() as u64)?;
        self.dirty = false;
        self.dirty_chunks = 0;
        self.last_flush = Instant::now();
        Ok(())
    }
}

impl Drop for LargeFileReceiver {
    fn drop(&mut self) {
        if self.dirty {
            let _ = self.flush_sidecar();
        }
    }
}

async fn run_data_recv(
    tree: Arc<TreeInboundState>,
    mut recv: RecvStream,
    timeout_fn: impl Fn() -> Duration,
    mut paused: watch::Receiver<bool>,
    on_progress: impl Fn(u64) + Send + Sync + 'static,
) -> TreeStreamOutcome {
    let mut total_buf = [0u8; 1];
    if read_exact_pause_aware(&mut recv, &mut total_buf, &timeout_fn, &mut paused)
        .await
        .is_err()
    {
        let _ = recv.stop(0u32.into());
        return TreeStreamOutcome::Failed(FileReject::Incomplete, "Incomplete".into());
    }
    let total_data_streams = u32::from(total_buf[0]);
    if total_data_streams == 0 || total_data_streams > u32::from(FILE_STREAMS) {
        let _ = recv.stop(0u32.into());
        return TreeStreamOutcome::Failed(FileReject::Incomplete, "Incomplete".into());
    }
    let _ = tree.expected_data_streams.compare_exchange(
        0,
        total_data_streams,
        Ordering::AcqRel,
        Ordering::Acquire,
    );
    let attached = tree.data_streams_attached.fetch_add(1, Ordering::AcqRel) + 1;
    if attached > total_data_streams {
        let _ = recv.stop(0u32.into());
        return TreeStreamOutcome::Continue;
    }

    let mut active_large: HashMap<u32, LargeFileReceiver> = HashMap::new();
    let mut chunk_buf = vec![0u8; FILE_CHUNK_MAX_LEN as usize];
    let mut last_emit = Instant::now();

    loop {
        let mut kind = [0u8; 1];
        match read_exact_pause_aware(&mut recv, &mut kind, &timeout_fn, &mut paused).await {
            Ok(()) => {}
            Err(ReadExactError::FinishedEarly(_)) => {
                // Unexpected EOF without DATA_FRAME_END -> incomplete disconnect.
                return TreeStreamOutcome::Failed(FileReject::Incomplete, "Incomplete".into());
            }
            Err(_) => {
                let _ = recv.stop(0u32.into());
                return TreeStreamOutcome::Failed(FileReject::Incomplete, "Incomplete".into());
            }
        }
        match kind[0] {
            DATA_FRAME_END => break,
            DATA_FRAME_SMALL_FILE => {
                let mut hdr = [0u8; 8];
                if read_exact_pause_aware(&mut recv, &mut hdr, &timeout_fn, &mut paused)
                    .await
                    .is_err()
                {
                    return TreeStreamOutcome::Failed(FileReject::Incomplete, "Incomplete".into());
                }
                let idx = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
                let len = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
                if u64::from(len) >= TREE_LARGE_FILE_THRESHOLD {
                    return TreeStreamOutcome::Failed(FileReject::TooLarge, "TooLarge".into());
                }
                let entry = {
                    let needed = tree
                        .remaining_needed
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .contains(&idx);
                    if !needed {
                        return TreeStreamOutcome::Failed(
                            FileReject::Incomplete,
                            "unexpected small file index".into(),
                        );
                    }
                    tree.manifest
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .get(idx as usize)
                        .cloned()
                };
                let Some(entry) = entry else {
                    return TreeStreamOutcome::Failed(FileReject::Incomplete, "Incomplete".into());
                };
                if entry.is_dir || u64::from(len) != entry.size {
                    return TreeStreamOutcome::Failed(FileReject::TooLarge, "TooLarge".into());
                }
                let mut payload = vec![0u8; len as usize];
                if read_exact_pause_aware(&mut recv, &mut payload, &timeout_fn, &mut paused)
                    .await
                    .is_err()
                {
                    return TreeStreamOutcome::Failed(FileReject::Incomplete, "Incomplete".into());
                }
                let root = tree.root_dir.clone();
                let res = tree
                    .spawn_io(move || {
                        let digest: [u8; 32] = Sha256::digest(&payload).into();
                        if digest != entry.fingerprint {
                            return Err(FileReject::HashMismatch);
                        }
                        let target = ensure_safe_target_file(&root, &entry.rel_path)?;
                        let (part_path, _) = part_and_sidecar_paths(&target);
                        {
                            let mut pf = super::sink::open_artifact(&part_path)
                                .map_err(|_| FileReject::IoFailed)?;
                            pf.set_len(0).map_err(|_| FileReject::IoFailed)?;
                            pf.write_all(&payload).map_err(|_| FileReject::IoFailed)?;
                        }
                        publish_tree_file_inplace(&part_path, &target)
                            .map_err(|_| FileReject::IoFailed)?;
                        Ok(())
                    })
                    .await;
                match res {
                    Ok(Ok(())) => {
                        let new_done = tree.done_bytes.fetch_add(u64::from(len), Ordering::Relaxed)
                            + u64::from(len);
                        let all_done = {
                            let mut rem = tree
                                .remaining_needed
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner);
                            rem.remove(&idx);
                            rem.is_empty()
                        };
                        if all_done || last_emit.elapsed() >= Duration::from_millis(50) {
                            on_progress(new_done);
                            last_emit = Instant::now();
                        }
                        if all_done {
                            return tree.complete();
                        }
                    }
                    Ok(Err(reject)) => {
                        return TreeStreamOutcome::Failed(reject.clone(), format!("{reject:?}"));
                    }
                    Err(e) => {
                        return TreeStreamOutcome::Failed(FileReject::IoFailed, e.to_string());
                    }
                }
            }
            DATA_FRAME_LARGE_CHUNK => {
                let mut hdr = [0u8; 16];
                if read_exact_pause_aware(&mut recv, &mut hdr, &timeout_fn, &mut paused)
                    .await
                    .is_err()
                {
                    return TreeStreamOutcome::Failed(FileReject::Incomplete, "Incomplete".into());
                }
                let idx = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
                let offset = u64::from_le_bytes(hdr[4..12].try_into().unwrap());
                let len = u32::from_le_bytes(hdr[12..16].try_into().unwrap());
                if len > FILE_CHUNK_MAX_LEN {
                    return TreeStreamOutcome::Failed(FileReject::TooLarge, "TooLarge".into());
                }
                if read_exact_pause_aware(
                    &mut recv,
                    &mut chunk_buf[..len as usize],
                    &timeout_fn,
                    &mut paused,
                )
                .await
                .is_err()
                {
                    return TreeStreamOutcome::Failed(FileReject::Incomplete, "Incomplete".into());
                }
                if !active_large.contains_key(&idx) {
                    if active_large.len() >= MAX_ACTIVE_LARGE_PER_STREAM {
                        return TreeStreamOutcome::Failed(
                            FileReject::TooLarge,
                            "too many concurrent large files on one stream".into(),
                        );
                    }
                    let entry = {
                        let needed = tree
                            .remaining_needed
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .contains(&idx);
                        if !needed {
                            return TreeStreamOutcome::Failed(
                                FileReject::Incomplete,
                                "unexpected large file index".into(),
                            );
                        }
                        tree.manifest
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .get(idx as usize)
                            .cloned()
                    };
                    let Some(entry) = entry else {
                        return TreeStreamOutcome::Failed(
                            FileReject::Incomplete,
                            "Incomplete".into(),
                        );
                    };
                    let root_dir = tree.root_dir.clone();
                    let seg_bytes = tree.segment_bytes;
                    let open_res = tree
                        .spawn_io(move || LargeFileReceiver::open(&root_dir, &entry, seg_bytes))
                        .await;
                    match open_res {
                        Ok(Ok(rec)) => {
                            tree.active_parts
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .insert(idx, (rec.part_path.clone(), rec.sidecar_path.clone()));
                            active_large.insert(idx, rec);
                        }
                        Ok(Err(reject)) => {
                            return TreeStreamOutcome::Failed(
                                reject.clone(),
                                format!("{reject:?}"),
                            );
                        }
                        Err(_) => {
                            return TreeStreamOutcome::Failed(
                                FileReject::IoFailed,
                                "IoFailed".into(),
                            );
                        }
                    }
                }
                let Some(mut rec) = active_large.remove(&idx) else {
                    return TreeStreamOutcome::Failed(FileReject::IoFailed, "IoFailed".into());
                };
                let chunk_owned = chunk_buf[..len as usize].to_vec();
                // Both handles were opened in the guarded worker above.
                // Chunk writes never perform a new path lookup.
                let write_res = tokio::task::spawn_blocking(move || {
                    let res = rec.write_chunk(offset, &chunk_owned);
                    (rec, res)
                })
                .await;
                let (rec, chunk_outcome) = match write_res {
                    Ok(pair) => pair,
                    Err(_) => {
                        return TreeStreamOutcome::Failed(FileReject::IoFailed, "IoFailed".into());
                    }
                };
                active_large.insert(idx, rec);
                match chunk_outcome {
                    Ok(added) => {
                        if added > 0 {
                            let new_done =
                                tree.done_bytes.fetch_add(added, Ordering::Relaxed) + added;
                            if last_emit.elapsed() >= Duration::from_millis(50) {
                                on_progress(new_done);
                                last_emit = Instant::now();
                            }
                        }
                    }
                    Err(reject) => {
                        return TreeStreamOutcome::Failed(reject.clone(), format!("{reject:?}"));
                    }
                }
            }
            DATA_FRAME_LARGE_SEG_VERIFY => {
                let mut vhdr = [0u8; 40];
                if read_exact_pause_aware(&mut recv, &mut vhdr, &timeout_fn, &mut paused)
                    .await
                    .is_err()
                {
                    return TreeStreamOutcome::Failed(FileReject::Incomplete, "Incomplete".into());
                }
                let idx = u32::from_le_bytes(vhdr[0..4].try_into().unwrap());
                let seg_idx = u32::from_le_bytes(vhdr[4..8].try_into().unwrap());
                let mut expected = [0u8; 32];
                expected.copy_from_slice(&vhdr[8..40]);
                let Some(mut rec) = active_large.remove(&idx) else {
                    return TreeStreamOutcome::Failed(
                        FileReject::Incomplete,
                        "segment verify for unopened file".into(),
                    );
                };
                let verify_res = tree
                    .spawn_io(move || match rec.verify_segment(seg_idx, &expected) {
                        Ok(false) => Ok(Some(rec)),
                        Ok(true) => {
                            rec.publish()?;
                            Ok(None)
                        }
                        Err(reject) => Err(reject),
                    })
                    .await;
                match verify_res {
                    Ok(Ok(Some(rec))) => {
                        active_large.insert(idx, rec);
                    }
                    Ok(Ok(None)) => {
                        tree.active_parts
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .remove(&idx);
                        let all_done = {
                            let mut rem = tree
                                .remaining_needed
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner);
                            rem.remove(&idx);
                            rem.is_empty()
                        };
                        on_progress(tree.done_bytes.load(Ordering::Relaxed));
                        if all_done {
                            return tree.complete();
                        }
                    }
                    Ok(Err(reject)) => {
                        tree.active_parts
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .remove(&idx);
                        return TreeStreamOutcome::Failed(reject.clone(), format!("{reject:?}"));
                    }
                    Err(_) => {
                        tree.active_parts
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .remove(&idx);
                        return TreeStreamOutcome::Failed(FileReject::IoFailed, "IoFailed".into());
                    }
                }
            }
            _ => {
                return TreeStreamOutcome::Failed(
                    FileReject::Incomplete,
                    "unknown tree data frame".into(),
                );
            }
        }
    }

    drop(active_large);
    let finished = tree.data_streams_finished.fetch_add(1, Ordering::AcqRel) + 1;
    let remaining_empty = tree
        .remaining_needed
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .is_empty();
    if remaining_empty {
        return tree.complete();
    }
    let expected = tree.expected_data_streams.load(Ordering::Acquire);
    if expected > 0 && finished >= expected {
        return TreeStreamOutcome::Failed(FileReject::Incomplete, "Incomplete".into());
    }
    TreeStreamOutcome::Continue
}

fn check_tree_source(path: &Path) -> io::Result<()> {
    let md = fs::symlink_metadata(path)?;
    if is_symlink_or_reparse(&md) || !md.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing symlink or non-file during tree send",
        ));
    }
    Ok(())
}

fn ensure_not_reparse_dir(dir: &Path) -> Result<(), FileReject> {
    let md = fs::symlink_metadata(dir).map_err(|_| FileReject::IoFailed)?;
    if is_symlink_or_reparse(&md) || !md.is_dir() {
        return Err(FileReject::NameRejected);
    }
    Ok(())
}

fn ensure_safe_dir_chain(root: &Path, components: &[&str]) -> Result<PathBuf, FileReject> {
    ensure_not_reparse_dir(root)?;
    let mut cur = root.to_path_buf();
    for &comp in components {
        validate_archive_component(comp).map_err(|_| FileReject::NameRejected)?;
        cur.push(comp);
        match fs::symlink_metadata(&cur) {
            Ok(md) => {
                if is_symlink_or_reparse(&md) || !md.is_dir() {
                    return Err(FileReject::NameRejected);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => match fs::create_dir(&cur) {
                Ok(()) => {}
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    ensure_not_reparse_dir(&cur)?;
                }
                Err(_) => return Err(FileReject::IoFailed),
            },
            Err(_) => return Err(FileReject::IoFailed),
        }
    }
    Ok(cur)
}

fn ensure_safe_target_file(root: &Path, rel_path: &str) -> Result<PathBuf, FileReject> {
    validate_archive_rel_path(rel_path).map_err(|_| FileReject::NameRejected)?;
    let parts: Vec<&str> = rel_path.split('/').collect();
    let (&file_name, parents) = parts.split_last().ok_or(FileReject::NameRejected)?;
    let parent_dir = ensure_safe_dir_chain(root, parents)?;
    let target = parent_dir.join(file_name);
    if let Ok(md) = fs::symlink_metadata(&target)
        && (is_symlink_or_reparse(&md) || md.is_dir())
    {
        return Err(FileReject::NameRejected);
    }
    let (part, sidecar) = part_and_sidecar_paths(&target);
    for aux in [&part, &sidecar] {
        if let Ok(md) = fs::symlink_metadata(aux)
            && (is_symlink_or_reparse(&md) || md.is_dir())
        {
            return Err(FileReject::NameRejected);
        }
    }
    Ok(target)
}

fn part_and_sidecar_paths(target: &Path) -> (PathBuf, PathBuf) {
    let mut part = target.as_os_str().to_os_string();
    part.push(PART_SUFFIX);
    let mut sidecar = target.as_os_str().to_os_string();
    sidecar.push(SIDECAR_SUFFIX);
    (PathBuf::from(part), PathBuf::from(sidecar))
}

fn publish_tree_file_inplace(part_path: &Path, target_path: &Path) -> io::Result<()> {
    if let Ok(md) = fs::symlink_metadata(target_path) {
        if is_symlink_or_reparse(&md) || md.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to overwrite symlink or directory",
            ));
        }
        fs::remove_file(target_path)?;
    }
    fs::rename(part_path, target_path)
}

fn join_rel_path(root: &Path, rel_path: &str) -> PathBuf {
    let mut out = root.to_path_buf();
    for seg in rel_path.split('/') {
        out.push(seg);
    }
    out
}

fn merge_u64_range(ranges: &mut Vec<(u64, u64)>, mut start: u64, mut end: u64) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_files_use_spare_streams_without_duplicating_work() {
        for (small, large, expected) in [
            (0, 5, 0),
            (1, 0, 1),
            (2_100, 0, 4),
            (1_100, 1, 3),
            (2_100, 2, 2),
            (5, 8, 1),
        ] {
            let needed: Vec<u32> = (0..small).map(|n| n * 3 + 1).collect();
            let streams = packed_streams(needed.clone(), large);
            assert_eq!(streams.len(), expected);
            for (i, stream) in streams.iter().enumerate() {
                assert!(!stream.is_empty());
                assert!(stream.iter().eq(needed.iter().skip(i).step_by(expected)));
            }
            let mut sent: Vec<_> = streams.into_iter().flatten().collect();
            sent.sort_unstable();
            assert_eq!(sent, needed);
        }
    }

    #[test]
    fn scan_tree_manifest_is_iterative_sorted_and_enforces_limits() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("TreeRoot");
        fs::create_dir_all(root.join("b_dir")).unwrap();
        fs::create_dir_all(root.join("a_dir/nested")).unwrap();
        fs::write(root.join("a_dir/nested/x.txt"), b"hello").unwrap();
        fs::write(root.join("root.bin"), vec![7u8; 64]).unwrap();

        let scan = scan_tree_manifest(&root).unwrap();
        assert_eq!(scan.root_name, "TreeRoot");
        assert_eq!(scan.entries.len(), 5);
        assert_eq!(scan.total_bytes, 69);

        let too_many = scan_tree_manifest_with_limits(&root, 4, FILE_MAX_SIZE).unwrap_err();
        assert!(matches!(too_many, ArchiveError::TooManyEntries(4)));
        let too_big = scan_tree_manifest_with_limits(&root, 100, 68).unwrap_err();
        assert!(matches!(too_big, ArchiveError::TooLarge(68)));
    }

    #[test]
    fn reconcile_promotes_exact_segment_multiple_part_instead_of_stalling() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("dest");
        fs::create_dir_all(&dest).unwrap();

        let seg_bytes = TREE_LARGE_FILE_THRESHOLD;
        let size = seg_bytes;
        let payload = vec![0x5Au8; size as usize];
        let entry = TreeManifestEntry {
            rel_path: "exact.bin".to_owned(),
            is_dir: false,
            size,
            fingerprint: [0x11u8; 32],
            fast_fingerprint: true,
        };
        let target = dest.join("exact.bin");
        let (part_path, sidecar_path) = part_and_sidecar_paths(&target);
        fs::write(&part_path, &payload).unwrap();
        let sc = TreePartSidecar {
            size,
            fast_id: entry.fingerprint,
            ranges: vec![(0, size)],
            verified_segments: vec![(0, 1)],
        };
        fs::write(&sidecar_path, serde_json::to_vec(&sc).unwrap()).unwrap();

        let (need, credited) = reconcile_manifest_batch(&dest, &[(0, entry)], seg_bytes).unwrap();
        assert!(
            need.is_empty(),
            "exact-multiple fully verified part must publish directly"
        );
        assert_eq!(credited, size);
        assert_eq!(fs::read(&target).unwrap(), payload);
        assert!(!part_path.exists());
        assert!(!sidecar_path.exists());
    }
}
