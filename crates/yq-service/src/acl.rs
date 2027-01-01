//! Two-tier `%ProgramData%\YQdesk` security layout, explicit SDDL DACL
//! hardening, and user-to-machine DPAPI key inheritance.
//!
//! Layout:
//! - `private\` (`D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)`): machine-DPAPI
//!   `node.key`, `settings.json`, `password.json`, `trusted_devices.json`,
//!   `pins.json`, `auth_state.json`. Only `SYSTEM` and `Administrators` have
//!   access; standard users cannot read or tamper with service secrets.
//! - `owner_code.json` (`D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;<OwnerSID>)`):
//!   temporary verification code readable only by `SYSTEM`, `Administrators`,
//!   and the installing user's SID.
//! - `service_status.json` (`D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;AU)`):
//!   zero-secret runtime status readable by all authenticated users so GUI can
//!   coordinate seamlessly without elevation.

use std::path::Path;

use yq_ffi::{
    OwnerCodeFile, OwnerControlFile, ServiceGnbStatus, ServiceStatusFile, ensure_not_reparse_point,
    ensure_tree_no_reparse_points, owner_code_path, owner_control_path, service_gnb_dir,
    service_gnb_status_path, service_private_dir, service_status_path, write_owner_code,
    write_owner_control, write_service_gnb_status, write_service_status,
};

/// Protected SDDL for `%ProgramData%\YQdesk` root directory:
/// Owner = Built-in `Administrators` (`BA`), `SYSTEM` (`SY`) and `BA` Full
/// Control, `Users` (`BU`) Read & Execute only (`0x1200a9`), blocking standard
/// users from creating child files/directories (eliminates `>512` DoS).
pub const PROGRAM_DATA_ROOT_SDDL: &str =
    "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)";

/// Protected SDDL for `%ProgramFiles%\YQdesk` service binary staging directory:
/// Owner = Built-in `Administrators` (`BA`), only `SYSTEM` (`SY`) and `BA`
/// may write/modify binaries; `Users` (`BU`) have Read & Execute (`0x1200a9`).
pub const PROGRAM_FILES_BIN_SDDL: &str =
    "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)";

/// Only `SYSTEM` (`SY`) and built-in `Administrators` (`BA`), protected with
/// object/container inheritance (`OICI`) and no inherited ACEs (`D:P`).
pub const PRIVATE_DIR_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// `SYSTEM` and `Administrators` full control; `Authenticated Users` (`AU`)
/// read-only. Must only be applied to zero-secret `service_status.json`.
pub const STATUS_FILE_SDDL: &str = "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;AU)";

/// Configuration files copied from the user's portable data directory into
/// `%ProgramData%\YQdesk\private\` during `install` and `sync`.
const SEEDED_CONFIG_FILES: &[&str] = &[
    "settings.json",
    "password.json",
    "trusted_devices.json",
    "pins.json",
    "auth_state.json",
    "account.json",
    "account_peers.json",
];

/// Validates a Windows SID string (`S-1-<authority>-<subauthority>...`) and returns the trimmed SID.
pub fn validate_sid(owner_sid: &str) -> Result<&str, String> {
    let trimmed = owner_sid.trim();
    let Some(rest) = trimmed.strip_prefix("S-1-") else {
        return Err(format!("无效的 Windows SID：{trimmed}"));
    };
    let mut parts = rest.split('-');
    let valid_authority = parts
        .next()
        .is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    let mut sub_count = 0usize;
    let mut valid_subs = true;
    for sub in parts {
        if sub.is_empty() || !sub.bytes().all(|b| b.is_ascii_digit()) {
            valid_subs = false;
            break;
        }
        sub_count += 1;
    }
    if !valid_authority || !valid_subs || sub_count == 0 {
        return Err(format!("无效的 Windows SID：{trimmed}"));
    }
    Ok(trimmed)
}

/// Validates a Windows SID string (`S-1-...`) and builds the owner-only
/// read-only SDDL for `owner_code.json`.
pub fn owner_code_sddl(owner_sid: &str) -> Result<String, String> {
    let trimmed = validate_sid(owner_sid)?;
    Ok(format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;{trimmed})"))
}

