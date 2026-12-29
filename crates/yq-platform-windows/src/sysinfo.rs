//! Lightweight local hardware health summary sampling (`GlobalMemoryStatusEx`,
//! `GetDiskFreeSpaceExW`, `GetTickCount64`), current-process user SID query,
//! and Windows `SYSTEM` service lock-screen gate + logged-in desktop user
//! token de-escalation (`WTSQueryUserToken` -> `DuplicateTokenEx` ->
//! `CreateEnvironmentBlock` -> `CreateProcessAsUserW`).
//!
//! Handle safety invariants:
//! - Every Win32 `HANDLE` (`WTSQueryUserToken`, `DuplicateTokenEx`, `CreatePipe`,
//!   `CreateProcessAsUserW`) is wrapped immediately in [`OwnedHandle`] so every
//!   success and error path calls `CloseHandle` with zero kernel handle leaks.
//! - Every environment block from `CreateEnvironmentBlock` is wrapped in
//!   [`EnvBlockGuard`] so `DestroyEnvironmentBlock` always runs.
//! - Parent-side anonymous pipe handles immediately clear `HANDLE_FLAG_INHERIT`
//!   via `SetHandleInformation`, and child-side pipe handles are closed in the
//!   parent right after `CreateProcessAsUserW` so reader threads never deadlock
//!   waiting for EOF.

use std::ffi::{OsStr, c_void};
use std::fs::File;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{FromRawHandle, RawHandle};
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, HLOCAL, LocalFree,
    SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{
    DuplicateTokenEx, GetTokenInformation, ImpersonateLoggedOnUser, RevertToSelf,
    SECURITY_ATTRIBUTES, SecurityImpersonation, TOKEN_ALL_ACCESS, TOKEN_QUERY, TOKEN_USER,
    TokenPrimary, TokenUser,
};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::RemoteDesktop::WTSQueryUserToken;
use windows::Win32::System::SystemInformation::{
    GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, GetCurrentProcess,
    GetExitCodeProcess, OpenProcessToken, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
    TerminateProcess, WaitForSingleObject,
};
use windows::Win32::UI::Shell::GetUserProfileDirectoryW;
use windows::core::{BOOL, PCWSTR, PWSTR};

use yq_core::protocol::clamp_health_summary;

const GIB: u64 = 1024 * 1024 * 1024;
const HALF_GIB: u64 = GIB / 2;
const NO_ACTIVE_CONSOLE_SESSION: u32 = 0xFFFF_FFFF;

/// Mandatory refusal message when `yq-service --agent` is on the `Winlogon`
/// secure/lock desktop or no interactive user is logged into the console session.
pub const SERVICE_LOCKED_REFUSAL_MSG: &str =
    "当前处于 Windows 锁屏或未登录状态，已保护锁定终端与文件访问，请先在桌面登录";

fn to_wide_nul(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// RAII Win32 `HANDLE` guard calling `CloseHandle` on drop.
pub struct OwnedHandle(HANDLE);

// SAFETY: Win32 kernel process/token/pipe handles are thread-safe OS objects.
unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

impl OwnedHandle {
    pub fn new(handle: HANDLE) -> Option<Self> {
        if handle.is_invalid() || handle.0.is_null() {
            None
        } else {
            Some(Self(handle))
        }
    }

    pub fn raw(&self) -> HANDLE {
        self.0
    }

    fn into_raw_handle(mut self) -> RawHandle {
        let raw = self.0.0;
        self.0 = HANDLE::default();
        raw
    }
}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            // SAFETY: `self.0` is an owned Win32 kernel handle not yet closed.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct EnvBlockGuard(*mut c_void);

impl Drop for EnvBlockGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was allocated by `CreateEnvironmentBlock`.
            unsafe {
                let _ = DestroyEnvironmentBlock(self.0);
            }
        }
    }
}

// ===========================================================================
// 1. Hardware health summary sampling & pure formatting
// ===========================================================================

/// Formats raw hardware metrics into a compact single-line Chinese summary
/// (`<= 160` characters), e.g. `"16核 · 内存 12/32 GB · 磁盘余 240 GB · 运行 2天"`.
pub fn format_health_summary(
    cpu_cores: usize,
    memory_used_total_bytes: Option<(u64, u64)>,
    disk_free_bytes: Option<u64>,
    uptime_ms: Option<u64>,
) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(4);
    parts.push(format!("{}核", cpu_cores.max(1)));

    if let Some((used_bytes, total_bytes)) = memory_used_total_bytes
        && total_bytes > 0
    {
        let total_gb = (total_bytes.saturating_add(HALF_GIB) / GIB).max(1);
        let used_gb = (used_bytes.saturating_add(HALF_GIB) / GIB).min(total_gb);
        parts.push(format!("内存 {used_gb}/{total_gb} GB"));
    }

    if let Some(free_bytes) = disk_free_bytes {
        let free_gb = free_bytes / GIB;
        parts.push(format!("磁盘余 {free_gb} GB"));
    }

    if let Some(ms) = uptime_ms {
        parts.push(format_uptime_segment(ms));
    }

    clamp_health_summary(&parts.join(" · "))
}

