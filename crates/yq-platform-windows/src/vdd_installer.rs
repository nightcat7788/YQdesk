//! Virtual Display Driver (VDD) offline-first locator, SHA-256 pinned online
//! downloader (`VirtualDrivers/Virtual-Display-Driver` `26.12.3`), and pure-Rust
//! `flate2` bounded safe ZIP extractor.
//!
//! Security & supply-chain invariants:
//! - **Offline priority**: `YQDESK_VDD_DIR` -> `<exe_dir>\drivers\vdd` ->
//!   `<data_dir>\drivers\vdd`, rejecting NTFS reparse points at every directory
//!   and `.inf` candidate via [`std::fs::symlink_metadata`].
//! - **Pinned SHA-256**: downloaded driver archive bytes (`<= 8 MiB` hard cap,
//!   `10s` connect timeout, `45s` total timeout) MUST match the compile-time
//!   architecture SHA-256 digest (`x86_64` / `aarch64`); any mismatch deletes
//!   the temporary `.zip.part` file immediately and aborts before extraction.
//! - **Pure-Rust bounded ZIP extraction**: parses EOCD + Central Directory +
//!   Local File Headers using `flate2` (`Store` & `Deflate`), enforces `<= 32`
//!   entries and `<= 16 MiB` cumulative uncompressed bytes in streaming chunks,
//!   verifies every entry's CRC32, and blocks Zip-Slip (`..`), drive prefixes,
//!   Windows reserved device names (`CON`, `NUL`, `COM*`, `LPT*`...), Unix
//!   symlinks, and DOS reparse attributes before atomically installing into
//!   `<data_dir>\drivers\vdd\`.

use std::fs::{self, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use flate2::Crc;
use flate2::read::DeflateDecoder;
use sha2::{Digest, Sha256};

use yq_core::file::validate_archive_component;

/// Pinned upstream release version of `VirtualDrivers/Virtual-Display-Driver`.
pub const VDD_RELEASE_VERSION: &str = "26.12.3";

/// Pinned SHA-256 for `VirtualDisplayDriver-x64.Driver.Only.zip` (`26.12.3`).
pub const VDD_ZIP_SHA256_X86_64: &str =
    "9238068c6288e05445381e7bfb111d71e1a554d44f5f9293d5156d181c83c066";

/// Pinned SHA-256 for `VirtualDisplayDriver-ARM64.Driver.Only.zip` (`26.12.3`).
pub const VDD_ZIP_SHA256_AARCH64: &str =
    "7cab01391c58219fd37d04d01114a1f9b55241c321b3b0b074ffbaa3868c2274";

/// Hard upper bound on downloaded VDD ZIP payload bytes (`8 MiB`).
pub const MAX_VDD_DOWNLOAD_BYTES: usize = 8 * 1024 * 1024;

/// HTTP TCP/TLS connect timeout (`10s`).
pub const VDD_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// HTTP end-to-end request + body download timeout (`45s`).
pub const VDD_TOTAL_TIMEOUT: Duration = Duration::from_secs(45);

/// Maximum entries allowed inside a VDD driver ZIP archive.
pub const MAX_VDD_ZIP_ENTRIES: usize = 32;

/// Maximum cumulative uncompressed bytes extracted from a VDD driver ZIP (`16 MiB`).
pub const MAX_VDD_UNPACKED_BYTES: u64 = 16 * 1024 * 1024;

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
const MAX_INF_SEARCH_DEPTH: usize = 3;
const MAX_INF_SEARCH_VISITED: usize = 64;
const MAX_ZIP_REL_DEPTH: usize = 8;
const ZIP_STREAM_BUF_LEN: usize = 16 * 1024;

const ZIP_EOCD_SIG: u32 = 0x0605_4b50;
const ZIP_CDFH_SIG: u32 = 0x0201_4b50;
const ZIP_LFH_SIG: u32 = 0x0403_4b50;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Architecture-specific official VDD driver package descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VddPackageSpec {
    pub arch: &'static str,
    pub urls: Vec<String>,
    pub expected_sha256_hex: String,
    pub connect_timeout: Duration,
    pub total_timeout: Duration,
}

/// Returns the pinned official `26.12.3` `Virtual-Display-Driver` (`Driver.Only.zip`)
/// URLs (official GitHub Release + fallback mirrors) and SHA-256 fingerprint for `arch`.
pub fn pinned_vdd_package_for_arch(arch: &str) -> Result<VddPackageSpec, String> {
    let (canonical_arch, asset_name, sha256) = match arch {
        "x86_64" => (
            "x86_64",
            "VirtualDisplayDriver-x64.Driver.Only.zip",
            VDD_ZIP_SHA256_X86_64,
        ),
        "aarch64" => (
            "aarch64",
            "VirtualDisplayDriver-ARM64.Driver.Only.zip",
            VDD_ZIP_SHA256_AARCH64,
        ),
        other => {
            return Err(format!("当前 CPU 架构（{other}）暂未内置虚拟显示器驱动包"));
        }
    };

    let primary = format!(
        "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/download/{VDD_RELEASE_VERSION}/{asset_name}"
    );
    let mut urls = Vec::new();
    if let Ok(raw_override) = std::env::var("YQDESK_VDD_DOWNLOAD_URLS") {
        for part in raw_override.split([',', ';']) {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                urls.push(trimmed.to_owned());
            }
        }
    }
    if urls.is_empty() {
        urls.push(primary.clone());
        urls.push(format!("https://ghfast.top/{primary}"));
        urls.push(format!("https://mirror.ghproxy.com/{primary}"));
    }

    Ok(VddPackageSpec {
        arch: canonical_arch,
        urls,
        expected_sha256_hex: sha256.to_owned(),
        connect_timeout: VDD_CONNECT_TIMEOUT,
        total_timeout: VDD_TOTAL_TIMEOUT,
    })
}

