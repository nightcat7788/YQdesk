//! Bidirectional rich clipboard sync: text, chunked PNG screenshots, and file
//! metadata with strict zero-echo-loop suppression.
//!
//! [`run_rich_clipboard_sync_with`] (and the plain text-compatible wrapper
//! [`run_clipboard_sync_with`]) owns one side's sync loop. It is the **sole**
//! writer to the local [`Clipboard`]: remote text, reassembled PNG screenshots,
//! and externally landed file lists ([`ClipboardLocalWrite`]) all pass through
//! this loop, which atomically records both the post-write
//! [`Clipboard::sequence`] and the content's SHA-256 [`ClipboardFingerprint`]
//! so no self-authored clipboard change is ever echoed back to the peer.

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use iroh::endpoint::RecvStream;
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot, watch};
use tracing::{debug, warn};

use crate::file::{is_symlink_or_reparse, scan_directory_stats};
use crate::platform::{Clipboard, ClipboardContent, ClipboardImage, PlatformError};
use crate::protocol::{
    CLIPBOARD_FILES_MAX_ITEMS, CLIPBOARD_IMAGE_CHUNK_MAX, CLIPBOARD_IMAGE_MAX_DIM,
    CLIPBOARD_IMAGE_MAX_LEN, CLIPBOARD_MAX_LEN, ClipboardFileItem, ClipboardFsEntry,
    ClipboardMessage, encode_clipboard, read_clipboard_within,
};
use crate::transport::controlled::ControlledSession;
use crate::transport::controller::ControllerSession;

/// The length prefix of the input/clipboard frame format (`protocol::input`):
/// `[u32 little-endian length][bincode body]`.
const LEN_PREFIX: usize = 4;

/// What encoding a `ClipboardMessage::Text` adds around the text itself,
/// under the wire's fixed-int bincode config: the variant tag (u32) plus the
/// string length (u64).
const ENCODE_OVERHEAD: usize = 12;

/// Maximum concurrent in-flight PNG reassembly slots kept per session.
const MAX_CONCURRENT_ASSEMBLIES: usize = 2;

/// Maximum recently completed `image_id`s remembered so late duplicate chunks
/// from an already-applied screenshot are ignored cleanly.
const MAX_COMPLETED_IMAGE_IDS: usize = 8;

/// Maximum incremental `Vec::reserve` step when growing an assembled PNG buffer.
const IMAGE_ASSEMBLER_RESERVE_STEP: usize = 256 * 1024;

/// Maximum non-contiguous (out-of-order) fragments buffered per in-flight image.
pub const IMAGE_ASSEMBLER_MAX_PENDING_CHUNKS: usize = 64;

/// Upper bound on reading one inbound clipboard stream before stopping it.
const CLIPBOARD_STREAM_READ_TIMEOUT: Duration = Duration::from_secs(60);

/// How often the local clipboard's sequence number is polled in production.
pub const CLIPBOARD_POLL: Duration = Duration::from_millis(250);

/// Content fingerprint used alongside [`Clipboard::sequence`] to guarantee
/// zero echo loops even if the OS bumps the clipboard sequence number after a
/// write (e.g. Windows clipboard history indexing).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardFingerprint {
    Text([u8; 32]),
    Image {
        width: u32,
        height: u32,
        hash: [u8; 32],
    },
    Files([u8; 32]),
}

/// Computes the SHA-256 fingerprint of a clipboard text string.
pub fn text_fingerprint(text: &str) -> ClipboardFingerprint {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    ClipboardFingerprint::Text(hasher.finalize().into())
}

/// Computes the SHA-256 fingerprint of a clipboard image via the platform's
/// canonical pixel/PNG hash.
pub fn image_fingerprint(clip: &dyn Clipboard, image: &ClipboardImage) -> ClipboardFingerprint {
    ClipboardFingerprint::Image {
        width: image.width,
        height: image.height,
        hash: clip.image_fingerprint(image),
    }
}

/// Computes a normalized SHA-256 fingerprint of a clipboard file path list.
pub fn files_fingerprint(paths: &[PathBuf]) -> ClipboardFingerprint {
    let mut hasher = Sha256::new();
    for path in paths {
        let raw = path.to_string_lossy();
        let trimmed = raw.trim();
        for ch in trimmed.chars() {
            let normalized = if ch == '/' {
                '\\'
            } else {
                ch.to_ascii_lowercase()
            };
            let mut buf = [0u8; 4];
            hasher.update(normalized.encode_utf8(&mut buf).as_bytes());
        }
        hasher.update([0u8]);
    }
    ClipboardFingerprint::Files(hasher.finalize().into())
}

/// Local clipboard mutations requested by an external coordinator (such as
/// mounting landed files after `FileEngine` finishes transferring them),
/// routed through the single clipboard sync loop for race-free echo suppression.
pub enum ClipboardLocalWrite {
    Text {
        text: String,
        reply: Option<oneshot::Sender<Result<(), String>>>,
    },
    Image {
        image: ClipboardImage,
        reply: Option<oneshot::Sender<Result<(), String>>>,
    },
    Files {
        paths: Vec<PathBuf>,
        reply: Option<oneshot::Sender<Result<(), String>>>,
    },
    /// Serializes an external platform clipboard operation (e.g. mounting an
    /// OLE virtual `IDataObject`) through the single clipboard writer loop,
    /// refreshing `last_seq` and resetting `last_fingerprint`.
    Custom {
        fut: Pin<Box<dyn Future<Output = Result<(), String>> + Send>>,
        reply: Option<oneshot::Sender<Result<(), String>>>,
    },
}

/// Direction of a rich clipboard transfer from this machine's perspective.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RichClipboardDirection {
    RemoteToLocal,
    LocalToRemote,
}