fn format_uptime_segment(uptime_ms: u64) -> String {
    let total_mins = uptime_ms / 60_000;
    let days = total_mins / (60 * 24);
    let hours = (total_mins / 60) % 24;
    let mins = total_mins % 60;

    if days >= 1 {
        if hours == 0 {
            format!("运行 {days}天")
        } else {
            format!("运行 {days}天{hours}小时")
        }
    } else if hours >= 1 {
        format!("运行 {hours}小时")
    } else {
        format!("运行 {}分钟", mins.max(1))
    }
}

fn system_drive_root() -> String {
    if let Some(drive) = std::env::var_os("SystemDrive") {
        let s = drive.to_string_lossy().trim().to_owned();
        if !s.is_empty() {
            return if s.ends_with('\\') || s.ends_with('/') {
                s
            } else {
                format!(r"{s}\")
            };
        }
    }
    if let Some(root) = std::env::var_os("SystemRoot") {
        let s = root.to_string_lossy();
        if let Some((prefix, _)) = s.split_once('\\')
            && prefix.ends_with(':')
        {
            return format!(r"{prefix}\");
        }
    }
    r"C:\".to_owned()
}

/// Samples lightweight local CPU, physical RAM, system-drive free disk space,
/// and OS uptime metrics into a `<= 160`-char summary string.
pub fn collect_local_health_summary() -> String {
    let cores = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);

    let mut mem = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `mem.dwLength` is initialized to the exact size of `MEMORYSTATUSEX`.
    let memory = unsafe { GlobalMemoryStatusEx(&mut mem) }.ok().map(|()| {
        let total = mem.ullTotalPhys;
        let used = total.saturating_sub(mem.ullAvailPhys);
        (used, total)
    });

    let drive_wide = to_wide_nul(&system_drive_root());
    let mut free_avail = 0u64;
    // SAFETY: `drive_wide` is NUL-terminated UTF-16 and `free_avail` is a valid out-param.
    let disk_free = unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(drive_wide.as_ptr()),
            Some(&mut free_avail),
            None,
            None,
        )
    }
    .ok()
    .map(|()| free_avail);

    // SAFETY: `GetTickCount64` takes no arguments and cannot fail.
    let uptime_ms = Some(unsafe { GetTickCount64() });

    format_health_summary(cores, memory, disk_free, uptime_ms)
}

// ===========================================================================
// 2. Current process user SID helper
// ===========================================================================

/// Resolves the calling process token's user SID string (e.g. `S-1-5-21-...-1001`).
pub fn current_process_user_sid() -> Result<String, String> {
    let mut raw_token = HANDLE::default();
    // SAFETY: opens calling process token for read-only `TOKEN_QUERY`.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) }
        .map_err(|e| format!("OpenProcessToken 失败：{e}"))?;
    let token =
        OwnedHandle::new(raw_token).ok_or_else(|| "OpenProcessToken 返回了无效句柄".to_owned())?;

    let mut needed = 0u32;
    let _ = unsafe { GetTokenInformation(token.raw(), TokenUser, None, 0, &mut needed) };
    if needed == 0 {
        return Err("GetTokenInformation(TokenUser) 返回长度为 0".to_owned());
    }

    let mut buf = vec![0u8; needed as usize];
    unsafe {
        GetTokenInformation(
            token.raw(),
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
    }
    .map_err(|e| format!("GetTokenInformation(TokenUser) 失败：{e}"))?;

    // SAFETY: `buf` holds a populated `TOKEN_USER`.
    let token_user = unsafe { &*(buf.as_ptr().cast::<TOKEN_USER>()) };
    let mut sid_wide = PWSTR::null();
    // SAFETY: `sid_wide` is allocated by Win32 and freed unconditionally via `LocalFree`.
    unsafe { ConvertSidToStringSidW(token_user.User.Sid, &mut sid_wide) }
        .map_err(|e| format!("ConvertSidToStringSidW 失败：{e}"))?;

    let sid_res = unsafe {
        let converted = sid_wide
            .to_string()
            .map_err(|e| format!("SID UTF-16 转换失败：{e}"));
        let _ = LocalFree(Some(HLOCAL(sid_wide.0.cast())));
        converted
    }?;
    Ok(sid_res)
}

// ===========================================================================
// 3. Service lock-screen gate & logged-in console user token de-escalation
// ===========================================================================

/// Pure predicate checking whether the observed active input desktop is an
/// unlocked interactive desktop (rejecting missing desktop or `"Winlogon"`
/// case-insensitively) AND an interactive logged-in user token exists.
pub fn evaluate_service_session_gate(
    active_desktop: Option<&str>,
    has_logged_in_user_token: bool,
) -> Result<(), &'static str> {
    let Some(desk) = active_desktop.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(SERVICE_LOCKED_REFUSAL_MSG);
    };
    if desk.eq_ignore_ascii_case("winlogon") || !has_logged_in_user_token {
        return Err(SERVICE_LOCKED_REFUSAL_MSG);
    }
    Ok(())
}

