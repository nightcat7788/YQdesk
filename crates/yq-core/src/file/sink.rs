//! The receiving sink: one inbound transfer's on-disk state.
//!
//! Bytes land in the receive directory as `<name>.part.yq` next to a JSON
//! sidecar (`<name>.part.yq.json`) that records the covered byte ranges,
//! so an interrupted transfer resumes instead of starting over. Only
//! `finalize` makes the file appear: it reads the part file back, verifies
//! the offer's SHA-256, and only then publishes it under its final name
//! with a link the file system refuses to let overwrite anything — until
//! that publish succeeds, nothing on disk looks like a complete file. The
//! sink knows nothing about the network; the
//! engine feeds it decoded chunks and decides what a disconnect means.
//! Logging records the user-visible name only, never a local path.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tracing::debug;

use super::archive::is_symlink_or_reparse;
use super::fast_hash::{
    ULTRA_SEGMENT_BYTES, all_segments_verified, is_segment_verified, merge_segment_range,
    normalize_segment_ranges, segment_count, segment_range, verified_prefix_segments,
};
use crate::file::names::{check_peer_name, suffixed_name};
use crate::protocol::{FILE_CHUNK_LEN, FILE_MAX_SIZE, FileReject, TransferId};

/// The data half of an interrupted transfer: `<name>.part.yq`.
const PART_SUFFIX: &str = ".part.yq";
/// The state half: `<name>.part.yq.json`.
const SIDECAR_SUFFIX: &str = ".part.yq.json";
/// How many ` (n)` names one publish may walk before it gives up as an
/// honest `Io` failure (a hundred same-named files in one receive
/// directory is not a state worth engineering past).
const PUBLISH_NAME_TRIES: u64 = 100;

/// What the receiver knows about one offer before any stream opens. The
/// fields mirror the wire's `FileOffer` / `FileUltraOffer`.
#[derive(Clone, Debug)]
pub struct OfferMeta {
    pub id: TransferId,
    pub name: String,
    pub size: u64,
    pub sha256: [u8; 32],
    pub chunk_len: u32,
    pub streams: u8,
}

/// Every disk failure maps here; every policy rejection maps to its wire
/// reason. Nothing panics: the sidecar is read tolerantly, and peer input
/// (name, size, offset) is checked before it can reach the disk.
#[derive(Debug, Error)]
pub enum SinkError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("offer rejected: {0:?}")]
    Rejected(FileReject),
}

/// The sidecar's JSON shape. Read tolerantly: a corrupt or older sidecar
/// means "start over", never an error passed to the caller.
#[derive(Serialize, Deserialize)]
struct Sidecar {
    name: String,
    size: u64,
    sha256: [u8; 32],
    /// Covered byte ranges, merged, non-overlapping, sorted by start.
    ranges: Vec<(u64, u64)>,
    /// `true` when this part file belongs to a `FileUltraOffer` (`fast_id`).
    #[serde(default)]
    ultra_fast: bool,
    /// Half-open `[start, end)` ranges of verified `segment_bytes` segments.
    #[serde(default)]
    verified_segments: Vec<(u32, u32)>,
}

/// What a successful sidecar scan hands back: the paths of the matched
/// part file and sidecar, and the scan's normalized ranges.
struct Resumable {
    part_path: PathBuf,
    sidecar_path: PathBuf,
    ranges: Vec<(u64, u64)>,
    verified_segments: Vec<(u32, u32)>,
}

/// Flush the JSON resume sidecar every N chunks (4 MiB at 256 KiB/chunk),
/// after 50 ms of dirty progress, on completion, and on Drop (disconnect) so
/// a 16 GiB transfer does not open/rewrite/close the sidecar 65,536 times
/// while paused/slow transfers stay promptly resumable.
const SIDECAR_FLUSH_STRIDE: u32 = 16;
const SIDECAR_FLUSH_INTERVAL: Duration = Duration::from_millis(50);

/// Maximum number of disjoint covered byte ranges tracked in memory and
/// persisted to the resume sidecar. Rejecting sparse out-of-order patterns
/// above this ceiling prevents O(N^2) sidecar rewrite amplification.
pub const MAX_DISCRETE_RANGES: usize = 64;