/// Events emitted by [`run_rich_clipboard_sync_with`] to the application's
/// file/UI coordinator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RichClipboardEvent {
    /// Local user copied paths into the system clipboard (`CF_HDROP`).
    LocalFilesCopied { batch_id: u64, paths: Vec<PathBuf> },
    /// Remote peer announced copied file metadata (`ClipboardMessage::Files`).
    RemoteFilesCopied {
        batch_id: u64,
        files: Vec<ClipboardFileItem>,
    },
    /// Remote peer announced copied file/folder metadata (`ClipboardMessage::Entries`).
    RemoteEntriesCopied {
        batch_id: u64,
        entries: Vec<ClipboardFsEntry>,
    },
    /// Multi-chunk PNG screenshot transfer progress.
    ImageProgress {
        direction: RichClipboardDirection,
        image_id: u64,
        transferred_bytes: u64,
        total_bytes: u64,
    },
    /// PNG screenshot finished syncing.
    ImageReady {
        direction: RichClipboardDirection,
        image_id: u64,
        width: u32,
        height: u32,
        total_bytes: u64,
    },
    /// Oversized/corrupt image or clipboard write failure.
    ImageError {
        direction: RichClipboardDirection,
        message: String,
    },
}

/// Channels connecting [`run_rich_clipboard_sync_with`] to the wire and the
/// local file/UI coordinator.
pub struct RichClipboardEndpoints {
    pub outgoing: mpsc::Sender<ClipboardMessage>,
    pub incoming: mpsc::Receiver<ClipboardMessage>,
    pub enabled: watch::Receiver<bool>,
    pub local_writes: Option<mpsc::Receiver<ClipboardLocalWrite>>,
    pub events: Option<mpsc::UnboundedSender<RichClipboardEvent>>,
}

/// Splits a validated [`ClipboardImage`] into `<= 512 KiB`
/// [`ClipboardMessage::ImageChunk`] wire messages.
pub fn split_image_chunks(
    image_id: u64,
    image: &ClipboardImage,
) -> Result<Vec<ClipboardMessage>, String> {
    if image.width == 0
        || image.height == 0
        || image.width > CLIPBOARD_IMAGE_MAX_DIM
        || image.height > CLIPBOARD_IMAGE_MAX_DIM
    {
        return Err(format!(
            "截图尺寸 {}x{} 超出上限（最大 {}x{}）",
            image.width, image.height, CLIPBOARD_IMAGE_MAX_DIM, CLIPBOARD_IMAGE_MAX_DIM
        ));
    }
    if image.png.is_empty() {
        return Err("截图 PNG 数据为空".to_owned());
    }
    if image.png.len() > CLIPBOARD_IMAGE_MAX_LEN {
        return Err(format!(
            "截图体积超过 {} MiB 上限，已跳过剪贴板同步",
            CLIPBOARD_IMAGE_MAX_LEN / (1024 * 1024)
        ));
    }
    let total_len = image.png.len() as u32;
    let mut chunks = Vec::with_capacity(image.png.len().div_ceil(CLIPBOARD_IMAGE_CHUNK_MAX));
    let mut offset = 0usize;
    while offset < image.png.len() {
        let end = (offset + CLIPBOARD_IMAGE_CHUNK_MAX).min(image.png.len());
        chunks.push(ClipboardMessage::ImageChunk {
            image_id,
            width: image.width,
            height: image.height,
            total_len,
            offset: offset as u32,
            data: image.png[offset..end].to_vec(),
        });
        offset = end;
    }
    Ok(chunks)
}

/// Outcome of feeding one [`ClipboardMessage::ImageChunk`] into [`ImageAssembler`].
#[derive(Debug, PartialEq, Eq)]
pub enum ChunkAssemblyOutcome {
    /// Late duplicate chunk for an image that already completed.
    IgnoredDuplicate,
    /// More chunks are still needed (`covered_bytes < total_bytes`).
    Partial {
        covered_bytes: usize,
        total_bytes: usize,
    },
    /// Every byte `[0, total_len)` has arrived; returns the whole PNG image.
    Complete(ClipboardImage),
    /// Chunk violated dimension, total size, offset, or consistency bounds.
    Invalid(String),
}

fn append_incremental(buf: &mut Vec<u8>, bytes: &[u8]) {
    let mut offset = 0usize;
    while offset < bytes.len() {
        let step = (bytes.len() - offset).min(IMAGE_ASSEMBLER_RESERVE_STEP);
        buf.reserve(step);
        buf.extend_from_slice(&bytes[offset..offset + step]);
        offset += step;
    }
}

struct PartialImage {
    image_id: u64,
    width: u32,
    height: u32,
    total_len: usize,
    /// Contiguously assembled prefix `[0, contiguous.len())`, grown
    /// incrementally in `<= 256 KiB` steps without pre-allocating `total_len`.
    contiguous: Vec<u8>,
    /// Bounded out-of-order non-contiguous fragments keyed by byte offset.
    pending: BTreeMap<usize, Vec<u8>>,
}

/// Out-of-order and duplicate-tolerant reassembler for chunked PNG clipboard
/// images, bounded in both memory and concurrent slots.
#[derive(Default)]
pub struct ImageAssembler {
    entries: VecDeque<PartialImage>,
    completed_ids: VecDeque<u64>,
}