/// Returns the pinned [`VddPackageSpec`] for the current build target architecture.
pub fn current_arch_vdd_package() -> Result<VddPackageSpec, String> {
    pinned_vdd_package_for_arch(std::env::consts::ARCH)
}

fn is_non_reparse_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| {
        m.is_dir()
            && !m.file_type().is_symlink()
            && (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0
    })
}

fn is_non_reparse_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| {
        m.is_file()
            && !m.file_type().is_symlink()
            && (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0
    })
}

fn ensure_dir_not_reparse(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(m) => {
            if m.file_type().is_symlink()
                || (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
            {
                Err(format!(
                    "拒绝访问符号链接或重解析点目录：{}",
                    path.display()
                ))
            } else if !m.is_dir() {
                Err(format!("目标路径不是有效目录：{}", path.display()))
            } else {
                Ok(())
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("读取目录元数据失败（{}）：{e}", path.display())),
    }
}

/// Bounded, reparse-point-safe search for `*.inf` inside `root` (up to depth 3)
/// so both flat driver directories and single-folder extracted packages resolve
/// deterministically.
pub fn find_vdd_inf_in_dir(root: &Path) -> Option<PathBuf> {
    if !is_non_reparse_dir(root) {
        return None;
    }
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut visited = 0usize;
    let mut found_infs = Vec::new();

    while let Some((dir, depth)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = rd.filter_map(Result::ok).map(|e| e.path()).collect();
        children.sort();
        for child in children {
            visited += 1;
            if visited > MAX_INF_SEARCH_VISITED {
                break;
            }
            if is_non_reparse_file(&child) {
                if child
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("inf"))
                {
                    found_infs.push(child);
                }
            } else if depth < MAX_INF_SEARCH_DEPTH && is_non_reparse_dir(&child) {
                stack.push((child, depth + 1));
            }
        }
    }

    found_infs.sort();
    found_infs.into_iter().next()
}

/// Resolves an offline VDD `.inf` in strict priority order:
/// 1. `YQDESK_VDD_DIR` (if set and non-empty; checks `<dir>` then `<dir>\drivers\vdd`)
/// 2. `<exe_dir>\drivers\vdd`
/// 3. `<data_dir>\drivers\vdd`
pub fn find_offline_vdd_inf(exe_dir: &Path, data_dir: &Path) -> Option<PathBuf> {
    let env_dir = std::env::var_os("YQDESK_VDD_DIR").and_then(|v| {
        let p = PathBuf::from(v);
        (!p.as_os_str().is_empty()).then_some(p)
    });
    find_offline_vdd_inf_with_env(env_dir.as_deref(), exe_dir, data_dir)
}

pub fn find_offline_vdd_inf_with_env(
    yqdesk_vdd_dir: Option<&Path>,
    exe_dir: &Path,
    data_dir: &Path,
) -> Option<PathBuf> {
    if let Some(custom) = yqdesk_vdd_dir
        && let Some(inf) = find_vdd_inf_in_dir(custom)
            .or_else(|| find_vdd_inf_in_dir(&custom.join("drivers").join("vdd")))
    {
        return Some(inf);
    }
    if let Some(inf) = find_vdd_inf_in_dir(&exe_dir.join("drivers").join("vdd")) {
        return Some(inf);
    }
    find_vdd_inf_in_dir(&data_dir.join("drivers").join("vdd"))
}

pub(crate) fn parse_sha256_hex(hex: &str) -> Result<[u8; 32], String> {
    let trimmed = hex.trim();
    if trimmed.len() != 64 {
        return Err("无效的 SHA-256 指纹配置长度".to_owned());
    }
    let mut out = [0u8; 32];
    for (idx, slot) in out.iter_mut().enumerate() {
        let pair = &trimmed[idx * 2..idx * 2 + 2];
        *slot = u8::from_str_radix(pair, 16)
            .map_err(|_| format!("无效的 SHA-256 十六进制字符：{pair}"))?;
    }
    Ok(out)
}

struct TempFileCleanup(PathBuf);

impl Drop for TempFileCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

struct TempDirCleanup {
    path: PathBuf,
    armed: bool,
}