pub struct Sink {
    meta: OfferMeta,
    /// `true` for `FileUltraOffer` (verified per-segment instead of whole-file SHA-256).
    ultra_fast: bool,
    /// Segment verification stride in bytes for `ultra_fast` sinks.
    segment_bytes: u64,
    /// The receive directory; also the parent of the final rename target.
    dir: PathBuf,
    part_path: PathBuf,
    sidecar_path: PathBuf,
    file: Option<File>,
    sidecar_file: Option<File>,
    /// Covered ranges, merged, non-overlapping, sorted by start.
    ranges: Vec<(u64, u64)>,
    /// Verified segment index ranges `[start, end)` for `ultra_fast` transfers.
    verified_segments: Vec<(u32, u32)>,
    done: u64,
    dirty_chunks: u32,
    sidecar_dirty: bool,
    last_sidecar_flush: Instant,
}

/// Opens a transfer artifact without following a final-component symlink or
/// Windows reparse point. The OS-level flag is required: a metadata precheck
/// alone would leave a path-swap race between inspection and `open`.
pub(super) fn open_artifact(path: &Path) -> std::io::Result<File> {
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(false);
    open_no_follow(&mut options, path)
}

/// Opens an existing file read-only without following a final-component
/// symlink or Windows reparse point.
pub(super) fn open_artifact_readonly(path: &Path) -> std::io::Result<File> {
    let mut options = File::options();
    options.read(true);
    open_no_follow(&mut options, path)
}

fn open_no_follow(options: &mut std::fs::OpenOptions, path: &Path) -> std::io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        const O_NOFOLLOW: i32 = 0x2_0000;
        options.custom_flags(O_NOFOLLOW);
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        const O_NOFOLLOW: i32 = 0x100;
        options.custom_flags(O_NOFOLLOW);
    }
    let file = options.open(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "refusing reparse point",
            ));
        }
    }
    Ok(file)
}

impl Sink {
    /// Opens (or resumes) the part file for one standard `FileOffer`. A part
    /// file whose sidecar matches this offer's `(sha256, size)` is reused;
    /// anything else in the directory is left alone. The name and size are
    /// checked before any disk access, so a rejected offer creates nothing.
    pub fn open(receive_dir: &Path, meta: &OfferMeta) -> Result<Sink, SinkError> {
        Self::open_inner(receive_dir, meta, false, ULTRA_SEGMENT_BYTES)
    }

    /// Opens (or resumes) the part file for a `FileUltraOffer` (`fast_id` +
    /// per-segment SHA-256 verification, zero whole-file re-read on finalize).
    pub fn open_ultra(
        receive_dir: &Path,
        meta: &OfferMeta,
        segment_bytes: u64,
    ) -> Result<Sink, SinkError> {
        Self::open_inner(receive_dir, meta, true, segment_bytes.max(1))
    }