impl ImageAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.completed_ids.clear();
    }

    pub fn push_chunk(
        &mut self,
        image_id: u64,
        width: u32,
        height: u32,
        total_len: u32,
        offset: u32,
        data: &[u8],
    ) -> ChunkAssemblyOutcome {
        if self.completed_ids.contains(&image_id) {
            return ChunkAssemblyOutcome::IgnoredDuplicate;
        }
        if width == 0
            || height == 0
            || width > CLIPBOARD_IMAGE_MAX_DIM
            || height > CLIPBOARD_IMAGE_MAX_DIM
        {
            self.remove_id(image_id);
            return ChunkAssemblyOutcome::Invalid(format!(
                "远端截图尺寸 {}x{} 超出安全上限",
                width, height
            ));
        }
        let total = total_len as usize;
        if total == 0 || total > CLIPBOARD_IMAGE_MAX_LEN {
            self.remove_id(image_id);
            return ChunkAssemblyOutcome::Invalid("远端截图大小超出 16 MiB 上限".to_owned());
        }
        if data.is_empty() || data.len() > CLIPBOARD_IMAGE_CHUNK_MAX {
            self.remove_id(image_id);
            return ChunkAssemblyOutcome::Invalid("远端截图分片长度异常".to_owned());
        }
        let start = offset as usize;
        let Some(end) = start.checked_add(data.len()) else {
            self.remove_id(image_id);
            return ChunkAssemblyOutcome::Invalid("远端截图分片偏移溢出".to_owned());
        };
        if end > total {
            self.remove_id(image_id);
            return ChunkAssemblyOutcome::Invalid("远端截图分片越界".to_owned());
        }

        let idx = if let Some(pos) = self.entries.iter().position(|e| e.image_id == image_id) {
            let existing = &self.entries[pos];
            if existing.width != width || existing.height != height || existing.total_len != total {
                self.entries.remove(pos);
                return ChunkAssemblyOutcome::Invalid("远端截图分片元数据不一致".to_owned());
            }
            pos
        } else {
            while self.entries.len() >= MAX_CONCURRENT_ASSEMBLIES {
                self.entries.pop_front();
            }
            self.entries.push_back(PartialImage {
                image_id,
                width,
                height,
                total_len: total,
                contiguous: Vec::new(),
                pending: BTreeMap::new(),
            });
            self.entries.len() - 1
        };

        let entry = &mut self.entries[idx];
        if end <= entry.contiguous.len() {
            // Duplicate of already-assembled prefix.
        } else if start <= entry.contiguous.len() {
            let skip = entry.contiguous.len() - start;
            append_incremental(&mut entry.contiguous, &data[skip..]);
            while let Some((&p_start, _)) = entry.pending.first_key_value() {
                if p_start > entry.contiguous.len() {
                    break;
                }
                let p_data = entry.pending.remove(&p_start).expect("first pending chunk");
                let p_end = p_start + p_data.len();
                if p_end > entry.contiguous.len() {
                    let p_skip = entry.contiguous.len() - p_start;
                    append_incremental(&mut entry.contiguous, &p_data[p_skip..]);
                }
            }
        } else {
            let replace_existing = entry.pending.contains_key(&start);
            if !replace_existing && entry.pending.len() >= IMAGE_ASSEMBLER_MAX_PENDING_CHUNKS {
                self.entries.remove(idx);
                return ChunkAssemblyOutcome::Invalid("远端截图非连续分片数量超出上限".to_owned());
            }
            let keep_new = entry
                .pending
                .get(&start)
                .is_none_or(|existing| data.len() > existing.len());
            if keep_new {
                entry.pending.insert(start, data.to_vec());
            }
        }

        if entry.contiguous.len() == total {
            let finished = self.entries.remove(idx).expect("entry at idx");
            if self.completed_ids.len() >= MAX_COMPLETED_IMAGE_IDS {
                self.completed_ids.pop_front();
            }
            self.completed_ids.push_back(image_id);
            ChunkAssemblyOutcome::Complete(ClipboardImage {
                width: finished.width,
                height: finished.height,
                png: finished.contiguous,
            })
        } else {
            let mut covered_bytes = entry.contiguous.len();
            let mut cursor = covered_bytes;
            for (&p_start, p_data) in &entry.pending {
                let p_end = p_start + p_data.len();
                if p_end > cursor {
                    covered_bytes += p_end - p_start.max(cursor);
                    cursor = p_end;
                }
            }
            ChunkAssemblyOutcome::Partial {
                covered_bytes,
                total_bytes: total,
            }
        }
    }

    fn remove_id(&mut self, image_id: u64) {
        if let Some(pos) = self.entries.iter().position(|e| e.image_id == image_id) {
            self.entries.remove(pos);
        }
    }
}

/// Filters local filesystem paths into at most [`CLIPBOARD_FILES_MAX_ITEMS`]
/// regular file items (skipping symlinks/reparse points), also reporting
/// whether any real directory was present.
pub fn collect_regular_file_items(paths: &[PathBuf]) -> (Vec<ClipboardFileItem>, bool) {
    let mut items = Vec::new();
    let mut saw_dir = false;
    let mut seen = Vec::new();
    for pb in paths {
        if pb.as_os_str().is_empty() {
            continue;
        }
        match std::fs::symlink_metadata(pb) {
            Ok(md) if is_symlink_or_reparse(&md) => {}
            Ok(md) if md.is_dir() => {
                saw_dir = true;
            }
            Ok(md)
                if md.is_file()
                    && !seen.contains(pb)
                    && items.len() < CLIPBOARD_FILES_MAX_ITEMS =>
            {
                seen.push(pb.clone());
                let name = pb
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| pb.to_string_lossy().into_owned());
                items.push(ClipboardFileItem {
                    path: pb.to_string_lossy().into_owned(),
                    name,
                    size: md.len(),
                });
            }
            _ => {}
        }
    }
    (items, saw_dir)
}

/// Scans local `CF_HDROP` paths (regular files AND real directories, skipping
/// symlinks and Windows reparse points) into at most [`CLIPBOARD_FILES_MAX_ITEMS`]
/// [`ClipboardFsEntry`] records, computing each directory's recursive
/// uncompressed byte size via [`scan_directory_stats`].
pub fn collect_clipboard_entries(paths: &[PathBuf]) -> Result<Vec<ClipboardFsEntry>, String> {
    let mut entries = Vec::new();
    let mut seen = Vec::new();
    for pb in paths {
        if pb.as_os_str().is_empty() || seen.contains(pb) {
            continue;
        }
        if entries.len() >= CLIPBOARD_FILES_MAX_ITEMS {
            break;
        }
        let Ok(md) = std::fs::symlink_metadata(pb) else {
            continue;
        };
        if is_symlink_or_reparse(&md) {
            continue;
        }
        let name = pb
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| pb.to_string_lossy().into_owned());
        if md.is_file() {
            seen.push(pb.clone());
            entries.push(ClipboardFsEntry {
                path: pb.to_string_lossy().into_owned(),
                name,
                size: md.len(),
                is_dir: false,
            });
        } else if md.is_dir() {
            let stats =
                scan_directory_stats(pb).map_err(|e| format!("无法同步文件夹「{name}」：{e}"))?;
            seen.push(pb.clone());
            entries.push(ClipboardFsEntry {
                path: pb.to_string_lossy().into_owned(),
                name,
                size: stats.total_bytes,
                is_dir: true,
            });
        }
    }
    Ok(entries)
}