/// Information about the currently logged-in interactive user on the console
/// session when the desktop is unlocked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoggedInConsoleUser {
    pub session_id: u32,
    pub active_desktop: String,
    pub profile_dir: PathBuf,
}

fn duplicate_to_primary_token(token: HANDLE) -> Result<OwnedHandle, String> {
    let mut dup_raw = HANDLE::default();
    // SAFETY: duplicates `token` into a primary token with `SecurityImpersonation`.
    unsafe {
        DuplicateTokenEx(
            token,
            TOKEN_ALL_ACCESS,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut dup_raw,
        )
    }
    .map_err(|e| format!("DuplicateTokenEx 失败：{e}"))?;
    OwnedHandle::new(dup_raw).ok_or_else(|| "DuplicateTokenEx 返回了无效令牌句柄".to_owned())
}

fn parse_userprofile_from_env_block(env_block: *const c_void) -> Option<PathBuf> {
    if env_block.is_null() {
        return None;
    }
    // `CreateEnvironmentBlock` produces a double-NUL-terminated sequence of
    // NUL-terminated UTF-16 `KEY=VALUE` entries; cap scan to 64 KiB `u16`s.
    const MAX_ENV_UNITS: usize = 65_536;
    let base = env_block.cast::<u16>();
    let mut offset = 0usize;
    while offset < MAX_ENV_UNITS {
        // SAFETY: scanning UTF-16 environment block up to double-NUL terminator.
        let first = unsafe { *base.add(offset) };
        if first == 0 {
            break;
        }
        let start = offset;
        while offset < MAX_ENV_UNITS && unsafe { *base.add(offset) } != 0 {
            offset += 1;
        }
        let slice = unsafe { std::slice::from_raw_parts(base.add(start), offset - start) };
        let entry = String::from_utf16_lossy(slice);
        if let Some((k, v)) = entry.split_once('=')
            && k.eq_ignore_ascii_case("USERPROFILE")
        {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed));
            }
        }
        offset += 1;
    }
    None
}

fn resolve_token_profile_dir(
    primary_token: HANDLE,
    env_block: *const c_void,
) -> Result<PathBuf, String> {
    let mut cch = 0u32;
    // Probe buffer size (expected to fail with ERROR_INSUFFICIENT_BUFFER and populate `cch`).
    let _ = unsafe { GetUserProfileDirectoryW(primary_token, None, &mut cch) };
    if cch > 0 && cch <= 32_768 {
        let mut buf = vec![0u16; cch as usize];
        if unsafe {
            GetUserProfileDirectoryW(primary_token, Some(PWSTR(buf.as_mut_ptr())), &mut cch)
        }
        .is_ok()
        {
            let nul = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
            let dir_str = String::from_utf16_lossy(&buf[..nul]).trim().to_owned();
            if !dir_str.is_empty() {
                let pb = PathBuf::from(dir_str);
                if pb.is_dir() {
                    return Ok(pb);
                }
            }
        }
    }

    if let Some(pb) = parse_userprofile_from_env_block(env_block)
        && pb.is_dir()
    {
        return Ok(pb);
    }

    Err("无法解析已登录桌面用户的 Profile 主目录".to_owned())
}

/// RAII guard that impersonates the logged-in interactive console user on the
/// current OS thread (`WTSQueryUserToken` -> `ImpersonateLoggedOnUser`) and
/// unconditionally reverts to the process token (`RevertToSelf`) + closes the
/// user token handle on [`Drop`].
///
/// Must NEVER be sent across threads (`!Send`) because Win32 thread
/// impersonation is strictly bound to the calling OS thread.
pub struct ConsoleUserImpersonationGuard {
    _token: OwnedHandle,
    _not_send: std::marker::PhantomData<*const ()>,
}

impl ConsoleUserImpersonationGuard {
    /// Verifies that the active console desktop is unlocked (`!= Winlogon`),
    /// queries the interactive user's token via `WTSQueryUserToken`, and begins
    /// thread-level impersonation via `ImpersonateLoggedOnUser`.
    pub fn enter(console_session_id: u32) -> Result<Self, String> {
        if console_session_id == NO_ACTIVE_CONSOLE_SESSION {
            return Err(SERVICE_LOCKED_REFUSAL_MSG.to_owned());
        }
        let active_desktop = crate::desktop_switch::query_input_desktop_name();
        evaluate_service_session_gate(active_desktop.as_deref(), true).map_err(str::to_owned)?;

        let mut raw_user_token = HANDLE::default();
        // SAFETY: queries logged-in user token for `console_session_id`; wrapped
        // immediately in `OwnedHandle` so `CloseHandle` always runs.
        if unsafe { WTSQueryUserToken(console_session_id, &mut raw_user_token) }.is_err() {
            return Err(SERVICE_LOCKED_REFUSAL_MSG.to_owned());
        }
        let user_token = OwnedHandle::new(raw_user_token)
            .ok_or_else(|| SERVICE_LOCKED_REFUSAL_MSG.to_owned())?;
        Self::from_token(user_token)
    }

