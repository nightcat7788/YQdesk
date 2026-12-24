//! The single write path every settings file goes through, and the tolerant
//! read all four stores share. `write_replaced` has the shape of the free
//! function `write_replaced` in `yq-platform-windows`'s `dpapi.rs` (plan
//! note N1): write to a sibling `.tmp` file, flush it to disk, then rename
//! over the target — so the file on disk is always a whole older or a whole
//! newer version, and a crash mid-write can never surface as a half-written
//! file under the real name.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;

use std::sync::atomic::{AtomicU64, Ordering};

use super::SettingsError;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Largest file any store will read. Every file these stores write is a few
/// kilobytes (the failure table is capped at 1024 entries, ruling R-2A-12),
/// so anything larger is not one of ours and is refused before it can be
/// pulled into memory.
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// Writes `bytes` to `path` through a unique sibling `.tmp` file: write,
/// flush to disk, then rename over the target, so concurrent writers never
/// clobber each other's temp file and every failure removes its own `.tmp`.
pub fn write_replaced(path: &Path, bytes: &[u8]) -> Result<(), SettingsError> {
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(format!(".tmp.{}.{seq}", std::process::id()));
    let tmp = PathBuf::from(tmp_name);
    let failed = |what: &str, e: std::io::Error| {
        let _ = std::fs::remove_file(&tmp);
        SettingsError::Io(std::io::Error::new(
            e.kind(),
            format!("{what} {}: {e}", tmp.display()),
        ))
    };
    let mut file = std::fs::File::create(&tmp).map_err(|e| failed("create", e))?;
    std::io::Write::write_all(&mut file, bytes).map_err(|e| failed("write", e))?;
    file.sync_all().map_err(|e| failed("sync", e))?;
    drop(file);
    std::fs::rename(&tmp, path).map_err(|e| {
        // The other three failures go through `failed`, which removes the
        // same-directory `.tmp`; a failed rename must not leave one behind
        // either.
        let _ = std::fs::remove_file(&tmp);
        SettingsError::Io(std::io::Error::new(
            e.kind(),
            format!("rename {} to {}: {e}", tmp.display(), path.display()),
        ))
    })
}

/// Reads and parses a store file tolerantly: a missing file is `Ok(None)`
/// and the caller applies its defaults; a file over [`MAX_FILE_BYTES`] or
/// with unparseable bytes is `Err(SettingsError::Corrupt)` — never a panic,
/// whatever the file holds. The error carries the path and serde's message;
/// a wrongly-typed scalar makes serde quote the value it saw, so a fragment
/// of the file's content can surface in the string (Task 3's review S2 —
/// our writer never produces such shapes, and nothing logs the error).
pub(super) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, SettingsError> {
    let len = match std::fs::metadata(path) {
        Ok(meta) => meta.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(SettingsError::Io(e)),
    };
    if len > MAX_FILE_BYTES {
        return Err(SettingsError::Corrupt(format!(
            "{} holds {len} bytes, over the {MAX_FILE_BYTES} byte limit",
            path.display()
        )));
    }
    let bytes = std::fs::read(path)?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| SettingsError::Corrupt(format!("{}: {e}", path.display())))
}

/// Serializes a store's value to pretty JSON. These plain data types cannot
/// fail to serialize; the error arm exists so no `unwrap` is needed on the
/// path.
pub(super) fn json_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>, SettingsError> {
    serde_json::to_vec_pretty(value).map_err(|e| SettingsError::Corrupt(format!("serialize: {e}")))
}