/// [`run_clipboard_sync_with`] at the production poll interval.
pub fn run_clipboard_sync(
    clip: Box<dyn Clipboard>,
    outgoing: mpsc::Sender<ClipboardMessage>,
    incoming: mpsc::Receiver<ClipboardMessage>,
    enabled: watch::Receiver<bool>,
) -> impl Future<Output = ()> + Send {
    run_clipboard_sync_with(clip, outgoing, incoming, enabled, CLIPBOARD_POLL)
}

/// One side's clipboard sync loop (backward-compatible entrypoint).
pub async fn run_clipboard_sync_with(
    clip: Box<dyn Clipboard>,
    outgoing: mpsc::Sender<ClipboardMessage>,
    incoming: mpsc::Receiver<ClipboardMessage>,
    enabled: watch::Receiver<bool>,
    poll: Duration,
) {
    run_rich_clipboard_sync_with(
        clip,
        RichClipboardEndpoints {
            outgoing,
            incoming,
            enabled,
            local_writes: None,
            events: None,
        },
        || true,
        poll,
    )
    .await;
}

/// [`run_rich_clipboard_sync_with`] at the production poll interval.
pub fn run_rich_clipboard_sync<F>(
    clip: Box<dyn Clipboard>,
    endpoints: RichClipboardEndpoints,
    peer_rich_supported: F,
) -> impl Future<Output = ()> + Send
where
    F: Fn() -> bool + Send + 'static,
{
    run_rich_clipboard_sync_with(clip, endpoints, peer_rich_supported, CLIPBOARD_POLL)
}

