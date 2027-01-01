//! Windows `SYSTEM` unattended service coordination, read-only SCM status
//! polling, UAC `ShellExecuteExW("runas")` elevation runner, and reusable
//! headless `--agent` entrypoint for `yq-service.exe`.
//!
//! Design invariants:
//! - Read-only SCM queries (`SC_MANAGER_CONNECT` + `SERVICE_QUERY_STATUS`)
//!   work without administrator privileges and have zero side effects.
//! - When `YQdeskService` is `SERVICE_RUNNING`, GUI automatically pauses its
//!   own local `ControlledBridge` (without overwriting `settings.json`), stops
//!   competing for directory presence / LAN mDNS, and overlays live service
//!   status (`deviceId`, `deviceCode` from `owner_code.json` when readable,
//!   `beingControlled`, `networkStatus`). When the service stops, GUI resumes
//!   its portable controlled standby seamlessly.
//! - `service_status.json` and `owner_code.json` are written in-place when they
//!   already exist so explicit DACLs applied during service installation are
//!   preserved across updates.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use yq_core::auth::{RateLimitConfig, RateLimiterState};
use yq_core::settings::AuthStateFile;

use crate::auth_store::{
    FfiAuthState, generate_temp_code, has_fixed_password, list_trusted_devices,
    load_or_create_machine_node_key, recent_device_snapshots, security_from_settings,
};
use crate::controlled_host::{
    ControlledBridge, ControlledHostOptions, PromptAnswer, spawn_controlled_host_with_options,
};
use crate::state::{
    AppState, ControlledSessionSnapshot, PromptSnapshot, SecuritySnapshot, TransferItemSnapshot,
    format_auth_summary, refresh_to_mode, unix_ms_now,
};

pub const SERVICE_NAME: &str = "YQdeskService";
pub const SERVICE_DISPLAY_NAME: &str = "YQdesk 无人值守远程服务";
pub const SERVICE_DESCRIPTION: &str =
    "提供开机锁屏前远程协助与 UAC 管理员界面穿透能力（YQdesk Unattended System Service）";
pub const STATUS_FRESHNESS_MS: u64 = 5_000;

const WATCHER_POLL_INTERVAL: Duration = Duration::from_secs(1);
const AGENT_STATUS_INTERVAL: Duration = Duration::from_secs(1);
#[cfg(windows)]
const ACTION_WAIT_TIMEOUT_MS: u32 = 60_000;

fn default_true() -> bool {
    true
}

/// Zero-secret live GNB status sampled by `yq-service` every 2.5s via
/// `gnb_ctl.exe -b %ProgramData%\YQdesk\gnb\gnb.map -s --address-secure=off`
/// and published inside `service_status.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceGnbStatus {
    #[serde(default)]
    pub configuration_id: u64,
    pub binary_found: bool,
    pub wintun_found: bool,
    pub running: bool,
    pub pid: u32,
    pub wan4_port: u16,
    pub local_node_id: u64,
    pub virtual_ip: String,
    pub direct_peer_count: u32,
    pub status_message: String,
    pub status_kind: String,
    pub peers: Vec<crate::state::GnbPeerSnapshot>,
    pub updated_unix_ms: u64,
}

/// Public status file written by `yq-service --agent` to
/// `%ProgramData%\YQdesk\service_status.json`.
///
/// MUST NEVER contain any plaintext password, verification code, or key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceStatusFile {
    /// Older agents do not advertise bounded GNB discovery. Never infer it from uptime.
    #[serde(default)]
    pub bounded_gnb_probes: bool,
    pub running: bool,
    pub pid: u32,
    pub console_session_id: u32,
    pub active_desktop: String,
    pub device_id: String,
    #[serde(default = "default_true")]
    pub allow_remote: bool,
    pub being_controlled: bool,
    pub has_fixed_password: bool,
    pub network_status: String,
    pub network_status_kind: String,
    #[serde(default)]
    pub account_username: String,
    #[serde(default)]
    pub account_bound: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gnb: Option<ServiceGnbStatus>,
    pub updated_unix_ms: u64,
}

impl Default for ServiceStatusFile {
    fn default() -> Self {
        Self {
            bounded_gnb_probes: false,
            running: false,
            pid: 0,
            console_session_id: 0,
            active_desktop: String::new(),
            device_id: String::new(),
            allow_remote: true,
            being_controlled: false,
            has_fixed_password: false,
            network_status: String::new(),
            network_status_kind: String::new(),
            account_username: String::new(),
            account_bound: false,
            gnb: None,
            updated_unix_ms: 0,
        }
    }
}

/// Owner-only temporary verification code file written by `yq-service --agent`
/// to `%ProgramData%\YQdesk\owner_code.json` (protected by an explicit DACL
/// granting read access only to `SYSTEM`, `Administrators`, and `<OwnerSID>`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnerCodeFile {
    pub temp_code: String,
    pub updated_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<PromptSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_agent_pid: Option<u32>,
    // Device labels and file names must never go into the public status file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controlled: Option<OwnerControlled>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnerControlled {
    pub agent_pid: u32,
    pub session: ControlledSessionSnapshot,
    pub transfers: Vec<TransferItemSnapshot>,
}

// Status and owner metadata are read separately. Do not display a previous
// sample through a lock-screen transition or a read-only grant.
fn show_service_transfers(session: &ControlledSessionSnapshot, desktop: &str) -> bool {
    !session.read_only && !desktop.trim().is_empty() && !desktop.eq_ignore_ascii_case("Winlogon")
}

impl OwnerCodeFile {
    fn live_controlled(&self, status: &ServiceStatusFile, now: u64) -> Option<&OwnerControlled> {
        let live = self.controlled.as_ref()?;
        (status.being_controlled
            && status.allow_remote
            && status.pid != 0
            && status.pid == live.agent_pid
            && is_status_fresh(status, now)
            && self.updated_unix_ms != 0
            && now.checked_sub(self.updated_unix_ms)? <= STATUS_FRESHNESS_MS)
            .then_some(live)
    }

    fn live_prompt(&self, status: &ServiceStatusFile, now: u64) -> Option<&PromptSnapshot> {
        let prompt = self.prompt.as_ref()?;
        (status.allow_remote
            && !status.being_controlled
            && status.pid != 0
            && self.prompt_agent_pid == Some(status.pid)
            && is_status_fresh(status, now)
            && self.updated_unix_ms != 0
            && now.checked_sub(self.updated_unix_ms)? <= STATUS_FRESHNESS_MS
            && !prompt.request_id.trim().is_empty())
        .then_some(prompt)
    }
}

/// Result of a read-only Windows Service Control Manager query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScmQueryResult {
    pub supported: bool,
    pub installed: bool,
    pub running: bool,
    pub state: &'static str,
    pub pid: u32,
}

impl ScmQueryResult {
    pub fn unsupported() -> Self {
        Self {
            supported: false,
            installed: false,
            running: false,
            state: "unsupported",
            pid: 0,
        }
    }

    pub fn not_installed() -> Self {
        Self {
            supported: true,
            installed: false,
            running: false,
            state: "not_installed",
            pid: 0,
        }
    }
}

/// Management action dispatched from Flutter settings via `yq_ffi_dispatch_json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceAction {
    Install,
    Uninstall,
    Start,
    Stop,
    Sync,
}

impl ServiceAction {
    fn success_message(self) -> &'static str {
        match self {
            Self::Install => "系统服务已安装并启动",
            Self::Uninstall => "系统服务已卸载，已恢复便携模式",
            Self::Start => "系统服务已启动",
            Self::Stop => "系统服务已停止",
            Self::Sync => "当前配置已同步到系统服务",
        }
    }
}

/// Returns `%ProgramData%\YQdesk` (overridable via `YQDESK_PROGRAM_DATA` for tests).
pub fn program_data_root() -> PathBuf {
    if let Some(override_dir) = std::env::var_os("YQDESK_PROGRAM_DATA") {
        let trimmed = override_dir.to_string_lossy().trim().to_owned();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    #[cfg(windows)]
    {
        if let Some(base) = std::env::var_os("ProgramData") {
            let trimmed = base.to_string_lossy().trim().to_owned();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("YQdesk");
            }
        }
        PathBuf::from(r"C:\ProgramData\YQdesk")
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/var/lib/yqdesk")
    }
}

pub fn service_private_dir(root: &Path) -> PathBuf {
    root.join("private")
}

pub fn service_gnb_dir(root: &Path) -> PathBuf {
    root.join("gnb")
}

/// Zero-secret GNB status file at `%ProgramData%\YQdesk\gnb_status.json`
/// (kept outside the `SYSTEM`-only `gnb\` directory so unelevated GUI can read
/// it with `STATUS_FILE_SDDL`, while `gnb\gnb.map` stays `PRIVATE_DIR_SDDL`).
pub fn service_gnb_status_path(root: &Path) -> PathBuf {
    root.join("gnb_status.json")
}

pub fn service_status_path(root: &Path) -> PathBuf {
    root.join("service_status.json")
}

pub fn owner_code_path(root: &Path) -> PathBuf {
    root.join("owner_code.json")
}

/// Returns `true` when the heartbeat file reports `running == true` and its
/// timestamp is within [`STATUS_FRESHNESS_MS`] of `now_unix_ms`.
pub fn is_status_fresh(status: &ServiceStatusFile, now_unix_ms: u64) -> bool {
    // A clock rollback must not delegate to a snapshot from a previous boot.
    status.running
        && status.updated_unix_ms != 0
        && now_unix_ms
            .checked_sub(status.updated_unix_ms)
            .is_some_and(|age| age <= STATUS_FRESHNESS_MS)
}

/// Writes `bytes` in-place when `path` already exists so explicit Windows file
/// DACLs (e.g. `owner_code.json`, `owner_control.json`, and
/// `service_status.json`) are preserved instead of being replaced by
/// parent-inherited permissions on temp rename.
pub fn write_preserving_dacl(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write_in_place(path, bytes, true)
}