/// Validates a Windows SID string (`S-1-...`) and builds the owner read/write
/// SDDL for `owner_control.json` (`SYSTEM` + `Administrators` Full Control,
/// `<OwnerSID>` File Generic Read + Write `FRFW`).
pub fn owner_control_sddl(owner_sid: &str) -> Result<String, String> {
    let trimmed = validate_sid(owner_sid)?;
    Ok(format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FRFW;;;{trimmed})"))
}

#[cfg(windows)]
fn to_wide_nul(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Resolves the calling process token's user SID string (e.g.
/// `S-1-5-21-...-1001`) via `OpenProcessToken` + `GetTokenInformation(TokenUser)`
/// + `ConvertSidToStringSidW`.
#[cfg(windows)]
pub fn current_user_sid_string() -> Result<String, String> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::core::PWSTR;

    let mut token = HANDLE::default();
    // SAFETY: queries current process token with `TOKEN_QUERY`; closed before return.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
        .map_err(|e| format!("OpenProcessToken 失败：{e}"))?;

    let mut needed = 0u32;
    // First call probes required buffer length (expected ERROR_INSUFFICIENT_BUFFER).
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut needed) };
    if needed == 0 {
        unsafe {
            let _ = CloseHandle(token);
        }
        return Err("GetTokenInformation(TokenUser) 返回长度为 0".to_owned());
    }

    let mut buf = vec![0u8; needed as usize];
    let info_res = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
    };
    unsafe {
        let _ = CloseHandle(token);
    }
    info_res.map_err(|e| format!("GetTokenInformation(TokenUser) 失败：{e}"))?;

    // SAFETY: `buf` was populated with a valid `TOKEN_USER` struct.
    let token_user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
    let mut sid_wide = PWSTR::null();
    // SAFETY: `token_user.User.Sid` lives inside `buf`; `sid_wide` is freed via `LocalFree`.
    unsafe { ConvertSidToStringSidW(token_user.User.Sid, &mut sid_wide) }
        .map_err(|e| format!("ConvertSidToStringSidW 失败：{e}"))?;

    let sid = unsafe {
        let s = sid_wide
            .to_string()
            .map_err(|e| format!("SID UTF-16 转换失败：{e}"));
        let _ = LocalFree(Some(HLOCAL(sid_wide.0.cast())));
        s
    }?;
    Ok(sid)
}

#[cfg(not(windows))]
pub fn current_user_sid_string() -> Result<String, String> {
    Err("仅支持 Windows 平台".to_owned())
}

#[cfg(windows)]
pub fn path_owner_sid_string(path: &Path) -> Option<String> {
    use windows::Win32::Foundation::{ERROR_SUCCESS, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
    };
    use windows::Win32::Security::{OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID};
    use windows::core::{PCWSTR, PWSTR};

    if ensure_not_reparse_point(path).is_err() {
        return None;
    }
    let path_wide = to_wide_nul(&path.to_string_lossy());
    let mut owner_sid = PSID::default();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let status = unsafe {
        GetNamedSecurityInfoW(
            PCWSTR(path_wide.as_ptr()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner_sid),
            None,
            None,
            None,
            &mut sd,
        )
    };
    if status != ERROR_SUCCESS || owner_sid.is_invalid() || owner_sid.0.is_null() {
        if !sd.0.is_null() {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(sd.0)));
            }
        }
        return None;
    }
    let mut sid_wide = PWSTR::null();
    let sid = if unsafe { ConvertSidToStringSidW(owner_sid, &mut sid_wide) }.is_ok() {
        let out = unsafe { sid_wide.to_string().ok() };
        unsafe {
            let _ = LocalFree(Some(HLOCAL(sid_wide.0.cast())));
        }
        out.filter(|s| validate_sid(s).is_ok())
    } else {
        None
    };
    if !sd.0.is_null() {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(sd.0)));
        }
    }
    sid
}

#[cfg(not(windows))]
pub fn path_owner_sid_string(_path: &Path) -> Option<String> {
    None
}

/// Prepends or updates the explicit SDDL owner (`O:BA` or `O:SY`) on `sddl`.
pub fn with_protected_owner_sddl(sddl: &str, owner_code: &str) -> String {
    if let Some(rest) = sddl
        .strip_prefix("O:BA")
        .or_else(|| sddl.strip_prefix("O:SY"))
    {
        format!("O:{owner_code}{rest}")
    } else if sddl.starts_with("O:") {
        sddl.to_owned()
    } else {
        format!("O:{owner_code}{sddl}")
    }
}

