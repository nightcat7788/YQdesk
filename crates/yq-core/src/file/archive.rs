//! Safe recursive directory bundling (`YQDIR01`) for folder file-transfer,
//! drag-and-drop, `FilePull`, and rich clipboard `CF_HDROP` sync.
//!
//! Security boundaries:
//! - **Packing (`scan_directory_stats` / `pack_directory_to_bundle`)**: every
//!   filesystem inspection goes strictly through [`std::fs::symlink_metadata`].
//!   A root symlink/junction is refused; child symlinks and Windows reparse
//!   points (`FILE_ATTRIBUTE_REPARSE_POINT`) are skipped without traversal,
//!   preventing directory loops and out-of-tree data exfiltration. Enforces
//!   at most [`FOLDER_MAX_ENTRIES`] (`10,000`) items and [`FILE_MAX_SIZE`]
//!   (`16 GiB`) total uncompressed bytes.
//! - **Unpacking (`unpack_bundle_to_dir`)**: verifies the `b"YQDIR01\0"` magic
//!   header, validates the root directory name and **every** `Component` of
//!   every relative entry path via [`validate_archive_component`] (rejecting
//!   `..`, `.`, root/prefix components, separators, NUL/control bytes, trailing
//!   dots/spaces, and Windows reserved device names `CON`/`NUL`/`AUX`/...),
//!   caps unpacked entry count (`<= 10,000`) and cumulative written bytes
//!   (`<= 16 GiB`) in streaming chunks against decompression bombs, picks a
//!   collision-free destination `<receive_dir>/<root>` or `<root> (1)`..,
//!   removes partial directories on any error, and deletes the temporary
//!   `.yqdir` bundle once unpacked.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;

use super::names::check_peer_name;
use crate::clock::monotonic_ns;
use crate::protocol::{FILE_MAX_SIZE, FILE_NAME_MAX};

/// Frozen 8-byte header magic identifying a YQdesk v3 Phase 2A folder archive.
pub const FOLDER_BUNDLE_MAGIC: &[u8; 8] = b"YQDIR01\0";

/// File extension carried by temporary folder bundle transfers on the wire.
pub const FOLDER_BUNDLE_EXT: &str = ".yqdir";

/// Maximum number of entries (subdirectories + regular files) permitted in one
/// folder archive on both pack and unpack paths.
pub const FOLDER_MAX_ENTRIES: usize = 10_000;

const MAX_REL_PATH_BYTES: usize = 4096;
const STREAM_IO_BUF_LEN: usize = 64 * 1024;
const UNPACK_NAME_TRIES: u64 = 1_000;

const ENTRY_END: u8 = 0;
const ENTRY_DIR: u8 = 1;
const ENTRY_FILE: u8 = 2;

const EXTRA_WINDOWS_RESERVED: [&str; 10] = [
    "COM0",
    "LPT0",
    "CONIN$",
    "CONOUT$",
    "COM\u{00b9}",
    "COM\u{00b2}",
    "COM\u{00b3}",
    "LPT\u{00b9}",
    "LPT\u{00b2}",
    "LPT\u{00b3}",
];

static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Summary returned by [`scan_directory_stats`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirectoryStats {
    pub entries: usize,
    pub total_bytes: u64,
}

/// Errors raised while scanning, packing, or unpacking a `YQDIR01` folder bundle.
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error("目录是符号链接或重解析点，已拒绝访问")]
    SymlinkRefused,
    #[error("目标路径不是文件夹")]
    NotADirectory,
    #[error("归档魔数无效或文件已损坏")]
    BadMagic,
    #[error("归档包含非法或不安全的路径组件：{0}")]
    UnsafePath(String),
    #[error("文件夹条目数超出上限（最多 {0} 项）")]
    TooManyEntries(usize),
    #[error("文件夹总大小超出上限（最大 {0} 字节）")]
    TooLarge(u64),
    #[error("归档数据被截断或格式损坏")]
    Corrupt(String),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<ArchiveError> for io::Error {
    fn from(err: ArchiveError) -> Self {
        match err {
            ArchiveError::Io(io_err) => io_err,
            ArchiveError::SymlinkRefused | ArchiveError::NotADirectory => {
                io::Error::new(io::ErrorKind::InvalidInput, err.to_string())
            }
            ArchiveError::BadMagic
            | ArchiveError::UnsafePath(_)
            | ArchiveError::TooManyEntries(_)
            | ArchiveError::TooLarge(_)
            | ArchiveError::Corrupt(_) => {
                io::Error::new(io::ErrorKind::InvalidData, err.to_string())
            }
        }
    }
}

/// RAII guard for a temporary `.yqdir` staging bundle created on the sender.
/// Deletes both the `.yqdir` file and its isolated temporary staging directory
/// when dropped or explicitly cleaned up.
#[derive(Debug)]
pub struct TempBundleGuard {
    bundle_path: PathBuf,
    stage_dir: PathBuf,
    cleanup_io: super::engine::FileIo,
}

impl TempBundleGuard {
    pub fn new(bundle_path: PathBuf, stage_dir: PathBuf) -> Self {
        Self {
            bundle_path,
            stage_dir,
            cleanup_io: Default::default(),
        }
    }

    /// The final reference may be released by the supervisor, a control
    /// handler, or task cancellation, long after the staging guard expired.
    pub(super) fn with_cleanup_io(mut self, io: super::engine::FileIo) -> Self {
        self.cleanup_io = io;
        self
    }

