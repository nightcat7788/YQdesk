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

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use yq_core::auth::{RateLimitConfig, RateLimiterState};
use yq_core::settings::{AuthStateFile, SettingsStore};

use crate::auth_store::{
    FfiAuthState, generate_temp_code, has_fixed_password, list_trusted_devices,
    load_or_create_machine_node_key, load_security, recent_device_snapshots,
};
use crate::controlled_host::{
    ControlledBridge, ControlledHostOptions, spawn_controlled_host_with_options,
};
use crate::state::{
    AppState, SecuritySnapshot, format_auth_summary, local_host_name, refresh_to_mode, unix_ms_now,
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

/// Public status file written by `yq-service --agent` to
/// `%ProgramData%\YQdesk\service_status.json`.
///
/// MUST NEVER contain any plaintext password, verification code, or key.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceStatusFile {
    pub running: bool,
    pub pid: u32,
    pub console_session_id: u32,
    pub active_desktop: String,
    pub device_id: String,
    pub allow_remote: bool,
    pub being_controlled: bool,
    pub has_fixed_password: bool,
    pub network_status: String,
    pub network_status_kind: String,
    #[serde(default)]
    pub account_username: String,
    #[serde(default)]
    pub account_bound: bool,
    pub updated_unix_ms: u64,
}

/// Owner-only temporary verification code file written by `yq-service --agent`
/// to `%ProgramData%\YQdesk\owner_code.json` (protected by an explicit DACL
/// granting read access only to `SYSTEM`, `Administrators`, and `<OwnerSID>`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnerCodeFile {
    pub temp_code: String,
    pub updated_unix_ms: u64,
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

pub fn service_status_path(root: &Path) -> PathBuf {
    root.join("service_status.json")
}

pub fn owner_code_path(root: &Path) -> PathBuf {
    root.join("owner_code.json")
}

/// Returns `true` when the heartbeat file reports `running == true` and its
/// timestamp is within [`STATUS_FRESHNESS_MS`] of `now_unix_ms`.
pub fn is_status_fresh(status: &ServiceStatusFile, now_unix_ms: u64) -> bool {
    status.running && now_unix_ms.saturating_sub(status.updated_unix_ms) <= STATUS_FRESHNESS_MS
}

/// Writes `bytes` in-place when `path` already exists so explicit Windows file
/// DACLs (e.g. `owner_code.json` and `service_status.json`) are preserved
/// instead of being replaced by parent-inherited permissions on temp rename.
pub fn write_preserving_dacl(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("无法创建目录 {}：{e}", parent.display()))?;
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .map_err(|e| format!("无法打开 {}：{e}", path.display()))?;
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
    let json =
        serde_json::to_vec_pretty(code).map_err(|e| format!("序列化 owner_code.json 失败：{e}"))?;
    write_preserving_dacl(&owner_code_path(root), &json)
}

fn read_json_with_retry<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    for attempt in 0..2 {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(_) => return None,
        };
        if let Ok(parsed) = serde_json::from_slice(&bytes) {
            return Some(parsed);
        }
        if attempt == 0 {
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    None
}

pub fn read_service_status(root: &Path) -> Option<ServiceStatusFile> {
    read_json_with_retry(&service_status_path(root))
}

pub fn read_owner_code(root: &Path) -> Option<OwnerCodeFile> {
    read_json_with_retry(&owner_code_path(root))
}