    /// Begins thread-level impersonation using an already-opened token handle.
    pub fn from_token(token: OwnedHandle) -> Result<Self, String> {
        // SAFETY: `token.raw()` is a valid token handle kept alive by `_token`
        // until after `RevertToSelf` executes in `Drop`.
        unsafe { ImpersonateLoggedOnUser(token.raw()) }
            .map_err(|e| format!("ImpersonateLoggedOnUser 失败：{e}"))?;
        Ok(Self {
            _token: token,
            _not_send: std::marker::PhantomData,
        })
    }
}

impl Drop for ConsoleUserImpersonationGuard {
    fn drop(&mut self) {
        // SAFETY: paired with `ImpersonateLoggedOnUser` on the same thread;
        // `_token` is closed automatically right after this `drop` body finishes.
        unsafe {
            let _ = RevertToSelf();
        }
    }
}

/// Queries the active console session's lock-screen state and logged-in user
/// profile directory.
///
/// Returns `Err(SERVICE_LOCKED_REFUSAL_MSG)` whenever:
/// - `console_session_id == 0xFFFF_FFFF`
/// - The active input desktop is missing or `"Winlogon"` (lock screen / UAC)
/// - `WTSQueryUserToken(console_session_id)` has no logged-in interactive user
pub fn query_logged_in_console_user(
    console_session_id: u32,
) -> Result<LoggedInConsoleUser, String> {
    if console_session_id == NO_ACTIVE_CONSOLE_SESSION {
        return Err(SERVICE_LOCKED_REFUSAL_MSG.to_owned());
    }
    let active_desktop = crate::desktop_switch::query_input_desktop_name();
    evaluate_service_session_gate(active_desktop.as_deref(), true).map_err(str::to_owned)?;
    let desktop_name = active_desktop.unwrap_or_default();

    let mut raw_user_token = HANDLE::default();
    // SAFETY: queries logged-in user token for `console_session_id`; wrapped
    // immediately in `OwnedHandle` so `CloseHandle` is guaranteed.
    if unsafe { WTSQueryUserToken(console_session_id, &mut raw_user_token) }.is_err() {
        return Err(SERVICE_LOCKED_REFUSAL_MSG.to_owned());
    }
    let user_token =
        OwnedHandle::new(raw_user_token).ok_or_else(|| SERVICE_LOCKED_REFUSAL_MSG.to_owned())?;

    let primary_token = duplicate_to_primary_token(user_token.raw())?;
    drop(user_token);

    let mut raw_env: *mut c_void = std::ptr::null_mut();
    let _ = unsafe { CreateEnvironmentBlock(&mut raw_env, Some(primary_token.raw()), false) };
    let env_guard = EnvBlockGuard(raw_env);

    let profile_dir = resolve_token_profile_dir(primary_token.raw(), env_guard.0)?;
    Ok(LoggedInConsoleUser {
        session_id: console_session_id,
        active_desktop: desktop_name,
        profile_dir,
    })
}

struct StdioPipes {
    stdin_read_child: OwnedHandle,
    stdin_write_parent: OwnedHandle,
    stdout_read_parent: OwnedHandle,
    stdout_write_child: OwnedHandle,
    stderr_read_parent: OwnedHandle,
    stderr_write_child: OwnedHandle,
}

fn create_inheritable_pipe_pair() -> Result<(OwnedHandle, OwnedHandle), String> {
    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: BOOL(1),
    };
    let mut read_raw = HANDLE::default();
    let mut write_raw = HANDLE::default();
    // SAFETY: creates an anonymous pipe with inheritable handles; both ends are
    // wrapped immediately in `OwnedHandle`.
    unsafe { CreatePipe(&mut read_raw, &mut write_raw, Some(&sa), 0) }
        .map_err(|e| format!("CreatePipe 失败：{e}"))?;
    let read_h = OwnedHandle::new(read_raw).ok_or_else(|| "CreatePipe 读句柄无效".to_owned())?;
    let write_h = OwnedHandle::new(write_raw).ok_or_else(|| "CreatePipe 写句柄无效".to_owned())?;
    Ok((read_h, write_h))
}

fn clear_handle_inherit(handle: HANDLE) -> Result<(), String> {
    // SAFETY: clears `HANDLE_FLAG_INHERIT` on the parent-owned pipe end so the
    // spawned child process does not inherit parent-side descriptors.
    unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)) }
        .map_err(|e| format!("SetHandleInformation(clear inherit) 失败：{e}"))
}

fn create_stdio_pipes() -> Result<StdioPipes, String> {
    let (stdin_read_child, stdin_write_parent) = create_inheritable_pipe_pair()?;
    clear_handle_inherit(stdin_write_parent.raw())?;

    let (stdout_read_parent, stdout_write_child) = create_inheritable_pipe_pair()?;
    clear_handle_inherit(stdout_read_parent.raw())?;

    let (stderr_read_parent, stderr_write_child) = create_inheritable_pipe_pair()?;
    clear_handle_inherit(stderr_read_parent.raw())?;

    Ok(StdioPipes {
        stdin_read_child,
        stdin_write_parent,
        stdout_read_parent,
        stdout_write_child,
        stderr_read_parent,
        stderr_write_child,
    })
}