impl TempDirCleanup {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempDirCleanup {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Downloads the VDD driver ZIP from `spec.urls` (with mirror fallback),
/// enforces `<= 8 MiB` byte cap + `10s` connect / `45s` total timeouts,
/// verifies `spec.expected_sha256_hex` (immediately deleting temporary `.part`
/// files on mismatch), extracts safely to `<data_dir>\drivers\vdd\`, and
/// returns the verified `.inf` path.
pub async fn download_and_extract_vdd_driver_async(
    data_dir: &Path,
    spec: &VddPackageSpec,
) -> Result<PathBuf, String> {
    if spec.urls.is_empty() {
        return Err("未配置可用的虚拟显示器驱动下载地址".to_owned());
    }
    let expected_hash = parse_sha256_hex(&spec.expected_sha256_hex)?;

    ensure_dir_not_reparse(data_dir)?;
    fs::create_dir_all(data_dir).map_err(|e| format!("无法创建数据目录：{e}"))?;
    ensure_dir_not_reparse(data_dir)?;

    let drivers_parent = data_dir.join("drivers");
    ensure_dir_not_reparse(&drivers_parent)?;
    fs::create_dir_all(&drivers_parent).map_err(|e| format!("无法创建 drivers 目录：{e}"))?;
    ensure_dir_not_reparse(&drivers_parent)?;

    let client = reqwest::Client::builder()
        .connect_timeout(spec.connect_timeout)
        .timeout(spec.total_timeout)
        .user_agent(concat!("YQdesk-VDD-Installer/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("初始化 HTTPS 下载客户端失败：{e}"))?;

    let mut last_err = String::from("所有驱动下载源均不可用");
    for url in &spec.urls {
        match download_one_verified_url(&client, url, &drivers_parent, &expected_hash).await {
            Ok(verified_zip_bytes) => {
                let target_vdd_dir = drivers_parent.join("vdd");
                extract_verified_vdd_zip(&verified_zip_bytes, &target_vdd_dir)?;
                return find_vdd_inf_in_dir(&target_vdd_dir).ok_or_else(|| {
                    let _ = fs::remove_dir_all(&target_vdd_dir);
                    "解压后的虚拟显示器驱动包内未找到 .inf 驱动清单文件".to_owned()
                });
            }
            Err(err) => {
                tracing::warn!(url = %url, error = %err, "VDD driver download attempt failed");
                last_err = err;
            }
        }
    }

    Err(last_err)
}

/// Synchronous entrypoint running [`download_and_extract_vdd_driver_async`] on a
/// lightweight single-threaded Tokio runtime from the dedicated install thread.
pub fn download_and_extract_vdd_driver_blocking(
    data_dir: &Path,
    spec: &VddPackageSpec,
) -> Result<PathBuf, String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("创建驱动下载运行时失败：{e}"))?;
    rt.block_on(download_and_extract_vdd_driver_async(data_dir, spec))
}

async fn download_one_verified_url(
    client: &reqwest::Client,
    url: &str,
    drivers_parent: &Path,
    expected_sha256: &[u8; 32],
) -> Result<Vec<u8>, String> {
    let nonce = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp_part =
        drivers_parent.join(format!(".vdd_dl_{}_{}.zip.part", std::process::id(), nonce));
    let _ = fs::remove_file(&temp_part);
    let mut temp_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_part)
        .map_err(|e| format!("创建驱动临时下载文件失败：{e}"))?;
    let _cleanup = TempFileCleanup(temp_part.clone());

    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("连接驱动下载源失败：{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("驱动下载源返回 HTTP {}", resp.status()));
    }
    if let Some(content_len) = resp.content_length()
        && content_len > MAX_VDD_DOWNLOAD_BYTES as u64
    {
        return Err(format!(
            "驱动安装包体积（{content_len} 字节）超出 8 MiB 安全上限"
        ));
    }

    let mut buf = Vec::with_capacity(256 * 1024);
    let mut hasher = Sha256::new();

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("读取驱动下载数据流中断：{e}"))?
    {
        let next_len = buf
            .len()
            .checked_add(chunk.len())
            .filter(|&len| len <= MAX_VDD_DOWNLOAD_BYTES)
            .ok_or_else(|| "驱动安装包体积超出 8 MiB 安全上限，已中止下载".to_owned())?;
        hasher.update(&chunk);
        temp_file
            .write_all(&chunk)
            .map_err(|e| format!("写入驱动临时文件失败：{e}"))?;
        buf.reserve(next_len - buf.len());
        buf.extend_from_slice(&chunk);
    }

    temp_file
        .flush()
        .map_err(|e| format!("刷新驱动临时文件失败：{e}"))?;
    drop(temp_file);

    if buf.is_empty() {
        let _ = fs::remove_file(&temp_part);
        return Err("下载的驱动安装包为空".to_owned());
    }

    let actual_sha256: [u8; 32] = hasher.finalize().into();
    if &actual_sha256 != expected_sha256 {
        let _ = fs::remove_file(&temp_part);
        return Err("驱动安装包 SHA-256 校验失败，已删除不可信临时文件".to_owned());
    }

    let _ = fs::remove_file(&temp_part);
    Ok(buf)
}

