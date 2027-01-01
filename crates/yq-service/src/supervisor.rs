//! Session 0 console-session agent supervisor.
//!
//! A Windows service runs inside isolated Session 0 where DXGI desktop
//! duplication and interactive `SendInput` cannot reach the user's desktop.
//! This supervisor tracks [`WTSGetActiveConsoleSessionId`], duplicates its own
//! `LocalSystem` primary token with `TokenSessionId` set to the active console
//! session, creates an environment block, and launches
//! `yq-service.exe --agent --data-dir <dir>` on `winsta0\default` with
//! `CREATE_NO_WINDOW`.
//!
//! When the active console session switches (fast user switching / logon /
//! logoff), the agent crashes, or the service receives `STOP` / `SHUTDOWN`,
//! the supervisor cleanly terminates the agent within `<= 3s` (signaling a
//! named Win32 stop event first, then falling back to `TerminateProcess`).

use std::path::Path;

use yq_ffi::{quote_windows_arg, write_service_status};

#[cfg(windows)]
use std::sync::atomic::{AtomicU64, Ordering};

/// Maximum time to wait for `--agent` to exit gracefully after signaling its
/// named stop event before forcing `TerminateProcess`. Together with the 400 ms
/// post-terminate wait, total teardown stays strictly `<= 3s`.
#[cfg(windows)]
const AGENT_GRACEFUL_STOP_MS: u32 = 2_400;
#[cfg(windows)]
const AGENT_FORCE_WAIT_MS: u32 = 400;
#[cfg(windows)]
const SUPERVISOR_POLL_MS: u32 = 500;
#[cfg(windows)]
const CRASH_RESPAWN_BACKOFF_MS: u32 = 1_000;
#[cfg(windows)]
const NO_ACTIVE_CONSOLE_SESSION: u32 = 0xFFFF_FFFF;

#[cfg(windows)]
static STOP_EVENT_SEQ: AtomicU64 = AtomicU64::new(1);

/// Builds the full command line passed to `CreateProcessAsUserW` for `--agent`.
pub fn build_agent_command_line(
    exe_path: &Path,
    root_dir: &Path,
    session_id: u32,
    stop_event_name: &str,
) -> String {
    let exe_q = quote_windows_arg(&exe_path.to_string_lossy());
    let dir_q = quote_windows_arg(&root_dir.to_string_lossy());
    let ev_q = quote_windows_arg(stop_event_name);
    format!("{exe_q} --agent --data-dir {dir_q} --session-id {session_id} --stop-event {ev_q}")
}