/// Chooses `"SY"` when running as `LocalSystem` (`S-1-5-18`), otherwise `"BA"`
/// (built-in `Administrators`).
pub fn preferred_service_owner_code() -> &'static str {
    match current_user_sid_string() {
        Ok(sid) if sid == "S-1-5-18" => "SY",
        _ => "BA",
    }
}

#[cfg(windows)]
fn enable_process_privilege(privilege_name: &str) {
    use windows::Win32::Foundation::{CloseHandle, HANDLE, LUID};
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LUID_AND_ATTRIBUTES, LookupPrivilegeValueW, SE_PRIVILEGE_ENABLED,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::core::PCWSTR;

    let mut token = HANDLE::default();
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
    }
    .is_err()
    {
        return;
    }

    let priv_wide = to_wide_nul(privilege_name);
    let mut luid = LUID::default();
    if unsafe { LookupPrivilegeValueW(PCWSTR::null(), PCWSTR(priv_wide.as_ptr()), &mut luid) }
        .is_ok()
    {
        let tp = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        let _ = unsafe { AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None) };
    }
    unsafe {
        let _ = CloseHandle(token);
    }
}

/// Parses `sddl` via `ConvertStringSecurityDescriptorToSecurityDescriptorW` and
/// applies its protected DACL (plus explicit `O:` NTFS Owner when present in
/// `sddl`, after enabling `SeTakeOwnershipPrivilege`/`SeRestorePrivilege`) onto
/// `path` via `SetNamedSecurityInfoW`.
#[cfg(windows)]
pub fn apply_sddl_to_path(path: &Path, sddl: &str) -> Result<(), String> {
    use windows::Win32::Foundation::{ERROR_SUCCESS, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT,
        SetNamedSecurityInfoW,
    };
    use windows::Win32::Security::{
        ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner,
        OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        PSID,
    };
    use windows::core::{BOOL, PCWSTR, PWSTR};

    let sddl_wide = to_wide_nul(sddl);
    let mut sd = PSECURITY_DESCRIPTOR::default();

    // SAFETY: `sddl_wide` is NUL-terminated UTF-16; `sd` is freed via `LocalFree`.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl_wide.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .map_err(|e| format!("解析 SDDL `{sddl}` 失败：{e}"))?;

    let mut dacl_present = BOOL(0);
    let mut dacl_ptr: *mut ACL = std::ptr::null_mut();
    let mut dacl_defaulted = BOOL(0);
    let dacl_res = unsafe {
        GetSecurityDescriptorDacl(sd, &mut dacl_present, &mut dacl_ptr, &mut dacl_defaulted)
    };
    if let Err(err) = dacl_res {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(sd.0)));
        }
        return Err(format!("提取安全描述符 DACL 失败：{err}"));
    }
    if !dacl_present.as_bool() || dacl_ptr.is_null() {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(sd.0)));
        }
        return Err(format!("SDDL `{sddl}` 未包含有效 DACL"));
    }

    let mut owner_sid = PSID::default();
    let mut owner_defaulted = BOOL(0);
    let has_owner = unsafe {
        GetSecurityDescriptorOwner(sd, &mut owner_sid, &mut owner_defaulted).is_ok()
            && !owner_sid.is_invalid()
            && !owner_sid.0.is_null()
    };

    let mut sec_info = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
    let owner_opt = if has_owner {
        enable_process_privilege("SeTakeOwnershipPrivilege");
        enable_process_privilege("SeRestorePrivilege");
        sec_info |= OWNER_SECURITY_INFORMATION;
        Some(owner_sid)
    } else {
        None
    };

    let path_str = path.to_string_lossy();
    let mut path_wide = to_wide_nul(&path_str);
    // SAFETY: `path_wide` is mutable NUL-terminated UTF-16; `dacl_ptr` and
    // optional `owner_sid` live inside `sd` until `LocalFree` below.
    let status = unsafe {
        SetNamedSecurityInfoW(
            PWSTR(path_wide.as_mut_ptr()),
            SE_FILE_OBJECT,
            sec_info,
            owner_opt,
            None,
            Some(dacl_ptr),
            None,
        )
    };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }

    if status != ERROR_SUCCESS {
        return Err(format!(
            "为 {} 应用 DACL/Owner 失败（错误码 {}）",
            path.display(),
            status.0
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn apply_sddl_to_path(_path: &Path, _sddl: &str) -> Result<(), String> {
    Ok(())
}

/// Creates `%ProgramData%\YQdesk`, `private\`, `service_status.json`,
/// `owner_code.json`, and `owner_control.json`, rejecting any NTFS reparse
/// points / symlinks before applying the two-tier least-privilege DACLs.
pub fn setup_program_data_layout(
    root: &Path,
    owner_sid_override: Option<&str>,
) -> Result<(), String> {
    let owner_sid = match owner_sid_override {
        Some(sid) if !sid.trim().is_empty() => {
            validate_sid(sid)?;
            sid.trim().to_owned()
        }
        _ => current_user_sid_string()?,
    };
    let owner_code = preferred_service_owner_code();
    let root_sddl = with_protected_owner_sddl(PROGRAM_DATA_ROOT_SDDL, owner_code);
    let private_sddl = with_protected_owner_sddl(PRIVATE_DIR_SDDL, owner_code);
    let status_sddl = with_protected_owner_sddl(STATUS_FILE_SDDL, owner_code);
    let code_sddl = with_protected_owner_sddl(&owner_code_sddl(&owner_sid)?, owner_code);
    let control_sddl = with_protected_owner_sddl(&owner_control_sddl(&owner_sid)?, owner_code);

    // Reject pre-planted NTFS junctions / symlinks on `root` or any existing child
    // BEFORE creating directories or invoking `SetNamedSecurityInfoW`.
    ensure_tree_no_reparse_points(root)?;
    std::fs::create_dir_all(root).map_err(|e| format!("无法创建 {}：{e}", root.display()))?;
    ensure_tree_no_reparse_points(root)?;
    apply_sddl_to_path(root, &root_sddl)?;

    let private_dir = service_private_dir(root);
    std::fs::create_dir_all(&private_dir)
        .map_err(|e| format!("无法创建 {}：{e}", private_dir.display()))?;
    ensure_tree_no_reparse_points(root)?;
    apply_sddl_to_path(&private_dir, &private_sddl)?;

    let gnb_dir = service_gnb_dir(root);
    std::fs::create_dir_all(&gnb_dir)
        .map_err(|e| format!("无法创建 {}：{e}", gnb_dir.display()))?;
    ensure_tree_no_reparse_points(root)?;
    apply_sddl_to_path(&gnb_dir, &private_sddl)?;

    let status_file = service_status_path(root);
    ensure_not_reparse_point(&status_file)?;
    if !status_file.exists() {
        write_service_status(root, &ServiceStatusFile::default())?;
    }
    ensure_not_reparse_point(&status_file)?;
    apply_sddl_to_path(&status_file, &status_sddl)?;

    let gnb_status_file = service_gnb_status_path(root);
    ensure_not_reparse_point(&gnb_status_file)?;
    if !gnb_status_file.exists() {
        write_service_gnb_status(root, &ServiceGnbStatus::default())?;
    }
    ensure_not_reparse_point(&gnb_status_file)?;
    apply_sddl_to_path(&gnb_status_file, &status_sddl)?;

    let owner_file = owner_code_path(root);
    ensure_not_reparse_point(&owner_file)?;
    if !owner_file.exists() {
        write_owner_code(root, &OwnerCodeFile::default())?;
    }
    ensure_not_reparse_point(&owner_file)?;
    apply_sddl_to_path(&owner_file, &code_sddl)?;

    let control_file = owner_control_path(root);
    ensure_not_reparse_point(&control_file)?;
    if !control_file.exists() {
        write_owner_control(root, &OwnerControlFile::default())?;
    }
    ensure_not_reparse_point(&control_file)?;
    apply_sddl_to_path(&control_file, &control_sddl)?;

    Ok(())
}

/// Install may also be an upgrade. Even a partially populated store belongs
/// to the service. Only an explicit sync may replace its data.
pub fn seed_new_service_store(seed_dir: &Path, private_dir: &Path) -> Result<(), String> {
    ensure_tree_no_reparse_points(private_dir)?;
    let first_entry = std::fs::read_dir(private_dir)
        .and_then(|mut entries| entries.next().transpose())
        .map_err(|e| format!("无法检查服务私有目录 {}：{e}", private_dir.display()))?;
    if first_entry.is_none() {
        seed_user_data(seed_dir, private_dir)?;
    }
    Ok(())
}

/// Copies user configuration files and re-wraps the user-DPAPI `node.key` into
/// machine-DPAPI inside `private_dir` so the 9-digit Device ID, fixed password,
/// trusted devices, and pins are inherited 100% intact.
pub fn seed_user_data(seed_dir: &Path, private_dir: &Path) -> Result<(), String> {
    ensure_tree_no_reparse_points(private_dir)?;
    std::fs::create_dir_all(private_dir)
        .map_err(|e| format!("无法创建服务私有目录 {}：{e}", private_dir.display()))?;
    ensure_tree_no_reparse_points(private_dir)?;

    ensure_not_reparse_point(seed_dir)?;
    if !seed_dir.is_dir() {
        return Err(format!("同步源目录不可用：{}", seed_dir.display()));
    }
    let mut files = Vec::new();
    for name in std::iter::once("node.key").chain(SEEDED_CONFIG_FILES.iter().copied()) {
        let src = seed_dir.join(name);
        ensure_not_reparse_point(&src)?;
        if src
            .try_exists()
            .map_err(|e| format!("检查 {} 失败：{e}", src.display()))?
        {
            if !src.is_file() {
                return Err(format!("同步源不是常规文件：{}", src.display()));
            }
            files.push((src, private_dir.join(name)));
        }
    }
    // Prepare the machine key and all configuration before changing any live file.
    crate::scm::replace_file_set(private_dir, &files, |src, dst| {
        if src.file_name() == Some(std::ffi::OsStr::new("node.key")) {
            return rewrap_node_key_to_machine(src, dst);
        }
        let bytes = std::fs::read(src).map_err(|e| format!("读取 {} 失败：{e}", src.display()))?;
        yq_core::settings::write_replaced(dst, &bytes)
            .map_err(|e| format!("写入 {} 失败：{e}", dst.display()))
    })
}

fn rewrap_node_key_to_machine(src_path: &Path, dst_path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        use yq_core::transport::keys::SecretStore;
        use yq_platform_windows::dpapi::DpapiFileStore;

        let src_store = DpapiFileStore::new(src_path.to_path_buf());
        let Some(secret_key) = src_store
            .load()
            .map_err(|e| format!("解封用户态 node.key 失败：{e}"))?
        else {
            return Ok(());
        };
        let dst_store = DpapiFileStore::new_machine(dst_path.to_path_buf());
        dst_store
            .save(&secret_key)
            .map_err(|e| format!("写入机器级 DPAPI node.key 失败：{e}"))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let bytes = std::fs::read(src_path)
            .map_err(|e| format!("读取 {} 失败：{e}", src_path.display()))?;
        yq_core::settings::write_replaced(dst_path, &bytes)
            .map_err(|e| format!("写入 {} 失败：{e}", dst_path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_code_and_control_sddl_validate_sid_and_format_protected_dacls() {
        let sddl = owner_code_sddl("S-1-5-21-100-200-300-1001").unwrap();
        assert_eq!(
            sddl,
            "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;S-1-5-21-100-200-300-1001)"
        );
        let ctrl_sddl = owner_control_sddl("S-1-5-21-100-200-300-1001").unwrap();
        assert_eq!(
            ctrl_sddl,
            "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FRFW;;;S-1-5-21-100-200-300-1001)"
        );
        assert!(owner_code_sddl("invalid").is_err());
        assert!(owner_control_sddl("S-1-5-21;inject").is_err());
        assert!(owner_code_sddl("").is_err());

        assert!(PROGRAM_DATA_ROOT_SDDL.starts_with("O:BAD:P"));
        assert!(PROGRAM_DATA_ROOT_SDDL.contains("0x1200a9;;;BU"));
        assert!(PROGRAM_FILES_BIN_SDDL.starts_with("O:BAD:P"));
        assert_eq!(
            with_protected_owner_sddl(PRIVATE_DIR_SDDL, "BA"),
            "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"
        );
        assert_eq!(
            with_protected_owner_sddl(PROGRAM_DATA_ROOT_SDDL, "SY"),
            "O:SYD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)"
        );
    }

    #[cfg(windows)]
    #[test]
    fn root_sddl_and_owner_sddl_parse_with_win32_sddl_parser() {
        use windows::Win32::Foundation::{HLOCAL, LocalFree};
        use windows::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        };
        use windows::Win32::Security::{GetSecurityDescriptorOwner, PSECURITY_DESCRIPTOR, PSID};
        use windows::core::{BOOL, PCWSTR};

        for sddl in [
            PROGRAM_DATA_ROOT_SDDL,
            PROGRAM_FILES_BIN_SDDL,
            &with_protected_owner_sddl(PRIVATE_DIR_SDDL, "SY"),
        ] {
            let wide = to_wide_nul(sddl);
            let mut sd = PSECURITY_DESCRIPTOR::default();
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    PCWSTR(wide.as_ptr()),
                    SDDL_REVISION_1,
                    &mut sd,
                    None,
                )
            }
            .unwrap_or_else(|e| panic!("SDDL `{sddl}` must parse cleanly: {e}"));
            let mut owner = PSID::default();
            let mut defaulted = BOOL(0);
            unsafe { GetSecurityDescriptorOwner(sd, &mut owner, &mut defaulted) }.unwrap();
            assert!(!owner.is_invalid() && !owner.0.is_null());
            unsafe {
                let _ = LocalFree(Some(HLOCAL(sd.0)));
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn current_user_sid_apply_sddl_and_dacl_preserving_overwrite_work_in_tempdir() {
        let sid = current_user_sid_string().unwrap();
        assert!(sid.starts_with("S-1-"), "unexpected SID: {sid}");

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("owner_control.json");
        std::fs::write(&file, b"{}").unwrap();
        // Verify real Win32 ConvertStringSecurityDescriptorToSecurityDescriptorW
        // + SetNamedSecurityInfoW accept `FRFW` owner-control SDDL and in-place
        // write_owner_control succeeds while preserving access.
        let ctrl_sddl = format!("D:P(A;;FA;;;{sid})(A;;FRFW;;;{sid})");
        apply_sddl_to_path(&file, &ctrl_sddl).unwrap();
        yq_ffi::record_owner_allow_remote(dir.path(), false).unwrap();
        assert_eq!(
            yq_ffi::read_owner_control(dir.path()).unwrap().allow_remote,
            Some(false)
        );
    }

    #[cfg(windows)]
    #[test]
    fn setup_program_data_layout_rejects_ntfs_junction_on_root_and_private() {
        use std::os::windows::process::CommandExt;

        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim_dir");
        std::fs::create_dir_all(&victim).unwrap();

        // 1. Junction at `root` itself -> must be rejected!
        let junction_root = dir.path().join("junction_root");
        let st1 = std::process::Command::new("cmd.exe")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction_root.to_string_lossy(),
                &victim.to_string_lossy(),
            ])
            .creation_flags(0x0800_0000)
            .status()
            .unwrap();
        assert!(st1.success(), "mklink /J failed");

        let sid = current_user_sid_string().unwrap();
        let err1 = setup_program_data_layout(&junction_root, Some(&sid)).unwrap_err();
        assert!(
            err1.contains("重解析点"),
            "expected reparse point rejection on root, got: {err1}"
        );
        // Clean up junction link (remove_dir deletes junction without touching target).
        std::fs::remove_dir(&junction_root).unwrap();

        // 2. Real `root`, but `root\private` pre-planted as an NTFS junction -> must be rejected!
        let real_root = dir.path().join("real_root");
        std::fs::create_dir_all(&real_root).unwrap();
        let junction_private = real_root.join("private");
        let st2 = std::process::Command::new("cmd.exe")
            .args([
                "/C",
                "mklink",
                "/J",
                &junction_private.to_string_lossy(),
                &victim.to_string_lossy(),
            ])
            .creation_flags(0x0800_0000)
            .status()
            .unwrap();
        assert!(st2.success(), "mklink /J on private failed");

        let err2 = setup_program_data_layout(&real_root, Some(&sid)).unwrap_err();
        assert!(
            err2.contains("重解析点"),
            "expected reparse point rejection on private, got: {err2}"
        );
        std::fs::remove_dir(&junction_private).unwrap();
    }

    #[test]
    fn failed_sync_does_not_leave_a_partial_private_store() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("settings.json"), b"desktop").unwrap();
        std::fs::write(src.path().join("password.json"), b"new").unwrap();
        let settings = dst.path().join("settings.json");
        std::fs::write(&settings, b"service").unwrap();
        std::fs::create_dir(dst.path().join("password.json")).unwrap();
        let error = seed_user_data(src.path(), dst.path()).unwrap_err();
        assert!(error.contains("password.json"));
        assert_eq!(std::fs::read(&settings).unwrap(), b"service");
        assert_eq!(std::fs::read_dir(dst.path()).unwrap().count(), 2);
    }

    #[test]
    fn install_preserves_a_partially_initialized_store_but_sync_can_replace_it() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("settings.json"), b"desktop").unwrap();
        std::fs::write(src.path().join("password.json"), b"new").unwrap();
        let settings = dst.path().join("settings.json");
        std::fs::write(&settings, b"service").unwrap();
        seed_new_service_store(src.path(), dst.path()).unwrap();
        assert_eq!(std::fs::read(&settings).unwrap(), b"service");
        assert!(!dst.path().join("password.json").exists());
        seed_user_data(src.path(), dst.path()).unwrap();
        assert_eq!(std::fs::read(&settings).unwrap(), b"desktop");
    }

    #[cfg(windows)]
    #[test]
    fn install_inherits_node_key_and_config_only_on_first_install() {
        use yq_core::transport::keys::SecretStore;
        use yq_platform_windows::dpapi::DpapiFileStore;

        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();

        let original = iroh::SecretKey::generate();
        DpapiFileStore::new(src.path().join("node.key"))
            .save(&original)
            .unwrap();
        std::fs::write(
            src.path().join("settings.json"),
            b"{\"shortId\":\"123456789\"}",
        )
        .unwrap();
        std::fs::write(src.path().join("password.json"), b"{\"fixed\":null}").unwrap();
        std::fs::write(src.path().join("trusted_devices.json"), b"{}").unwrap();
        std::fs::write(src.path().join("pins.json"), b"{}").unwrap();
        std::fs::write(
            src.path().join("account.json"),
            b"{\"username\":\"alice\",\"device_bound\":true}",
        )
        .unwrap();
        std::fs::write(
            src.path().join("account_peers.json"),
            b"{\"this_device_bound\":true,\"peer_endpoint_ids\":[]}",
        )
        .unwrap();

        seed_new_service_store(src.path(), dst.path()).unwrap();
        // A later desktop launch may have created a different identity.
        DpapiFileStore::new(src.path().join("node.key"))
            .save(&iroh::SecretKey::generate())
            .unwrap();
        std::fs::write(
            src.path().join("settings.json"),
            br#"{"shortId":"987654321"}"#,
        )
        .unwrap();
        seed_new_service_store(src.path(), dst.path()).unwrap();

        let loaded = DpapiFileStore::new_machine(dst.path().join("node.key"))
            .load()
            .unwrap()
            .expect("machine node.key must exist");
        assert_eq!(loaded.public(), original.public());
        assert_eq!(
            std::fs::read_to_string(dst.path().join("settings.json")).unwrap(),
            "{\"shortId\":\"123456789\"}"
        );
        assert!(dst.path().join("password.json").is_file());
        assert!(dst.path().join("trusted_devices.json").is_file());
        assert!(dst.path().join("pins.json").is_file());
        assert!(dst.path().join("account.json").is_file());
        assert!(dst.path().join("account_peers.json").is_file());
    }

    #[test]
    fn validate_sid_rejects_malformed_subauthorities() {
        assert!(validate_sid("S-1-5-21-100-200-1001").is_ok());
        assert!(validate_sid("S-1-5-18").is_ok());
        assert!(validate_sid("S-1-SSS").is_err());
        assert!(validate_sid("S-1---0").is_err());
        assert!(validate_sid("S-1-5-").is_err());
        assert!(validate_sid("S-1-5").is_err());
    }
}