    fn open_inner(
        receive_dir: &Path,
        meta: &OfferMeta,
        ultra_fast: bool,
        segment_bytes: u64,
    ) -> Result<Sink, SinkError> {
        check_peer_name(&meta.name).map_err(SinkError::Rejected)?;
        if meta.size > FILE_MAX_SIZE {
            return Err(SinkError::Rejected(FileReject::TooLarge));
        }
        fs::create_dir_all(receive_dir)?;
        let total_segments = if ultra_fast {
            segment_count(meta.size, segment_bytes)
        } else {
            0
        };
        if let Some(resumed) =
            find_resumable(receive_dir, meta, ultra_fast, total_segments, segment_bytes)?
        {
            let (ranges, verified_segments) = if ultra_fast {
                // Clamp resumed ranges to the contiguous verified segment prefix
                // so any partial unverified segment bytes are cleanly re-sent
                // and cryptographically verified without re-reading verified data.
                let written_prefix = match resumed.ranges.first() {
                    Some(&(0, end)) => end,
                    _ => 0,
                };
                let verified_segs = verified_prefix_segments(&resumed.verified_segments);
                let verified_bytes = u64::from(verified_segs)
                    .saturating_mul(segment_bytes)
                    .min(written_prefix)
                    .min(meta.size);
                let kept_segs = if verified_bytes == meta.size {
                    total_segments
                } else {
                    u32::try_from(verified_bytes / segment_bytes).unwrap_or(0)
                };
                let clamped_ranges = if verified_bytes > 0 {
                    vec![(0, verified_bytes)]
                } else {
                    Vec::new()
                };
                let clamped_verified = if kept_segs > 0 {
                    vec![(0, kept_segs)]
                } else {
                    Vec::new()
                };
                (clamped_ranges, clamped_verified)
            } else {
                (resumed.ranges, Vec::new())
            };
            let done = ranges.iter().map(|&(s, e)| e - s).sum::<u64>();
            let resume_offset = match ranges.first() {
                Some(&(0, end)) => end,
                _ => 0,
            };
            debug!(name = %meta.name, resume_offset, ultra_fast, "resuming part file");
            // No truncate: an existing part file keeps its bytes; the fresh
            // start below truncates explicitly with `set_len(0)`.
            let file = open_artifact(&resumed.part_path)?;
            if file.metadata()?.len() > meta.size {
                file.set_len(meta.size)?;
            }
            let sidecar_file = open_sidecar_file(&resumed.sidecar_path)?;
            return Ok(Sink {
                meta: meta.clone(),
                ultra_fast,
                segment_bytes,
                dir: receive_dir.to_path_buf(),
                part_path: resumed.part_path,
                sidecar_path: resumed.sidecar_path,
                file: Some(file),
                sidecar_file: Some(sidecar_file),
                ranges,
                verified_segments,
                done,
                dirty_chunks: 0,
                sidecar_dirty: false,
                last_sidecar_flush: Instant::now(),
            });
        }
        // Fresh start. A stale part file of the same name from different
        // content must not linger: truncate it to zero, or its tail would
        // ride along into the renamed file.
        let part_path = receive_dir.join(format!("{}{PART_SUFFIX}", meta.name));
        let sidecar_path = receive_dir.join(format!("{}{SIDECAR_SUFFIX}", meta.name));
        debug!(name = %meta.name, size = meta.size, ultra_fast, "new part file");
        let file = open_artifact(&part_path)?;
        file.set_len(0)?;
        let mut sidecar_file = open_sidecar_file(&sidecar_path)?;
        write_sidecar_into(&mut sidecar_file, meta, &[], ultra_fast, &[])?;
        Ok(Sink {
            meta: meta.clone(),
            ultra_fast,
            segment_bytes,
            dir: receive_dir.to_path_buf(),
            part_path,
            sidecar_path,
            file: Some(file),
            sidecar_file: Some(sidecar_file),
            ranges: Vec::new(),
            verified_segments: Vec::new(),
            done: 0,
            dirty_chunks: 0,
            sidecar_dirty: false,
            last_sidecar_flush: Instant::now(),
        })
    }

    /// Actual on-disk `(part_path, sidecar_path)` owned by this sink (may
    /// carry an older filename when resumed via content hash).
    pub(crate) fn artifact_paths(&self) -> (PathBuf, PathBuf) {
        (self.part_path.clone(), self.sidecar_path.clone())
    }