fn quote_win_arg(arg: &str) -> String {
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

fn system32_dir() -> PathBuf {
    let root = std::env::var_os("SystemRoot")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32")
}

/// Owned child process handle spawned via `CreateProcessAsUserW`.
pub struct SpawnedUserProcess {
    process: OwnedHandle,
    pub pid: u32,
}

impl std::os::windows::io::AsRawHandle for SpawnedUserProcess {
    fn as_raw_handle(&self) -> RawHandle {
        self.process.raw().0
    }
}

impl SpawnedUserProcess {
    /// Non-blocking check for process exit, mirroring `Child::try_wait`.
    pub fn try_wait(&self) -> Result<Option<i32>, String> {
        // SAFETY: `self.process` is a live process handle owned by `self`.
        let waited = unsafe { WaitForSingleObject(self.process.raw(), 0) };
        if waited == WAIT_OBJECT_0 {
            let mut exit_code = 0u32;
            unsafe { GetExitCodeProcess(self.process.raw(), &mut exit_code) }
                .map_err(|e| format!("GetExitCodeProcess 失败：{e}"))?;
            Ok(Some(exit_code as i32))
        } else if waited == WAIT_TIMEOUT {
            Ok(None)
        } else {
            Err("WaitForSingleObject 返回异常状态".to_owned())
        }
    }

    /// Terminates the process if still running and waits briefly for teardown.
    pub fn kill_and_wait(&self) {
        // SAFETY: `self.process` is a valid owned process handle.
        unsafe {
            let _ = TerminateProcess(self.process.raw(), 1);
            let _ = WaitForSingleObject(self.process.raw(), 2_000);
        }
    }
}

/// De-escalated user shell spawned inside the interactive desktop user's token
/// and profile working directory.
pub struct SpawnedUserShell {
    pub process: SpawnedUserProcess,
    pub stdin: File,
    pub stdout: File,
    pub stderr: File,
    pub shell_name: String,
    pub is_cmd: bool,
    pub profile_dir: PathBuf,
}

fn try_create_user_process(
    primary_token: HANDLE,
    exe_path: &Path,
    cmd_line: &str,
    cwd: &Path,
    env_block: *const c_void,
    pipes: &StdioPipes,
) -> Result<SpawnedUserProcess, String> {
    let exe_wide = to_wide_nul(&exe_path.to_string_lossy());
    let mut cmd_wide = to_wide_nul(cmd_line);
    let cwd_wide = to_wide_nul(&cwd.to_string_lossy());
    let mut desktop_wide = to_wide_nul(r"winsta0\default");

    let startup_info = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(desktop_wide.as_mut_ptr()),
        dwFlags: STARTF_USESTDHANDLES,
        hStdInput: pipes.stdin_read_child.raw(),
        hStdOutput: pipes.stdout_write_child.raw(),
        hStdError: pipes.stderr_write_child.raw(),
        ..Default::default()
    };
    let mut proc_info = PROCESS_INFORMATION::default();
    let creation_flags = CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT;

    // SAFETY: all wide buffers, `env_block`, and inheritable child stdio pipe
    // handles outlive `CreateProcessAsUserW`; returned `hThread` is closed
    // immediately and `hProcess` is wrapped in `OwnedHandle`.
    unsafe {
        CreateProcessAsUserW(
            Some(primary_token),
            PCWSTR(exe_wide.as_ptr()),
            Some(PWSTR(cmd_wide.as_mut_ptr())),
            None,
            None,
            true,
            creation_flags,
            Some(env_block),
            PCWSTR(cwd_wide.as_ptr()),
            &startup_info,
            &mut proc_info,
        )
    }
    .map_err(|e| format!("CreateProcessAsUserW({}) 失败：{e}", exe_path.display()))?;

    // Close child primary thread handle immediately; retain only `hProcess`.
    if !proc_info.hThread.is_invalid() && !proc_info.hThread.0.is_null() {
        unsafe {
            let _ = CloseHandle(proc_info.hThread);
        }
    }
    let process = OwnedHandle::new(proc_info.hProcess)
        .ok_or_else(|| "CreateProcessAsUserW 返回了无效进程句柄".to_owned())?;
    Ok(SpawnedUserProcess {
        process,
        pid: proc_info.dwProcessId,
    })
}