// ===========================================================================
// Pure-Rust Bounded Safe ZIP Extractor (`Store` + `Deflate`, CRC32, Anti-Slip)
// ===========================================================================

fn read_u16_le(slice: &[u8], off: usize) -> Result<u16, String> {
    let bytes: [u8; 2] = slice
        .get(off..off + 2)
        .ok_or_else(|| "ZIP 结构被截断".to_owned())?
        .try_into()
        .map_err(|_| "ZIP 字段长度异常".to_owned())?;
    Ok(u16::from_le_bytes(bytes))
}

fn read_u32_le(slice: &[u8], off: usize) -> Result<u32, String> {
    let bytes: [u8; 4] = slice
        .get(off..off + 4)
        .ok_or_else(|| "ZIP 结构被截断".to_owned())?
        .try_into()
        .map_err(|_| "ZIP 字段长度异常".to_owned())?;
    Ok(u32::from_le_bytes(bytes))
}

fn find_zip_eocd(zip: &[u8]) -> Result<(usize, usize, usize, usize), String> {
    if zip.len() < 22 {
        return Err("驱动包不是有效的 ZIP 归档（体积过小）".to_owned());
    }
    let min_pos = zip.len().saturating_sub(22 + 65_535);
    let mut pos = zip.len() - 22;
    loop {
        if read_u32_le(zip, pos)? == ZIP_EOCD_SIG {
            let comment_len = usize::from(read_u16_le(zip, pos + 20)?);
            if pos + 22 + comment_len == zip.len() {
                let disk_no = read_u16_le(zip, pos + 4)?;
                let cd_disk = read_u16_le(zip, pos + 6)?;
                if disk_no != 0 || cd_disk != 0 {
                    return Err("不支持分卷 ZIP 归档".to_owned());
                }
                let entries_disk = usize::from(read_u16_le(zip, pos + 8)?);
                let total_entries = usize::from(read_u16_le(zip, pos + 10)?);
                if entries_disk != total_entries || total_entries == 0 {
                    return Err("ZIP 中央目录条目数无效或为空".to_owned());
                }
                if total_entries > MAX_VDD_ZIP_ENTRIES {
                    return Err(format!(
                        "驱动 ZIP 条目数（{total_entries}）超出安全上限 {MAX_VDD_ZIP_ENTRIES}"
                    ));
                }
                let cd_size = read_u32_le(zip, pos + 12)? as usize;
                let cd_offset = read_u32_le(zip, pos + 16)? as usize;
                let cd_end = cd_offset
                    .checked_add(cd_size)
                    .filter(|&end| end <= pos)
                    .ok_or_else(|| "ZIP 中央目录偏移越界".to_owned())?;
                return Ok((total_entries, cd_offset, cd_end, pos));
            }
        }
        if pos == min_pos {
            break;
        }
        pos -= 1;
    }
    Err("未找到有效的 ZIP EOCD 签名".to_owned())
}

fn sanitize_zip_rel_path(raw_name: &str) -> Result<(PathBuf, bool), String> {
    if raw_name.is_empty()
        || raw_name.len() > 240
        || raw_name.starts_with('/')
        || raw_name.starts_with('\\')
        || raw_name.contains(':')
        || raw_name.bytes().any(|b| b < 0x20)
    {
        return Err(format!("驱动 ZIP 包含非法路径：{raw_name}"));
    }

    let is_dir = raw_name.ends_with('/') || raw_name.ends_with('\\');
    let trimmed = raw_name.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return Err("驱动 ZIP 包含空目录项".to_owned());
    }

    let mut rel = PathBuf::new();
    let mut depth = 0usize;
    for seg in trimmed.split(['/', '\\']) {
        if seg.is_empty() {
            return Err(format!("驱动 ZIP 包含空路径段：{raw_name}"));
        }
        validate_archive_component(seg)
            .map_err(|_| format!("驱动 ZIP 包含不安全或保留设备名路径段：{seg}"))?;
        let mut comps = Path::new(seg).components();
        if !matches!(
            (comps.next(), comps.next()),
            (Some(Component::Normal(_)), None)
        ) {
            return Err(format!("驱动 ZIP 路径段异常：{seg}"));
        }
        depth += 1;
        if depth > MAX_ZIP_REL_DEPTH {
            return Err(format!("驱动 ZIP 目录层级过深：{raw_name}"));
        }
        rel.push(seg);
    }
    Ok((rel, is_dir))
}

fn create_safe_subdirs(base: &Path, rel_dir: &Path) -> Result<PathBuf, String> {
    let mut cur = base.to_path_buf();
    ensure_dir_not_reparse(&cur)?;
    for comp in rel_dir.components() {
        let Component::Normal(seg) = comp else {
            return Err("非法子目录路径组件".to_owned());
        };
        cur.push(seg);
        ensure_dir_not_reparse(&cur)?;
        if !cur.exists() {
            fs::create_dir(&cur).map_err(|e| format!("创建驱动子目录失败：{e}"))?;
        }
        ensure_dir_not_reparse(&cur)?;
    }
    Ok(cur)
}