    /// Writes one chunk at its absolute offset. The offset is peer input:
    /// the size bound is checked before any seek, because a seek + write
    /// past EOF on Windows zero-fills the gap, and bytes past the offered
    /// size would ride along into the renamed file.
    pub fn write_chunk(&mut self, offset: u64, data: &[u8]) -> Result<(), SinkError> {
        let Some(end) = offset.checked_add(data.len() as u64) else {
            return Err(SinkError::Rejected(FileReject::TooLarge));
        };
        if end > self.meta.size {
            return Err(SinkError::Rejected(FileReject::TooLarge));
        }
        if data.is_empty() {
            return Ok(());
        }
        let mut next_ranges = self.ranges.clone();
        merge_range(&mut next_ranges, offset, end);
        if next_ranges.len() > MAX_DISCRETE_RANGES {
            return Err(SinkError::Rejected(FileReject::Incomplete));
        }
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| SinkError::Io(std::io::Error::other("sink file already closed")))?;
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(data)?;
        // Count only the bytes this chunk adds (an out-of-order duplicate
        // must not inflate `done`).
        let overlap: u64 = self
            .ranges
            .iter()
            .map(|&(s, e)| e.min(end).saturating_sub(s.max(offset)))
            .sum();
        self.ranges = next_ranges;
        self.done += end - offset - overlap;
        self.dirty_chunks += 1;
        self.sidecar_dirty = true;
        let first_chunk = self.done <= u64::from(self.meta.chunk_len);
        if first_chunk
            || self.dirty_chunks >= SIDECAR_FLUSH_STRIDE
            || self.last_sidecar_flush.elapsed() >= SIDECAR_FLUSH_INTERVAL
            || self.complete()
        {
            self.flush_sidecar()?;
        }
        Ok(())
    }

    fn flush_sidecar(&mut self) -> std::io::Result<()> {
        // Drop may run on any thread. Only use the handle opened when the
        // offer was accepted, never reopen a path with the process identity.
        let sidecar_file = self
            .sidecar_file
            .as_mut()
            .ok_or_else(|| std::io::Error::other("sink sidecar already closed"))?;
        write_sidecar_into(
            sidecar_file,
            &self.meta,
            &self.ranges,
            self.ultra_fast,
            &self.verified_segments,
        )?;
        self.dirty_chunks = 0;
        self.sidecar_dirty = false;
        self.last_sidecar_flush = Instant::now();
        Ok(())
    }

    /// True when this sink was opened via [`Self::open_ultra`].
    pub fn is_ultra_fast(&self) -> bool {
        self.ultra_fast
    }

    /// Segment verification stride in bytes.
    pub fn segment_bytes(&self) -> u64 {
        self.segment_bytes
    }

    /// Total verification segment count for `ultra_fast` transfers.
    pub fn total_segments(&self) -> u32 {
        if self.ultra_fast {
            segment_count(self.meta.size, self.segment_bytes)
        } else {
            0
        }
    }

    /// Returns `true` when the full byte span of `segment_index` has been
    /// written to the part file.
    pub fn is_segment_covered(&self, segment_index: u32) -> bool {
        let Some((seg_start, seg_end)) =
            segment_range(segment_index, self.meta.size, self.segment_bytes)
        else {
            return false;
        };
        self.ranges
            .iter()
            .any(|&(s, e)| s <= seg_start && e >= seg_end)
    }

    /// Returns `true` when `segment_index` has already been verified.
    pub fn is_segment_verified(&self, segment_index: u32) -> bool {
        is_segment_verified(&self.verified_segments, segment_index)
    }

    /// Records `segment_index` as SHA-256 verified and immediately persists
    /// the updated sidecar so a disconnect preserves the verified checkpoint.
    pub fn mark_segment_verified(&mut self, segment_index: u32) -> Result<(), SinkError> {
        merge_segment_range(&mut self.verified_segments, segment_index);
        self.flush_sidecar()?;
        Ok(())
    }

    /// Returns `true` when every segment `0..total_segments()` is verified.
    pub fn all_segments_verified(&self) -> bool {
        all_segments_verified(&self.verified_segments, self.total_segments())
    }

    /// Path to the on-disk `.part.yq` file for read-only segment verification.
    pub fn part_path(&self) -> &Path {
        &self.part_path
    }

    /// Bytes covered by the merged ranges.
    pub fn bytes_done(&self) -> u64 {
        self.done
    }

    /// True when the ranges cover `[0, size)`. An empty offer (size 0) is
    /// complete from the start.
    pub fn complete(&self) -> bool {
        self.meta.size == 0
            || self
                .ranges
                .first()
                .is_some_and(|&(s, e)| s == 0 && e == self.meta.size)
    }

    /// The covered prefix `[0, resume_offset)` — where the sender may skip
    /// ahead to. Holes past it are refilled by re-sent chunks.
    pub fn resume_offset(&self) -> u64 {
        match self.ranges.first() {
            Some(&(0, end)) => end,
            _ => 0,
        }
    }

    /// Verifies the whole part file against the offer's hash and publishes
    /// it under its final, never-clobbering name (see
    /// [`publish_noclobber`]). A mismatch deletes the part file
    /// and the sidecar: bad data must not poison the next resume. An
    /// incomplete range set is defensive — the engine never calls this
    /// early, and the answer is the typed reason, not a panic.
    pub fn finalize(mut self) -> Result<PathBuf, SinkError> {
        self.sidecar_dirty = false;
        if !self.complete() {
            return Err(SinkError::Rejected(FileReject::Incomplete));
        }
        let mut file = self
            .file
            .take()
            .ok_or_else(|| SinkError::Io(std::io::Error::other("sink file already closed")))?;
        if self.ultra_fast {
            if !self.all_segments_verified() {
                // Keep part & sidecar intact when a finalize was called early.
                self.file = Some(file);
                return Err(SinkError::Rejected(FileReject::Incomplete));
            }
            // Every segment has already passed streaming SHA-256 verification:
            // verify physical file length matches offered size and publish with
            // ZERO second whole-file re-read!
            let actual_len = file.metadata()?.len();
            if actual_len != self.meta.size {
                debug!(name = %self.meta.name, actual_len, expected = self.meta.size, "ultra part file length mismatch");
                drop(file);
                drop(self.sidecar_file.take());
                let _ = fs::remove_file(&self.part_path);
                let _ = fs::remove_file(&self.sidecar_path);
                return Err(SinkError::Rejected(FileReject::HashMismatch));
            }
            drop(file);
            drop(self.sidecar_file.take());
            let final_path = publish_noclobber(&self.part_path, &self.dir, &self.meta.name)?;
            let _ = fs::remove_file(&self.sidecar_path);
            debug!(name = %self.meta.name, "ultra file received and published without re-read");
            return Ok(final_path);
        }
        file.seek(SeekFrom::Start(0))?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; FILE_CHUNK_LEN as usize];
        let mut remaining = self.meta.size;
        while remaining > 0 {
            let want = remaining.min(buf.len() as u64) as usize;
            let read = file.read(&mut buf[..want])?;
            if read == 0 {
                // Shorter than promised: the ranges lied. The comparison
                // below fails and the part file is deleted.
                break;
            }
            hasher.update(&buf[..read]);
            remaining -= read as u64;
        }
        let digest = hasher.finalize();
        if digest.as_slice() != self.meta.sha256.as_slice() {
            debug!(name = %self.meta.name, "hash mismatch, deleting the part file");
            drop(file); // close the handle so Windows allows the delete
            drop(self.sidecar_file.take());
            let _ = fs::remove_file(&self.part_path);
            let _ = fs::remove_file(&self.sidecar_path);
            return Err(SinkError::Rejected(FileReject::HashMismatch));
        }
        // Release our own handles first: hard_link works on an open file,
        // but removing the temp name / sidecar on Windows requires closed handles.
        drop(file);
        drop(self.sidecar_file.take());
        let final_path = publish_noclobber(&self.part_path, &self.dir, &self.meta.name)?;
        // The file is in place; losing the sidecar's removal must not fail
        // the finished transfer (a leftover sidecar without a part file
        // simply starts over on the next open).
        let _ = fs::remove_file(&self.sidecar_path);
        debug!(name = %self.meta.name, "file received");
        Ok(final_path)
    }

    /// Deletes the part file and the sidecar. The engine calls this on
    /// cancel; a plain drop (a disconnect) flushes dirty progress and keeps
    /// them so the next offer of the same content resumes.
    pub fn discard(mut self) {
        self.sidecar_dirty = false;
        debug!(name = %self.meta.name, "part file discarded");
        drop(self.file.take()); // close handles so Windows allows the delete
        drop(self.sidecar_file.take());
        let _ = fs::remove_file(&self.part_path);
        let _ = fs::remove_file(&self.sidecar_path);
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        if self.sidecar_dirty {
            let _ = self.flush_sidecar();
        }
    }
}

