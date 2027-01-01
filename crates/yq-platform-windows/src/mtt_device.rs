//! One narrowly scoped installer for the official Driver.Only package.
//! Windows' /add-driver /install only binds devices that already exist.
//! Never use GameViewer, another display adapter or a friendly name as a match.

use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Foundation::{ERROR_INVALID_DATA, ERROR_NO_MORE_ITEMS};
use windows::core::{BOOL, HSTRING, PCWSTR, w};

// File digests for the two archives pinned in vdd_installer.rs (26.12.3).
// Recheck them in the elevated process, including cached/offline packages.
const X64: [&str; 3] = [
    "2cb2bbf71a3174bc37e5e12be245eb8b767b6b3aac0ab2b36da55ccc61f943b9",
    "ee3501e3120210e16cf198b57cac55b23f4ad41a58f597199d99c47d6a5f5ac8",
    "b0e39e6ea01171f1dca7b047d09100400f40883ce6a4fe1b37eb80ac095d7828",
];
const ARM64: [&str; 3] = [
    "ffa14f3356037dacd8936158515f3fc8d1679aba6e39c196c9460cd55e7cc46b",
    "eb0b345b0c068b491fb2ee9fbd818db05f4e01889a228028e820834b507bd734",
    "b544a546faaef6d70be0fa4312d5034a858e538e5b0260fda3400167883ff22c",
];
const ROOT: &str = r"Root\MttVDD";
pub const REBOOT: i32 = 10;
pub const INVALID_PACKAGE: i32 = 11;
pub const ENUM_FAILED: i32 = 12;
pub const REGISTER_FAILED: i32 = 13;
pub const BIND_FAILED: i32 = 14;
pub const ROLLBACK_FAILED: i32 = 15;

fn verified_files(inf: &Path) -> Result<Vec<File>, String> {
    let hashes = match std::env::consts::ARCH {
        "x86_64" => X64,
        "aarch64" => ARM64,
        _ => return Err("不支持此架构".into()),
    };
    if !inf.is_absolute()
        || !inf
            .file_name()
            .is_some_and(|s| s.eq_ignore_ascii_case("MttVDD.inf"))
    {
        return Err("需要 MttVDD.inf 的绝对路径".into());
    }
    let mut held = Vec::new();
    for (ext, hash) in ["inf", "cat", "dll"].into_iter().zip(hashes) {
        let path = inf.with_extension(ext);
        // Deny write and deletion until Windows has finished reading the files.
        let mut file = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&path)
            .map_err(|e| e.to_string())?;
        let mut bytes = Vec::new();
        (&mut file)
            .take(1_048_577)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        if digest != crate::vdd_installer::parse_sha256_hex(hash)? {
            return Err(format!("MttVDD.{ext} 与内置驱动版本不匹配"));
        }
        held.push(file);
    }
    Ok(held)
}

struct Devices(HDEVINFO);
impl Drop for Devices {
    fn drop(&mut self) {
        unsafe {
            let _ = SetupDiDestroyDeviceInfoList(self.0);
        }
    }
}

fn info() -> SP_DEVINFO_DATA {
    SP_DEVINFO_DATA {
        cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
        ..Default::default()
    }
}

fn hardware_id(ids: &[u16]) -> Option<&'static str> {
    ids.split(|c| *c == 0)
        .take_while(|s| !s.is_empty())
        .find_map(|s| {
            let id = String::from_utf16_lossy(s);
            [ROOT, "MttVDD"]
                .into_iter()
                .find(|target| id.eq_ignore_ascii_case(target))
        })
}

fn existing() -> windows::core::Result<Option<&'static str>> {
    // Enumerate both present and non-present/phantom ROOT device nodes so an
    // interrupted prior install does not leave ROOT\MTTVDD\0000 blocking register().
    unsafe {
        let set = Devices(SetupDiGetClassDevsW(
            None,
            w!("ROOT"),
            None,
            DIGCF_ALLCLASSES,
        )?);
        let mut dev = info();
        for index in 0.. {
            if let Err(e) = SetupDiEnumDeviceInfo(set.0, index, &mut dev) {
                if e.code() == ERROR_NO_MORE_ITEMS.to_hresult() {
                    return Ok(None);
                }
                return Err(e);
            }
            let mut ids = [0u16; 4096];
            let mut size = 0;
            let buffer =
                std::slice::from_raw_parts_mut(ids.as_mut_ptr().cast::<u8>(), size_of_val(&ids));
            match SetupDiGetDeviceRegistryPropertyW(
                set.0,
                &dev,
                SPDRP_HARDWAREID,
                None,
                Some(buffer),
                Some(&mut size),
            ) {
                Ok(()) => {
                    if let Some(id) = hardware_id(&ids[..size as usize / 2]) {
                        return Ok(Some(id));
                    }
                }
                Err(e) if e.code() == ERROR_INVALID_DATA.to_hresult() => continue,
                Err(e) => return Err(e),
            }
        }
        unreachable!()
    }
}