/// Pure-Rust bounded safe ZIP extractor backed by `flate2` (`Store` + `Deflate`):
/// - Rejects `> 32` entries, `> 16 MiB` cumulative uncompressed bytes, encrypted
///   entries, unsupported codecs, CRC32 mismatches, Unix symlinks, DOS reparse
///   points, Zip-Slip (`..`), drive prefixes, and Windows reserved device names.
/// - Extracts into an isolated staging directory and atomically renames to
///   `target_dir`.
pub fn extract_verified_vdd_zip(zip_bytes: &[u8], target_dir: &Path) -> Result<(), String> {
    let (total_entries, cd_offset, cd_end, _eocd_pos) = find_zip_eocd(zip_bytes)?;
    let parent = target_dir
        .parent()
        .ok_or_else(|| "目标驱动目录缺少父目录".to_owned())?;
    ensure_dir_not_reparse(parent)?;
    fs::create_dir_all(parent).map_err(|e| format!("创建驱动父目录失败：{e}"))?;
    ensure_dir_not_reparse(parent)?;

    let nonce = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stage_dir = parent.join(format!(".vdd_unpack_{}_{}", std::process::id(), nonce));
    if stage_dir.exists() {
        ensure_dir_not_reparse(&stage_dir)?;
        let _ = fs::remove_dir_all(&stage_dir);
    }
    fs::create_dir(&stage_dir).map_err(|e| format!("创建驱动解压暂存目录失败：{e}"))?;
    let mut stage_guard = TempDirCleanup::new(stage_dir.clone());

    let mut cd_cursor = cd_offset;
    let mut cumulative_unpacked = 0u64;
    let mut io_buf = [0u8; ZIP_STREAM_BUF_LEN];

    for _ in 0..total_entries {
        if cd_cursor + 46 > cd_end {
            return Err("ZIP 中央目录头被截断".to_owned());
        }
        if read_u32_le(zip_bytes, cd_cursor)? != ZIP_CDFH_SIG {
            return Err("ZIP 中央目录条目签名损坏".to_owned());
        }
        let version_made_by = read_u16_le(zip_bytes, cd_cursor + 4)?;
        let gp_flags = read_u16_le(zip_bytes, cd_cursor + 8)?;
        if (gp_flags & 0x0001) != 0 {
            return Err("拒绝解压加密的 ZIP 条目".to_owned());
        }
        let method = read_u16_le(zip_bytes, cd_cursor + 10)?;
        if method != 0 && method != 8 {
            return Err(format!("不支持的 ZIP 压缩算法：{method}"));
        }
        let expected_crc32 = read_u32_le(zip_bytes, cd_cursor + 16)?;
        let comp_size = read_u32_le(zip_bytes, cd_cursor + 20)?;
        let uncomp_size = read_u32_le(zip_bytes, cd_cursor + 24)?;
        if comp_size == u32::MAX || uncomp_size == u32::MAX {
            return Err("驱动 ZIP 不支持超大 Zip64 条目".to_owned());
        }
        let name_len = usize::from(read_u16_le(zip_bytes, cd_cursor + 28)?);
        let extra_len = usize::from(read_u16_le(zip_bytes, cd_cursor + 30)?);
        let comment_len = usize::from(read_u16_le(zip_bytes, cd_cursor + 32)?);
        let external_attrs = read_u32_le(zip_bytes, cd_cursor + 38)?;
        let lfh_offset = read_u32_le(zip_bytes, cd_cursor + 42)? as usize;

        // Reject Unix symlinks (S_IFLNK = 0o120000) and Windows/DOS reparse points.
        let host_os = version_made_by >> 8;
        if host_os == 3 && ((external_attrs >> 16) & 0o170000) == 0o120000 {
            return Err("驱动 ZIP 包含符号链接条目，已拒绝解压".to_owned());
        }
        if (external_attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err("驱动 ZIP 包含重解析点属性条目，已拒绝解压".to_owned());
        }

        let name_end = cd_cursor
            .checked_add(46)
            .and_then(|v| v.checked_add(name_len))
            .filter(|&end| end <= cd_end)
            .ok_or_else(|| "ZIP 文件名越界".to_owned())?;
        let next_cd = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .filter(|&end| end <= cd_end)
            .ok_or_else(|| "ZIP 扩展或注释字段越界".to_owned())?;

        let raw_name = std::str::from_utf8(&zip_bytes[cd_cursor + 46..name_end])
            .map_err(|_| "ZIP 条目文件名不是有效的 UTF-8 编码".to_owned())?;
        let (rel_path, is_dir_entry) = sanitize_zip_rel_path(raw_name)?;
        let dos_is_dir = (external_attrs & 0x10) != 0 && uncomp_size == 0;
        let is_dir = is_dir_entry || dos_is_dir;

        // Validate matching Local File Header (`0x04034b50`).
        if lfh_offset + 30 > cd_offset || read_u32_le(zip_bytes, lfh_offset)? != ZIP_LFH_SIG {
            return Err("ZIP 本地文件头偏移或签名无效".to_owned());
        }
        let lfh_method = read_u16_le(zip_bytes, lfh_offset + 8)?;
        if lfh_method != method {
            return Err("ZIP 本地文件头与中央目录压缩方式不一致".to_owned());
        }
        let lfh_name_len = usize::from(read_u16_le(zip_bytes, lfh_offset + 26)?);
        let lfh_extra_len = usize::from(read_u16_le(zip_bytes, lfh_offset + 28)?);
        let data_start = lfh_offset
            .checked_add(30)
            .and_then(|v| v.checked_add(lfh_name_len))
            .and_then(|v| v.checked_add(lfh_extra_len))
            .ok_or_else(|| "ZIP 数据段偏移溢出".to_owned())?;
        let data_end = data_start
            .checked_add(comp_size as usize)
            .filter(|&end| end <= cd_offset)
            .ok_or_else(|| "ZIP 压缩数据段越界".to_owned())?;

        if is_dir {
            if uncomp_size != 0 {
                return Err("ZIP 目录条目声明了非零文件体积".to_owned());
            }
            create_safe_subdirs(&stage_dir, &rel_path)?;
        } else {
            let declared = u64::from(uncomp_size);
            if cumulative_unpacked.saturating_add(declared) > MAX_VDD_UNPACKED_BYTES {
                return Err("驱动 ZIP 解压体积超出 16 MiB 安全上限".to_owned());
            }
            if let Some(rel_parent) = rel_path.parent()
                && !rel_parent.as_os_str().is_empty()
            {
                create_safe_subdirs(&stage_dir, rel_parent)?;
            }
            let out_path = stage_dir.join(&rel_path);
            let mut out_file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&out_path)
                .map_err(|e| format!("创建解压目标文件失败（{}）：{e}", rel_path.display()))?;

            let payload = &zip_bytes[data_start..data_end];
            let mut reader: Box<dyn Read + '_> = match method {
                0 => Box::new(Cursor::new(payload)),
                8 => Box::new(DeflateDecoder::new(payload)),
                _ => unreachable!(),
            };

            let mut crc = Crc::new();
            let mut entry_written = 0u64;
            loop {
                let n = reader
                    .read(&mut io_buf)
                    .map_err(|e| format!("解压 ZIP 数据流损坏（{}）：{e}", rel_path.display()))?;
                if n == 0 {
                    break;
                }
                entry_written = entry_written.saturating_add(n as u64);
                cumulative_unpacked = cumulative_unpacked.saturating_add(n as u64);
                if cumulative_unpacked > MAX_VDD_UNPACKED_BYTES || entry_written > declared {
                    return Err("检测到 ZIP 压缩炸弹或解压长度与头信息不符".to_owned());
                }
                crc.update(&io_buf[..n]);
                out_file
                    .write_all(&io_buf[..n])
                    .map_err(|e| format!("写入解压文件失败：{e}"))?;
            }
            if entry_written != declared {
                return Err(format!(
                    "ZIP 条目解压字节数不匹配（预期 {declared}，实际 {entry_written}）"
                ));
            }
            if crc.sum() != expected_crc32 {
                return Err(format!("ZIP 条目 CRC32 校验失败：{}", rel_path.display()));
            }
            out_file
                .sync_all()
                .map_err(|e| format!("落盘解压文件失败：{e}"))?;
        }

        cd_cursor = next_cd;
    }

    if cd_cursor != cd_end {
        return Err("ZIP 中央目录存在未解析冗余字节".to_owned());
    }

    if target_dir.exists() {
        ensure_dir_not_reparse(target_dir)?;
        fs::remove_dir_all(target_dir).map_err(|e| format!("清理旧驱动目录失败：{e}"))?;
    }
    fs::rename(&stage_dir, target_dir).map_err(|e| format!("切换驱动安装目录失败：{e}"))?;
    stage_guard.disarm();
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::DeflateEncoder;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    pub(crate) struct TestZipEntry<'a> {
        pub name: &'a str,
        pub data: &'a [u8],
        pub deflate: bool,
        pub unix_symlink: bool,
    }

    /// Clean-room minimal ZIP builder used exclusively by unit tests to craft
    /// valid Deflate/Store archives as well as adversarial Zip-Slip, symlink,
    /// entry-flood, and decompression-bomb fixtures.
    pub(crate) fn build_test_zip(entries: &[TestZipEntry<'_>]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cd = Vec::new();

        for entry in entries {
            let lfh_offset = out.len() as u32;
            let name_bytes = entry.name.as_bytes();
            let is_dir = entry.name.ends_with('/');
            let mut crc = Crc::new();
            crc.update(entry.data);
            let crc32 = if is_dir { 0 } else { crc.sum() };

            let (method, compressed) = if is_dir || !entry.deflate {
                (0u16, entry.data.to_vec())
            } else {
                let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
                enc.write_all(entry.data).unwrap();
                (8u16, enc.finish().unwrap())
            };

            let uncomp_len = if is_dir { 0 } else { entry.data.len() as u32 };
            let comp_len = if is_dir { 0 } else { compressed.len() as u32 };

            // Local File Header (30 bytes + name)
            out.extend_from_slice(&ZIP_LFH_SIG.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&crc32.to_le_bytes());
            out.extend_from_slice(&comp_len.to_le_bytes());
            out.extend_from_slice(&uncomp_len.to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_bytes);
            if !is_dir {
                out.extend_from_slice(&compressed);
            }

            // Central Directory File Header (46 bytes + name)
            let version_made_by: u16 = if entry.unix_symlink {
                (3 << 8) | 20
            } else {
                20
            };
            let ext_attrs: u32 = if entry.unix_symlink {
                0o120777 << 16
            } else if is_dir {
                0x10
            } else {
                0
            };
            cd.extend_from_slice(&ZIP_CDFH_SIG.to_le_bytes());
            cd.extend_from_slice(&version_made_by.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&method.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&crc32.to_le_bytes());
            cd.extend_from_slice(&comp_len.to_le_bytes());
            cd.extend_from_slice(&uncomp_len.to_le_bytes());
            cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&ext_attrs.to_le_bytes());
            cd.extend_from_slice(&lfh_offset.to_le_bytes());
            cd.extend_from_slice(name_bytes);
        }

        let cd_offset = out.len() as u32;
        let cd_size = cd.len() as u32;
        out.extend_from_slice(&cd);

        // EOCD (22 bytes)
        let count = entries.len() as u16;
        out.extend_from_slice(&ZIP_EOCD_SIG.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
        let digest: [u8; 32] = Sha256::digest(bytes).into();
        let mut s = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    }

    async fn spawn_one_shot_http(status: &str, body: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let status_owned = status.to_owned();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut req_buf = [0u8; 1024];
                let _ = sock.read(&mut req_buf).await;
                let hdr = format!(
                    "HTTP/1.1 {status_owned}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&body).await;
                let _ = sock.shutdown().await;
            }
        });
        format!("http://{addr}/driver.zip")
    }

    #[test]
    fn pinned_specs_match_contract_sha256_and_offline_order_prioritizes_env_exe_data() {
        let x64 = pinned_vdd_package_for_arch("x86_64").unwrap();
        assert_eq!(x64.expected_sha256_hex, VDD_ZIP_SHA256_X86_64);
        assert!(x64.urls[0].contains("26.12.3/VirtualDisplayDriver-x64.Driver.Only.zip"));

        let arm = pinned_vdd_package_for_arch("aarch64").unwrap();
        assert_eq!(arm.expected_sha256_hex, VDD_ZIP_SHA256_AARCH64);
        assert!(arm.urls[0].contains("26.12.3/VirtualDisplayDriver-ARM64.Driver.Only.zip"));

        let tmp = tempfile::tempdir().unwrap();
        let env_dir = tmp.path().join("env_vdd");
        let exe_dir = tmp.path().join("exe");
        let data_dir = tmp.path().join("data");
        fs::create_dir_all(&env_dir).unwrap();
        fs::create_dir_all(exe_dir.join("drivers").join("vdd")).unwrap();
        fs::create_dir_all(data_dir.join("drivers").join("vdd").join("MttVDD")).unwrap();

        let data_inf = data_dir
            .join("drivers")
            .join("vdd")
            .join("MttVDD")
            .join("MttVDD.inf");
        fs::write(&data_inf, b"[Version]").unwrap();
        assert_eq!(
            find_offline_vdd_inf_with_env(Some(&env_dir), &exe_dir, &data_dir),
            Some(data_inf)
        );

        let exe_inf = exe_dir.join("drivers").join("vdd").join("Bundled.inf");
        fs::write(&exe_inf, b"[Version]").unwrap();
        assert_eq!(
            find_offline_vdd_inf_with_env(Some(&env_dir), &exe_dir, &data_dir),
            Some(exe_inf)
        );

        let env_inf = env_dir.join("EnvOverride.inf");
        fs::write(&env_inf, b"[Version]").unwrap();
        assert_eq!(
            find_offline_vdd_inf_with_env(Some(&env_dir), &exe_dir, &data_dir),
            Some(env_inf)
        );
    }

    #[test]
    fn zip_extractor_blocks_zip_slip_reserved_names_symlinks_crc_tamper_and_entry_flood() {
        let tmp = tempfile::tempdir().unwrap();

        // 1. Zip-Slip (`../`) rejected.
        let slip_zip = build_test_zip(&[TestZipEntry {
            name: "../escaped.inf",
            data: b"evil",
            deflate: true,
            unix_symlink: false,
        }]);
        assert!(extract_verified_vdd_zip(&slip_zip, &tmp.path().join("vdd1")).is_err());
        assert!(!tmp.path().join("escaped.inf").exists());

        // 2. Windows reserved device name (`CON.inf`) rejected.
        let con_zip = build_test_zip(&[TestZipEntry {
            name: "MttVDD/CON.inf",
            data: b"evil",
            deflate: false,
            unix_symlink: false,
        }]);
        assert!(extract_verified_vdd_zip(&con_zip, &tmp.path().join("vdd2")).is_err());

        // 3. Unix symlink entry rejected.
        let sym_zip = build_test_zip(&[TestZipEntry {
            name: "MttVDD/link.inf",
            data: b"/etc/passwd",
            deflate: false,
            unix_symlink: true,
        }]);
        assert!(extract_verified_vdd_zip(&sym_zip, &tmp.path().join("vdd3")).is_err());

        // 4. > 32 entries flood rejected.
        let names: Vec<String> = (0..33).map(|i| format!("f{i}.bin")).collect();
        let flood_entries: Vec<TestZipEntry<'_>> = names
            .iter()
            .map(|n| TestZipEntry {
                name: n.as_str(),
                data: b"x",
                deflate: false,
                unix_symlink: false,
            })
            .collect();
        let flood_zip = build_test_zip(&flood_entries);
        assert!(extract_verified_vdd_zip(&flood_zip, &tmp.path().join("vdd4")).is_err());

        // 5. CRC32 payload corruption rejected.
        let mut crc_bad = build_test_zip(&[TestZipEntry {
            name: "MttVDD.inf",
            data: b"driver-inf-contents",
            deflate: false,
            unix_symlink: false,
        }]);
        crc_bad[30 + 10] ^= 0xFF;
        assert!(extract_verified_vdd_zip(&crc_bad, &tmp.path().join("vdd5")).is_err());

        // 6. Lying-header decompression bomb (header declares 16 bytes, deflate expands to 64 KiB) rejected.
        let mut bomb_zip = build_test_zip(&[TestZipEntry {
            name: "MttVDD.dll",
            data: &vec![0x41u8; 65_536],
            deflate: true,
            unix_symlink: false,
        }]);
        // Tamper Central Directory uncompressed_size down to 16 bytes.
        let (total_e, cd_off, _, _) = find_zip_eocd(&bomb_zip).unwrap();
        assert_eq!(total_e, 1);
        bomb_zip[cd_off + 24..cd_off + 28].copy_from_slice(&16u32.to_le_bytes());
        assert!(extract_verified_vdd_zip(&bomb_zip, &tmp.path().join("vdd6")).is_err());
        assert!(!tmp.path().join("vdd6").exists());
    }

    #[tokio::test]
    async fn local_http_download_verifies_sha256_extracts_inf_and_rejects_tampered_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let valid_zip = build_test_zip(&[
            TestZipEntry {
                name: "MttVDD/",
                data: b"",
                deflate: false,
                unix_symlink: false,
            },
            TestZipEntry {
                name: "MttVDD/MttVDD.inf",
                data: b"; Clean-room signed VDD INF\r\n[Version]\r\nSignature=\"$WINDOWS NT$\"\r\n",
                deflate: true,
                unix_symlink: false,
            },
            TestZipEntry {
                name: "MttVDD/MttVDD.cat",
                data: &[0x30, 0x82, 0x01, 0x0A],
                deflate: true,
                unix_symlink: false,
            },
        ]);
        let expected_sha = sha256_hex(&valid_zip);

        // 1. Tampered payload fails SHA-256 verification and leaves zero `.part` or `vdd` files.
        let mut tampered = valid_zip.clone();
        *tampered.last_mut().unwrap() ^= 0x01;
        let bad_url = spawn_one_shot_http("200 OK", tampered).await;
        let bad_spec = VddPackageSpec {
            arch: "x86_64",
            urls: vec![bad_url],
            expected_sha256_hex: expected_sha.clone(),
            connect_timeout: Duration::from_secs(3),
            total_timeout: Duration::from_secs(5),
        };
        let err = download_and_extract_vdd_driver_async(tmp.path(), &bad_spec)
            .await
            .unwrap_err();
        assert!(err.contains("SHA-256"), "unexpected error: {err}");
        assert!(!tmp.path().join("drivers").join("vdd").exists());
        let leftover_parts = fs::read_dir(tmp.path().join("drivers"))
            .unwrap()
            .filter_map(Result::ok)
            .count();
        assert_eq!(
            leftover_parts, 0,
            "tampered `.zip.part` must be deleted immediately"
        );

        // 2. Primary URL 503 -> falls back to mirror URL -> SHA-256 matches -> extracts `.inf`.
        let dead_url = spawn_one_shot_http("503 Service Unavailable", b"err".to_vec()).await;
        let good_url = spawn_one_shot_http("200 OK", valid_zip).await;
        let good_spec = VddPackageSpec {
            arch: "x86_64",
            urls: vec![dead_url, good_url],
            expected_sha256_hex: expected_sha,
            connect_timeout: Duration::from_secs(3),
            total_timeout: Duration::from_secs(5),
        };
        let inf_path = download_and_extract_vdd_driver_async(tmp.path(), &good_spec)
            .await
            .unwrap();
        assert_eq!(
            inf_path,
            tmp.path()
                .join("drivers")
                .join("vdd")
                .join("MttVDD")
                .join("MttVDD.inf")
        );
        let inf_text = fs::read_to_string(&inf_path).unwrap();
        assert!(inf_text.contains("$WINDOWS NT$"));
    }
}