fn write_in_place(path: &Path, bytes: &[u8], create: bool) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        crate::service_ipc::ensure_not_reparse_point(parent)?;
    }
    crate::service_ipc::ensure_not_reparse_point(path)?;

    let mut file = match std::fs::OpenOptions::new().write(true).open(path) {
        Ok(f) => f,
        Err(e) if create && e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| format!("无法创建目录 {}：{err}", parent.display()))?;
                crate::service_ipc::ensure_not_reparse_point(parent)?;
            }
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(path)
                .map_err(|err| format!("无法打开 {}：{err}", path.display()))?
        }
        Err(e) => return Err(format!("无法打开 {}：{e}", path.display())),
    };
    file.lock()
        .map_err(|e| format!("无法锁定 {}：{e}", path.display()))?;
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("无法定位 {}：{e}", path.display()))?;
    file.set_len(0)
        .map_err(|e| format!("无法截断 {}：{e}", path.display()))?;
    file.write_all(bytes)
        .map_err(|e| format!("无法写入 {}：{e}", path.display()))?;
    file.flush()
        .map_err(|e| format!("无法刷新 {}：{e}", path.display()))?;
    Ok(())
}

pub fn write_service_status(root: &Path, status: &ServiceStatusFile) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(status)
        .map_err(|e| format!("序列化 service_status.json 失败：{e}"))?;
    write_preserving_dacl(&service_status_path(root), &json)
}

pub fn write_owner_code(root: &Path, code: &OwnerCodeFile) -> Result<(), String> {
    // Only the installer initializes a missing owner file, before applying its DACL.
    let json =
        serde_json::to_vec_pretty(code).map_err(|e| format!("序列化 owner_code.json 失败：{e}"))?;
    write_in_place(
        &owner_code_path(root),
        &json,
        code == &OwnerCodeFile::default(),
    )
}

fn publish_agent_owner_code(
    root: &Path,
    last: &mut Option<OwnerCodeFile>,
    temp_code: String,
    mut prompt: Option<PromptSnapshot>,
    controlled: Option<OwnerControlled>,
    now: u64,
) -> Result<(), String> {
    if let Some(p) = &mut prompt {
        p.trust_offered = false;
    }
    // Keep requests and active sessions fresh without rewriting an idle file.
    if last.as_ref().is_some_and(|old| {
        old.temp_code == temp_code
            && old.prompt == prompt
            && old.controlled == controlled
            && ((prompt.is_none() && controlled.is_none())
                || now
                    .checked_sub(old.updated_unix_ms)
                    .is_some_and(|age| age < 1_000))
    }) {
        return Ok(());
    }
    let next = OwnerCodeFile {
        temp_code,
        updated_unix_ms: now,
        prompt_agent_pid: prompt.as_ref().map(|_| std::process::id()),
        prompt,
        controlled,
    };
    write_owner_code(root, &next)?;
    *last = Some(next);
    Ok(())
}

fn read_json_with_retry<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let file = std::fs::File::open(path).ok()?;
    let _ = file.lock_shared();
    let mut bytes = Vec::new();
    file.take(crate::service_ipc::MAX_IPC_JSON_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > crate::service_ipc::MAX_IPC_JSON_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

pub fn read_service_status(root: &Path) -> Option<ServiceStatusFile> {
    read_json_with_retry(&service_status_path(root))
}

pub fn write_service_gnb_status(root: &Path, gnb: &ServiceGnbStatus) -> Result<(), String> {
    crate::service_ipc::ensure_not_reparse_point(root)?;
    std::fs::create_dir_all(root)
        .map_err(|e| format!("无法创建服务状态目录 {}：{e}", root.display()))?;
    crate::service_ipc::ensure_not_reparse_point(root)?;
    let status_path = service_gnb_status_path(root);
    crate::service_ipc::ensure_not_reparse_point(&status_path)?;
    let json =
        serde_json::to_vec_pretty(gnb).map_err(|e| format!("序列化 gnb_status.json 失败：{e}"))?;
    write_preserving_dacl(&status_path, &json)?;

    // Propagate into `service_status.json` under a single cross-process lock so
    // concurrent Session 1+ `--agent` heartbeats and Session 0 GNB ticks never
    // tear or clobber each other's fields.
    let svc_path = service_status_path(root);
    crate::service_ipc::ensure_not_reparse_point(&svc_path)?;
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&svc_path)
        .map_err(|e| format!("无法打开 {}：{e}", svc_path.display()))?;
    file.lock()
        .map_err(|e| format!("无法锁定 {}：{e}", svc_path.display()))?;
    let mut buf = Vec::new();
    (&file)
        .take(crate::service_ipc::MAX_IPC_JSON_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("无法读取 {}：{e}", svc_path.display()))?;
    let mut svc_status =
        if buf.is_empty() || buf.len() as u64 > crate::service_ipc::MAX_IPC_JSON_BYTES {
            ServiceStatusFile::default()
        } else {
            serde_json::from_slice::<ServiceStatusFile>(&buf).unwrap_or_default()
        };
    svc_status.gnb = Some(gnb.clone());
    if svc_status.updated_unix_ms == 0 {
        svc_status.updated_unix_ms = gnb.updated_unix_ms;
    }
    let svc_json = serde_json::to_vec_pretty(&svc_status)
        .map_err(|e| format!("序列化 service_status.json 失败：{e}"))?;
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("无法定位 {}：{e}", svc_path.display()))?;
    file.set_len(0)
        .map_err(|e| format!("无法截断 {}：{e}", svc_path.display()))?;
    file.write_all(&svc_json)
        .map_err(|e| format!("无法写入 {}：{e}", svc_path.display()))?;
    file.flush()
        .map_err(|e| format!("无法刷新 {}：{e}", svc_path.display()))?;
    Ok(())
}

pub fn read_service_gnb_status(root: &Path) -> Option<ServiceGnbStatus> {
    crate::service_ipc::ensure_not_reparse_point(root).ok()?;
    let path = service_gnb_status_path(root);
    crate::service_ipc::ensure_not_reparse_point(&path).ok()?;
    read_json_with_retry(&path).or_else(|| read_service_status(root).and_then(|s| s.gnb))
}

pub fn read_owner_code(root: &Path) -> Option<OwnerCodeFile> {
    crate::service_ipc::ensure_not_reparse_point(root).ok()?;
    let path = owner_code_path(root);
    crate::service_ipc::ensure_not_reparse_point(&path).ok()?;
    read_json_with_retry(&path)
}