/// Spawns PowerShell (or fallback `cmd.exe`) strictly under the logged-in
/// console desktop user's primary token — NEVER as `LocalSystem`.
///
/// Refuses immediately with [`SERVICE_LOCKED_REFUSAL_MSG`] when the desktop is
/// on `Winlogon` (locked/UAC) or no interactive user is logged in.
pub fn spawn_shell_as_console_user(
    console_session_id: u32,
    ps_utf8_loop_script: &str,
) -> Result<SpawnedUserShell, String> {
    if console_session_id == NO_ACTIVE_CONSOLE_SESSION {
        return Err(SERVICE_LOCKED_REFUSAL_MSG.to_owned());
    }
    let active_desktop = crate::desktop_switch::query_input_desktop_name();
    evaluate_service_session_gate(active_desktop.as_deref(), true).map_err(str::to_owned)?;

    let mut raw_user_token = HANDLE::default();
    if unsafe { WTSQueryUserToken(console_session_id, &mut raw_user_token) }.is_err() {
        return Err(SERVICE_LOCKED_REFUSAL_MSG.to_owned());
    }
    let user_token =
        OwnedHandle::new(raw_user_token).ok_or_else(|| SERVICE_LOCKED_REFUSAL_MSG.to_owned())?;

    let primary_token = duplicate_to_primary_token(user_token.raw())?;
    drop(user_token);

    let mut raw_env: *mut c_void = std::ptr::null_mut();
    unsafe { CreateEnvironmentBlock(&mut raw_env, Some(primary_token.raw()), false) }
        .map_err(|e| format!("CreateEnvironmentBlock 失败：{e}"))?;
    if raw_env.is_null() {
        return Err("CreateEnvironmentBlock 返回空环境块".to_owned());
    }
    let env_guard = EnvBlockGuard(raw_env);

    let profile_dir = resolve_token_profile_dir(primary_token.raw(), env_guard.0)?;
    let pipes = create_stdio_pipes()?;

    let sys32 = system32_dir();
    let ps_exe = sys32
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let ps_cmd = format!(
        "{} -NoLogo -NoProfile -Command {}",
        quote_win_arg(&ps_exe.to_string_lossy()),
        quote_win_arg(ps_utf8_loop_script)
    );

    let (process, shell_name, is_cmd) = match try_create_user_process(
        primary_token.raw(),
        &ps_exe,
        &ps_cmd,
        &profile_dir,
        env_guard.0,
        &pipes,
    ) {
        Ok(proc_h) => (proc_h, "powershell".to_owned(), false),
        Err(ps_err) => {
            let cmd_exe = sys32.join("cmd.exe");
            let cmd_line = format!(
                "{} /Q /K \"chcp 65001 >nul\"",
                quote_win_arg(&cmd_exe.to_string_lossy())
            );
            let proc_h = try_create_user_process(
                primary_token.raw(),
                &cmd_exe,
                &cmd_line,
                &profile_dir,
                env_guard.0,
                &pipes,
            )
            .map_err(|cmd_err| {
                format!(
                    "以登录桌面用户身份启动远程终端失败（PowerShell: {ps_err}; cmd: {cmd_err}）"
                )
            })?;
            (proc_h, "cmd".to_owned(), true)
        }
    };

    // Destructure `pipes` so the 3 child-side handles drop & close right here in
    // the parent process while the 3 non-inheritable parent-side handles move
    // into `std::fs::File`.
    let StdioPipes {
        stdin_read_child,
        stdin_write_parent,
        stdout_read_parent,
        stdout_write_child,
        stderr_read_parent,
        stderr_write_child,
    } = pipes;
    drop(stdin_read_child);
    drop(stdout_write_child);
    drop(stderr_write_child);

    // SAFETY: each parent handle is uniquely owned and `into_raw_handle`
    // transfers ownership cleanly without double-closing.
    let stdin = unsafe { File::from_raw_handle(stdin_write_parent.into_raw_handle()) };
    let stdout = unsafe { File::from_raw_handle(stdout_read_parent.into_raw_handle()) };
    let stderr = unsafe { File::from_raw_handle(stderr_read_parent.into_raw_handle()) };

    Ok(SpawnedUserShell {
        process,
        stdin,
        stdout,
        stderr,
        shell_name,
        is_cmd,
        profile_dir,
    })
}

/// De-escalated one-shot command spawned inside the interactive desktop user's
/// primary token (`CreateProcessAsUserW`) for `AgentOp::Exec` in service mode.
pub struct SpawnedUserCommand {
    pub process: SpawnedUserProcess,
    pub stdout: File,
    pub stderr: File,
    pub profile_dir: PathBuf,
}

