//! The node key in one file, protected with DPAPI and no
//! `CRYPTPROTECT_LOCAL_MACHINE`: only this Windows user on this machine can
//! unwrap it, so after a user, machine or OS change `load` errors and Task
//! 6's rule takes over — move the file aside, hand out a new key, report the
//! identity change.

use std::io::ErrorKind;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use iroh::SecretKey;
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData,
    CryptUnprotectData,
};
use windows::core::{PCWSTR, PWSTR, w};

use yq_core::transport::keys::{KeyStoreError, SecretStore};

/// The first eight bytes of a key file: `YQKEY1` and two zero bytes.
const MAGIC: &[u8; 8] = b"YQKEY1\0\0";

const KEY_LEN: usize = 32;

/// The description DPAPI stores with the blob (not a secret).
const DESCRIPTION: PCWSTR = w!("YQdesk node key");

/// A node key in one file, protected with DPAPI (either per-user by default or
/// machine-scoped for `LocalSystem` service inheritance).
pub struct DpapiFileStore {
    path: PathBuf,
    machine_scope: bool,
}

impl DpapiFileStore {
    /// Creates a per-user DPAPI key store (`CRYPTPROTECT_UI_FORBIDDEN`).
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            machine_scope: false,
        }
    }

    /// Creates a machine-scoped DPAPI key store
    /// (`CRYPTPROTECT_UI_FORBIDDEN | CRYPTPROTECT_LOCAL_MACHINE`), readable by
    /// the `LocalSystem` Windows service inside its ACL-restricted `private\`
    /// directory so the 9-digit Device ID stays identical across GUI and
    /// service modes.
    pub fn new_machine(path: PathBuf) -> Self {
        Self {
            path,
            machine_scope: true,
        }
    }
}

impl SecretStore for DpapiFileStore {
    fn load(&self) -> Result<Option<SecretKey>, KeyStoreError> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(KeyStoreError(format!("读取 {}：{e}", self.path.display()))),
        };
        let blob = bytes.strip_prefix(MAGIC).ok_or_else(|| {
            KeyStoreError(format!("{} 不是 YQdesk 的密钥文件", self.path.display()))
        })?;
        let mut raw = unprotect(blob)?;
        let mut plain: [u8; KEY_LEN] = match raw.as_slice().try_into() {
            Ok(arr) => arr,
            Err(_) => {
                zeroize_bytes(&mut raw);
                return Err(KeyStoreError(format!(
                    "{} 里的密钥不是 {KEY_LEN} 字节",
                    self.path.display()
                )));
            }
        };
        zeroize_bytes(&mut raw);
        let key = SecretKey::from_bytes(&plain);
        zeroize_bytes(&mut plain);
        Ok(Some(key))
    }

    fn discard(&self) -> Result<(), KeyStoreError> {
        if !self.path.exists() {
            return Ok(());
        }
        let name = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "node.key".to_string());
        let aside = self
            .path
            .with_file_name(format!("{name}.unreadable-{}", unix_ms_now()));
        std::fs::rename(&self.path, &aside)
            .map_err(|e| KeyStoreError(format!("挪不开 {}：{e}", self.path.display())))
    }

    fn save(&self, key: &SecretKey) -> Result<(), KeyStoreError> {
        let mut raw = key.to_bytes();
        let blob = protect(&raw, self.machine_scope);
        zeroize_bytes(&mut raw);
        let blob = blob?;
        let mut bytes = Vec::with_capacity(MAGIC.len() + blob.len());
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&blob);
        yq_core::settings::write_replaced(&self.path, &bytes)
            .map_err(|e| KeyStoreError(format!("写入 {}：{e}", self.path.display())))
    }
}