/// Locates the sibling `yq-service.exe` next to the running executable
/// (`YQDESK_SERVICE_BIN` override is restricted to debug/test builds so release
/// UAC elevation cannot be redirected through inherited environment variables).
pub fn find_service_binary() -> Option<PathBuf> {
    #[cfg(any(debug_assertions, test))]
    if let Some(override_bin) = std::env::var_os("YQDESK_SERVICE_BIN") {
        let path = PathBuf::from(override_bin);
        if path.is_file() {
            return Some(path);
        }
    }
    #[cfg(windows)]
    {
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?;
        for name in ["yq-service-update.exe", "yq-service.exe"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Escapes a Windows command-line argument following `CommandLineToArgvW` rules.
pub fn quote_windows_arg(arg: &str) -> String {
    let needs_quotes = arg.is_empty()
        || arg
            .chars()
            .any(|c| matches!(c, ' ' | '\t' | '\n' | '\x0B' | '"'));
    if !needs_quotes {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            _ => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(ch);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Builds the argument string passed to `yq-service.exe` via `ShellExecuteExW`.
pub fn build_service_action_args(action: ServiceAction, data_dir: &Path) -> String {
    build_service_action_args_with_owner(action, data_dir, None)
}

/// Builds the argument string passed to `yq-service.exe` via `ShellExecuteExW`,
/// forwarding `--owner-sid <SID>` on `install` and `sync-config` so the unelevated
/// desktop user retains explicit DACL access to `owner_code.json` and
/// `owner_control.json` even when UAC elevates under a different admin account.
pub fn build_service_action_args_with_owner(
    action: ServiceAction,
    data_dir: &Path,
    owner_sid: Option<&str>,
) -> String {
    let dir_str = data_dir.to_string_lossy();
    let quoted_dir = quote_windows_arg(&dir_str);
    let sid_suffix = owner_sid
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|sid| format!(" --owner-sid {}", quote_windows_arg(sid)))
        .unwrap_or_default();
    match action {
        ServiceAction::Install => format!("install --seed-from {quoted_dir}{sid_suffix}"),
        // A pre-split helper rejects this verb instead of copying portable
        // binaries over a newer installation during a settings change.
        ServiceAction::Sync => format!("sync-config --seed-from {quoted_dir}{sid_suffix}"),
        ServiceAction::Start => "start".to_owned(),
        ServiceAction::Stop => "stop".to_owned(),
        ServiceAction::Uninstall => "uninstall".to_owned(),
    }
}

/// Queries the Windows Service Control Manager for `YQdeskService` using
/// read-only access (`SC_MANAGER_CONNECT`, `SERVICE_QUERY_STATUS`).
pub fn query_scm_service_status() -> ScmQueryResult {
    #[cfg(windows)]
    {
        use std::mem::size_of;
        use windows::Win32::Foundation::ERROR_SERVICE_DOES_NOT_EXIST;
        use windows::Win32::System::Services::{
            CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx,
            SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO, SERVICE_QUERY_STATUS, SERVICE_RUNNING,
            SERVICE_START_PENDING, SERVICE_STATUS_PROCESS, SERVICE_STOP_PENDING,
        };
        use windows::core::{PCWSTR, w};

        // SAFETY: read-only SCM handle opened and closed within this function.
        let Ok(scm) =
            (unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) })
        else {
            return ScmQueryResult::not_installed();
        };

        // SAFETY: `scm` is a valid SC_HANDLE; `svc` is closed before returning.
        let svc = match unsafe { OpenServiceW(scm, w!("YQdeskService"), SERVICE_QUERY_STATUS) } {
            Ok(svc) => svc,
            Err(err) => {
                unsafe {
                    let _ = CloseServiceHandle(scm);
                }
                if err.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() {
                    return ScmQueryResult::not_installed();
                }
                return ScmQueryResult::not_installed();
            }
        };

        let mut buf = [0u8; size_of::<SERVICE_STATUS_PROCESS>()];
        let mut needed = 0u32;
        // SAFETY: `buf` is sized to `SERVICE_STATUS_PROCESS` and `svc` is valid.
        let queried = unsafe {
            QueryServiceStatusEx(svc, SC_STATUS_PROCESS_INFO, Some(&mut buf), &mut needed)
        };
        // SAFETY: closing both handles unconditionally.
        unsafe {
            let _ = CloseServiceHandle(svc);
            let _ = CloseServiceHandle(scm);
        }

        if queried.is_err() {
            return ScmQueryResult {
                supported: true,
                installed: true,
                running: false,
                state: "stopped",
                pid: 0,
            };
        }

        // SAFETY: `QueryServiceStatusEx` populated `SERVICE_STATUS_PROCESS` in `buf`.
        let status: SERVICE_STATUS_PROCESS =
            unsafe { std::ptr::read_unaligned(buf.as_ptr().cast()) };
        let (running, state) = match status.dwCurrentState {
            s if s == SERVICE_RUNNING => (true, "running"),
            s if s == SERVICE_START_PENDING => (false, "starting"),
            s if s == SERVICE_STOP_PENDING => (false, "stopping"),
            _ => (false, "stopped"),
        };

        ScmQueryResult {
            supported: true,
            installed: true,
            running,
            state,
            pid: status.dwProcessId,
        }
    }
    #[cfg(not(windows))]
    {
        ScmQueryResult::unsupported()
    }
}

#[cfg(windows)]
fn to_wide_nul(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Runs `binary` with `args` elevated via `ShellExecuteExW("runas")`, waiting up
/// to 60 seconds for completion.
#[cfg(windows)]
fn run_elevated_service_command(binary: &Path, args: &str) -> Result<u32, String> {
    use std::mem::size_of;
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{PCWSTR, w};

    let binary_str = binary.to_string_lossy();
    let file_wide = to_wide_nul(&binary_str);
    let params_wide = to_wide_nul(args);

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file_wide.as_ptr()),
        lpParameters: PCWSTR(params_wide.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    // SAFETY: `sei` points to live NUL-terminated UTF-16 buffers for the
    // duration of `ShellExecuteExW`.
    if let Err(err) = unsafe { ShellExecuteExW(&mut sei) } {
        if err.code() == ERROR_CANCELLED.to_hresult() {
            return Err("已取消管理员授权".to_owned());
        }
        return Err(format!("启动管理员授权失败：{err}"));
    }

    if sei.hProcess.is_invalid() {
        return Err("未能获取管理员进程句柄".to_owned());
    }

    // SAFETY: `sei.hProcess` is a valid process handle returned by
    // `ShellExecuteExW` and closed unconditionally before returning.
    let wait_res = unsafe { WaitForSingleObject(sei.hProcess, ACTION_WAIT_TIMEOUT_MS) };
    let result = if wait_res == WAIT_OBJECT_0 {
        let mut exit_code = 0u32;
        match unsafe { GetExitCodeProcess(sei.hProcess, &mut exit_code) } {
            Ok(()) => Ok(exit_code),
            Err(err) => Err(format!("读取服务操作退出码失败：{err}")),
        }
    } else if wait_res == WAIT_TIMEOUT {
        Err("等待服务操作超时（60 秒）".to_owned())
    } else {
        Err("等待服务操作进程结束失败".to_owned())
    };

    unsafe {
        let _ = CloseHandle(sei.hProcess);
    }
    result
}

// The service's latest heartbeat describes that service, not a new permission
// for the GUI when it resumes. Serialize transitions with explicit user edits.
struct GuiAccess {
    choice: Option<bool>,
    pending_service_change: Option<(bool, std::time::Instant)>,
    answered_prompt: Option<String>,
}

/// One SCM/heartbeat observation drives both endpoint ownership and the
/// first UI snapshot. Owner credentials are read only when publishing it.
pub(crate) struct ServiceProbe {
    scm: ScmQueryResult,
    status: Option<ServiceStatusFile>,
    binary_found: bool,
}

impl ServiceProbe {
    pub(crate) fn read(root: &Path) -> Self {
        Self::read_with_binary(root, find_service_binary().is_some())
    }

    pub(crate) fn read_with_binary(root: &Path, binary_found: bool) -> Self {
        let scm = query_scm_service_status();
        let status = if scm.supported && scm.running {
            read_service_status(root).filter(|st| is_status_fresh(st, unix_ms_now()))
        } else {
            None
        };
        Self {
            scm,
            status,
            binary_found,
        }
    }

    pub(crate) fn delegated(&self, now: u64) -> bool {
        self.scm.supported
            && self.scm.running
            && self
                .status
                .as_ref()
                .is_some_and(|st| is_status_fresh(st, now))
    }
}

/// Coordinates GUI controlled-host delegation, 1-second SCM/status watching,
/// and UAC-elevated service lifecycle actions.
pub struct ServiceCoordinator {
    data_dir: PathBuf,
    status_root: PathBuf,
    state: Arc<AppState>,
    controlled: Arc<ControlledBridge>,
    auth_state: Arc<FfiAuthState>,
    delegated_tx: watch::Sender<bool>,
    delegated_flag: AtomicBool,
    access: Mutex<GuiAccess>,
    busy: AtomicBool,
    shutdown_tx: watch::Sender<bool>,
}

impl ServiceCoordinator {
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        rt_handle: &tokio::runtime::Handle,
        data_dir: PathBuf,
        status_root: PathBuf,
        state: Arc<AppState>,
        controlled: Arc<ControlledBridge>,
        auth_state: Arc<FfiAuthState>,
        delegated_tx: watch::Sender<bool>,
        initial_delegated: bool,
    ) -> Arc<Self> {
        let probe = ServiceProbe::read(&status_root);
        Self::spawn_with_probe(
            rt_handle,
            data_dir,
            status_root,
            state,
            controlled,
            auth_state,
            delegated_tx,
            initial_delegated,
            probe,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_with_probe(
        rt_handle: &tokio::runtime::Handle,
        data_dir: PathBuf,
        status_root: PathBuf,
        state: Arc<AppState>,
        controlled: Arc<ControlledBridge>,
        auth_state: Arc<FfiAuthState>,
        delegated_tx: watch::Sender<bool>,
        initial_delegated: bool,
        probe: ServiceProbe,
    ) -> Arc<Self> {
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let choice = {
            let s = state.lock();
            (!s.needs_access_setup).then_some(s.allow_remote)
        };
        let coord = Arc::new(Self {
            data_dir,
            status_root,
            state,
            controlled,
            auth_state,
            delegated_tx,
            delegated_flag: AtomicBool::new(initial_delegated),
            access: Mutex::new(GuiAccess {
                choice,
                pending_service_change: None,
                answered_prompt: None,
            }),
            busy: AtomicBool::new(false),
            shutdown_tx,
        });

        coord.publish_probe(probe);
        let watcher_coord = Arc::clone(&coord);
        rt_handle.spawn(async move {
            // Startup already provided the first observation, even when
            // the service is absent. Avoid waking a blocking worker twice.
            let mut ticker = tokio::time::interval_at(
                tokio::time::Instant::now() + WATCHER_POLL_INTERVAL,
                WATCHER_POLL_INTERVAL,
            );
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    _ = ticker.tick() => {}
                }
                let c = Arc::clone(&watcher_coord);
                let _ = tokio::task::spawn_blocking(move || c.refresh_once()).await;
            }
        });

        coord
    }

    pub fn is_delegated(&self) -> bool {
        self.delegated_flag.load(Ordering::Acquire)
    }

    pub fn status_root(&self) -> &Path {
        &self.status_root
    }

    pub fn answer_prompt(
        &self,
        request_id: &str,
        answer: PromptAnswer,
        trust: bool,
    ) -> Result<(), String> {
        let mut access = self
            .access
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if trust {
            return Err("系统服务只支持本次授权".to_owned());
        }
        let stale = "远程连接请求已失效，请等待新的请求";
        if !self.is_delegated()
            || request_id.trim().is_empty()
            || access.answered_prompt.as_deref() == Some(request_id)
        {
            return Err(stale.to_owned());
        }
        {
            let s = self.state.lock();
            if !s.allow_remote
                || s.prompt.as_ref().map(|p| p.request_id.as_str()) != Some(request_id)
            {
                return Err(stale.to_owned());
            }
        }
        // Re-read both files at click time. Access may have been revoked since
        // the previous UI poll, or the service may have changed agents.
        let status = read_service_status(&self.status_root)
            .filter(|st| is_status_fresh(st, unix_ms_now()))
            .ok_or_else(|| stale.to_owned())?;
        let owner = read_owner_code(&self.status_root).ok_or_else(|| stale.to_owned())?;
        if owner
            .live_prompt(&status, unix_ms_now())
            .map(|p| p.request_id.as_str())
            != Some(request_id)
        {
            return Err(stale.to_owned());
        }
        crate::service_ipc::record_owner_prompt_reply(&self.status_root, request_id, answer)?;
        access.answered_prompt = Some(request_id.to_owned());
        self.state.update(|s| {
            if s.prompt
                .as_ref()
                .is_some_and(|p| p.request_id == request_id)
            {
                s.prompt = None;
            }
        });
        Ok(())
    }

    /// Records the user's preferred GUI `allow_remote` toggle without clobbering
    /// service delegation when `YQdeskService` is active, and relays the update
    /// via `owner_control.json` when delegated.
    pub fn set_user_allow_remote(&self, enabled: bool) -> Result<(), &'static str> {
        let mut access = self
            .access
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let delegated = self.is_delegated();
        let previous = access.choice;
        // Never grant inbound access if the preference could not be persisted.
        // Revocations still take effect for this session on a failed write.
        let saved = crate::auth_store::save_allow_remote(&self.data_dir, Some(enabled)).is_ok();
        if !saved && enabled {
            return Err("无法保存远程访问设置，未开启远程协助。请检查设置文件和写入权限");
        }
        if delegated {
            if crate::service_ipc::record_owner_allow_remote(&self.status_root, enabled).is_err() {
                if enabled {
                    if crate::auth_store::save_allow_remote(&self.data_dir, previous).is_err() {
                        return Err("无法更新系统服务或还原本机设置，请立即检查两处远程访问权限");
                    }
                } else {
                    access.choice = Some(false);
                }
                return Err("无法更改系统服务的远程访问设置，请使用服务所有者账号重试");
            }
            access.pending_service_change = Some((enabled, std::time::Instant::now()));
        }
        if saved || previous.is_some() {
            access.choice = Some(enabled);
        }
        self.state.update(|s| {
            s.allow_remote = enabled;
            s.needs_access_setup = !delegated && access.choice.is_none();
            if !enabled {
                s.prompt = None;
                s.clear_controlled();
            }
        });
        if !delegated {
            self.controlled.set_allow_remote(enabled);
            if !enabled {
                self.controlled.request_disconnect();
            }
            if previous.is_none() && saved {
                self.controlled.reload_presence();
            }
        }
        if !saved {
            return Err("本次已关闭远程协助，但设置未保存。请检查文件权限，并在重启前重试");
        }
        Ok(())
    }

    /// Signals `YQdeskService` via `owner_control.json` to terminate any active
    /// incoming remote-control session immediately.
    pub fn notify_disconnect_controlled(&self) -> Result<(), &'static str> {
        if self.is_delegated() {
            // Keep the warning visible until the agent reports the end of the session.
            crate::service_ipc::record_owner_disconnect(&self.status_root)
                .map_err(|_| "无法通知系统服务断开远程连接，请使用服务所有者账号重试")?;
        }
        Ok(())
    }

    /// Signals `YQdeskService` via `owner_control.json` to update `overlay_show`.
    pub fn notify_overlay_show(&self, show: bool) {
        if self.is_delegated() {
            let _ = crate::service_ipc::record_owner_overlay_show(&self.status_root, show);
        }
    }

    /// Signals `YQdeskService` via `owner_control.json` to clear its private
    /// `account.json` & `account_peers.json` immediately on GUI logout.
    pub fn notify_account_logout(&self) {
        if self.is_delegated()
            || crate::service_ipc::owner_control_path(&self.status_root).is_file()
        {
            let _ = crate::service_ipc::record_owner_logout(&self.status_root);
        }
    }

    /// Syncs GUI account login, same-account peer keys, and auto-trust settings
    /// into `owner_control.json` without UAC whenever `owner_control.json` exists.
    pub fn notify_account_sync(&self) {
        crate::service_ipc::sync_owner_account_from_user_dir(&self.data_dir, &self.status_root);
    }

    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    /// Performs one synchronous poll of SCM, sibling binary existence,
    /// `service_status.json`, and `owner_code.json`.
    pub fn refresh_once(&self) {
        self.publish_probe(ServiceProbe::read(&self.status_root));
    }

    fn publish_probe(&self, probe: ServiceProbe) {
        // The heartbeat can expire between reading it and applying it.
        let owner_code = if probe.delegated(unix_ms_now()) {
            read_owner_code(&self.status_root)
        } else {
            None
        };
        self.apply_snapshot(
            probe.scm,
            probe.binary_found,
            probe.status,
            owner_code,
            unix_ms_now(),
        );
    }

    /// Applies an observed SCM + status snapshot onto GUI state and pauses or
    /// resumes the local `ControlledBridge` as needed. Pure with respect to
    /// external OS calls so unit tests can verify every transition deterministically.
    pub fn apply_snapshot(
        &self,
        scm: ScmQueryResult,
        binary_found: bool,
        status_file: Option<ServiceStatusFile>,
        owner_code: Option<OwnerCodeFile>,
        now_unix_ms: u64,
    ) {
        let fresh_status = status_file.filter(|st| is_status_fresh(st, now_unix_ms));
        let delegated = scm.supported && scm.running && fresh_status.is_some();
        let mut access = self
            .access
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev_delegated = self.delegated_flag.swap(delegated, Ordering::AcqRel);

        if !prev_delegated && delegated {
            // Installation can happen after desktop startup, when the
            // owner-only control channel did not yet exist.
            self.notify_account_sync();
            let _ = self.delegated_tx.send(true);
            self.controlled.set_allow_remote(false);
            self.controlled.request_disconnect();
        }

        let local_code = (prev_delegated && !delegated).then(|| self.auth_state.current_code());
        let delegated_allow = if delegated && let Some(ref st) = fresh_status {
            let eff = match access.pending_service_change {
                Some((desired, since)) => {
                    if st.allow_remote == desired || since.elapsed() > Duration::from_millis(1_500)
                    {
                        access.pending_service_change = None;
                        st.allow_remote
                    } else {
                        desired
                    }
                }
                None => st.allow_remote,
            };
            Some(eff)
        } else {
            access.pending_service_change = None;
            None
        };

        // A mutable dereference advances the UI revision. A service heartbeat
        // without a visible change must leave it untouched.
        {
            let mut s = self.state.lock();
            macro_rules! assign {
                ($field:expr, $value:expr) => {{
                    let value = $value;
                    if $field != value {
                        $field = value;
                    }
                }};
            }
            assign!(s.needs_access_setup, !delegated && access.choice.is_none());
            assign!(s.service.supported, scm.supported);
            assign!(s.service.installed, scm.installed);
            assign!(s.service.running, delegated);
            if s.service.state != scm.state {
                s.service.state = scm.state.to_owned();
            }
            assign!(s.service.binary_found, binary_found);

            if delegated && let Some(st) = fresh_status {
                let live = owner_code
                    .as_ref()
                    .and_then(|owner| owner.live_controlled(&st, now_unix_ms))
                    .filter(|_| delegated_allow == Some(true));
                assign!(s.controlled_session, live.map(|c| c.session.clone()));
                let rows = live
                    .filter(|c| show_service_transfers(&c.session, &st.active_desktop))
                    .map(|c| c.transfers.as_slice())
                    .unwrap_or_default();
                if s.controlled_transfers != rows {
                    s.controlled_transfers = rows.to_vec();
                }
                let prompt = owner_code
                    .as_ref()
                    .and_then(|owner| owner.live_prompt(&st, now_unix_ms))
                    .filter(|p| {
                        delegated_allow == Some(true)
                            && access.answered_prompt.as_deref() != Some(p.request_id.as_str())
                    })
                    .cloned()
                    .map(|mut prompt| {
                        prompt.trust_offered = false;
                        prompt
                    });
                assign!(s.prompt, prompt);
                assign!(s.service.active_desktop, st.active_desktop);
                assign!(s.service.console_session_id, st.console_session_id);
                assign!(s.service.account_username, st.account_username);
                assign!(s.service.account_bound, st.account_bound);
                if !st.device_id.is_empty() {
                    assign!(s.device_id, st.device_id);
                }
                if let Some(allow_val) = delegated_allow {
                    assign!(s.allow_remote, allow_val);
                }
                assign!(s.being_controlled, st.being_controlled);
                if !st.network_status.is_empty() {
                    let online = matches!(st.network_status_kind.as_str(), "success" | "ok");
                    assign!(s.network_status, st.network_status);
                    assign!(s.network_status_kind, st.network_status_kind);
                    assign!(s.footer_online, online);
                    let footer = if online {
                        "系统服务在线 · 守护中"
                    } else {
                        "系统服务守护中"
                    };
                    if s.footer_status != footer {
                        s.footer_status = footer.to_owned();
                    }
                }
                // Never retain an owner-only code once it becomes unreadable.
                assign!(
                    s.device_code,
                    owner_code
                        .map(|oc| oc.temp_code)
                        .filter(|c| !c.trim().is_empty())
                        .unwrap_or_default()
                );
            } else {
                assign!(s.allow_remote, access.choice.unwrap_or(false));
                assign!(s.service.active_desktop, String::new());
                assign!(s.service.console_session_id, 0);
                assign!(s.service.account_username, String::new());
                assign!(s.service.account_bound, false);
                if let Some(code) = local_code {
                    s.prompt = None;
                    s.device_code = code;
                    s.clear_controlled();
                    s.footer_online = false;
                    s.footer_status = if s.server_url.trim().is_empty() {
                        "未配置目录服务器".to_owned()
                    } else {
                        "正在恢复目录服务器连接…".to_owned()
                    };
                }
            }
        }
        if prev_delegated && !delegated {
            // Publish the GUI policy before waking its endpoint task.
            self.controlled
                .set_allow_remote(access.choice.unwrap_or(false));
            let _ = self.delegated_tx.send(false);
            self.controlled.reload_presence();
        }
    }

    /// Launches a detached worker thread that runs `yq-service.exe` with UAC
    /// elevation (`ShellExecuteExW` `"runas"`). Never blocks the caller thread.
    pub fn dispatch_action(self: &Arc<Self>, action: ServiceAction) -> Result<String, String> {
        #[cfg(not(windows))]
        {
            let _ = action;
            Err("当前平台不支持 Windows 系统服务".to_owned())
        }
        #[cfg(windows)]
        {
            if self
                .busy
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return Err("正在执行系统服务操作，请稍候".to_owned());
            }

            let Some(binary) = find_service_binary() else {
                self.busy.store(false, Ordering::Release);
                let msg = "未找到服务程序 yq-service.exe，请重新安装完整安装包".to_owned();
                self.state.update(|s| {
                    s.service.binary_found = false;
                    s.service.busy = false;
                    s.service.status_message = msg.clone();
                    s.service.status_kind = "error".to_owned();
                });
                return Err(msg);
            };

            self.state.update(|s| {
                s.service.binary_found = true;
                s.service.busy = true;
                s.service.status_message = "等待管理员授权并执行操作…".to_owned();
                s.service.status_kind = "info".to_owned();
            });

            let coord = Arc::clone(self);
            let owner_sid = crate::service_ipc::current_process_user_sid();
            let args =
                build_service_action_args_with_owner(action, &self.data_dir, owner_sid.as_deref());
            let spawned = std::thread::Builder::new()
                .name("yq-svc-action".into())
                .spawn(move || {
                    struct BusyGuard(Arc<ServiceCoordinator>);
                    impl Drop for BusyGuard {
                        fn drop(&mut self) {
                            self.0.busy.store(false, Ordering::Release);
                            self.0.state.update(|s| s.service.busy = false);
                        }
                    }
                    let _guard = BusyGuard(Arc::clone(&coord));

                    let outcome = run_elevated_service_command(&binary, &args);
                    let (msg, kind) = match outcome {
                        Ok(0) => (action.success_message().to_owned(), "ok".to_owned()),
                        Ok(code) => (
                            format!("系统服务操作失败（退出码 {code}）"),
                            "error".to_owned(),
                        ),
                        Err(err) => (err, "error".to_owned()),
                    };

                    coord.refresh_once();
                    coord.state.update(|s| {
                        s.service.status_message = msg;
                        s.service.status_kind = kind;
                    });
                });

            if let Err(err) = spawned {
                self.busy.store(false, Ordering::Release);
                let msg = format!("无法启动服务操作线程：{err}");
                self.state.update(|s| {
                    s.service.busy = false;
                    s.service.status_message = msg.clone();
                    s.service.status_kind = "error".to_owned();
                });
                return Err(msg);
            }

            Ok("已发起系统服务操作".to_owned())
        }
    }
}