/// Marks `service_status.json` as `running: false` so GUI detects stop promptly.
pub fn mark_service_stopped(root_dir: &Path) {
    let mut status = yq_ffi::read_service_status(root_dir).unwrap_or_default();
    status.running = false;
    status.being_controlled = false;
    status.active_desktop.clear();
    if let Some(ref mut gnb) = status.gnb {
        gnb.running = false;
        gnb.pid = 0;
    }
    status.updated_unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let _ = write_service_status(root_dir, &status);
    // A forcibly stopped agent cannot withdraw its last peer and transfer names.
    if let Some(mut owner) = yq_ffi::read_owner_code(root_dir)
        && owner.controlled.take().is_some()
    {
        let _ = yq_ffi::write_owner_code(root_dir, &owner);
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

#[cfg(windows)]
struct AgentChild {
    process: windows::Win32::Foundation::HANDLE,
    stop_event: windows::Win32::Foundation::HANDLE,
    _job: Option<yq_platform_windows::job_object::KillOnCloseJob>,
    pid: u32,
    session_id: u32,
}

#[cfg(windows)]
impl AgentChild {
    fn is_exited(&self) -> bool {
        use windows::Win32::Foundation::WAIT_OBJECT_0;
        use windows::Win32::System::Threading::WaitForSingleObject;
        // SAFETY: `self.process` is a live process handle owned by `AgentChild`.
        unsafe { WaitForSingleObject(self.process, 0) == WAIT_OBJECT_0 }
    }

    /// Cleanly terminates the child agent within `<= 3s` and closes handles.
    fn stop_and_close(self) {
        use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::{SetEvent, TerminateProcess, WaitForSingleObject};

        // SAFETY: `self.stop_event` and `self.process` are valid handles owned
        // by `self` and closed unconditionally at the end of this method.
        unsafe {
            let _ = SetEvent(self.stop_event);
            let waited = WaitForSingleObject(self.process, AGENT_GRACEFUL_STOP_MS);
            if waited != WAIT_OBJECT_0 {
                tracing::warn!(
                    pid = self.pid,
                    session = self.session_id,
                    "agent did not exit gracefully within 2.4s; terminating"
                );
                let _ = TerminateProcess(self.process, 1);
                let _ = WaitForSingleObject(self.process, AGENT_FORCE_WAIT_MS);
            }
            let _ = CloseHandle(self.stop_event);
            let _ = CloseHandle(self.process);
        }
    }
}

#[cfg(windows)]
fn spawn_agent_in_session(
    exe_path: &Path,
    root_dir: &Path,
    session_id: u32,
) -> Result<AgentChild, String> {
    use std::ffi::c_void;
    use std::mem::size_of;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TOKEN_ALL_ACCESS,
        TokenPrimary, TokenSessionId,
    };
    use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows::Win32::System::Threading::{
        CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateEventW, CreateProcessAsUserW,
        GetCurrentProcess, OpenProcessToken, PROCESS_INFORMATION, STARTUPINFOW,
    };
    use windows::core::{PCWSTR, PWSTR};

    let seq = STOP_EVENT_SEQ.fetch_add(1, Ordering::Relaxed);
    let stop_event_name = format!("Global\\YQdeskAgentStop_{}_{}", std::process::id(), seq);
    let event_wide = to_wide_nul(&stop_event_name);

    // SAFETY: manual-reset initially non-signaled named event for clean agent teardown.
    let stop_event = unsafe { CreateEventW(None, true, false, PCWSTR(event_wide.as_ptr())) }
        .map_err(|e| format!("CreateEventW 失败：{e}"))?;

    let mut self_token = HANDLE::default();
    if let Err(err) =
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut self_token) }
    {
        unsafe {
            let _ = CloseHandle(stop_event);
        }
        return Err(format!("OpenProcessToken 失败：{err}"));
    }

    let mut dup_token = HANDLE::default();
    let dup_res = unsafe {
        DuplicateTokenEx(
            self_token,
            TOKEN_ALL_ACCESS,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut dup_token,
        )
    };
    unsafe {
        let _ = CloseHandle(self_token);
    }
    if let Err(err) = dup_res {
        unsafe {
            let _ = CloseHandle(stop_event);
        }
        return Err(format!("DuplicateTokenEx 失败：{err}"));
    }

    let sid_val = session_id;
    let set_res = unsafe {
        SetTokenInformation(
            dup_token,
            TokenSessionId,
            (&sid_val as *const u32).cast::<c_void>(),
            size_of::<u32>() as u32,
        )
    };
    if let Err(err) = set_res {
        unsafe {
            let _ = CloseHandle(dup_token);
            let _ = CloseHandle(stop_event);
        }
        return Err(format!(
            "SetTokenInformation(TokenSessionId={session_id}) 失败：{err}"
        ));
    }

    let mut env_block: *mut c_void = std::ptr::null_mut();
    let env_ok = unsafe { CreateEnvironmentBlock(&mut env_block, Some(dup_token), false) }.is_ok();

    let mut desktop_wide = to_wide_nul(r"winsta0\default");
    let startup_info = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(desktop_wide.as_mut_ptr()),
        ..Default::default()
    };

    let exe_wide = to_wide_nul(&exe_path.to_string_lossy());
    let cmd_line = build_agent_command_line(exe_path, root_dir, session_id, &stop_event_name);
    let mut cmd_wide = to_wide_nul(&cmd_line);
    let mut proc_info = PROCESS_INFORMATION::default();

    let mut creation_flags = CREATE_NO_WINDOW;
    let env_ptr = if env_ok && !env_block.is_null() {
        creation_flags |= CREATE_UNICODE_ENVIRONMENT;
        Some(env_block as *const c_void)
    } else {
        None
    };

    // SAFETY: all wide string buffers and optional environment block live for
    // the entire `CreateProcessAsUserW` call; all handles are cleaned up below.
    let spawn_res = unsafe {
        CreateProcessAsUserW(
            Some(dup_token),
            PCWSTR(exe_wide.as_ptr()),
            Some(PWSTR(cmd_wide.as_mut_ptr())),
            None,
            None,
            false,
            creation_flags,
            env_ptr,
            None,
            &startup_info,
            &mut proc_info,
        )
    };

    if env_ok && !env_block.is_null() {
        unsafe {
            let _ = DestroyEnvironmentBlock(env_block);
        }
    }
    unsafe {
        let _ = CloseHandle(dup_token);
    }

    if let Err(err) = spawn_res {
        unsafe {
            let _ = CloseHandle(stop_event);
        }
        return Err(format!(
            "CreateProcessAsUserW(session={session_id}) 失败：{err}"
        ));
    }

    unsafe {
        let _ = CloseHandle(proc_info.hThread);
    }
    let job = match yq_platform_windows::job_object::KillOnCloseJob::new() {
        Ok(j) => {
            // SAFETY: `proc_info.hProcess` is a live process handle we own.
            if let Err(err) = unsafe { j.assign_raw_process_handle(proc_info.hProcess.0) } {
                tracing::warn!(pid = proc_info.dwProcessId, error = %err, "绑定 --agent 至 Job Object 失败");
                None
            } else {
                Some(j)
            }
        }
        Err(err) => {
            tracing::warn!(error = %err, "创建 --agent Job Object 失败");
            None
        }
    };
    tracing::info!(
        pid = proc_info.dwProcessId,
        session_id,
        "spawned console-session SYSTEM agent"
    );
    Ok(AgentChild {
        process: proc_info.hProcess,
        stop_event,
        _job: job,
        pid: proc_info.dwProcessId,
        session_id,
    })
}