pub(crate) fn remove_artifact_paths(part_path: &Path, sidecar_path: &Path) {
    let _ = fs::remove_file(part_path);
    let _ = fs::remove_file(sidecar_path);
}

/// Publishes the verified part file under `name` inside `dir`, never
/// replacing an existing file. The last step is [`fs::hard_link`], which
/// the file system itself refuses when the target name exists at link
/// time — so a file planted between the name choice and this call, or a
/// Unicode fold the local case table disagrees with, cannot be overwritten
/// (ruling R-2B-4). The temp file shares the directory, hence the volume,
/// so the link is a same-volume operation; on success the temp name is
/// removed (best effort — the data is already in place, and a leftover
/// part is truncated by the next fresh open). On `AlreadyExists` the next
/// ` (n)` name is tried, bounded; when the bound runs out the error is an
/// honest `Io` and the part file stays for a later resume.
pub fn publish_noclobber(part_path: &Path, dir: &Path, name: &str) -> std::io::Result<PathBuf> {
    let source = fs::symlink_metadata(part_path)?;
    if is_symlink_or_reparse(&source) || !source.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to publish a linked or non-file transfer artifact",
        ));
    }
    for n in 1..=PUBLISH_NAME_TRIES {
        let candidate = if n == 1 {
            name.to_string()
        } else {
            suffixed_name(name, n)
        };
        let target = dir.join(&candidate);
        match fs::hard_link(part_path, &target) {
            Ok(()) => {
                let _ = fs::remove_file(part_path);
                return Ok(target);
            }
            // The name was taken (or was taken just now): move to the
            // next one, never replace.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other(format!(
        "no free name for the received file after {PUBLISH_NAME_TRIES} tries"
    )))
}