/// Locates the sibling `yq-service.exe` next to the running executable (or via
/// `YQDESK_SERVICE_BIN` override).
pub fn find_service_binary() -> Option<PathBuf> {
    if let Some(override_bin) = std::env::var_os("YQDESK_SERVICE_BIN") {
        let path = PathBuf::from(override_bin);
        if path.is_file() {
            return Some(path);
        }
    }
    #[cfg(windows)]
    {
        let exe = std::env::current_exe().ok()?;
        let candidate = exe.parent()?.join("yq-service.exe");
        if candidate.is_file() {
            return Some(candidate);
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
    let dir_str = data_dir.to_string_lossy();
    let quoted_dir = quote_windows_arg(&dir_str);
    match action {
        ServiceAction::Install => format!("install --seed-from {quoted_dir}"),
        ServiceAction::Sync => format!("sync --seed-from {quoted_dir}"),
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
    user_allow_remote: AtomicBool,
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
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let coord = Arc::new(Self {
            data_dir,
            status_root,
            state,
            controlled,
            auth_state,
            delegated_tx,
            delegated_flag: AtomicBool::new(initial_delegated),
            user_allow_remote: AtomicBool::new(true),
            busy: AtomicBool::new(false),
            shutdown_tx,
        });

        let watcher_coord = Arc::clone(&coord);
        rt_handle.spawn(async move {
            let mut ticker = tokio::time::interval(WATCHER_POLL_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                let c = Arc::clone(&watcher_coord);
                let _ = tokio::task::spawn_blocking(move || c.refresh_once()).await;
                tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    _ = ticker.tick() => {}
                }
            }
        });

        coord
    }

    /// Records the user's preferred GUI `allow_remote` toggle without clobbering
    /// service delegation when `YQdeskService` is active.
    pub fn set_user_allow_remote(&self, enabled: bool) {
        self.user_allow_remote.store(enabled, Ordering::Release);
        self.state.update(|s| s.allow_remote = enabled);
        if !self.delegated_flag.load(Ordering::Acquire) {
            self.controlled.set_allow_remote(enabled);
        }
    }

    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }

    /// Performs one synchronous poll of SCM, sibling binary existence,
    /// `service_status.json`, and `owner_code.json`.
    pub fn refresh_once(&self) {
        let scm = query_scm_service_status();
        let binary_found = find_service_binary().is_some();
        let status_file = read_service_status(&self.status_root);
        let owner_code = read_owner_code(&self.status_root);
        self.apply_snapshot(scm, binary_found, status_file, owner_code, unix_ms_now());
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
        let prev_delegated = self.delegated_flag.swap(delegated, Ordering::AcqRel);

        if !prev_delegated && delegated {
            let _ = self.delegated_tx.send(true);
            self.controlled.set_allow_remote(false);
            self.controlled.request_disconnect();
        } else if prev_delegated && !delegated {
            let _ = self.delegated_tx.send(false);
            let restore_allow = self.user_allow_remote.load(Ordering::Acquire);
            self.controlled.set_allow_remote(restore_allow);
            self.controlled.reload_presence();
        }

        let local_code = self.auth_state.current_code();

        self.state.update(|s| {
            s.service.supported = scm.supported;
            s.service.installed = scm.installed;
            s.service.running = delegated;
            s.service.state = scm.state.to_owned();
            s.service.binary_found = binary_found;

            if delegated && let Some(ref st) = fresh_status {
                s.service.active_desktop = st.active_desktop.clone();
                s.service.console_session_id = st.console_session_id;
                if !st.device_id.is_empty() {
                    s.device_id = st.device_id.clone();
                }
                s.being_controlled = st.being_controlled;
                if !st.network_status.is_empty() {
                    s.network_status = st.network_status.clone();
                    s.network_status_kind = st.network_status_kind.clone();
                    let online =
                        st.network_status_kind == "success" || st.network_status_kind == "ok";
                    s.footer_online = online;
                    s.footer_status = if online {
                        "系统服务在线 · 守护中".to_owned()
                    } else {
                        "系统服务守护中".to_owned()
                    };
                }

                // Owner-only code: show service's temporary code if readable,
                // otherwise leave blank so UI hints using fixed password.
                s.device_code = owner_code
                    .map(|oc| oc.temp_code)
                    .filter(|c| !c.trim().is_empty())
                    .unwrap_or_default();
            } else {
                s.service.active_desktop.clear();
                s.service.console_session_id = 0;
                if prev_delegated {
                    s.device_code = local_code;
                    s.being_controlled = false;
                    s.footer_online = false;
                    s.footer_status = if s.server_url.trim().is_empty() {
                        "未配置目录服务器".to_owned()
                    } else {
                        "正在恢复目录服务器连接…".to_owned()
                    };
                }
            }
        });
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
            let args = build_service_action_args(action, &self.data_dir);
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

    let node_key = load_or_create_machine_node_key(&private_dir)?;
    let endpoint_id = node_key.key.public();

    let settings = SettingsStore::open(&private_dir)
        .and_then(|s| s.load())
        .unwrap_or_default();
    let security = load_security(&private_dir);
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

    let device_name = if settings.device_alias.trim().is_empty() {
        local_host_name()
    } else {
        settings.device_alias.trim().to_owned()
    };
    let device_id = settings
        .short_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_owned();

    let state = Arc::new(AppState::default());
    state.update(|s| {
        s.device_name = device_name;
        s.device_id = device_id;
        s.device_code = auth_state.current_code();
        s.allow_remote = true;
        s.being_controlled = false;
        s.auth_summary = format_auth_summary(
            security.code,
            security.prompt,
            security.dual,
            security.refresh.clone(),
        );
        s.server_url = settings.server_url.clone();
        s.registration_code = settings.registration_code.clone();
        s.lan_discovery = settings.lan_discovery;
        s.machine_alias = settings.device_alias.clone();
        s.overlay_show = false;
        s.security = SecuritySnapshot {
            auth_code: security.code,
            auth_prompt: security.prompt,
            auth_dual: security.dual,
            refresh_mode: refresh_to_mode(security.refresh),
            allow_terminal: security.allow_terminal,
            account_auto_trust: security.account_auto_trust,
            account_require_password: security.account_require_password,
            password_status: String::new(),
            trusted_devices: trusted_list,
        };
        s.recent_devices = recent_list;
    });
    crate::account_host::sync_account_state_from_disk(&private_dir, &state);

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
            initial_allow_remote: true,
            spawn_overlay: false,
            service_delegated_rx: never_delegated_rx,
        },
    );

    let pid = std::process::id();
    let mut last_written_code = String::new();
    let mut ticker = tokio::time::interval(AGENT_STATUS_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        let now_ms = unix_ms_now();
        let active_desktop = current_active_desktop_name();
        let snap = state.snapshot();
        let status = ServiceStatusFile {
            running: true,
            pid,
            console_session_id,
            active_desktop,
            device_id: snap.device_id,
            allow_remote: snap.allow_remote,
            being_controlled: snap.being_controlled,
            has_fixed_password: has_fixed_password(&private_dir),
            network_status: snap.network_status,
            network_status_kind: snap.network_status_kind,
            account_username: snap.account.username,
            account_bound: snap.account.this_device_bound,
            updated_unix_ms: now_ms,
        };
        if let Err(err) = write_service_status(&root_dir, &status) {
            tracing::warn!(error = %err, "写入 service_status.json 失败");
        }

        let current_code = auth_state.current_code();
        if current_code != last_written_code {
            let owner_code = OwnerCodeFile {
                temp_code: current_code.clone(),
                updated_unix_ms: now_ms,
            };
            if let Err(err) = write_owner_code(&root_dir, &owner_code) {
                tracing::warn!(error = %err, "写入 owner_code.json 失败");
            } else {
                last_written_code = current_code;
            }
        }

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
    if let Some(host_task) = controlled.take_host_task() {
        let _ = tokio::time::timeout(Duration::from_secs(2), host_task).await;
    }

    let snap = state.snapshot();
    let stopped = ServiceStatusFile {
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
    fn status_and_owner_code_roundtrip_and_freshness_window() {
        let dir = tempfile::tempdir().unwrap();
        let status = ServiceStatusFile {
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
        assert!(is_status_fresh(&loaded, 100_000));
        assert!(is_status_fresh(&loaded, 105_000));
        assert!(!is_status_fresh(&loaded, 105_001));

        let owner = OwnerCodeFile {
            temp_code: "ABCD2345".to_owned(),
            updated_unix_ms: 100_000,
        };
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
        assert_eq!(
            build_service_action_args(ServiceAction::Stop, Path::new(r"C:\a")),
            "stop"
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

    #[test]
    fn coordinator_pauses_gui_when_service_running_and_resumes_when_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::default());
        let (allow_tx, allow_rx) = watch::channel(true);
        let (cmd_tx, mut cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (prompt_tx, _prompt_rx) = tokio::sync::mpsc::channel(1);
        let (presence_reload_tx, mut presence_reload_rx) = watch::channel(0u64);
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);
        let controlled = Arc::new(ControlledBridge {
            allow_tx,
            cmd_tx,
            prompt_tx,
            prompt_trust: Arc::new(AtomicBool::new(false)),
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
            data_dir: dir.path().to_path_buf(),
            status_root: dir.path().to_path_buf(),
            state: Arc::clone(&state),
            controlled,
            auth_state,
            delegated_tx,
            delegated_flag: AtomicBool::new(false),
            user_allow_remote: AtomicBool::new(true),
            busy: AtomicBool::new(false),
            shutdown_tx: coord_shut_tx,
        };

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
            updated_unix_ms: 50_000,
        };
        let owner_code = OwnerCodeFile {
            temp_code: "SVCCODE9".to_owned(),
            updated_unix_ms: 50_000,
        };
        coord.apply_snapshot(
            running_scm.clone(),
            true,
            Some(fresh_status.clone()),
            Some(owner_code),
            51_000,
        );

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

        // Transition 1b: unreadable owner_code.json clears device_code so UI
        // prompts using fixed password instead of leaking stale GUI code.
        coord.apply_snapshot(
            running_scm.clone(),
            true,
            Some(fresh_status.clone()),
            None,
            52_000,
        );
        assert_eq!(state.snapshot().device_code, "");

        // Transition 1c: SCM still reports SERVICE_RUNNING, but agent heartbeat
        // is stale (> STATUS_FRESHNESS_MS) -> must exit delegation, restore GUI
        // ControlledBridge & local_code, clear stale footer_online, and report
        // service.running == false while preserving service.state == "running".
        let stale_owner = OwnerCodeFile {
            temp_code: "STALE999".to_owned(),
            updated_unix_ms: 50_000,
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
            running_scm,
            true,
            Some(recovered_status),
            Some(OwnerCodeFile {
                temp_code: "FRESH123".to_owned(),
                updated_unix_ms: 60_000,
            }),
            61_000,
        );
        assert!(*delegated_rx.borrow());
        assert_eq!(state.snapshot().device_code, "FRESH123");

        coord.set_user_allow_remote(false);
        assert!(!state.snapshot().allow_remote);
        assert!(!*allow_rx.borrow());

        let stopped_scm = ScmQueryResult {
            supported: true,
            installed: true,
            running: false,
            state: "stopped",
            pid: 0,
        };
        coord.apply_snapshot(stopped_scm, true, None, None, 65_000);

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
    }
}