/// Runs the Session 0 supervisor loop until `stop_event` is signaled by the SCM
/// control handler (`SERVICE_CONTROL_STOP` / `SERVICE_CONTROL_SHUTDOWN`).
#[cfg(windows)]
pub fn run_supervisor_loop(
    exe_path: &Path,
    root_dir: &Path,
    stop_event: windows::Win32::Foundation::HANDLE,
    wake_event: windows::Win32::Foundation::HANDLE,
) {
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
    use windows::Win32::System::Threading::{
        ResetEvent, WaitForMultipleObjects, WaitForSingleObject,
    };

    let mut current: Option<AgentChild> = None;
    let mut gnb_runner =
        crate::gnb_runner::GnbServiceRunner::new(exe_path.to_path_buf(), root_dir.to_path_buf());
    let wait_handles = [stop_event, wake_event];

    loop {
        // Check for stop request before any spawn/restart work.
        if unsafe { WaitForSingleObject(stop_event, 0) } == WAIT_OBJECT_0 {
            break;
        }

        // Reconcile zero-UAC OpenGNB virtual overlay in Session 0 (`<= 500ms` IPC poll, `2.5s` gnb_ctl sample).
        gnb_runner.tick();

        let active_session = unsafe { WTSGetActiveConsoleSessionId() };

        // Tear down existing agent if console session changed or child exited.
        let mut need_backoff = false;
        if let Some(child) = current.take() {
            if child.is_exited() {
                tracing::warn!(
                    pid = child.pid,
                    session = child.session_id,
                    "console-session agent exited unexpectedly; will respawn"
                );
                child.stop_and_close();
                need_backoff = true;
            } else if active_session == NO_ACTIVE_CONSOLE_SESSION
                || child.session_id != active_session
            {
                tracing::info!(
                    old_session = child.session_id,
                    new_session = active_session,
                    "active console session changed; recycling agent"
                );
                child.stop_and_close();
            } else {
                current = Some(child);
            }
        }

        if need_backoff
            && unsafe { WaitForSingleObject(stop_event, CRASH_RESPAWN_BACKOFF_MS) } == WAIT_OBJECT_0
        {
            break;
        }

        if current.is_none() && active_session != NO_ACTIVE_CONSOLE_SESSION {
            match spawn_agent_in_session(exe_path, root_dir, active_session) {
                Ok(child) => current = Some(child),
                Err(err) => {
                    tracing::error!(error = %err, session = active_session, "启动控制台代理进程失败");
                    if unsafe { WaitForSingleObject(stop_event, CRASH_RESPAWN_BACKOFF_MS) }
                        == WAIT_OBJECT_0
                    {
                        break;
                    }
                }
            }
        }

        // Wait up to 500 ms or wake immediately on STOP / SESSIONCHANGE.
        let waited = unsafe { WaitForMultipleObjects(&wait_handles, false, SUPERVISOR_POLL_MS) };
        if waited == WAIT_OBJECT_0 {
            break;
        }
        let _ = unsafe { ResetEvent(wake_event) };
    }

    gnb_runner.stop_and_clear();
    if let Some(child) = current.take() {
        child.stop_and_close();
    }
    mark_service_stopped(root_dir);
}