/// Scans `dir` for a `*.part.yq.json` whose `(sha256, size)` matches the
/// offer. Corrupt, older, or non-matching sidecars are skipped, never
/// errors. Returns the part path, the sidecar path, and the sidecar's
/// ranges clamped to the bytes that physically exist — `resume_offset`
/// must never promise a hole.
fn find_resumable(
    dir: &Path,
    meta: &OfferMeta,
    ultra_fast: bool,
    total_segments: u32,
    segment_bytes: u64,
) -> Result<Option<Resumable>, SinkError> {
    for entry in fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let sidecar_path = entry.path();
        if !sidecar_path.to_string_lossy().ends_with(SIDECAR_SUFFIX) {
            continue;
        }
        let Ok(sidecar_md) = fs::symlink_metadata(&sidecar_path) else {
            continue;
        };
        if is_symlink_or_reparse(&sidecar_md) || !sidecar_md.is_file() {
            continue;
        }
        let Ok(bytes) = fs::read(&sidecar_path) else {
            continue;
        };
        let Ok(sidecar) = serde_json::from_slice::<Sidecar>(&bytes) else {
            continue;
        };
        if sidecar.size != meta.size
            || sidecar.sha256 != meta.sha256
            || sidecar.ultra_fast != ultra_fast
        {
            continue;
        }
        // The part file belongs to the sidecar's own name, not to this
        // offer's: the same content may arrive again under a new name and
        // still resumes, then lands under the new name at finalize.
        let part_path = sidecar_path.with_extension("");
        if part_path == sidecar_path {
            continue; // a planted `.part.yq.json` with nothing to strip
        }
        let Ok(part_meta) = fs::symlink_metadata(&part_path) else {
            continue;
        };
        if is_symlink_or_reparse(&part_meta) || !part_meta.is_file() {
            continue;
        }
        let ceiling = part_meta.len().min(meta.size);
        let ranges = normalize_ranges(
            sidecar
                .ranges
                .into_iter()
                .map(|(s, e)| (s, e.min(ceiling)))
                .collect(),
        );
        if ranges.len() > MAX_DISCRETE_RANGES {
            continue;
        }
        let verified_segments = if ultra_fast {
            let max_physical_segs = if ceiling == meta.size {
                total_segments
            } else {
                u32::try_from(ceiling / segment_bytes.max(1)).unwrap_or(0)
            };
            normalize_segment_ranges(sidecar.verified_segments, max_physical_segs)
        } else {
            Vec::new()
        };
        return Ok(Some(Resumable {
            part_path,
            sidecar_path,
            ranges,
            verified_segments,
        }));
    }
    Ok(None)
}

fn open_sidecar_file(path: &Path) -> std::io::Result<File> {
    // No truncate: `write_sidecar_into` seeks to zero, writes, and sets the
    // length itself, so a failed write cannot silently empty the sidecar.
    open_artifact(path)
}