/// Spawns a single non-interactive command strictly under the logged-in console
/// desktop user's primary token via `CreateProcessAsUserW` — NEVER as `LocalSystem`.
///
/// Refuses immediately with [`SERVICE_LOCKED_REFUSAL_MSG`] when the desktop is
/// on `Winlogon` (locked/UAC) or no interactive user is logged in.
pub fn spawn_command_as_console_user(
    console_session_id: u32,
    command: &str,
    cwd_override: Option<&Path>,
) -> Result<SpawnedUserCommand, String> {
    if console_session_id == NO_ACTIVE_CONSOLE_SESSION {
        return Err(SERVICE_LOCKED_REFUSAL_MSG.to_owned());
    }
    let active_desktop = crate::desktop_switch::query_input_desktop_name();
    evaluate_service_session_gate(active_desktop.as_deref(), true).map_err(str::to_owned)?;

    let mut raw_user_token = HANDLE::default();
    if unsafe { WTSQueryUserToken(console_session_id, &mut raw_user_token) }.is_err() {
        return Err(SERVICE_LOCKED_REFUSAL_MSG.to_owned());
    }
    let user_token =
        OwnedHandle::new(raw_user_token).ok_or_else(|| SERVICE_LOCKED_REFUSAL_MSG.to_owned())?;

    let primary_token = duplicate_to_primary_token(user_token.raw())?;
    drop(user_token);

    let mut raw_env: *mut c_void = std::ptr::null_mut();
    unsafe { CreateEnvironmentBlock(&mut raw_env, Some(primary_token.raw()), false) }
        .map_err(|e| format!("CreateEnvironmentBlock 失败：{e}"))?;
    if raw_env.is_null() {
        return Err("CreateEnvironmentBlock 返回空环境块".to_owned());
    }
    let env_guard = EnvBlockGuard(raw_env);

    let profile_dir = resolve_token_profile_dir(primary_token.raw(), env_guard.0)?;
    let work_dir = match cwd_override {
        Some(p) if p.is_dir() => p.to_path_buf(),
        Some(p) => {
            return Err(format!("指定的工作目录不存在或不可用：{}", p.display()));
        }
        None => profile_dir.clone(),
    };
    let pipes = create_stdio_pipes()?;

    let sys32 = system32_dir();
    let ps_exe = sys32
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let ps_script = format!(
        "$utf8=[System.Text.UTF8Encoding]::new($false); \
         try {{ [Console]::OutputEncoding=$utf8 }} catch {{}}; \
         $OutputEncoding=$utf8; \
         {command}"
    );
    let ps_cmd = format!(
        "{} -NoLogo -NoProfile -NonInteractive -Command {}",
        quote_win_arg(&ps_exe.to_string_lossy()),
        quote_win_arg(&ps_script)
    );

    let process = match try_create_user_process(
        primary_token.raw(),
        &ps_exe,
        &ps_cmd,
        &work_dir,
        env_guard.0,
        &pipes,
    ) {
        Ok(proc_h) => proc_h,
        Err(ps_err) => {
            let cmd_exe = sys32.join("cmd.exe");
            let cmd_line = format!(
                "{} /D /S /C \"chcp 65001 >nul & {}\"",
                quote_win_arg(&cmd_exe.to_string_lossy()),
                command
            );
            try_create_user_process(
                primary_token.raw(),
                &cmd_exe,
                &cmd_line,
                &work_dir,
                env_guard.0,
                &pipes,
            )
            .map_err(|cmd_err| {
                format!("以登录桌面用户身份执行命令失败（PowerShell: {ps_err}; cmd: {cmd_err}）")
            })?
        }
    };

    let StdioPipes {
        stdin_read_child,
        stdin_write_parent,
        stdout_read_parent,
        stdout_write_child,
        stderr_read_parent,
        stderr_write_child,
    } = pipes;
    // Close child ends AND parent stdin immediately so non-interactive commands
    // reading stdin receive EOF instead of hanging.
    drop(stdin_read_child);
    drop(stdin_write_parent);
    drop(stdout_write_child);
    drop(stderr_write_child);

    // SAFETY: each parent handle is uniquely owned and `into_raw_handle`
    // transfers ownership cleanly without double-closing.
    let stdout = unsafe { File::from_raw_handle(stdout_read_parent.into_raw_handle()) };
    let stderr = unsafe { File::from_raw_handle(stderr_read_parent.into_raw_handle()) };

    Ok(SpawnedUserCommand {
        process,
        stdout,
        stderr,
        profile_dir,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::GetHandleInformation;

    #[test]
    fn format_health_summary_matches_contract_and_clamps_length() {
        let summary = format_health_summary(
            16,
            Some((12 * GIB, 32 * GIB)),
            Some(240 * GIB + 500 * 1024 * 1024),
            Some(2 * 24 * 60 * 60 * 1_000),
        );
        assert_eq!(summary, "16核 · 内存 12/32 GB · 磁盘余 240 GB · 运行 2天");
        assert!(summary.chars().count() <= 160);

        let sub_hour =
            format_health_summary(8, Some((6 * GIB, 16 * GIB)), Some(90 * GIB), Some(45_000));
        assert_eq!(sub_hour, "8核 · 内存 6/16 GB · 磁盘余 90 GB · 运行 1分钟");

        let days_hours = format_health_summary(
            24,
            Some((20 * GIB, 64 * GIB)),
            Some(512 * GIB),
            Some((3 * 24 + 5) * 60 * 60 * 1_000),
        );
        assert_eq!(
            days_hours,
            "24核 · 内存 20/64 GB · 磁盘余 512 GB · 运行 3天5小时"
        );
    }

    #[test]
    fn collect_local_health_summary_returns_real_machine_metrics() {
        let live = collect_local_health_summary();
        assert!(live.contains("核"), "got: {live}");
        assert!(live.contains("内存 "), "got: {live}");
        assert!(live.contains("磁盘余 "), "got: {live}");
        assert!(live.contains("运行 "), "got: {live}");
        assert!(
            live.chars().count() <= 160,
            "got len {}: {live}",
            live.chars().count()
        );
    }

    #[test]
    fn evaluate_service_session_gate_blocks_winlogon_and_missing_user_token() {
        assert_eq!(
            evaluate_service_session_gate(Some("Winlogon"), true),
            Err(SERVICE_LOCKED_REFUSAL_MSG)
        );
        assert_eq!(
            evaluate_service_session_gate(Some("WINLOGON"), true),
            Err(SERVICE_LOCKED_REFUSAL_MSG)
        );
        assert_eq!(
            evaluate_service_session_gate(Some("winlogon"), false),
            Err(SERVICE_LOCKED_REFUSAL_MSG)
        );
        assert_eq!(
            evaluate_service_session_gate(None, true),
            Err(SERVICE_LOCKED_REFUSAL_MSG)
        );
        assert_eq!(
            evaluate_service_session_gate(Some(""), true),
            Err(SERVICE_LOCKED_REFUSAL_MSG)
        );
        assert_eq!(
            evaluate_service_session_gate(Some("Default"), false),
            Err(SERVICE_LOCKED_REFUSAL_MSG)
        );
        assert_eq!(evaluate_service_session_gate(Some("Default"), true), Ok(()));
        assert_eq!(
            query_logged_in_console_user(NO_ACTIVE_CONSOLE_SESSION),
            Err(SERVICE_LOCKED_REFUSAL_MSG.to_owned())
        );
    }

    #[test]
    fn current_user_sid_token_duplication_profile_resolution_and_pipe_inheritance_work() {
        let sid = current_process_user_sid().unwrap();
        assert!(sid.starts_with("S-1-"), "unexpected SID: {sid}");

        // Exercise DuplicateTokenEx + CreateEnvironmentBlock + GetUserProfileDirectoryW
        // on the current process token and verify zero-leak RAII teardown.
        let mut raw_tok = HANDLE::default();
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut raw_tok) }.unwrap();
        let proc_tok = OwnedHandle::new(raw_tok).unwrap();
        let primary_tok = duplicate_to_primary_token(proc_tok.raw()).unwrap();

        let mut raw_env: *mut c_void = std::ptr::null_mut();
        unsafe { CreateEnvironmentBlock(&mut raw_env, Some(primary_tok.raw()), false) }.unwrap();
        let env_guard = EnvBlockGuard(raw_env);

        let profile = resolve_token_profile_dir(primary_tok.raw(), env_guard.0).unwrap();
        assert!(
            profile.is_dir(),
            "profile must exist: {}",
            profile.display()
        );
        let lower = profile.to_string_lossy().to_ascii_lowercase();
        assert!(
            !lower.ends_with(r"\windows\system32"),
            "profile must not be system32: {}",
            profile.display()
        );

        // Verify parent-end stdio pipe handles have HANDLE_FLAG_INHERIT cleared
        // while child-end handles remain inheritable.
        let pipes = create_stdio_pipes().unwrap();
        for parent_h in [
            pipes.stdin_write_parent.raw(),
            pipes.stdout_read_parent.raw(),
            pipes.stderr_read_parent.raw(),
        ] {
            let mut flags = 0u32;
            unsafe { GetHandleInformation(parent_h, &mut flags) }.unwrap();
            assert_eq!(
                flags & HANDLE_FLAG_INHERIT.0,
                0,
                "parent pipe handle must NOT be inheritable"
            );
        }
        for child_h in [
            pipes.stdin_read_child.raw(),
            pipes.stdout_write_child.raw(),
            pipes.stderr_write_child.raw(),
        ] {
            let mut flags = 0u32;
            unsafe { GetHandleInformation(child_h, &mut flags) }.unwrap();
            assert_ne!(
                flags & HANDLE_FLAG_INHERIT.0,
                0,
                "child pipe handle MUST be inheritable"
            );
        }
    }

    #[test]
    fn console_user_impersonation_guard_impersonates_and_reverts_cleanly_on_drop() {
        use windows::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

        // Invalid console session must fail fast with SERVICE_LOCKED_REFUSAL_MSG.
        assert_eq!(
            ConsoleUserImpersonationGuard::enter(NO_ACTIVE_CONSOLE_SESSION).err(),
            Some(SERVICE_LOCKED_REFUSAL_MSG.to_owned())
        );

        // Exercise real `ImpersonateLoggedOnUser` + `RevertToSelf` on Drop using
        // a duplicated token of the current user (safe without SYSTEM privilege).
        let mut raw_proc_tok = HANDLE::default();
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut raw_proc_tok) }
            .unwrap();
        let proc_tok = OwnedHandle::new(raw_proc_tok).unwrap();
        let dup_tok = duplicate_to_primary_token(proc_tok.raw()).unwrap();

        {
            let _guard = ConsoleUserImpersonationGuard::from_token(dup_tok)
                .expect("ImpersonateLoggedOnUser on duplicated current-user token");
            let mut thread_tok = HANDLE::default();
            let opened =
                unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut thread_tok) };
            assert!(
                opened.is_ok(),
                "thread must hold active impersonation token while guard is alive"
            );
            let _owned_thread_tok = OwnedHandle::new(thread_tok);
        }

        // After Drop (`RevertToSelf`), thread must no longer have an impersonation token.
        let mut after_tok = HANDLE::default();
        let after =
            unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut after_tok) };
        assert!(
            after.is_err(),
            "RevertToSelf on Drop must clear the thread impersonation token"
        );
    }
}