fn register() -> windows::core::Result<(Devices, SP_DEVINFO_DATA)> {
    let mut dev = info();
    let hwids: Vec<_> = ROOT.encode_utf16().chain([0, 0]).collect();
    unsafe {
        let set = Devices(SetupDiCreateDeviceInfoList(
            Some(&GUID_DEVCLASS_DISPLAY),
            None,
        )?);
        // A fixed instance ID also prevents two simultaneous helpers from
        // manufacturing two different adapters on first install.
        SetupDiCreateDeviceInfoW(
            set.0,
            w!("ROOT\\MTTVDD\\0000"),
            &GUID_DEVCLASS_DISPLAY,
            PCWSTR::null(),
            None,
            Default::default(),
            Some(&mut dev),
        )?;
        let bytes = std::slice::from_raw_parts(hwids.as_ptr().cast::<u8>(), hwids.len() * 2);
        SetupDiSetDeviceRegistryPropertyW(set.0, &mut dev, SPDRP_HARDWAREID, Some(bytes))?;
        SetupDiCallClassInstaller(DIF_REGISTERDEVICE, set.0, Some(&dev))?;
        Ok((set, dev))
    }
}

/// Read-only package and device check. Does not require administrator rights.
pub fn preflight(inf: &Path) -> Result<bool, String> {
    let _files = verified_files(inf)?;
    existing().map(|id| id.is_some()).map_err(|e| e.to_string())
}

pub fn install(inf: &Path) -> i32 {
    let Ok(_files) = verified_files(inf) else {
        return INVALID_PACKAGE;
    };
    let Ok(found) = existing() else {
        return ENUM_FAILED;
    };
    let created = if found.is_none() {
        match register() {
            Ok(device) => Some(device),
            Err(e) => {
                eprintln!("{e}");
                return REGISTER_FAILED;
            }
        }
    } else {
        None
    };
    let mut reboot = BOOL::default();
    // Let Windows enforce signature and driver rank. Do not force a downgrade.
    let result = unsafe {
        UpdateDriverForPlugAndPlayDevicesW(
            None,
            &HSTRING::from(found.unwrap_or(ROOT)),
            &HSTRING::from(inf.as_os_str()),
            Default::default(),
            Some(&mut reboot),
        )
    };
    match result {
        Ok(()) if reboot.as_bool() => REBOOT,
        Ok(()) => 0,
        Err(e) if found.is_some() && e.code() == ERROR_NO_MORE_ITEMS.to_hresult() => {
            if crate::virtual_display::detect_vdd_driver().installed {
                0
            } else {
                eprintln!("{e}");
                BIND_FAILED
            }
        }
        Err(e) => {
            eprintln!("{e}");
            if let Some((set, dev)) = created
                && unsafe { SetupDiCallClassInstaller(DIF_REMOVE, set.0, Some(&dev)) }.is_err()
            {
                return ROLLBACK_FAILED;
            }
            BIND_FAILED
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_hardware_ids_only() {
        let detect = |s: &str| hardware_id(&s.encode_utf16().collect::<Vec<_>>());
        assert_eq!(detect("ROOT\\GameViewer\0\0"), None);
        assert_eq!(detect("ROOT\\MttVDD2\0\0"), None);
        assert_eq!(detect("Other\0root\\MTTVDD\0\0"), Some(ROOT));
        assert_eq!(detect("MttVDD\0\0"), Some("MttVDD"));
        assert_eq!(detect("Other\0\0MttVDD\0"), None);
    }
    #[test]
    fn unverified_driver_never_reaches_registration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("MttVDD.inf");
        std::fs::write(&path, b"invalid").unwrap();
        assert!(verified_files(&path).is_err());
        assert_eq!(install(&path), INVALID_PACKAGE);
    }
}