    pub fn bundle_path(&self) -> &Path {
        &self.bundle_path
    }

    pub fn cleanup_now(&self) {
        let Ok(_guard) = self.cleanup_io.enter() else {
            return;
        };
        let _ = fs::remove_file(&self.bundle_path);
        let _ = fs::remove_dir_all(&self.stage_dir);
    }
}

impl Drop for TempBundleGuard {
    fn drop(&mut self) {
        self.cleanup_now();
    }
}

/// Returns `true` when `md` (obtained via [`std::fs::symlink_metadata`]) is a
/// symbolic link or a Windows reparse point (including NTFS directory junctions).
pub fn is_symlink_or_reparse(md: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    md.file_type().is_symlink()
}

/// Returns `true` iff `path` exists, is NOT a symlink or Windows reparse point
/// (checked via [`std::fs::symlink_metadata`]), and is a real directory.
pub fn is_real_directory(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(md) => !is_symlink_or_reparse(&md) && md.is_dir(),
        Err(_) => false,
    }
}

/// Returns `true` if `name` is a single-component `.yqdir` bundle filename
/// (case-insensitive extension match, non-empty stem).
pub fn is_folder_bundle_name(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.len() > FOLDER_BUNDLE_EXT.len()
        && trimmed
            .as_bytes()
            .get(trimmed.len() - FOLDER_BUNDLE_EXT.len()..)
            .is_some_and(|tail| tail.eq_ignore_ascii_case(FOLDER_BUNDLE_EXT.as_bytes()))
}

/// Validates a single path component for archive root or relative segments:
/// enforces [`check_peer_name`], extra Windows reserved device stems, and
/// `std::path::Path::components` single-`Component::Normal` equivalence.
pub fn validate_archive_component(name: &str) -> Result<(), ArchiveError> {
    if check_peer_name(name).is_err() {
        return Err(ArchiveError::UnsafePath(name.to_owned()));
    }
    let stem = name.split_once('.').map_or(name, |(s, _)| s).trim();
    if EXTRA_WINDOWS_RESERVED
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
    {
        return Err(ArchiveError::UnsafePath(name.to_owned()));
    }
    let mut comps = Path::new(name).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(os)), None) if os.to_str() == Some(name) => Ok(()),
        _ => Err(ArchiveError::UnsafePath(name.to_owned())),
    }
}

/// Validates a `/`-separated relative path inside a `YQDIR01` archive and
/// converts it into a clean relative [`PathBuf`] after checking every single
/// component with [`validate_archive_component`].
pub fn validate_archive_rel_path(raw: &str) -> Result<PathBuf, ArchiveError> {
    if raw.is_empty()
        || raw.len() > MAX_REL_PATH_BYTES
        || raw.starts_with('/')
        || raw.ends_with('/')
        || raw.contains('\\')
        || raw.contains(':')
        || raw.contains('\0')
    {
        return Err(ArchiveError::UnsafePath(raw.to_owned()));
    }
    let mut out = PathBuf::new();
    let mut seg_count = 0usize;
    for seg in raw.split('/') {
        if seg.is_empty() {
            return Err(ArchiveError::UnsafePath(raw.to_owned()));
        }
        validate_archive_component(seg)?;
        out.push(seg);
        seg_count += 1;
    }
    // Belt-and-suspenders: verify std::path::Path::components on `raw` agrees
    // component-for-component and contains zero Prefix / RootDir / ParentDir / CurDir.
    let mut comp_count = 0usize;
    for comp in Path::new(raw).components() {
        match comp {
            Component::Normal(os) => {
                let Some(s) = os.to_str() else {
                    return Err(ArchiveError::UnsafePath(raw.to_owned()));
                };
                validate_archive_component(s)?;
                comp_count += 1;
            }
            Component::Prefix(_)
            | Component::RootDir
            | Component::CurDir
            | Component::ParentDir => {
                return Err(ArchiveError::UnsafePath(raw.to_owned()));
            }
        }
    }
    if seg_count == 0 || comp_count != seg_count {
        return Err(ArchiveError::UnsafePath(raw.to_owned()));
    }
    Ok(out)
}

/// Produces a single-component Windows-safe stem suitable for `<safe_stem>.yqdir`
/// and guaranteed to pass [`validate_archive_component`].
pub fn safe_bundle_stem(raw_name: &str) -> String {
    let max_stem = FILE_NAME_MAX.saturating_sub(FOLDER_BUNDLE_EXT.len());
    let mut cleaned: String = raw_name
        .chars()
        .map(|ch| {
            if matches!(ch, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*') || ch.is_control()
            {
                '_'
            } else {
                ch
            }
        })
        .collect();
    while cleaned.ends_with('.') || cleaned.ends_with(' ') {
        cleaned.pop();
    }
    cleaned = truncate_utf8(&cleaned, max_stem).to_owned();
    while cleaned.ends_with('.') || cleaned.ends_with(' ') {
        cleaned.pop();
    }
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        cleaned = "folder".to_owned();
    }
    if validate_archive_component(&cleaned).is_err() {
        let prefixed = format!("_{cleaned}");
        cleaned = truncate_utf8(&prefixed, max_stem).to_owned();
        while cleaned.ends_with('.') || cleaned.ends_with(' ') {
            cleaned.pop();
        }
        if validate_archive_component(&cleaned).is_err() {
            cleaned = "folder".to_owned();
        }
    }
    cleaned
}