/// A recent service sample proves only local readiness. Import endpoint keys
/// exclusively from the owner-only lease for the same launch, never from ctl.
fn agent_lease<'a>(
    owner: &'a crate::service_ipc::OwnerControlFile,
    spec: &crate::service_ipc::OwnerGnbSpec,
    now: u64,
) -> Option<&'a [yq_core::gnb::GnbMeshPeer]> {
    let bindings = owner.gnb_bindings.as_ref()?;
    if bindings.configuration_id != spec.configuration_id || bindings.expires_unix_ms <= now {
        return None;
    }
    match spec.mode.as_str() {
        "account" => {
            let account = owner.account_sync.as_ref()?;
            if account.username.trim().is_empty()
                || account.session_token.trim().is_empty()
                || account.expires_unix_ms != bindings.expires_unix_ms
            {
                return None;
            }
        }
        "room" => {}
        _ => return None,
    }
    let (_, routes) = yq_core::gnb::parse_and_validate_gnb_node_route(&spec.node_route).ok()?;
    if bindings.peers.is_empty()
        || bindings.peers.len() > routes.len()
        || !bindings.peers.iter().all(|p| {
            let Ok(ip) = p.virtual_ip.parse::<std::net::Ipv4Addr>() else {
                return false;
            };
            routes
                .iter()
                .any(|r| r.node_id == p.node_id && r.virtual_ip == ip)
        })
    {
        return None;
    }
    Some(&bindings.peers)
}