/// Full rich clipboard sync loop supporting text, chunked PNG images, file
/// list notifications, live `FEATURE_RICH_CLIPBOARD` fallback, and race-free
/// external local clipboard mounts ([`ClipboardLocalWrite`]).
pub async fn run_rich_clipboard_sync_with<F>(
    clip: Box<dyn Clipboard>,
    endpoints: RichClipboardEndpoints,
    peer_rich_supported: F,
    poll: Duration,
) where
    F: Fn() -> bool + Send,
{
    let RichClipboardEndpoints {
        outgoing,
        mut incoming,
        mut enabled,
        mut local_writes,
        events,
    } = endpoints;

    let mut last_seq = current_seq(&*clip);
    let mut last_fingerprint: Option<ClipboardFingerprint> = None;
    let mut read_failures: u32 = 0;
    let mut sync_on = *enabled.borrow();
    let mut watch_open = true;
    let mut next_item_id: u64 = 1;
    let mut assembler = ImageAssembler::new();
    let mut timer = tokio::time::interval(poll);

    let emit = |ev: RichClipboardEvent| {
        if let Some(tx) = &events {
            let _ = tx.send(ev);
        }
    };

    loop {
        tokio::select! {
            _ = timer.tick(), if sync_on => {
                let seq = match clip.sequence() {
                    Ok(seq) => seq,
                    Err(e) => {
                        warn!(error = %e, "reading the clipboard sequence failed");
                        continue;
                    }
                };
                let Some(last) = last_seq else {
                    last_seq = Some(seq);
                    continue;
                };
                if seq == last {
                    continue;
                }

                let rich = peer_rich_supported();
                let content_res = if rich {
                    clip.read_content()
                } else {
                    clip.text().map(|opt| opt.map(ClipboardContent::Text))
                };

                let content = match content_res {
                    Err(PlatformError::Unsupported(reason)) => {
                        read_failures = 0;
                        last_seq = Some(seq);
                        warn!(reason = %reason, "skipping unsupported/oversized clipboard content");
                        emit(RichClipboardEvent::ImageError {
                            direction: RichClipboardDirection::LocalToRemote,
                            message: reason,
                        });
                        continue;
                    }
                    Err(e) => {
                        read_failures += 1;
                        if read_failures == 1 {
                            warn!(error = %e, "reading the clipboard failed; retrying next poll");
                        } else {
                            debug!(error = %e, failures = read_failures, "reading the clipboard still failing");
                        }
                        continue;
                    }
                    Ok(content) => content,
                };
                if read_failures > 0 {
                    warn!(failures = read_failures, "reading the clipboard succeeded again");
                    read_failures = 0;
                }
                last_seq = Some(seq);

                let Some(content) = content else { continue };
                match content {
                    ClipboardContent::Text(text) => {
                        if text.is_empty() {
                            continue;
                        }
                        let fp = text_fingerprint(&text);
                        if last_fingerprint.as_ref() == Some(&fp) {
                            continue;
                        }
                        if text.len() + ENCODE_OVERHEAD > CLIPBOARD_MAX_LEN {
                            warn!("not sending clipboard text longer than CLIPBOARD_MAX_LEN");
                            last_fingerprint = Some(fp);
                            continue;
                        }
                        let msg = ClipboardMessage::Text(text);
                        let frame = match encode_clipboard(&msg) {
                            Ok(frame) => frame,
                            Err(e) => {
                                warn!(error = %e, "encoding the clipboard text failed; not sending it");
                                continue;
                            }
                        };
                        if frame.len() > CLIPBOARD_MAX_LEN + LEN_PREFIX {
                            warn!("not sending clipboard text longer than CLIPBOARD_MAX_LEN");
                            last_fingerprint = Some(fp);
                            continue;
                        }
                        if outgoing.send(msg).await.is_err() {
                            return;
                        }
                        last_fingerprint = Some(fp);
                    }
                    ClipboardContent::Image(image) => {
                        let fp = image_fingerprint(&*clip, &image);
                        if last_fingerprint.as_ref() == Some(&fp) {
                            continue;
                        }
                        last_fingerprint = Some(fp);
                        let image_id = next_item_id;
                        next_item_id = next_item_id.wrapping_add(1).max(1);
                        let chunks = match split_image_chunks(image_id, &image) {
                            Ok(c) => c,
                            Err(reason) => {
                                warn!(reason = %reason, "skipping invalid/oversized clipboard image");
                                emit(RichClipboardEvent::ImageError {
                                    direction: RichClipboardDirection::LocalToRemote,
                                    message: reason,
                                });
                                continue;
                            }
                        };
                        let total_bytes = image.png.len() as u64;
                        let mut sent_bytes = 0u64;
                        for chunk in chunks {
                            let chunk_bytes = match &chunk {
                                ClipboardMessage::ImageChunk { data, .. } => data.len() as u64,
                                _ => 0,
                            };
                            match encode_clipboard(&chunk) {
                                Ok(frame) if frame.len() <= CLIPBOARD_MAX_LEN + LEN_PREFIX => {}
                                _ => {
                                    warn!("encoded clipboard image chunk exceeded CLIPBOARD_MAX_LEN");
                                    break;
                                }
                            }
                            if outgoing.send(chunk).await.is_err() {
                                return;
                            }
                            sent_bytes = sent_bytes.saturating_add(chunk_bytes);
                            if sent_bytes < total_bytes {
                                emit(RichClipboardEvent::ImageProgress {
                                    direction: RichClipboardDirection::LocalToRemote,
                                    image_id,
                                    transferred_bytes: sent_bytes,
                                    total_bytes,
                                });
                            }
                        }
                        if sent_bytes == total_bytes {
                            emit(RichClipboardEvent::ImageReady {
                                direction: RichClipboardDirection::LocalToRemote,
                                image_id,
                                width: image.width,
                                height: image.height,
                                total_bytes,
                            });
                        }
                    }
                    ClipboardContent::Files(paths) => {
                        if paths.is_empty() {
                            continue;
                        }
                        let fp = files_fingerprint(&paths);
                        if last_fingerprint.as_ref() == Some(&fp) {
                            continue;
                        }
                        last_fingerprint = Some(fp);
                        let batch_id = next_item_id;
                        next_item_id = next_item_id.wrapping_add(1).max(1);
                        if events.is_some() {
                            emit(RichClipboardEvent::LocalFilesCopied { batch_id, paths });
                        } else {
                            let (files, saw_dir) = collect_regular_file_items(&paths);
                            if files.is_empty() && !saw_dir {
                                continue;
                            }
                            let msg = ClipboardMessage::Files { batch_id, files };
                            if let Ok(frame) = encode_clipboard(&msg)
                                && frame.len() <= CLIPBOARD_MAX_LEN + LEN_PREFIX
                                && outgoing.send(msg).await.is_err()
                            {
                                return;
                            }
                        }
                    }
                }
            }
            msg = incoming.recv() => match msg {
                Some(ClipboardMessage::Text(text)) => {
                    if !sync_on {
                        continue;
                    }
                    if let Err(e) = clip.set_text(&text) {
                        warn!(error = %e, "writing the remote text to the clipboard failed");
                        continue;
                    }
                    last_seq = current_seq(&*clip).or(last_seq);
                    last_fingerprint = Some(text_fingerprint(&text));
                }
                Some(ClipboardMessage::ImageChunk {
                    image_id,
                    width,
                    height,
                    total_len,
                    offset,
                    data,
                }) => {
                    if !sync_on {
                        continue;
                    }
                    match assembler.push_chunk(image_id, width, height, total_len, offset, &data) {
                        ChunkAssemblyOutcome::IgnoredDuplicate => {}
                        ChunkAssemblyOutcome::Partial {
                            covered_bytes,
                            total_bytes,
                        } => {
                            emit(RichClipboardEvent::ImageProgress {
                                direction: RichClipboardDirection::RemoteToLocal,
                                image_id,
                                transferred_bytes: covered_bytes as u64,
                                total_bytes: total_bytes as u64,
                            });
                        }
                        ChunkAssemblyOutcome::Complete(image) => {
                            let total_bytes = image.png.len() as u64;
                            let (w, h) = (image.width, image.height);
                            if let Err(e) = clip.set_image(&image) {
                                warn!(error = %e, "writing the remote image to the clipboard failed");
                                emit(RichClipboardEvent::ImageError {
                                    direction: RichClipboardDirection::RemoteToLocal,
                                    message: format!("写入本地剪贴板图片失败：{e}"),
                                });
                                continue;
                            }
                            last_seq = current_seq(&*clip).or(last_seq);
                            last_fingerprint = Some(image_fingerprint(&*clip, &image));
                            emit(RichClipboardEvent::ImageReady {
                                direction: RichClipboardDirection::RemoteToLocal,
                                image_id,
                                width: w,
                                height: h,
                                total_bytes,
                            });
                        }
                        ChunkAssemblyOutcome::Invalid(reason) => {
                            warn!(reason = %reason, "dropping invalid clipboard image chunk");
                            emit(RichClipboardEvent::ImageError {
                                direction: RichClipboardDirection::RemoteToLocal,
                                message: reason,
                            });
                        }
                    }
                }
                Some(ClipboardMessage::Files { batch_id, files }) => {
                    if !sync_on {
                        continue;
                    }
                    if files.len() > CLIPBOARD_FILES_MAX_ITEMS {
                        warn!(
                            count = files.len(),
                            "dropping remote clipboard file batch exceeding CLIPBOARD_FILES_MAX_ITEMS"
                        );
                        continue;
                    }
                    emit(RichClipboardEvent::RemoteFilesCopied { batch_id, files });
                }
                Some(ClipboardMessage::Entries { batch_id, entries }) => {
                    if !sync_on {
                        continue;
                    }
                    if entries.len() > CLIPBOARD_FILES_MAX_ITEMS {
                        warn!(
                            count = entries.len(),
                            "dropping remote clipboard entry batch exceeding CLIPBOARD_FILES_MAX_ITEMS"
                        );
                        continue;
                    }
                    emit(RichClipboardEvent::RemoteEntriesCopied { batch_id, entries });
                }
                Some(
                    ClipboardMessage::VirtualEntriesOffer { .. }
                    | ClipboardMessage::VirtualStreamRequest { .. }
                    | ClipboardMessage::VirtualStreamCredit { .. }
                    | ClipboardMessage::VirtualStreamChunk { .. }
                    | ClipboardMessage::VirtualStreamCancel { .. }
                    | ClipboardMessage::VirtualStreamError { .. }
                    | ClipboardMessage::VirtualResumableHint { .. },
                ) => {
                    debug!("virtual clipboard frame bypassed stream router; ignoring in base loop");
                }
                None => return,
            },
            write_req = recv_local_write(&mut local_writes) => {
                if !sync_on {
                    reply_write(write_req, Err("剪贴板同步已关闭".to_owned()));
                    continue;
                }
                match write_req {
                    ClipboardLocalWrite::Text { text, reply } => {
                        match clip.set_text(&text) {
                            Ok(()) => {
                                last_seq = current_seq(&*clip).or(last_seq);
                                last_fingerprint = Some(text_fingerprint(&text));
                                if let Some(tx) = reply {
                                    let _ = tx.send(Ok(()));
                                }
                            }
                            Err(e) => {
                                if let Some(tx) = reply {
                                    let _ = tx.send(Err(e.to_string()));
                                }
                            }
                        }
                    }
                    ClipboardLocalWrite::Image { image, reply } => {
                        match clip.set_image(&image) {
                            Ok(()) => {
                                last_seq = current_seq(&*clip).or(last_seq);
                                last_fingerprint = Some(image_fingerprint(&*clip, &image));
                                if let Some(tx) = reply {
                                    let _ = tx.send(Ok(()));
                                }
                            }
                            Err(e) => {
                                if let Some(tx) = reply {
                                    let _ = tx.send(Err(e.to_string()));
                                }
                            }
                        }
                    }
                    ClipboardLocalWrite::Files { paths, reply } => {
                        match clip.set_files(&paths) {
                            Ok(()) => {
                                last_seq = current_seq(&*clip).or(last_seq);
                                last_fingerprint = Some(files_fingerprint(&paths));
                                if let Some(tx) = reply {
                                    let _ = tx.send(Ok(()));
                                }
                            }
                            Err(e) => {
                                if let Some(tx) = reply {
                                    let _ = tx.send(Err(e.to_string()));
                                }
                            }
                        }
                    }
                    ClipboardLocalWrite::Custom { fut, reply } => {
                        match fut.await {
                            Ok(()) => {
                                last_seq = current_seq(&*clip).or(last_seq);
                                last_fingerprint = None;
                                if let Some(tx) = reply {
                                    let _ = tx.send(Ok(()));
                                }
                            }
                            Err(err) => {
                                if let Some(tx) = reply {
                                    let _ = tx.send(Err(err));
                                }
                            }
                        }
                    }
                }
            },
            change = enabled.changed(), if watch_open => match change {
                Ok(()) => {
                    sync_on = *enabled.borrow();
                    if !sync_on {
                        assembler.clear();
                    }
                    last_seq = current_seq(&*clip).or(last_seq);
                    last_fingerprint = None;
                }
                Err(_) => watch_open = false,
            },
        }
    }
}