/// Returns the wire bundle filename `<safe_stem>.yqdir` for a raw folder name.
pub fn bundle_file_name_for_name(raw_name: &str) -> String {
    format!("{}{FOLDER_BUNDLE_EXT}", safe_bundle_stem(raw_name))
}

/// Returns the wire bundle filename `<safe_stem>.yqdir` for a local directory path.
pub fn bundle_file_name_for_dir(dir: &Path) -> String {
    let raw = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "folder".to_owned());
    bundle_file_name_for_name(&raw)
}

/// Recursively scans `dir` using [`std::fs::symlink_metadata`], skipping all
/// child symlinks and Windows reparse points while enforcing
/// `entries <= FOLDER_MAX_ENTRIES` (`10,000`) and `total_bytes <= FILE_MAX_SIZE` (`16 GiB`).
pub fn scan_directory_stats(dir: &Path) -> Result<DirectoryStats, ArchiveError> {
    scan_directory_stats_with_limits(dir, FOLDER_MAX_ENTRIES, FILE_MAX_SIZE)
}

/// Same as [`scan_directory_stats`] with configurable entry and byte caps.
pub fn scan_directory_stats_with_limits(
    dir: &Path,
    max_entries: usize,
    max_total_bytes: u64,
) -> Result<DirectoryStats, ArchiveError> {
    let root_md = fs::symlink_metadata(dir)?;
    if is_symlink_or_reparse(&root_md) {
        return Err(ArchiveError::SymlinkRefused);
    }
    if !root_md.is_dir() {
        return Err(ArchiveError::NotADirectory);
    }

    let mut stats = DirectoryStats::default();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        for entry in fs::read_dir(&cur)? {
            let entry = entry?;
            let path = entry.path();
            let md = match fs::symlink_metadata(&path) {
                Ok(md) => md,
                Err(_) => continue,
            };
            if is_symlink_or_reparse(&md) {
                continue;
            }
            if md.is_dir() {
                stats.entries = stats
                    .entries
                    .checked_add(1)
                    .ok_or(ArchiveError::TooManyEntries(max_entries))?;
                if stats.entries > max_entries {
                    return Err(ArchiveError::TooManyEntries(max_entries));
                }
                stack.push(path);
            } else if md.is_file() {
                stats.entries = stats
                    .entries
                    .checked_add(1)
                    .ok_or(ArchiveError::TooManyEntries(max_entries))?;
                if stats.entries > max_entries {
                    return Err(ArchiveError::TooManyEntries(max_entries));
                }
                stats.total_bytes = stats
                    .total_bytes
                    .checked_add(md.len())
                    .ok_or(ArchiveError::TooLarge(max_total_bytes))?;
                if stats.total_bytes > max_total_bytes {
                    return Err(ArchiveError::TooLarge(max_total_bytes));
                }
            }
        }
    }
    Ok(stats)
}

/// Recursively packs `dir` into `dest_bundle_path` (`YQDIR01\0` header + safe
/// root folder name + `flate2` gzip-compressed directory/file stream).
/// Removes any partial `dest_bundle_path` if packing fails.
pub fn pack_directory_to_bundle(
    dir: &Path,
    dest_bundle_path: &Path,
) -> Result<DirectoryStats, ArchiveError> {
    pack_directory_to_bundle_with_limits(dir, dest_bundle_path, FOLDER_MAX_ENTRIES, FILE_MAX_SIZE)
}

/// Same as [`pack_directory_to_bundle`] with explicit entry and byte caps.
pub fn pack_directory_to_bundle_with_limits(
    dir: &Path,
    dest_bundle_path: &Path,
    max_entries: usize,
    max_total_bytes: u64,
) -> Result<DirectoryStats, ArchiveError> {
    let res = pack_directory_inner(dir, dest_bundle_path, max_entries, max_total_bytes);
    if res.is_err() {
        let _ = fs::remove_file(dest_bundle_path);
    }
    res
}

/// Creates an isolated temporary staging directory and packs `dir` into
/// `<stage_dir>/<safe_stem>.yqdir`, returning the [`TempBundleGuard`] and stats.
pub fn stage_directory_bundle(
    dir: &Path,
) -> Result<(TempBundleGuard, DirectoryStats), ArchiveError> {
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut rnd = [0u8; 8];
    if getrandom::getrandom(&mut rnd).is_err() {
        rnd = monotonic_ns().to_le_bytes();
    }
    let rand_u64 = u64::from_le_bytes(rnd);
    let stage_dir = std::env::temp_dir()
        .join(format!("yqdesk-folder-stage-{}", std::process::id()))
        .join(format!("{seq:08x}-{rand_u64:016x}"));
    fs::create_dir_all(&stage_dir)?;
    let bundle_name = bundle_file_name_for_dir(dir);
    let bundle_path = stage_dir.join(bundle_name);
    let guard = TempBundleGuard::new(bundle_path, stage_dir);
    let stats = pack_directory_to_bundle(dir, guard.bundle_path())?;
    Ok((guard, stats))
}