/// Returns whether the listening endpoint needs to refresh its advertised
/// interfaces. A change of peer keys alone takes effect via the shared state.
pub(crate) fn update_agent_network(
    state: &AppState,
    owner: Option<&crate::service_ipc::OwnerControlFile>,
    sample: Option<&ServiceGnbStatus>,
    now: u64,
) -> bool {
    let route = owner
        .and_then(|o| o.network_route_mode.as_deref())
        .map(yq_core::settings::normalize_network_route_mode);
    let live = owner.and_then(|o| {
        let spec = o.gnb.as_ref()?;
        let sample = sample
            .filter(|s| s.running && crate::gnb_host::service_sample_matches(spec, s, now))?;
        let peers = if spec.mode == "custom_conf" {
            &[][..] // no directory-provided bindings for user-supplied routes
        } else {
            agent_lease(o, spec, now)?
        };
        Some((spec, sample, peers))
    });
    let mut reload = false;
    state.update(|s| {
        if let Some(mode) = route
            && s.network_route_mode != mode
        {
            s.network_route_mode = mode.to_owned();
            reload = true;
        }
        let g = &mut s.gnb;
        if let Some((spec, sample, peers)) = live {
            reload |= !g.running
                || g.virtual_ip != sample.virtual_ip
                || g.generation != spec.configuration_id;
            if g.lease_peers.as_ref() != peers {
                g.lease_peers = peers.into();
            }
            g.enabled = true;
            g.running = true;
            g.service_managed = true;
            g.generation = spec.configuration_id;
            g.mode.clone_from(&spec.mode);
            g.virtual_ip.clone_from(&sample.virtual_ip);
            g.local_node_id = sample.local_node_id;
            g.peers.clone_from(&sample.peers);
        } else if g.running || g.enabled {
            *g = Default::default();
            reload = true;
        }
    });
    reload
}

/// Reusable headless `LocalSystem` service agent entrypoint called by
/// `yq-service.exe --agent --data-dir <ProgramData\YQdesk>`.
///
/// Reuses `yq-ffi`'s controlled host pipeline directly with machine-scoped
/// DPAPI (`DpapiFileStore::new_machine`), refreshing `service_status.json` and
/// `owner_code.json` every second and on state changes until `shutdown_rx`
/// signals `true`.
pub fn run_headless_service_agent(
    root_dir: PathBuf,
    console_session_id: u32,
    shutdown_rx: watch::Receiver<bool>,
) -> Result<(), String> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(crate::runtime::io_workers(
            std::thread::available_parallelism().map_or(2, usize::from),
            true,
        ))
        .enable_all()
        .thread_name("yq-svc-agent")
        .build()
        .map_err(|e| format!("创建服务后台 Tokio 运行时失败：{e}"))?;

    let result = rt.block_on(run_headless_service_agent_async(
        root_dir,
        console_session_id,
        shutdown_rx,
    ));
    rt.shutdown_timeout(Duration::from_secs(2));
    result
}

pub async fn run_headless_service_agent_async(
    root_dir: PathBuf,
    console_session_id: u32,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(), String> {
    let private_dir = service_private_dir(&root_dir);
    std::fs::create_dir_all(&private_dir)
        .map_err(|e| format!("无法创建服务私有目录 {}：{e}", private_dir.display()))?;

    #[cfg(windows)]
    {
        let _ = yq_platform_windows::audio_mute::recover_stale_mute(&private_dir);
        let _ = yq_platform_windows::virtual_display::recover_stale_display(&private_dir);
        let _ = yq_platform_windows::window_fit::recover_stale_window_fit(&private_dir);
    }

    let node_key = load_or_create_machine_node_key(&private_dir)?;
    let endpoint_id = node_key.key.public();

    let (mut settings, account) = crate::auth_store::load_startup_settings(&private_dir);
    let initial_ctrl = crate::service_ipc::read_owner_control(&root_dir);
    let initial_allow = initial_ctrl
        .as_ref()
        .and_then(|c| c.allow_remote)
        .unwrap_or(true);
    let initial_overlay = initial_ctrl
        .as_ref()
        .and_then(|c| c.overlay_show)
        .unwrap_or(settings.overlay_show);
    if initial_overlay != settings.overlay_show {
        let _ = crate::auth_store::save_overlay_show(&private_dir, initial_overlay);
    }
    let security = security_from_settings(&private_dir, &settings);
    let trusted_list = list_trusted_devices(&private_dir);
    let recent_list = recent_device_snapshots(&settings);

    let limiter_entries = AuthStateFile::open(&private_dir)
        .and_then(|s| s.load())
        .unwrap_or_default();
    let limiter = RateLimiterState::restore(limiter_entries, RateLimitConfig::default());
    let (temp_code, temp_record) = generate_temp_code()?;
    let auth_state = Arc::new(FfiAuthState::new(
        temp_record,
        temp_code,
        limiter,
        endpoint_id,
        unix_ms_now(),
    ));

    let device_id = settings
        .short_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_owned();

    let state = Arc::new(AppState::default());
    state.update(|s| {
        // Retain the live host and health already sampled by AppState.
        let alias = settings.device_alias.trim();
        if !alias.is_empty() {
            alias.clone_into(&mut s.device_name);
        }
        s.device_id = device_id;
        s.device_code = auth_state.current_code();
        s.allow_remote = initial_allow;
        s.clear_controlled();
        s.auth_summary = format_auth_summary(
            security.code,
            security.prompt,
            security.dual,
            security.refresh.clone(),
        );
        s.account = account;
        s.server_url = std::mem::take(&mut settings.server_url);
        s.registration_code = std::mem::take(&mut settings.registration_code);
        s.lan_discovery = settings.lan_discovery;
        s.network_route_mode =
            yq_core::settings::normalize_network_route_mode(&settings.network_route_mode)
                .to_owned();
        s.machine_alias = std::mem::take(&mut settings.device_alias);
        s.overlay_show = initial_overlay;
        s.security = SecuritySnapshot {
            auth_code: security.code,
            auth_prompt: security.prompt,
            auth_dual: security.dual,
            refresh_mode: refresh_to_mode(security.refresh),
            allow_terminal: security.allow_terminal,
            account_auto_trust: security.account_auto_trust,
            account_require_password: security.account_require_password,
            account_prompt_only: security.account_prompt_only,
            password_status: String::new(),
            trusted_devices: trusted_list,
        };
        s.recent_devices = recent_list;
    });
    // The agent loop can run indefinitely. Never keep the startup
    // settings vectors or a second owner payload across these awaits.
    drop(settings);
    update_agent_network(
        &state,
        initial_ctrl.as_ref(),
        read_service_gnb_status(&root_dir).as_ref(),
        unix_ms_now(),
    );
    crate::vdisplay_host::refresh_local_vdd(&state);

    let (_never_delegated_tx, never_delegated_rx) = watch::channel(false);
    let controlling_short_id = Arc::new(Mutex::new(None));
    let controlled = spawn_controlled_host_with_options(
        &tokio::runtime::Handle::current(),
        private_dir.clone(),
        node_key.key,
        Arc::clone(&auth_state),
        Arc::clone(&state),
        controlling_short_id,
        ControlledHostOptions {
            initial_allow_remote: initial_allow,
            spawn_overlay: initial_overlay,
            service_delegated_rx: never_delegated_rx,
            is_service_agent: true,
            console_session_id,
        },
    );

    let pid = std::process::id();
    let mut last_owner: Option<OwnerCodeFile> = None;
    let mut ctrl_tracker = crate::service_ipc::OwnerControlTracker::from_initial(
        initial_ctrl.as_ref(),
        initial_allow,
        initial_overlay,
    );
    drop(initial_ctrl);
    // Every pass processes owner commands and publishes a heartbeat. One
    // clock at the faster cadence covers both without a duplicate file write
    // every second. The first pass runs immediately, before waiting.
    let period = AGENT_STATUS_INTERVAL.min(crate::service_ipc::OWNER_CONTROL_POLL_INTERVAL);
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        let owner = crate::service_ipc::read_owner_control(&root_dir);
        if let Some(ctrl) = owner.as_ref() {
            let actions = ctrl_tracker.diff(ctrl);
            if actions.any() {
                crate::service_ipc::apply_owner_control_actions(
                    &actions,
                    &private_dir,
                    &state,
                    &controlled,
                );
            }
            if let Some(reply) = &ctrl.prompt_reply {
                let published_id = last_owner
                    .as_ref()
                    .and_then(|last| last.prompt.as_ref())
                    .filter(|_| !actions.disconnect && !actions.logout && state.lock().allow_remote)
                    .map(|p| p.request_id.as_str());
                let _ = crate::service_ipc::consume_owner_prompt_reply(
                    &root_dir,
                    reply,
                    published_id,
                    &controlled,
                );
            }
        }

        // A fresh agent heartbeat must not renew a stale or replaced GNB sample.
        let now_ms = unix_ms_now();
        let svc_gnb = owner
            .as_ref()
            .and_then(|c| c.gnb.as_ref())
            .and_then(|spec| {
                read_service_gnb_status(&root_dir)
                    .filter(|sample| crate::gnb_host::service_sample_matches(spec, sample, now_ms))
            });
        if update_agent_network(&state, owner.as_ref(), svc_gnb.as_ref(), now_ms) {
            controlled.reload_presence();
        }
        drop(owner);

        let active_desktop = current_active_desktop_name();
        let has_fixed_password = has_fixed_password(&private_dir);
        let snap = state.lock();
        let prompt = if snap.allow_remote && !snap.being_controlled {
            snap.prompt.clone()
        } else {
            None
        };
        let live = snap
            .controlled_session
            .as_ref()
            .filter(|_| snap.being_controlled && snap.allow_remote)
            .map(|session| OwnerControlled {
                agent_pid: pid,
                session: session.clone(),
                transfers: if show_service_transfers(session, &active_desktop) {
                    snap.controlled_transfers.clone()
                } else {
                    Vec::new()
                },
            });
        let status = ServiceStatusFile {
            bounded_gnb_probes: true,
            running: true,
            pid,
            console_session_id,
            active_desktop,
            device_id: snap.device_id.clone(),
            allow_remote: snap.allow_remote,
            being_controlled: snap.being_controlled,
            has_fixed_password,
            network_status: snap.network_status.clone(),
            network_status_kind: snap.network_status_kind.clone(),
            account_username: snap.account.username.clone(),
            account_bound: snap.account.this_device_bound,
            gnb: svc_gnb,
            updated_unix_ms: now_ms,
        };
        drop(snap);
        if let Err(err) = publish_agent_owner_code(
            &root_dir,
            &mut last_owner,
            auth_state.current_code(),
            prompt,
            live,
            now_ms,
        ) {
            tracing::warn!(error = %err, "写入 owner_code.json 失败");
        }
        if let Err(err) = write_service_status(&root_dir, &status) {
            tracing::warn!(error = %err, "写入 service_status.json 失败");
        }
        drop(status);

        if *shutdown_rx.borrow_and_update() {
            break;
        }
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow_and_update() {
                    break;
                }
            }
            _ = ticker.tick() => {}
        }
    }

    controlled.request_disconnect();
    controlled.shutdown();
    let _ = publish_agent_owner_code(
        &root_dir,
        &mut last_owner,
        auth_state.current_code(),
        None,
        None,
        unix_ms_now(),
    );
    if let Some(host_task) = controlled.take_host_task() {
        let _ = tokio::time::timeout(Duration::from_secs(2), host_task).await;
    }

    let snap = state.snapshot();
    let stopped = ServiceStatusFile {
        bounded_gnb_probes: false,
        running: false,
        pid,
        console_session_id,
        active_desktop: String::new(),
        device_id: snap.device_id,
        allow_remote: false,
        being_controlled: false,
        has_fixed_password: has_fixed_password(&private_dir),
        network_status: snap.network_status,
        network_status_kind: snap.network_status_kind,
        account_username: snap.account.username,
        account_bound: snap.account.this_device_bound,
        gnb: read_service_gnb_status(&root_dir),
        updated_unix_ms: unix_ms_now(),
    };
    let _ = write_service_status(&root_dir, &stopped);
    Ok(())
}