/// Spawns a tiny OS thread in `--agent` that waits on the supervisor's named
/// stop event and signals `shutdown_tx` when triggered.
#[cfg(windows)]
pub fn spawn_agent_stop_event_watcher(
    event_name: String,
    shutdown_tx: tokio::sync::watch::Sender<bool>,
) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        INFINITE, OpenEventW, SYNCHRONIZATION_ACCESS_RIGHTS, WaitForSingleObject,
    };
    use windows::core::PCWSTR;

    let _ = std::thread::Builder::new()
        .name("yq-agent-stop".into())
        .spawn(move || {
            let wide = to_wide_nul(&event_name);
            // `SYNCHRONIZE` = 0x0010_0000
            let Ok(handle) = (unsafe {
                OpenEventW(
                    SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0000),
                    false,
                    PCWSTR(wide.as_ptr()),
                )
            }) else {
                tracing::warn!(event = %event_name, "OpenEventW 失败，回退为信号退出");
                return;
            };
            unsafe {
                let _ = WaitForSingleObject(handle, INFINITE);
                let _ = CloseHandle(handle);
            }
            let _ = shutdown_tx.send(true);
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use yq_ffi::ServiceStatusFile;

    #[test]
    fn agent_command_line_quotes_paths_with_spaces_cleanly() {
        let cmd = build_agent_command_line(
            Path::new(r"C:\Program Files\YQdesk\yq-service.exe"),
            Path::new(r"C:\ProgramData\YQdesk"),
            2,
            "Global\\YQdeskAgentStop_100_1",
        );
        assert_eq!(
            cmd,
            r#""C:\Program Files\YQdesk\yq-service.exe" --agent --data-dir C:\ProgramData\YQdesk --session-id 2 --stop-event Global\YQdeskAgentStop_100_1"#
        );
    }

    #[test]
    fn mark_service_stopped_flips_running_flag_in_tempdir() {
        let dir = tempfile::tempdir().unwrap();
        let initial = ServiceStatusFile {
            bounded_gnb_probes: true,
            running: true,
            pid: 123,
            console_session_id: 1,
            active_desktop: "Winlogon".to_owned(),
            device_id: "111222333".to_owned(),
            allow_remote: true,
            being_controlled: true,
            has_fixed_password: true,
            network_status: "online".to_owned(),
            network_status_kind: "success".to_owned(),
            account_username: String::new(),
            account_bound: false,
            gnb: None,
            updated_unix_ms: 100,
        };
        write_service_status(dir.path(), &initial).unwrap();
        let owner = serde_json::json!({
            "tempCode": "existing",
            "updatedUnixMs": 100,
            "controlled": {
                "agentPid": 123,
                "session": {
                    "peerLabel": "Previous peer",
                    "startedAtMs": 50,
                    "readOnly": false,
                    "sameAccount": true
                },
                "transfers": []
            }
        });
        std::fs::write(yq_ffi::owner_code_path(dir.path()), owner.to_string()).unwrap();

        mark_service_stopped(dir.path());
        let after = yq_ffi::read_service_status(dir.path()).unwrap();
        assert!(!after.running);
        assert!(!after.being_controlled);
        assert_eq!(after.device_id, "111222333");
        assert!(after.active_desktop.is_empty());
        let owner = yq_ffi::read_owner_code(dir.path()).unwrap();
        assert_eq!(owner.temp_code, "existing");
        assert!(owner.controlled.is_none());
    }
}