fn pack_directory_inner(
    dir: &Path,
    dest_bundle_path: &Path,
    max_entries: usize,
    max_total_bytes: u64,
) -> Result<DirectoryStats, ArchiveError> {
    let root_md = fs::symlink_metadata(dir)?;
    if is_symlink_or_reparse(&root_md) {
        return Err(ArchiveError::SymlinkRefused);
    }
    if !root_md.is_dir() {
        return Err(ArchiveError::NotADirectory);
    }

    let raw_root_name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "folder".to_owned());
    let safe_root = safe_bundle_stem(&raw_root_name);
    validate_archive_component(&safe_root)?;

    if let Some(parent) = dest_bundle_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let out_file = File::create(dest_bundle_path)?;
    let mut writer = BufWriter::with_capacity(STREAM_IO_BUF_LEN, out_file);
    writer.write_all(FOLDER_BUNDLE_MAGIC)?;
    let root_bytes = safe_root.as_bytes();
    let root_len =
        u16::try_from(root_bytes.len()).map_err(|_| ArchiveError::UnsafePath(safe_root.clone()))?;
    writer.write_all(&root_len.to_le_bytes())?;
    writer.write_all(root_bytes)?;

    let mut gz = GzEncoder::new(writer, Compression::fast());
    let mut stats = DirectoryStats::default();
    let mut copy_buf = vec![0u8; STREAM_IO_BUF_LEN];

    pack_walk_dir(
        dir,
        "",
        &mut gz,
        &mut stats,
        &mut copy_buf,
        max_entries,
        max_total_bytes,
    )?;

    gz.write_all(&[ENTRY_END])?;
    let mut writer = gz.finish()?;
    writer.flush()?;
    Ok(stats)
}

fn pack_walk_dir<W: Write>(
    cur_dir: &Path,
    rel_prefix: &str,
    gz: &mut W,
    stats: &mut DirectoryStats,
    copy_buf: &mut [u8],
    max_entries: usize,
    max_total_bytes: u64,
) -> Result<(), ArchiveError> {
    let mut children: Vec<(String, PathBuf)> = Vec::new();
    for entry in fs::read_dir(cur_dir)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|os| ArchiveError::UnsafePath(os.to_string_lossy().into_owned()))?;
        children.push((name, entry.path()));
    }
    children.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, path) in children {
        let md = match fs::symlink_metadata(&path) {
            Ok(md) => md,
            Err(_) => continue,
        };
        if is_symlink_or_reparse(&md) {
            continue;
        }
        if !md.is_dir() && !md.is_file() {
            continue;
        }
        validate_archive_component(&name)?;
        let rel_path = if rel_prefix.is_empty() {
            name
        } else {
            format!("{rel_prefix}/{name}")
        };
        if rel_path.len() > MAX_REL_PATH_BYTES {
            return Err(ArchiveError::UnsafePath(rel_path));
        }
        let rel_len = u16::try_from(rel_path.len())
            .map_err(|_| ArchiveError::UnsafePath(rel_path.clone()))?;

        if md.is_dir() {
            stats.entries = stats
                .entries
                .checked_add(1)
                .ok_or(ArchiveError::TooManyEntries(max_entries))?;
            if stats.entries > max_entries {
                return Err(ArchiveError::TooManyEntries(max_entries));
            }
            gz.write_all(&[ENTRY_DIR])?;
            gz.write_all(&rel_len.to_le_bytes())?;
            gz.write_all(rel_path.as_bytes())?;
            pack_walk_dir(
                &path,
                &rel_path,
                gz,
                stats,
                copy_buf,
                max_entries,
                max_total_bytes,
            )?;
        } else if md.is_file() {
            let expected_len = md.len();
            stats.entries = stats
                .entries
                .checked_add(1)
                .ok_or(ArchiveError::TooManyEntries(max_entries))?;
            if stats.entries > max_entries {
                return Err(ArchiveError::TooManyEntries(max_entries));
            }
            stats.total_bytes = stats
                .total_bytes
                .checked_add(expected_len)
                .ok_or(ArchiveError::TooLarge(max_total_bytes))?;
            if stats.total_bytes > max_total_bytes {
                return Err(ArchiveError::TooLarge(max_total_bytes));
            }

            let mut f = File::open(&path)?;
            gz.write_all(&[ENTRY_FILE])?;
            gz.write_all(&rel_len.to_le_bytes())?;
            gz.write_all(rel_path.as_bytes())?;
            gz.write_all(&expected_len.to_le_bytes())?;

            let mut remaining = expected_len;
            while remaining > 0 {
                let want = remaining.min(copy_buf.len() as u64) as usize;
                let n = f.read(&mut copy_buf[..want])?;
                if n == 0 {
                    return Err(ArchiveError::Io(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "打包期间文件大小发生变化",
                    )));
                }
                gz.write_all(&copy_buf[..n])?;
                remaining -= n as u64;
            }
        }
    }
    Ok(())
}

/// Unpacks a `YQDIR01` `.yqdir` bundle into a collision-free directory under
/// `receive_dir` (`<receive_dir>/<root_name>` or `<root_name> (1)`..), deletes
/// `bundle_path` upon successful extraction, and returns the final directory path.
pub fn unpack_bundle_to_dir(
    bundle_path: &Path,
    receive_dir: &Path,
) -> Result<PathBuf, ArchiveError> {
    unpack_bundle_to_dir_with_limits(bundle_path, receive_dir, FOLDER_MAX_ENTRIES, FILE_MAX_SIZE)
}