fn current_active_desktop_name() -> String {
    #[cfg(windows)]
    {
        yq_platform_windows::desktop_switch::query_input_desktop_name()
            .unwrap_or_else(yq_platform_windows::desktop_switch::last_observed_desktop)
    }
    #[cfg(not(windows))]
    {
        String::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegated_gnb_identity_tracks_live_configuration_and_owner_only_keys() {
        use crate::service_ipc::{
            OwnerAccountSync, OwnerControlFile, OwnerGnbBindings, OwnerGnbSpec, read_owner_control,
            record_owner_gnb_lease, record_owner_logout, write_owner_control,
        };
        let dir = tempfile::tempdir().unwrap();
        let spec = OwnerGnbSpec {
            enabled: true,
            configuration_id: 17,
            mode: "account".into(),
            node_id: 1001,
            virtual_ip: "10.199.0.1".into(),
            node_route: "1001|10.199.0.1|255.255.0.0,1002|10.199.0.2|255.255.0.0".into(),
            ..Default::default()
        };
        let sample = ServiceGnbStatus {
            configuration_id: 17,
            running: true,
            binary_found: true,
            wintun_found: true,
            pid: 5,
            status_kind: "ok".into(),
            local_node_id: 1001,
            virtual_ip: spec.virtual_ip.clone(),
            updated_unix_ms: 100_000,
            ..Default::default()
        };
        let owner = OwnerControlFile {
            network_route_mode: Some("auto".into()),
            account_sync: Some(OwnerAccountSync {
                username: "test".into(),
                session_token: "test".into(),
                expires_unix_ms: 200_000,
                ..Default::default()
            }),
            ..Default::default()
        };
        let peer = iroh::SecretKey::from([11; 32]).public();
        let bindings = OwnerGnbBindings {
            configuration_id: 17,
            expires_unix_ms: 200_000,
            peers: vec![yq_core::gnb::GnbMeshPeer {
                node_id: 1002,
                virtual_ip: "10.199.0.2".into(),
                public_key: peer.to_string(),
                ..Default::default()
            }],
        };
        write_owner_control(dir.path(), &owner).unwrap();
        record_owner_gnb_lease(dir.path(), &spec, Some(bindings)).unwrap();
        let owner = read_owner_control(dir.path()).unwrap();
        let state = AppState::default();
        let refresh = |ctrl: &OwnerControlFile, now| {
            update_agent_network(&state, Some(ctrl), Some(&sample), now)
        };
        assert!(refresh(&owner, 105_000));
        let snapshot = state.snapshot();
        assert_eq!(snapshot.gnb.virtual_ip, "10.199.0.1");
        assert_eq!(
            crate::gnb_host::lease_ip(&snapshot.gnb, &peer),
            Some("10.199.0.2".parse().unwrap())
        );
        assert!(
            !serde_json::to_string(&snapshot)
                .unwrap()
                .contains(&peer.to_string())
        );
        assert!(!refresh(&owner, 105_000));
        assert!(refresh(&owner, 105_001));
        assert!(state.lock().gnb.lease_peers.is_empty());
        let mut expired = sample.clone();
        expired.updated_unix_ms = 200_000;
        update_agent_network(&state, Some(&owner), Some(&expired), 200_000);
        assert!(!state.lock().gnb.running);
        let mut wrong = owner.clone();
        wrong.gnb_bindings.as_mut().unwrap().configuration_id = 999;
        refresh(&wrong, 100_000);
        assert!(!state.lock().gnb.running);
        let mut replaced = owner.clone();
        replaced.gnb_bindings.as_mut().unwrap().peers[0].virtual_ip = "10.199.0.9".into();
        refresh(&replaced, 100_000);
        assert!(!state.lock().gnb.running);
        let mut standard = owner.clone();
        standard.network_route_mode = Some("standard".into());
        refresh(&owner, 100_000);
        assert!(refresh(&standard, 100_000));
        assert_eq!(state.lock().network_route_mode, "standard");
        let logged_out = record_owner_logout(dir.path()).unwrap();
        assert!(logged_out.gnb_bindings.is_none());
        refresh(&logged_out, 100_000);
        assert!(state.lock().gnb.virtual_ip.is_empty());
        assert!(state.lock().gnb.lease_peers.is_empty());
    }

    #[test]
    fn startup_probe_must_still_be_fresh_when_published() {
        let mut probe = ServiceProbe {
            binary_found: true,
            scm: ScmQueryResult {
                supported: true,
                installed: true,
                running: true,
                state: "running",
                pid: 101,
            },
            status: Some(ServiceStatusFile {
                running: true,
                updated_unix_ms: 10_000,
                ..Default::default()
            }),
        };
        assert!(!probe.delegated(9_999));
        assert!(probe.delegated(10_000));
        assert!(probe.delegated(10_000 + STATUS_FRESHNESS_MS));
        assert!(!probe.delegated(10_001 + STATUS_FRESHNESS_MS));
        probe.scm.running = false;
        assert!(!probe.delegated(10_000));
    }

    #[test]
    fn status_and_owner_code_roundtrip_and_freshness_window() {
        let dir = tempfile::tempdir().unwrap();
        let status = ServiceStatusFile {
            bounded_gnb_probes: false,
            running: true,
            pid: 4321,
            console_session_id: 2,
            active_desktop: "Winlogon".to_owned(),
            device_id: "123456789".to_owned(),
            allow_remote: true,
            being_controlled: true,
            has_fixed_password: true,
            network_status: "已连接服务器，设备 ID：123456789".to_owned(),
            network_status_kind: "success".to_owned(),
            account_username: "alice".to_owned(),
            account_bound: true,
            gnb: None,
            updated_unix_ms: 100_000,
        };
        write_service_status(dir.path(), &status).unwrap();
        let raw_status = std::fs::read_to_string(service_status_path(dir.path())).unwrap();
        // Verify camelCase keys and zero secret fields in service_status.json.
        assert!(raw_status.contains("\"consoleSessionId\""));
        assert!(raw_status.contains("\"activeDesktop\""));
        assert!(raw_status.contains("\"accountUsername\""));
        assert!(raw_status.contains("\"accountBound\""));
        assert!(!raw_status.contains("tempCode"));
        assert!(!raw_status.contains("sessionToken"));

        let loaded = read_service_status(dir.path()).unwrap();
        assert_eq!(loaded, status);
        assert!(!is_status_fresh(&loaded, 99_999));
        assert!(is_status_fresh(&loaded, 100_000));
        assert!(is_status_fresh(&loaded, 105_000));
        assert!(!is_status_fresh(&loaded, 105_001));

        let owner = OwnerCodeFile {
            temp_code: "ABCD2345".to_owned(),
            updated_unix_ms: 100_000,
            ..Default::default()
        };
        write_owner_code(dir.path(), &OwnerCodeFile::default()).unwrap();
        write_owner_code(dir.path(), &owner).unwrap();
        let loaded_owner = read_owner_code(dir.path()).unwrap();
        assert_eq!(loaded_owner, owner);
    }

    #[test]
    fn windows_arg_quoting_handles_spaces_and_trailing_backslashes() {
        assert_eq!(quote_windows_arg(r"C:\YQdesk"), r"C:\YQdesk");
        assert_eq!(
            quote_windows_arg(r"C:\Users\Alice Smith\AppData\Local\YQdesk"),
            r#""C:\Users\Alice Smith\AppData\Local\YQdesk""#
        );
        assert_eq!(
            quote_windows_arg(r"C:\Users\Alice Smith\YQdesk\"),
            r#""C:\Users\Alice Smith\YQdesk\\""#
        );
        let args = build_service_action_args(
            ServiceAction::Install,
            Path::new(r"C:\Users\Alice Smith\YQdesk"),
        );
        assert_eq!(args, r#"install --seed-from "C:\Users\Alice Smith\YQdesk""#);
        let args_sid = build_service_action_args_with_owner(
            ServiceAction::Install,
            Path::new(r"C:\Users\Alice Smith\YQdesk"),
            Some("S-1-5-21-100-200-300-1001"),
        );
        assert_eq!(
            args_sid,
            r#"install --seed-from "C:\Users\Alice Smith\YQdesk" --owner-sid S-1-5-21-100-200-300-1001"#
        );
        assert_eq!(
            build_service_action_args(ServiceAction::Stop, Path::new(r"C:\a")),
            "stop"
        );
    }

    #[test]
    fn settings_sync_requires_a_config_only_helper() {
        let path = Path::new(r"C:\Users\Alice Smith\YQdesk");
        assert_eq!(
            build_service_action_args_with_owner(
                ServiceAction::Sync,
                path,
                Some("S-1-5-21-100-200-300-1001"),
            ),
            r#"sync-config --seed-from "C:\Users\Alice Smith\YQdesk" --owner-sid S-1-5-21-100-200-300-1001"#
        );
        assert_eq!(
            build_service_action_args(ServiceAction::Sync, path),
            r#"sync-config --seed-from "C:\Users\Alice Smith\YQdesk""#
        );
    }

    #[test]
    fn read_only_scm_query_succeeds_without_side_effects() {
        let res = query_scm_service_status();
        #[cfg(windows)]
        {
            assert!(res.supported);
            assert!(matches!(
                res.state,
                "not_installed" | "stopped" | "starting" | "running" | "stopping"
            ));
        }
        #[cfg(not(windows))]
        {
            assert!(!res.supported);
            assert_eq!(res.state, "unsupported");
        }
    }

    struct TestCoordinator {
        coord: ServiceCoordinator,
        allow_rx: watch::Receiver<bool>,
        cmd_rx: tokio::sync::mpsc::UnboundedReceiver<crate::controlled_host::ControlledCommand>,
        presence_reload_rx: watch::Receiver<u64>,
        delegated_rx: watch::Receiver<bool>,
    }

    fn test_coordinator(root: &Path) -> TestCoordinator {
        let state = Arc::new(AppState::default());
        let (allow_tx, allow_rx) = watch::channel(true);
        let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (presence_reload_tx, presence_reload_rx) = watch::channel(0u64);
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);
        let controlled = Arc::new(ControlledBridge {
            allow_tx,
            cmd_tx,
            pending_prompt: Default::default(),
            presence_reload_tx,
            shutdown_tx,
            host_task: Mutex::new(None),
            #[cfg(windows)]
            overlay: None,
        });

        let secret = iroh::SecretKey::generate();
        let (code_input, code_rec) = generate_temp_code().unwrap();
        let local_code = code_input.expose().to_owned();
        let auth_state = Arc::new(FfiAuthState::new(
            code_rec,
            code_input,
            RateLimiterState::restore(
                std::collections::BTreeMap::new(),
                RateLimitConfig::default(),
            ),
            secret.public(),
            1000,
        ));
        state.update(|s| s.device_code = local_code.clone());

        let (delegated_tx, delegated_rx) = watch::channel(false);
        let (coord_shut_tx, _coord_shut_rx) = watch::channel(false);
        let coord = ServiceCoordinator {
            data_dir: root.to_path_buf(),
            status_root: root.to_path_buf(),
            state: Arc::clone(&state),
            controlled,
            auth_state,
            delegated_tx,
            delegated_flag: AtomicBool::new(false),
            access: Mutex::new(GuiAccess {
                choice: Some(true),
                pending_service_change: None,
                answered_prompt: None,
            }),
            busy: AtomicBool::new(false),
            shutdown_tx: coord_shut_tx,
        };
        TestCoordinator {
            coord,
            allow_rx,
            cmd_rx,
            presence_reload_rx,
            delegated_rx,
        }
    }

    #[test]
    fn delegated_session_and_transfers_are_private_and_expire_together() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let fixture = test_coordinator(root);
        let coord = &fixture.coord;
        let now = unix_ms_now();
        let status = ServiceStatusFile {
            running: true,
            pid: std::process::id(),
            updated_unix_ms: now,
            being_controlled: true,
            active_desktop: "Default".into(),
            ..Default::default()
        };
        let scm = ScmQueryResult {
            supported: true,
            installed: true,
            running: true,
            state: "running",
            pid: 1,
        };
        let live = OwnerControlled {
            agent_pid: status.pid,
            session: ControlledSessionSnapshot {
                peer_label: "OnlyOwner-PC".into(),
                started_at_ms: now,
                read_only: false,
                same_account: true,
            },
            transfers: vec![TransferItemSnapshot {
                id: "42".into(),
                name: "only-owner.pdf".into(),
                size: 10,
                done_bytes: 4,
                progress: 0.4,
                ..Default::default()
            }],
        };
        let mut last = None;
        let publish = |last: &mut Option<OwnerCodeFile>, controlled| {
            publish_agent_owner_code(root, last, String::new(), None, controlled, now)
        };
        assert!(publish(&mut last, Some(live.clone())).is_err());
        write_owner_code(root, &OwnerCodeFile::default()).unwrap();
        publish(&mut last, Some(live.clone())).unwrap();
        write_service_status(root, &status).unwrap();
        let public = std::fs::read_to_string(service_status_path(root)).unwrap();
        assert!(!public.contains(&live.session.peer_label));
        assert!(!public.contains(&live.transfers[0].name));
        let owner = read_owner_code(root).unwrap();
        let apply = |st, oc| coord.apply_snapshot(scm.clone(), true, Some(st), oc, now);
        apply(status.clone(), Some(owner.clone()));
        let snap = coord.state.snapshot();
        assert_eq!(snap.controlled_session.as_ref(), Some(&live.session));
        assert_eq!(snap.controlled_transfers, live.transfers);
        let wire = serde_json::to_value(&snap).unwrap();
        assert_eq!(wire["controlledSession"]["startedAtMs"], now);
        assert_eq!(wire["controlledTransfers"][0]["doneBytes"], 4);
        let rev = coord.state.revision();
        apply(status.clone(), Some(owner.clone()));
        assert_eq!(coord.state.revision(), rev);
        let mut locked = status.clone();
        locked.active_desktop = "Winlogon".into();
        let mut view_only = owner.clone();
        view_only.controlled.as_mut().unwrap().session.read_only = true;
        for (st, oc) in [(locked, owner.clone()), (status.clone(), view_only)] {
            apply(st, Some(oc));
            let snap = coord.state.snapshot();
            assert!(snap.controlled_session.is_some());
            assert!(snap.controlled_transfers.is_empty());
            apply(status.clone(), Some(owner.clone()));
            assert_eq!(coord.state.snapshot().controlled_transfers, live.transfers);
        }
        let control_path = crate::service_ipc::owner_control_path(root);
        std::fs::write(&control_path, b"{invalid").unwrap();
        assert!(coord.notify_disconnect_controlled().is_err());
        assert!(coord.state.snapshot().being_controlled);
        std::fs::write(&control_path, b"{}").unwrap();
        coord.notify_disconnect_controlled().unwrap();
        assert_eq!(
            coord.state.snapshot().controlled_session,
            Some(live.session.clone())
        );

        let mut replacement = status.clone();
        replacement.pid += 1;
        let mut stale_owner = owner.clone();
        stale_owner.updated_unix_ms -= STATUS_FRESHNESS_MS + 1;
        for (st, oc) in [
            (status.clone(), None),
            (replacement, Some(owner.clone())),
            (status.clone(), Some(stale_owner)),
        ] {
            apply(st, oc);
            let snap = coord.state.snapshot();
            assert!(snap.being_controlled);
            assert!(snap.controlled_session.is_none());
            assert!(snap.controlled_transfers.is_empty());
            apply(status.clone(), Some(owner.clone()));
        }
        let mut ended = status.clone();
        ended.being_controlled = false;
        let mut stale = status.clone();
        stale.updated_unix_ms -= STATUS_FRESHNESS_MS + 1;
        for st in [ended, stale] {
            apply(status.clone(), Some(owner.clone()));
            apply(st, Some(owner.clone()));
            let snap = coord.state.snapshot();
            assert!(!snap.being_controlled);
            assert!(snap.controlled_session.is_none());
            assert!(snap.controlled_transfers.is_empty());
        }
        publish(&mut last, None).unwrap();
        assert!(read_owner_code(root).unwrap().controlled.is_none());
    }

    #[test]
    fn delegated_prompt_is_owner_only_fresh_and_withdrawn_on_answer_or_handoff() {
        use crate::service_ipc::{OwnerControlFile, read_owner_control, write_owner_control};

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let fixture = test_coordinator(root);
        let coord = &fixture.coord;
        let now = unix_ms_now();
        let status = ServiceStatusFile {
            running: true,
            pid: std::process::id(),
            updated_unix_ms: now,
            ..Default::default()
        };
        let scm = ScmQueryResult {
            supported: true,
            installed: true,
            running: true,
            state: "running",
            pid: 1,
        };
        let request = PromptSnapshot {
            request_id: "owner-request".into(),
            text: "仅供所有者确认".into(),
            trust_offered: true,
        };
        let mut last = None;
        let publish = |last: &mut Option<OwnerCodeFile>, prompt, time| {
            publish_agent_owner_code(root, last, "CODE".into(), prompt, None, time)
        };
        // Never create a secret-bearing file without the installer-applied DACL.
        assert!(publish(&mut last, Some(request.clone()), now).is_err());
        write_owner_code(root, &OwnerCodeFile::default()).unwrap();
        write_owner_control(root, &OwnerControlFile::default()).unwrap();
        write_service_status(root, &status).unwrap();
        publish(&mut last, Some(request.clone()), now).unwrap();
        let owner = read_owner_code(root).unwrap();
        assert!(!owner.prompt.as_ref().unwrap().trust_offered);
        let public = std::fs::read_to_string(service_status_path(root)).unwrap();
        assert!(!public.contains(&request.text));
        assert!(!public.contains(&request.request_id));
        assert!(!public.contains("prompt"));

        let apply = |owner| {
            coord.apply_snapshot(scm.clone(), true, Some(status.clone()), owner, now);
        };
        coord.state.update(|s| s.prompt = Some(request.clone()));
        apply(None);
        assert!(coord.state.snapshot().prompt.is_none());
        for invalid in [
            OwnerCodeFile {
                updated_unix_ms: now - STATUS_FRESHNESS_MS - 1,
                ..owner.clone()
            },
            OwnerCodeFile {
                updated_unix_ms: now + 1,
                ..owner.clone()
            },
            OwnerCodeFile {
                prompt_agent_pid: Some(status.pid + 1),
                ..owner.clone()
            },
        ] {
            apply(Some(invalid));
            assert!(coord.state.snapshot().prompt.is_none());
        }
        apply(Some(owner.clone()));
        assert_eq!(coord.state.snapshot().prompt, owner.prompt);
        assert!(
            coord
                .answer_prompt("wrong", PromptAnswer::Control, false)
                .is_err()
        );
        assert!(
            coord
                .answer_prompt(&request.request_id, PromptAnswer::Control, true)
                .is_err()
        );
        assert!(read_owner_control(root).unwrap().prompt_reply.is_none());
        // The agent may withdraw the request before the next GUI tick.
        publish(&mut last, None, now).unwrap();
        assert!(
            coord
                .answer_prompt(&request.request_id, PromptAnswer::Control, false)
                .is_err()
        );
        apply(read_owner_code(root));
        assert!(coord.state.snapshot().prompt.is_none());
        let next = PromptSnapshot {
            request_id: "second".into(),
            ..request
        };
        publish(&mut last, Some(next.clone()), now).unwrap();
        apply(read_owner_code(root));
        coord
            .answer_prompt("second", PromptAnswer::View, false)
            .unwrap();
        assert_eq!(
            read_owner_control(root)
                .unwrap()
                .prompt_reply
                .unwrap()
                .answer,
            PromptAnswer::View
        );
        apply(read_owner_code(root));
        assert!(coord.state.snapshot().prompt.is_none());
        assert!(
            coord
                .answer_prompt("second", PromptAnswer::Control, false)
                .is_err()
        );

        let third = PromptSnapshot {
            request_id: "third".into(),
            ..next
        };
        publish(&mut last, Some(third.clone()), now).unwrap();
        apply(read_owner_code(root));
        assert!(coord.state.snapshot().prompt.is_some());
        coord.apply_snapshot(scm, true, None, read_owner_code(root), now);
        assert!(coord.state.snapshot().prompt.is_none());
        assert!(
            coord
                .answer_prompt("third", PromptAnswer::View, false)
                .is_err()
        );
        // A later non-delegated heartbeat must leave a new local prompt alone.
        coord.state.update(|s| s.prompt = Some(third.clone()));
        coord.apply_snapshot(ScmQueryResult::unsupported(), false, None, None, now);
        assert_eq!(coord.state.snapshot().prompt, Some(third));
    }

    #[test]
    fn coordinator_pauses_gui_when_service_running_and_resumes_when_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let TestCoordinator {
            coord,
            allow_rx,
            mut cmd_rx,
            mut presence_reload_rx,
            delegated_rx,
        } = test_coordinator(dir.path());
        let state = &coord.state;
        let local_code = coord.auth_state.current_code();

        // Transition 1: service starts running -> GUI pauses local ControlledBridge
        // and overlays service status + owner code.
        let running_scm = ScmQueryResult {
            supported: true,
            installed: true,
            running: true,
            state: "running",
            pid: 9001,
        };
        let fresh_status = ServiceStatusFile {
            bounded_gnb_probes: false,
            running: true,
            pid: 9001,
            console_session_id: 1,
            active_desktop: "Winlogon".to_owned(),
            device_id: "987654321".to_owned(),
            allow_remote: true,
            being_controlled: true,
            has_fixed_password: true,
            network_status: "已连接服务器，设备 ID：987654321".to_owned(),
            network_status_kind: "success".to_owned(),
            account_username: String::new(),
            account_bound: false,
            gnb: None,
            updated_unix_ms: 50_000,
        };
        let owner_code = OwnerCodeFile {
            temp_code: "SVCCODE9".to_owned(),
            updated_unix_ms: 50_000,
            ..Default::default()
        };
        coord.apply_snapshot(
            running_scm.clone(),
            true,
            Some(fresh_status.clone()),
            Some(owner_code.clone()),
            51_000,
        );
        let revision = state.revision();
        coord.apply_snapshot(
            running_scm.clone(),
            true,
            Some(fresh_status.clone()),
            Some(owner_code),
            51_001,
        );
        assert_eq!(state.revision(), revision, "unchanged service heartbeat");

        assert!(*delegated_rx.borrow());
        assert!(!*allow_rx.borrow(), "GUI controlled bridge must pause");
        assert!(
            cmd_rx.try_recv().is_ok(),
            "active GUI controlled session must disconnect"
        );
        let snap = state.snapshot();
        assert!(snap.service.running);
        assert_eq!(snap.service.state, "running");
        assert_eq!(snap.service.active_desktop, "Winlogon");
        assert_eq!(snap.service.console_session_id, 1);
        assert_eq!(snap.device_id, "987654321");
        assert_eq!(snap.device_code, "SVCCODE9");
        assert!(snap.being_controlled);
        assert!(snap.footer_online);

        // Legacy service_status.json without allowRemote defaults allow_remote to true.
        let legacy_status: ServiceStatusFile = serde_json::from_str(
            r#"{"running":true,"pid":1,"consoleSessionId":1,"activeDesktop":"Default","deviceId":"111222333","beingControlled":false,"hasFixedPassword":false,"networkStatus":"","networkStatusKind":"","updatedUnixMs":1000}"#,
        )
        .unwrap();
        assert!(legacy_status.allow_remote);

        // Transition 1b: unreadable owner_code.json clears device_code so UI
        // prompts using fixed password instead of leaking stale GUI code, and
        // st.allow_remote == false propagates into AppState.allow_remote!
        let mut status_disallowed = fresh_status.clone();
        status_disallowed.allow_remote = false;
        coord.apply_snapshot(
            running_scm.clone(),
            true,
            Some(status_disallowed),
            None,
            52_000,
        );
        assert_eq!(state.snapshot().device_code, "");
        assert!(!state.snapshot().allow_remote);
        coord.set_user_allow_remote(true).unwrap();

        // Transition 1c: SCM still reports SERVICE_RUNNING, but agent heartbeat
        // is stale (> STATUS_FRESHNESS_MS) -> must exit delegation, restore GUI
        // ControlledBridge & local_code, clear stale footer_online, and report
        // service.running == false while preserving service.state == "running".
        let stale_owner = OwnerCodeFile {
            temp_code: "STALE999".to_owned(),
            updated_unix_ms: 50_000,
            ..Default::default()
        };
        coord.apply_snapshot(
            running_scm.clone(),
            true,
            Some(fresh_status.clone()),
            Some(stale_owner),
            50_000 + STATUS_FRESHNESS_MS + 1,
        );
        assert!(
            !*delegated_rx.borrow(),
            "stale heartbeat must exit service delegation"
        );
        assert!(
            *allow_rx.borrow(),
            "GUI controlled bridge must resume when agent heartbeat expires"
        );
        let reload_after_stale = *presence_reload_rx.borrow_and_update();
        assert!(
            reload_after_stale > 0,
            "GUI presence supervisor must reload on stale-heartbeat fallback"
        );
        let snap_stale = state.snapshot();
        assert!(!snap_stale.service.running);
        assert_eq!(snap_stale.service.state, "running");
        assert!(snap_stale.service.active_desktop.is_empty());
        assert_eq!(snap_stale.device_code, local_code);
        assert!(!snap_stale.being_controlled);
        assert!(!snap_stale.footer_online);
        assert_ne!(snap_stale.footer_status, "系统服务在线 · 守护中");

        // Transition 2: service recovers with a fresh heartbeat, user disables
        // allow_remote while delegated, then service stops -> GUI must preserve
        // user's `allow_remote == false` preference upon resuming.
        let recovered_status = ServiceStatusFile {
            updated_unix_ms: 60_000,
            ..fresh_status
        };
        coord.apply_snapshot(
            running_scm.clone(),
            true,
            Some(recovered_status.clone()),
            Some(OwnerCodeFile {
                temp_code: "FRESH123".to_owned(),
                updated_unix_ms: 60_000,
                ..Default::default()
            }),
            61_000,
        );
        assert!(*delegated_rx.borrow());
        assert_eq!(state.snapshot().device_code, "FRESH123");

        coord.set_user_allow_remote(false).unwrap();
        assert!(!state.snapshot().allow_remote);
        assert!(!*allow_rx.borrow());
        // Delegated GUI actions also write owner_control.json for YQdeskService!
        coord.notify_overlay_show(false);
        coord.notify_disconnect_controlled().unwrap();
        coord.notify_account_logout();
        let owner_ctrl = crate::service_ipc::read_owner_control(dir.path()).unwrap();
        assert_eq!(owner_ctrl.allow_remote, Some(false));
        assert_eq!(owner_ctrl.overlay_show, Some(false));
        assert_eq!(owner_ctrl.disconnect_seq, 1);
        assert_eq!(owner_ctrl.logout_seq, 1);

        let stopped_scm = ScmQueryResult {
            supported: true,
            installed: true,
            running: false,
            state: "stopped",
            pid: 0,
        };
        coord.apply_snapshot(stopped_scm.clone(), true, None, None, 65_000);

        assert!(!*delegated_rx.borrow());
        assert!(
            !*allow_rx.borrow(),
            "user allow_remote=false preference must be preserved on resume"
        );
        assert!(
            *presence_reload_rx.borrow_and_update() > reload_after_stale,
            "GUI presence supervisor must reload on service stop"
        );
        let snap_after = state.snapshot();
        assert!(!snap_after.service.running);
        assert_eq!(snap_after.service.state, "stopped");
        assert!(!snap_after.allow_remote);
        assert_eq!(snap_after.device_code, local_code);
        assert!(!snap_after.being_controlled);
        assert!(!snap_after.footer_online);

        // A service with a different policy must not silently enable the GUI
        // after the user explicitly disabled it.
        coord.apply_snapshot(running_scm, true, Some(recovered_status), None, 61_000);
        assert!(state.snapshot().allow_remote);
        assert!(!state.snapshot().needs_access_setup);
        coord.apply_snapshot(stopped_scm, true, None, None, 65_000);
        assert!(!state.snapshot().allow_remote);
        assert!(!*allow_rx.borrow());

        // Denying access takes effect immediately, even on a storage error.
        coord.set_user_allow_remote(true).unwrap();
        assert!(*allow_rx.borrow());
        std::fs::write(dir.path().join("settings.json"), b"broken").unwrap();
        assert!(coord.set_user_allow_remote(false).is_err());
        assert!(!*allow_rx.borrow());
        assert!(!state.snapshot().allow_remote);
        assert!(coord.set_user_allow_remote(true).is_err());
        assert!(!*allow_rx.borrow());
    }
}