fn zeroize_bytes(bytes: &mut [u8]) {
    for b in bytes {
        // SAFETY: volatile write to valid mutable slice prevents dead-store
        // elimination of secret key material.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Wraps `plain` with DPAPI. When `machine_scope` is false, the blob is bound
/// to the current Windows user; when true, `CRYPTPROTECT_LOCAL_MACHINE` binds
/// it to this machine so the `LocalSystem` service can unwrap it.
fn protect(plain: &[u8], machine_scope: bool) -> Result<Vec<u8>, KeyStoreError> {
    let input = as_blob(plain)?;
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let flags = if machine_scope {
        CRYPTPROTECT_UI_FORBIDDEN | CRYPTPROTECT_LOCAL_MACHINE
    } else {
        CRYPTPROTECT_UI_FORBIDDEN
    };
    // SAFETY: `input` points at `plain` for the call; `output` is a valid
    // out-pointer whose buffer is released in `take_blob`.
    unsafe { CryptProtectData(&input, DESCRIPTION, None, None, None, flags, &mut output) }
        .map_err(|e| KeyStoreError(format!("DPAPI 保护失败：{e}")))?;
    take_blob(output)
}

/// Unwraps a blob `protect` made.
fn unprotect(blob: &[u8]) -> Result<Vec<u8>, KeyStoreError> {
    let input = as_blob(blob)?;
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let mut description = PWSTR::null();
    // SAFETY: as in `protect`; the description string is released when set.
    unsafe {
        CryptUnprotectData(
            &input,
            Some(&mut description),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    }
    .map_err(|e| {
        KeyStoreError(format!(
            "DPAPI 解不开这个文件（换了 Windows 用户或机器，或文件损坏）：{e}"
        ))
    })?;
    if !description.is_null() {
        // SAFETY: DPAPI allocated the string with LocalAlloc.
        unsafe {
            let _ = LocalFree(Some(HLOCAL(description.0.cast())));
        }
    }
    take_blob(output)
}

/// A `CRYPT_INTEGER_BLOB` view of `bytes`. An input over `u32::MAX` bytes
/// does not fit `cbData`: it is refused with an error instead of clamping
/// the length past the buffer's end. Unreachable through the 32-byte node
/// key; the check keeps the blob honest whatever the caller passes.
fn as_blob(bytes: &[u8]) -> Result<CRYPT_INTEGER_BLOB, KeyStoreError> {
    let len = u32::try_from(bytes.len()).map_err(|_| {
        KeyStoreError(format!(
            "DPAPI 的输入有 {} 字节，超过 DPAPI 能表达的 {} 字节上限",
            bytes.len(),
            u32::MAX
        ))
    })?;
    Ok(CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: bytes.as_ptr() as *mut u8,
    })
}

/// Copies a blob DPAPI produced out of its buffer and releases the buffer.
fn take_blob(blob: CRYPT_INTEGER_BLOB) -> Result<Vec<u8>, KeyStoreError> {
    if blob.pbData.is_null() {
        return Err(KeyStoreError("DPAPI 没有返回数据".into()));
    }
    let len = blob.cbData as usize;
    // SAFETY: DPAPI reports `cbData` valid bytes at `pbData` and expects the
    // buffer back through LocalFree; its result is ignored on purpose
    // (windows 0.101 answers `Err` with code 0 when the free succeeds).
    unsafe {
        let bytes = std::slice::from_raw_parts(blob.pbData, len).to_vec();
        zeroize_bytes(std::slice::from_raw_parts_mut(blob.pbData, len));
        let _ = LocalFree(Some(HLOCAL(blob.pbData.cast())));
        Ok(bytes)
    }
}

fn unix_ms_now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store(name: &str) -> (tempfile::TempDir, DpapiFileStore, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        let store = DpapiFileStore::new(path.clone());
        (dir, store, path)
    }

    #[test]
    fn a_key_survives_save_and_load() {
        let (_dir, store, path) = store("node.key");
        let key = SecretKey::generate();
        store.save(&key).unwrap();
        let loaded = store.load().unwrap().expect("the key was not saved");
        assert_eq!(loaded.public(), key.public());
        assert!(path.is_file());
        // Nothing is left behind from the write.
        let entries: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, ["node.key"]);
    }

    #[test]
    fn a_missing_file_means_no_key_and_discard_is_harmless() {
        let (_dir, store, _) = store("node.key");
        assert!(store.load().unwrap().is_none());
        store.discard().unwrap();
        assert!(store.load().unwrap().is_none());
    }

    #[test]
    fn the_saved_file_holds_no_plaintext_key() {
        let (_dir, store, path) = store("node.key");
        let key = SecretKey::generate();
        store.save(&key).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.starts_with(MAGIC));
        assert!(
            !bytes
                .windows(KEY_LEN)
                .any(|window| window == key.to_bytes())
        );
    }

    #[test]
    fn a_truncated_file_is_unreadable_not_empty() {
        let (_dir, store, path) = store("node.key");
        store.save(&SecretKey::generate()).unwrap();
        let whole = std::fs::read(&path).unwrap();
        std::fs::write(&path, &whole[..whole.len() / 2]).unwrap();
        let error = store.load().unwrap_err();
        assert!(error.to_string().contains("DPAPI"), "{error}");
        // A file without the magic is refused without going near DPAPI.
        std::fs::write(
            &path,
            b"not a key file at all, much longer than eight bytes",
        )
        .unwrap();
        let error = store.load().unwrap_err();
        assert!(
            error.to_string().contains("不是 YQdesk 的密钥文件"),
            "{error}"
        );
        // Six bytes is shorter than the magic.
        std::fs::write(&path, b"YQKEY1").unwrap();
        assert!(store.load().is_err());
    }

    #[test]
    fn discard_moves_an_unreadable_file_aside_instead_of_deleting_it() {
        let (_dir, store, path) = store("node.key");
        std::fs::write(&path, b"YQKEY1\0\0broken blob").unwrap();
        assert!(store.load().is_err());
        store.discard().unwrap();
        assert!(
            store.load().unwrap().is_none(),
            "the store still hands out a key"
        );
        let entries: Vec<String> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert!(
            entries[0].starts_with("node.key.unreadable-"),
            "{entries:?}"
        );
        let moved = path.parent().unwrap().join(&entries[0]);
        assert_eq!(std::fs::read(&moved).unwrap(), b"YQKEY1\0\0broken blob");
    }

    #[test]
    fn discard_reports_a_file_it_cannot_move() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let (_dir, store, path) = store("node.key");
        store.save(&SecretKey::generate()).unwrap();
        // A handle that shares nothing: the file cannot be renamed under it.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert!(
            store.discard().is_err(),
            "discard moved a file it must not touch"
        );
        assert!(path.is_file());
        drop(held);
        store.discard().unwrap();
        assert!(!path.exists());
    }

    /// A save whose rename fails leaves no second blob behind: the sibling
    /// `.tmp` it wrote is removed on that path too, the target keeps its old
    /// content, and the directory holds only the original file.
    #[test]
    fn a_failed_rename_removes_the_tmp_it_wrote() {
        use std::os::windows::fs::OpenOptionsExt as _;
        let (_dir, store, path) = store("node.key");
        let first = SecretKey::generate();
        store.save(&first).unwrap();
        // A handle that shares nothing: the sibling's rename onto the file
        // fails with a sharing violation.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        assert!(
            store.save(&SecretKey::generate()).is_err(),
            "the save must fail at the rename"
        );
        drop(held);
        assert_eq!(
            store.load().unwrap().unwrap().public(),
            first.public(),
            "the failed save left the old key in place"
        );
        let entries: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, ["node.key"], "{entries:?}");
        // With the handle gone, saving works again.
        store.save(&SecretKey::generate()).unwrap();
    }

    #[test]
    fn save_replaces_an_older_key() {
        let (_dir, store, _) = store("node.key");
        store.save(&SecretKey::generate()).unwrap();
        let second = SecretKey::generate();
        store.save(&second).unwrap();
        assert_eq!(store.load().unwrap().unwrap().public(), second.public());
    }

    #[test]
    fn a_read_error_other_than_missing_is_reported() {
        // A directory where the file should be: reading it is not "missing".
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("node.key");
        std::fs::create_dir(&path).unwrap();
        let store = DpapiFileStore::new(path);
        assert!(store.load().is_err());
    }

    #[test]
    fn machine_scope_key_survives_save_load_and_rewrap_from_user_scope() {
        let dir = tempfile::tempdir().unwrap();
        let user_path = dir.path().join("user.key");
        let machine_path = dir.path().join("machine.key");

        let user_store = DpapiFileStore::new(user_path);
        let machine_store = DpapiFileStore::new_machine(machine_path.clone());

        let original = SecretKey::generate();
        user_store.save(&original).unwrap();
        let unwrapped = user_store.load().unwrap().expect("user key should unwrap");
        machine_store.save(&unwrapped).unwrap();

        let bytes = std::fs::read(&machine_path).unwrap();
        assert!(bytes.starts_with(MAGIC));
        assert!(
            !bytes
                .windows(KEY_LEN)
                .any(|window| window == original.to_bytes()),
            "machine-DPAPI key file must not contain plaintext key bytes"
        );

        let reloaded = machine_store
            .load()
            .unwrap()
            .expect("machine key should load");
        assert_eq!(reloaded.public(), original.public());
    }
}