/// Same as [`unpack_bundle_to_dir`] with configurable entry and byte caps.
pub fn unpack_bundle_to_dir_with_limits(
    bundle_path: &Path,
    receive_dir: &Path,
    max_entries: usize,
    max_total_bytes: u64,
) -> Result<PathBuf, ArchiveError> {
    let dest_root = {
        let in_file = File::open(bundle_path)?;
        let mut reader = BufReader::with_capacity(STREAM_IO_BUF_LEN, in_file);

        let mut magic = [0u8; 8];
        reader
            .read_exact(&mut magic)
            .map_err(|_| ArchiveError::BadMagic)?;
        if &magic != FOLDER_BUNDLE_MAGIC {
            return Err(ArchiveError::BadMagic);
        }

        let mut root_len_bytes = [0u8; 2];
        reader
            .read_exact(&mut root_len_bytes)
            .map_err(|e| ArchiveError::Corrupt(e.to_string()))?;
        let root_len = u16::from_le_bytes(root_len_bytes) as usize;
        if root_len == 0 || root_len > FILE_NAME_MAX {
            return Err(ArchiveError::UnsafePath(format!("root_len={root_len}")));
        }
        let mut root_buf = vec![0u8; root_len];
        reader
            .read_exact(&mut root_buf)
            .map_err(|e| ArchiveError::Corrupt(e.to_string()))?;
        let root_name = std::str::from_utf8(&root_buf)
            .map_err(|_| ArchiveError::UnsafePath("<non-utf8-root>".to_owned()))?;
        validate_archive_component(root_name)?;

        fs::create_dir_all(receive_dir)?;
        let dest_root = create_collision_free_dir(receive_dir, root_name)?;

        let mut gz = GzDecoder::new(reader);
        if let Err(err) = unpack_stream(&mut gz, &dest_root, max_entries, max_total_bytes) {
            let _ = fs::remove_dir_all(&dest_root);
            return Err(err);
        }
        dest_root
    };

    // File handle is closed; delete the temporary `.yqdir` bundle.
    let _ = fs::remove_file(bundle_path);
    Ok(dest_root)
}

fn unpack_stream<R: Read>(
    gz: &mut R,
    dest_root: &Path,
    max_entries: usize,
    max_total_bytes: u64,
) -> Result<(), ArchiveError> {
    let mut entries_seen = 0usize;
    let mut bytes_written = 0u64;
    let mut io_buf = vec![0u8; STREAM_IO_BUF_LEN];

    loop {
        let mut tag = [0u8; 1];
        gz.read_exact(&mut tag)
            .map_err(|e| ArchiveError::Corrupt(format!("归档缺少结束标记：{e}")))?;
        match tag[0] {
            ENTRY_END => return Ok(()),
            ENTRY_DIR => {
                entries_seen = entries_seen
                    .checked_add(1)
                    .ok_or(ArchiveError::TooManyEntries(max_entries))?;
                if entries_seen > max_entries {
                    return Err(ArchiveError::TooManyEntries(max_entries));
                }
                let rel = read_validated_rel_path(gz)?;
                let target = join_verified_inside(dest_root, &rel)?;
                fs::create_dir_all(&target)?;
            }
            ENTRY_FILE => {
                entries_seen = entries_seen
                    .checked_add(1)
                    .ok_or(ArchiveError::TooManyEntries(max_entries))?;
                if entries_seen > max_entries {
                    return Err(ArchiveError::TooManyEntries(max_entries));
                }
                let rel = read_validated_rel_path(gz)?;
                let mut len_bytes = [0u8; 8];
                gz.read_exact(&mut len_bytes)
                    .map_err(|e| ArchiveError::Corrupt(e.to_string()))?;
                let file_len = u64::from_le_bytes(len_bytes);

                bytes_written = bytes_written
                    .checked_add(file_len)
                    .ok_or(ArchiveError::TooLarge(max_total_bytes))?;
                if bytes_written > max_total_bytes {
                    return Err(ArchiveError::TooLarge(max_total_bytes));
                }

                let target = join_verified_inside(dest_root, &rel)?;
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                let out_f = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&target)?;
                let mut out_w = BufWriter::with_capacity(
                    file_len.clamp(1, STREAM_IO_BUF_LEN as u64) as usize,
                    out_f,
                );
                let mut remaining = file_len;
                while remaining > 0 {
                    let want = remaining.min(io_buf.len() as u64) as usize;
                    gz.read_exact(&mut io_buf[..want])
                        .map_err(|e| ArchiveError::Corrupt(format!("归档文件载荷截断：{e}")))?;
                    out_w.write_all(&io_buf[..want])?;
                    remaining -= want as u64;
                }
                out_w.flush()?;
            }
            other => {
                return Err(ArchiveError::Corrupt(format!("未知归档条目标记：{other}")));
            }
        }
    }
}

fn read_validated_rel_path<R: Read>(gz: &mut R) -> Result<PathBuf, ArchiveError> {
    let mut len_bytes = [0u8; 2];
    gz.read_exact(&mut len_bytes)
        .map_err(|e| ArchiveError::Corrupt(e.to_string()))?;
    let len = u16::from_le_bytes(len_bytes) as usize;
    if len == 0 || len > MAX_REL_PATH_BYTES {
        return Err(ArchiveError::UnsafePath(format!("rel_len={len}")));
    }
    let mut buf = vec![0u8; len];
    gz.read_exact(&mut buf)
        .map_err(|e| ArchiveError::Corrupt(e.to_string()))?;
    let raw = std::str::from_utf8(&buf)
        .map_err(|_| ArchiveError::UnsafePath("<non-utf8-path>".to_owned()))?;
    validate_archive_rel_path(raw)
}