fn reply_write(req: ClipboardLocalWrite, res: Result<(), String>) {
    let tx = match req {
        ClipboardLocalWrite::Text { reply, .. }
        | ClipboardLocalWrite::Image { reply, .. }
        | ClipboardLocalWrite::Files { reply, .. }
        | ClipboardLocalWrite::Custom { reply, .. } => reply,
    };
    if let Some(tx) = tx {
        let _ = tx.send(res);
    }
}

async fn recv_local_write(
    rx: &mut Option<mpsc::Receiver<ClipboardLocalWrite>>,
) -> ClipboardLocalWrite {
    match rx.as_mut() {
        Some(channel) => match channel.recv().await {
            Some(cmd) => cmd,
            None => {
                *rx = None;
                std::future::pending().await
            }
        },
        None => std::future::pending().await,
    }
}

fn current_seq(clip: &dyn Clipboard) -> Option<u64> {
    match clip.sequence() {
        Ok(seq) => Some(seq),
        Err(e) => {
            warn!(error = %e, "reading the clipboard sequence failed");
            None
        }
    }
}

/// Forwards everything the local sync loop produced to the controlled
/// machine. A send failure means the session is over: log it and end.
pub async fn send_controller_clipboard(
    mut outgoing: mpsc::Receiver<ClipboardMessage>,
    session: Arc<ControllerSession>,
) {
    while let Some(msg) = outgoing.recv().await {
        if let Err(e) = session.send_clipboard(&msg).await {
            warn!(error = %e, "sending a clipboard message to the controlled machine failed");
            return;
        }
    }
}

/// Forwards everything the local sync loop produced to the controller. A
/// send failure means the session is over: log it and end.
pub async fn send_controlled_clipboard(
    mut outgoing: mpsc::Receiver<ClipboardMessage>,
    session: Arc<ControlledSession>,
) {
    while let Some(msg) = outgoing.recv().await {
        if let Err(e) = session.send_clipboard(&msg).await {
            warn!(error = %e, "sending a clipboard message to the controller failed");
            return;
        }
    }
}