/// Rewrites the sidecar in place via a persistent handle: seek to zero,
/// write, truncate to the new length. Avoids repeated Windows CreateFileW /
/// CloseHandle churn across multi-hundred-GB transfers.
fn write_sidecar_into(
    file: &mut File,
    meta: &OfferMeta,
    ranges: &[(u64, u64)],
    ultra_fast: bool,
    verified_segments: &[(u32, u32)],
) -> std::io::Result<()> {
    let sidecar = Sidecar {
        name: meta.name.clone(),
        size: meta.size,
        sha256: meta.sha256,
        ranges: ranges.to_vec(),
        ultra_fast,
        verified_segments: verified_segments.to_vec(),
    };
    let bytes = serde_json::to_vec(&sidecar).map_err(std::io::Error::other)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(&bytes)?;
    file.set_len(bytes.len() as u64)?;
    Ok(())
}

/// Sorts, merges (adjacent counts as touching), and drops empty ranges, so
/// a hand-made or older sidecar cannot break the invariants the rest of
/// the module relies on.
fn normalize_ranges(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    ranges.retain(|&(s, e)| e > s);
    ranges.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
    for (s, e) in ranges {
        match out.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => out.push((s, e)),
        }
    }
    out
}

/// Inserts `(start, end)` into the sorted, merged `ranges`, coalescing
/// with every range it overlaps or touches, so `complete` is one
/// comparison. The new range may fall *between* existing ones — chunks
/// arrive out of order across the transfer's parallel streams — so the
/// merged output is re-sorted before it is stored: the invariant (sorted,
/// disjoint) is restored here, not at the call site.
fn merge_range(ranges: &mut Vec<(u64, u64)>, mut start: u64, mut end: u64) {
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
    debug_assert!(merged.windows(2).all(|w| w[0].1 < w[1].0));
    *ranges = merged;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_chunk_rejects_more_than_64_discrete_ranges() {
        let dir = tempfile::tempdir().expect("tempdir");
        let meta = OfferMeta {
            id: [7u8; 16],
            name: "sparse.bin".to_owned(),
            size: 1024 * 1024,
            sha256: [0u8; 32],
            chunk_len: FILE_CHUNK_LEN,
            streams: 4,
        };
        let mut sink = Sink::open(dir.path(), &meta).expect("open sink");
        for i in 0..MAX_DISCRETE_RANGES {
            // Non-touching 1-byte chunks at offsets 0, 2, 4, ..., 126.
            sink.write_chunk((i as u64) * 2, &[0xAA])
                .expect("up to 64 discrete ranges allowed");
        }
        assert_eq!(sink.ranges.len(), MAX_DISCRETE_RANGES);
        // 65th discrete range MUST be rejected!
        let err = sink
            .write_chunk((MAX_DISCRETE_RANGES as u64) * 2, &[0xBB])
            .expect_err("65th discrete range must be rejected");
        assert!(matches!(err, SinkError::Rejected(FileReject::Incomplete)));
        // A chunk that bridges two existing ranges (offset 1) reduces range count and succeeds.
        sink.write_chunk(1, &[0xCC])
            .expect("coalescing chunk succeeds");
        assert_eq!(sink.ranges.len(), MAX_DISCRETE_RANGES - 1);
    }

    #[test]
    fn linked_artifacts_never_redirect_fresh_writes() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let receive = tmp.path().join("receive");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&receive).unwrap();
        fs::create_dir_all(&outside).unwrap();
        for suffix in [PART_SUFFIX, SIDECAR_SUFFIX] {
            let target = outside.join(format!("victim{suffix}"));
            fs::write(&target, b"do-not-change").unwrap();
            let link = receive.join(format!("report.bin{suffix}"));
            #[cfg(unix)]
            std::os::unix::fs::symlink(&target, &link).unwrap();
            #[cfg(windows)]
            if std::os::windows::fs::symlink_file(&target, &link).is_err() {
                // Symlink creation can require a privilege or Developer Mode.
                return;
            }
            let meta = OfferMeta {
                id: [9; 16],
                name: "report.bin".into(),
                size: 4,
                sha256: [0; 32],
                chunk_len: FILE_CHUNK_LEN,
                streams: 1,
            };
            assert!(Sink::open(&receive, &meta).is_err());
            assert_eq!(fs::read(&target).unwrap(), b"do-not-change");
            fs::remove_file(link).unwrap();
        }
    }
}