fn join_verified_inside(dest_root: &Path, clean_rel: &Path) -> Result<PathBuf, ArchiveError> {
    let mut cur = dest_root.to_path_buf();
    for comp in clean_rel.components() {
        match comp {
            Component::Normal(seg) => {
                cur.push(seg);
                if let Ok(md) = fs::symlink_metadata(&cur)
                    && is_symlink_or_reparse(&md)
                {
                    return Err(ArchiveError::SymlinkRefused);
                }
            }
            _ => {
                return Err(ArchiveError::UnsafePath(
                    clean_rel.to_string_lossy().into_owned(),
                ));
            }
        }
    }
    if !cur.starts_with(dest_root) {
        return Err(ArchiveError::UnsafePath(
            clean_rel.to_string_lossy().into_owned(),
        ));
    }
    Ok(cur)
}

/// Atomically creates `<receive_dir>/<root_name>`, or `<root_name> (1)`,
/// `<root_name> (2)`, ... when a case-insensitive or on-disk collision exists.
fn create_collision_free_dir(receive_dir: &Path, root_name: &str) -> io::Result<PathBuf> {
    let taken_lower: Vec<String> = fs::read_dir(receive_dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().to_lowercase())
        .collect();

    for n in 0..=UNPACK_NAME_TRIES {
        let candidate = if n == 0 {
            root_name.to_owned()
        } else {
            let suffix = format!(" ({n})");
            let budget = FILE_NAME_MAX.saturating_sub(suffix.len());
            format!("{}{suffix}", truncate_utf8(root_name, budget))
        };
        if taken_lower.iter().any(|t| *t == candidate.to_lowercase()) {
            continue;
        }
        let target = receive_dir.join(&candidate);
        match fs::create_dir(&target) {
            Ok(()) => return Ok(target),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other(
        "接收目录中同名文件夹过多，无法分配不冲突目录名",
    ))
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn write_crafted_bundle(
        bundle_path: &Path,
        root_name: &str,
        write_payload: impl FnOnce(&mut GzEncoder<Vec<u8>>),
    ) {
        let mut raw = Vec::new();
        raw.extend_from_slice(FOLDER_BUNDLE_MAGIC);
        raw.extend_from_slice(&(root_name.len() as u16).to_le_bytes());
        raw.extend_from_slice(root_name.as_bytes());
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        write_payload(&mut gz);
        raw.extend_from_slice(&gz.finish().unwrap());
        fs::write(bundle_path, raw).unwrap();
    }

    #[test]
    fn pack_and_unpack_preserves_nested_files_empty_dirs_and_avoids_collisions() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("项目资料 2026");
        fs::create_dir_all(src.join("empty_sub")).unwrap();
        fs::create_dir_all(src.join("deep").join("leaf_empty")).unwrap();
        fs::create_dir_all(src.join("deep").join("docs")).unwrap();
        fs::write(src.join("README.md"), b"# YQdesk Phase 2A\n").unwrap();
        let payload: Vec<u8> = (0..90_000).map(|i| (i % 251) as u8).collect();
        fs::write(src.join("deep").join("docs").join("data.bin"), &payload).unwrap();

        let stats = scan_directory_stats(&src).unwrap();
        // 4 subdirs (empty_sub, deep, deep/leaf_empty, deep/docs) + 2 files = 6 entries.
        assert_eq!(stats.entries, 6);
        assert_eq!(stats.total_bytes, 18 + 90_000);

        let recv_dir = tmp.path().join("recv");
        fs::create_dir_all(&recv_dir).unwrap();

        // First unpack -> `recv/项目资料 2026`
        let b1 = tmp.path().join("b1.yqdir");
        assert!(is_folder_bundle_name("项目资料 2026.yqdir"));
        assert!(is_folder_bundle_name("ARCHIVE.YQDIR"));
        assert!(!is_folder_bundle_name(".yqdir"));
        assert!(!is_folder_bundle_name("plain.zip"));

        pack_directory_to_bundle(&src, &b1).unwrap();
        assert!(b1.is_file());
        let out1 = unpack_bundle_to_dir(&b1, &recv_dir).unwrap();
        assert!(!b1.exists(), ".yqdir bundle must be deleted after unpack");
        assert_eq!(out1, recv_dir.join("项目资料 2026"));
        assert!(out1.join("empty_sub").is_dir());
        assert!(out1.join("deep").join("leaf_empty").is_dir());
        assert_eq!(
            fs::read(out1.join("README.md")).unwrap(),
            b"# YQdesk Phase 2A\n"
        );
        assert_eq!(
            fs::read(out1.join("deep").join("docs").join("data.bin")).unwrap(),
            payload
        );

        // Second unpack into same receive_dir -> `recv/项目资料 2026 (1)` without overwriting!
        fs::write(out1.join("README.md"), b"modified local copy").unwrap();
        let b2 = tmp.path().join("b2.yqdir");
        pack_directory_to_bundle(&src, &b2).unwrap();
        let out2 = unpack_bundle_to_dir(&b2, &recv_dir).unwrap();
        assert!(!b2.exists());
        assert_eq!(out2, recv_dir.join("项目资料 2026 (1)"));
        assert_eq!(
            fs::read(out1.join("README.md")).unwrap(),
            b"modified local copy"
        );
        assert_eq!(
            fs::read(out2.join("README.md")).unwrap(),
            b"# YQdesk Phase 2A\n"
        );

        // Empty root directory also packs and unpacks cleanly.
        let empty_root = tmp.path().join("EmptyFolder");
        fs::create_dir(&empty_root).unwrap();
        let (guard, empty_stats) = stage_directory_bundle(&empty_root).unwrap();
        assert_eq!(
            empty_stats,
            DirectoryStats {
                entries: 0,
                total_bytes: 0
            }
        );
        let stage_file = guard.bundle_path().to_path_buf();
        assert!(stage_file.is_file());
        let unpacked_empty = unpack_bundle_to_dir(&stage_file, &recv_dir).unwrap();
        assert_eq!(unpacked_empty, recv_dir.join("EmptyFolder"));
        assert!(unpacked_empty.is_dir());
        drop(guard);
    }

    #[test]
    fn unpack_rejects_zip_slip_root_traversal_drive_prefixes_and_windows_reserved_names() {
        let tmp = tempdir().unwrap();
        let recv_dir = tmp.path().join("recv");
        fs::create_dir_all(&recv_dir).unwrap();

        // 1. Bad magic rejected.
        let bad_magic = tmp.path().join("bad.yqdir");
        fs::write(&bad_magic, b"NOTMAGIC123456").unwrap();
        assert!(matches!(
            unpack_bundle_to_dir(&bad_magic, &recv_dir),
            Err(ArchiveError::BadMagic)
        ));

        // 2. Hostile root names rejected before creating any folder in `recv_dir`.
        for hostile_root in [
            "..",
            ".",
            "../escape",
            "..\\escape",
            "/abs",
            "\\abs",
            "C:drive",
            "C:\\Windows",
            "CON",
            "nul.txt",
            "LPT1",
            "AUX",
            "bad\0name",
            "trailing.",
            "trailing ",
        ] {
            let bundle = tmp.path().join("hostile_root.yqdir");
            write_crafted_bundle(&bundle, hostile_root, |gz| {
                gz.write_all(&[ENTRY_END]).unwrap();
            });
            assert!(
                matches!(
                    unpack_bundle_to_dir(&bundle, &recv_dir),
                    Err(ArchiveError::UnsafePath(_))
                ),
                "hostile root {hostile_root:?} must be rejected"
            );
            assert_eq!(fs::read_dir(&recv_dir).unwrap().count(), 0);
        }

        // 3. Hostile relative entry paths rejected and partial root folder rolled back.
        for hostile_rel in [
            "..",
            "../outside.txt",
            "sub/../../outside.txt",
            "sub\\evil.txt",
            "/etc/passwd",
            "C:/Windows/win.ini",
            "C:win.ini",
            "a//b.txt",
            "a/./b.txt",
            "sub/CON/a.txt",
            "sub/NUL",
            "sub/com1.log",
            "sub/conout$",
            "sub/bad\0file.txt",
            "sub/trailing ",
        ] {
            let bundle = tmp.path().join("hostile_rel.yqdir");
            write_crafted_bundle(&bundle, "CleanRoot", |gz| {
                // First write one valid file, then a hostile entry: rollback must remove CleanRoot!
                let ok_rel = b"ok.txt";
                gz.write_all(&[ENTRY_FILE]).unwrap();
                gz.write_all(&(ok_rel.len() as u16).to_le_bytes()).unwrap();
                gz.write_all(ok_rel).unwrap();
                gz.write_all(&2u64.to_le_bytes()).unwrap();
                gz.write_all(b"hi").unwrap();

                gz.write_all(&[ENTRY_FILE]).unwrap();
                gz.write_all(&(hostile_rel.len() as u16).to_le_bytes())
                    .unwrap();
                gz.write_all(hostile_rel.as_bytes()).unwrap();
                gz.write_all(&1u64.to_le_bytes()).unwrap();
                gz.write_all(b"x").unwrap();
                gz.write_all(&[ENTRY_END]).unwrap();
            });
            assert!(
                matches!(
                    unpack_bundle_to_dir(&bundle, &recv_dir),
                    Err(ArchiveError::UnsafePath(_))
                ),
                "hostile rel path {hostile_rel:?} must be rejected"
            );
            assert!(
                !tmp.path().join("outside.txt").exists(),
                "path traversal must never escape receive_dir"
            );
            assert_eq!(
                fs::read_dir(&recv_dir).unwrap().count(),
                0,
                "failed unpack must roll back partial destination directory for {hostile_rel:?}"
            );
        }
    }

    #[test]
    fn unpack_rejects_entry_count_and_byte_size_decompression_bombs() {
        let tmp = tempdir().unwrap();
        let recv_dir = tmp.path().join("recv");
        fs::create_dir_all(&recv_dir).unwrap();

        // 1. Over 10,000 entries rejected against real `unpack_bundle_to_dir`.
        let many_bundle = tmp.path().join("many_entries.yqdir");
        write_crafted_bundle(&many_bundle, "EntryBomb", |gz| {
            for idx in 0..=FOLDER_MAX_ENTRIES {
                let rel = format!("d_{idx}");
                gz.write_all(&[ENTRY_DIR]).unwrap();
                gz.write_all(&(rel.len() as u16).to_le_bytes()).unwrap();
                gz.write_all(rel.as_bytes()).unwrap();
            }
            gz.write_all(&[ENTRY_END]).unwrap();
        });
        assert!(matches!(
            unpack_bundle_to_dir(&many_bundle, &recv_dir),
            Err(ArchiveError::TooManyEntries(FOLDER_MAX_ENTRIES))
        ));
        assert_eq!(fs::read_dir(&recv_dir).unwrap().count(), 0);

        // 2. Declared size > FILE_MAX_SIZE (16 GiB) rejected immediately without OOM.
        let giant_header_bundle = tmp.path().join("giant_header.yqdir");
        write_crafted_bundle(&giant_header_bundle, "ByteBomb16G", |gz| {
            let rel = b"huge.bin";
            gz.write_all(&[ENTRY_FILE]).unwrap();
            gz.write_all(&(rel.len() as u16).to_le_bytes()).unwrap();
            gz.write_all(rel).unwrap();
            gz.write_all(&(FILE_MAX_SIZE + 1).to_le_bytes()).unwrap();
            gz.write_all(&[ENTRY_END]).unwrap();
        });
        assert!(matches!(
            unpack_bundle_to_dir(&giant_header_bundle, &recv_dir),
            Err(ArchiveError::TooLarge(FILE_MAX_SIZE))
        ));
        assert_eq!(fs::read_dir(&recv_dir).unwrap().count(), 0);

        // 3. Cumulative multi-file gzip bomb exceeding streaming byte cap rejected cleanly.
        let stream_bomb = tmp.path().join("stream_bomb.yqdir");
        write_crafted_bundle(&stream_bomb, "StreamBomb", |gz| {
            let zeros = vec![0u8; 512 * 1024];
            for idx in 0..3 {
                let rel = format!("part_{idx}.bin");
                gz.write_all(&[ENTRY_FILE]).unwrap();
                gz.write_all(&(rel.len() as u16).to_le_bytes()).unwrap();
                gz.write_all(rel.as_bytes()).unwrap();
                gz.write_all(&(zeros.len() as u64).to_le_bytes()).unwrap();
                gz.write_all(&zeros).unwrap();
            }
            gz.write_all(&[ENTRY_END]).unwrap();
        });
        assert!(matches!(
            unpack_bundle_to_dir_with_limits(&stream_bomb, &recv_dir, 100, 1024 * 1024),
            Err(ArchiveError::TooLarge(1_048_576))
        ));
        assert_eq!(fs::read_dir(&recv_dir).unwrap().count(), 0);
    }

    #[test]
    fn pack_and_scan_skip_symlinks_and_windows_junctions() {
        let tmp = tempdir().unwrap();
        let secret_outside = tmp.path().join("outside_secret");
        fs::create_dir_all(&secret_outside).unwrap();
        fs::write(secret_outside.join("secret.key"), b"TOP_SECRET_KEY").unwrap();

        let src = tmp.path().join("workspace");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("legit.txt"), b"hello").unwrap();

        #[cfg(windows)]
        {
            // Create a real NTFS directory junction (`IO_REPARSE_TAG_MOUNT_POINT`) pointing
            // outside `src` AND a cyclic junction pointing back to `src` — requires zero elevation!
            let junc_outside = src.join("junction_outside");
            let status1 = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&junc_outside)
                .arg(&secret_outside)
                .output()
                .expect("cmd mklink /J");
            assert!(
                status1.status.success(),
                "mklink /J must succeed: {:?}",
                status1
            );

            let junc_cycle = src.join("junction_cycle");
            let status2 = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&junc_cycle)
                .arg(&src)
                .output()
                .expect("cmd mklink /J cycle");
            assert!(status2.status.success());

            assert!(!is_real_directory(&junc_outside));
            assert!(matches!(
                scan_directory_stats(&junc_outside),
                Err(ArchiveError::SymlinkRefused)
            ));

            // Also test `symlink_file` if Developer Mode / privilege permits on this host.
            let sym_file = src.join("sym_secret.key");
            let _ = std::os::windows::fs::symlink_file(secret_outside.join("secret.key"), sym_file);
        }

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&secret_outside, src.join("sym_outside")).unwrap();
            std::os::unix::fs::symlink(&src, src.join("sym_cycle")).unwrap();
            std::os::unix::fs::symlink(
                secret_outside.join("secret.key"),
                src.join("sym_secret.key"),
            )
            .unwrap();
        }

        let stats = scan_directory_stats(&src).unwrap();
        assert_eq!(stats.entries, 1, "only legit.txt may be counted");
        assert_eq!(stats.total_bytes, 5);

        let bundle = tmp.path().join("workspace.yqdir");
        pack_directory_to_bundle(&src, &bundle).unwrap();
        let recv = tmp.path().join("recv");
        let unpacked = unpack_bundle_to_dir(&bundle, &recv).unwrap();
        assert_eq!(fs::read(unpacked.join("legit.txt")).unwrap(), b"hello");
        assert!(!unpacked.join("junction_outside").exists());
        assert!(!unpacked.join("junction_cycle").exists());
        assert!(!unpacked.join("sym_outside").exists());
        assert!(!unpacked.join("sym_secret.key").exists());

        // Remove Windows junctions cleanly before TempDir teardown.
        #[cfg(windows)]
        {
            let _ = fs::remove_dir(src.join("junction_outside"));
            let _ = fs::remove_dir(src.join("junction_cycle"));
        }
    }
}