/// Feeds every clipboard message the controller receives into `incoming`
/// (the sync loop's channel). Ends when the session ends, or when the
/// consumer is gone.
pub async fn receive_controller_clipboard(
    session: Arc<ControllerSession>,
    incoming: mpsc::Sender<ClipboardMessage>,
) {
    while let Some(msg) = session.next_clipboard().await {
        if incoming.send(msg).await.is_err() {
            debug!("the clipboard sync loop is gone; ending the receive loop");
            return;
        }
    }
}

/// Reads the one clipboard message a controlled-side clipboard stream
/// carries and forwards it into `incoming`. A stream that cannot be read
/// (oversized, unknown, truncated) is stopped and logged — the session goes
/// on, and the peer's next copy arrives on its own stream.
pub async fn read_clipboard_stream(mut recv: RecvStream, incoming: mpsc::Sender<ClipboardMessage>) {
    match tokio::time::timeout(
        CLIPBOARD_STREAM_READ_TIMEOUT,
        read_clipboard_within(&mut recv, Some(CLIPBOARD_STREAM_READ_TIMEOUT)),
    )
    .await
    {
        Ok(Ok(msg)) => {
            if incoming.send(msg).await.is_err() {
                debug!("the clipboard sync loop is gone; dropping the message");
            }
        }
        Ok(Err(e)) => {
            warn!(error = %e, "stopping a clipboard stream that could not be read");
            let _ = recv.stop(0u32.into());
        }
        Err(_) => {
            warn!("stopping a clipboard stream that stalled past 60s timeout");
            let _ = recv.stop(0u32.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::FakeClipboard;

    #[test]
    fn split_and_reassemble_multi_chunk_png_out_of_order_and_duplicate() {
        let png: Vec<u8> = (0..(CLIPBOARD_IMAGE_CHUNK_MAX * 2 + 13_579))
            .map(|i| (i % 251) as u8)
            .collect();
        let img = ClipboardImage {
            width: 1920,
            height: 1080,
            png: png.clone(),
        };
        let chunks = split_image_chunks(42, &img).expect("valid chunks");
        assert_eq!(chunks.len(), 3);
        for chunk in &chunks {
            let encoded = encode_clipboard(chunk).expect("encodes");
            assert!(
                encoded.len() <= CLIPBOARD_MAX_LEN + LEN_PREFIX,
                "every chunk must stay strictly within CLIPBOARD_MAX_LEN"
            );
        }

        let mut assembler = ImageAssembler::new();
        // Deliver out of order: chunk 2, chunk 0, duplicate chunk 2, then chunk 1.
        for idx in [2usize, 0, 2] {
            let ClipboardMessage::ImageChunk {
                image_id,
                width,
                height,
                total_len,
                offset,
                data,
            } = &chunks[idx]
            else {
                panic!("expected ImageChunk");
            };
            let res = assembler.push_chunk(*image_id, *width, *height, *total_len, *offset, data);
            assert!(matches!(res, ChunkAssemblyOutcome::Partial { .. }));
        }
        let ClipboardMessage::ImageChunk {
            image_id,
            width,
            height,
            total_len,
            offset,
            data,
        } = &chunks[1]
        else {
            panic!("expected ImageChunk");
        };
        let done = assembler.push_chunk(*image_id, *width, *height, *total_len, *offset, data);
        assert_eq!(done, ChunkAssemblyOutcome::Complete(img));

        // A late duplicate chunk for an already-completed image_id is ignored cleanly.
        let late = assembler.push_chunk(*image_id, *width, *height, *total_len, *offset, data);
        assert_eq!(late, ChunkAssemblyOutcome::IgnoredDuplicate);
    }

    #[test]
    fn image_bounds_reject_oversized_dimensions_and_byte_lengths() {
        let too_wide = ClipboardImage {
            width: CLIPBOARD_IMAGE_MAX_DIM + 1,
            height: 100,
            png: vec![1, 2, 3],
        };
        assert!(split_image_chunks(1, &too_wide).is_err());

        let mut assembler = ImageAssembler::new();
        assert!(matches!(
            assembler.push_chunk(1, 0, 100, 10, 0, &[1, 2]),
            ChunkAssemblyOutcome::Invalid(_)
        ));
        assert!(matches!(
            assembler.push_chunk(
                2,
                100,
                100,
                (CLIPBOARD_IMAGE_MAX_LEN + 1) as u32,
                0,
                &[1, 2]
            ),
            ChunkAssemblyOutcome::Invalid(_)
        ));
        // Offset + data exceeding total_len is rejected without panicking.
        assert!(matches!(
            assembler.push_chunk(3, 100, 100, 10, 8, &[1, 2, 3]),
            ChunkAssemblyOutcome::Invalid(_)
        ));
    }

    #[test]
    fn files_fingerprint_normalizes_separators_and_case() {
        let a = files_fingerprint(&[PathBuf::from(r"C:\Users\Alice\Report.PDF")]);
        let b = files_fingerprint(&[PathBuf::from("c:/users/alice/report.pdf")]);
        assert_eq!(a, b);
    }

    #[tokio::test]
    async fn external_local_write_mounts_files_without_echoing_back() {
        let clip = Arc::new(FakeClipboard::new(None));
        let (_en_tx, en_rx) = watch::channel(true);
        let (out_tx, mut out_rx) = mpsc::channel(16);
        let (_in_tx, in_rx) = mpsc::channel(16);
        let (lw_tx, lw_rx) = mpsc::channel(8);
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();

        let task_clip = Arc::clone(&clip);
        let poll = Duration::from_millis(15);
        tokio::spawn(async move {
            run_rich_clipboard_sync_with(
                Box::new(task_clip),
                RichClipboardEndpoints {
                    outgoing: out_tx,
                    incoming: in_rx,
                    enabled: en_rx,
                    local_writes: Some(lw_rx),
                    events: Some(ev_tx),
                },
                || true,
                poll,
            )
            .await;
        });
        tokio::task::yield_now().await;

        let target = vec![PathBuf::from(r"C:\Recv\mounted.zip")];
        let (ack_tx, ack_rx) = oneshot::channel();
        lw_tx
            .send(ClipboardLocalWrite::Files {
                paths: target.clone(),
                reply: Some(ack_tx),
            })
            .await
            .unwrap();
        assert!(ack_rx.await.unwrap().is_ok());
        assert_eq!(clip.files(), Some(target.clone()));

        // Even if the OS bumps the clipboard sequence number asynchronously
        // with the exact same file paths still on the clipboard, the SHA-256
        // fingerprint suppresses any echo!
        clip.user_copies_files(target);
        tokio::time::sleep(poll * 5).await;
        assert!(out_rx.try_recv().is_err());
        assert!(ev_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn unsupported_read_emits_single_image_error_without_250ms_retry_spin() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

        struct UnsupportedOnceClipboard {
            seq: AtomicU64,
            reads: AtomicUsize,
            mode: Mutex<Result<Option<ClipboardContent>, String>>,
        }

        impl Clipboard for UnsupportedOnceClipboard {
            fn sequence(&self) -> Result<u64, PlatformError> {
                Ok(self.seq.load(Ordering::Acquire))
            }

            fn text(&self) -> Result<Option<String>, PlatformError> {
                Ok(None)
            }

            fn set_text(&self, _text: &str) -> Result<(), PlatformError> {
                Ok(())
            }

            fn read_content(&self) -> Result<Option<ClipboardContent>, PlatformError> {
                self.reads.fetch_add(1, Ordering::AcqRel);
                match &*self.mode.lock().unwrap() {
                    Ok(content) => Ok(content.clone()),
                    Err(reason) => Err(PlatformError::Unsupported(reason.clone())),
                }
            }
        }

        let clip = Arc::new(UnsupportedOnceClipboard {
            seq: AtomicU64::new(1),
            reads: AtomicUsize::new(0),
            mode: Mutex::new(Err("编码后的 PNG 超过 16 MiB 上限".to_owned())),
        });
        let (_en_tx, en_rx) = watch::channel(true);
        let (out_tx, mut out_rx) = mpsc::channel(16);
        let (_in_tx, in_rx) = mpsc::channel(16);
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();

        let poll = Duration::from_millis(15);
        let task_clip = Arc::clone(&clip);
        tokio::spawn(async move {
            run_rich_clipboard_sync_with(
                Box::new(task_clip),
                RichClipboardEndpoints {
                    outgoing: out_tx,
                    incoming: in_rx,
                    enabled: en_rx,
                    local_writes: None,
                    events: Some(ev_tx),
                },
                || true,
                poll,
            )
            .await;
        });
        tokio::task::yield_now().await;

        // Simulate user copying an oversized >16 MiB screenshot (`seq` 1 -> 2).
        clip.seq.store(2, Ordering::Release);

        let ev = tokio::time::timeout(Duration::from_secs(2), ev_rx.recv())
            .await
            .expect("ImageError event must arrive")
            .unwrap();
        assert_eq!(
            ev,
            RichClipboardEvent::ImageError {
                direction: RichClipboardDirection::LocalToRemote,
                message: "编码后的 PNG 超过 16 MiB 上限".to_owned(),
            }
        );

        // Wait across multiple poll ticks: `read_content` must NOT be called again
        // for the same sequence number, and no duplicate ImageError may fire.
        tokio::time::sleep(poll * 6).await;
        assert_eq!(clip.reads.load(Ordering::Acquire), 1);
        assert!(ev_rx.try_recv().is_err());
        assert!(out_rx.try_recv().is_err());

        // Subsequent normal text copy (`seq` 2 -> 3) still syncs cleanly.
        *clip.mode.lock().unwrap() = Ok(Some(ClipboardContent::Text("recovered".to_owned())));
        clip.seq.store(3, Ordering::Release);
        let msg = tokio::time::timeout(Duration::from_secs(2), out_rx.recv())
            .await
            .expect("subsequent text copy must flow")
            .unwrap();
        assert_eq!(msg, ClipboardMessage::Text("recovered".to_owned()));
        assert_eq!(clip.reads.load(Ordering::Acquire), 2);
    }

    #[test]
    fn image_assembler_grows_incrementally_and_caps_non_contiguous_fragments() {
        let mut assembler = ImageAssembler::new();
        let total_16m = CLIPBOARD_IMAGE_MAX_LEN as u32;

        // A single 64-byte chunk claiming 16 MiB total MUST NOT pre-allocate 16 MiB!
        let outcome = assembler.push_chunk(77, 1920, 1080, total_16m, 0, &[0xAB; 64]);
        assert_eq!(
            outcome,
            ChunkAssemblyOutcome::Partial {
                covered_bytes: 64,
                total_bytes: CLIPBOARD_IMAGE_MAX_LEN,
            }
        );
        assert!(
            assembler.entries[0].contiguous.capacity() <= IMAGE_ASSEMBLER_RESERVE_STEP * 2,
            "contiguous capacity {} must grow incrementally instead of preallocating 16 MiB",
            assembler.entries[0].contiguous.capacity()
        );

        // Sending > 64 non-contiguous out-of-order fragments must be rejected.
        for i in 1..=IMAGE_ASSEMBLER_MAX_PENDING_CHUNKS {
            let off = (i as u32) * 1024;
            let res = assembler.push_chunk(77, 1920, 1080, total_16m, off, &[0xCD; 16]);
            assert!(matches!(res, ChunkAssemblyOutcome::Partial { .. }));
        }
        let overflow_off = ((IMAGE_ASSEMBLER_MAX_PENDING_CHUNKS + 1) as u32) * 1024;
        let rejected = assembler.push_chunk(77, 1920, 1080, total_16m, overflow_off, &[0xCD; 16]);
        assert!(
            matches!(rejected, ChunkAssemblyOutcome::Invalid(_)),
            "65th non-contiguous fragment must be rejected"
        );
    }
}
