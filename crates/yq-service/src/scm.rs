//! Windows Service Control Manager (SCM) lifecycle management (`install`,
//! `uninstall`, `start`, `stop`, `sync`, `status`) and Session 0 service
//! dispatcher (`--service`).

use std::path::{Path, PathBuf};

use yq_ffi::{
    ensure_not_reparse_point, ensure_tree_no_reparse_points, quote_windows_arg, service_private_dir,
};

#[cfg(windows)]
use std::sync::OnceLock;

/// Returns the default protected service binary staging directory
/// (`%ProgramFiles%\YQdesk`).
pub fn default_program_files_install_dir() -> PathBuf {
    let base = std::env::var_os("ProgramFiles")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    base.join("YQdesk")
}

fn same_canonical_path(a: &Path, b: &Path) -> bool {
    let Ok(ca) = std::fs::canonicalize(a) else {
        return false;
    };
    let Ok(cb) = std::fs::canonicalize(b) else {
        return false;
    };
    ca.to_string_lossy()
        .eq_ignore_ascii_case(&cb.to_string_lossy())
}

/// Returns `true` when overwriting `%ProgramFiles%\YQdesk\yq-service.exe`
/// from a different source binary while the Windows service is currently
/// running, so `install_service` must stop the service first to release image
/// locks on `yq-service.exe` and its Job-Object children (`--agent`, `gnb.exe`).
pub(crate) fn should_stop_service_before_staging(
    exe_path: &Path,
    target_exe: &Path,
    service_running: bool,
) -> bool {
    service_running && !same_canonical_path(exe_path, target_exe)
}

fn copy_regular_non_reparse_file(src: &Path, dst: &Path) -> Result<(), String> {
    ensure_not_reparse_point(src)?;
    ensure_not_reparse_point(dst)?;
    let md = std::fs::symlink_metadata(src)
        .map_err(|e| format!("读取 {} 元数据失败：{e}", src.display()))?;
    if !md.is_file() {
        return Err(format!("待托管文件不是常规文件：{}", src.display()));
    }
    if same_canonical_path(src, dst) {
        return Ok(());
    }
    std::fs::copy(src, dst)
        .map_err(|e| format!("托管复制 {} -> {} 失败：{e}", src.display(), dst.display()))?;
    Ok(())
}

/// Validates that `exe_path`, optional sibling `yq-cli.exe` / `gnb\*`, and
/// `target_dir` contain zero NTFS reparse points, copies the binaries into
/// `target_dir`, optionally applies `PROGRAM_FILES_BIN_SDDL` (`SY`/`BA` write
/// only), and returns the staged `yq-service.exe` path.
pub fn stage_service_binaries_to_dir(
    exe_path: &Path,
    target_dir: &Path,
    apply_sddl: bool,
) -> Result<PathBuf, String> {
    ensure_not_reparse_point(exe_path)?;
    let src_dir = exe_path
        .parent()
        .ok_or_else(|| format!("无法确定 {} 所在目录", exe_path.display()))?;
    ensure_not_reparse_point(src_dir)?;

    ensure_tree_no_reparse_points(target_dir)?;
    std::fs::create_dir_all(target_dir)
        .map_err(|e| format!("创建托管目录 {} 失败：{e}", target_dir.display()))?;
    ensure_tree_no_reparse_points(target_dir)?;

    let staged_exe = target_dir.join("yq-service.exe");
    copy_regular_non_reparse_file(exe_path, &staged_exe)?;

    let src_cli = src_dir.join("yq-cli.exe");
    if src_cli.exists() {
        ensure_not_reparse_point(&src_cli)?;
        if std::fs::symlink_metadata(&src_cli).is_ok_and(|m| m.is_file()) {
            copy_regular_non_reparse_file(&src_cli, &target_dir.join("yq-cli.exe"))?;
        }
    }

    let src_gnb = src_dir.join("gnb");
    if src_gnb.exists() {
        ensure_not_reparse_point(&src_gnb)?;
        if std::fs::symlink_metadata(&src_gnb).is_ok_and(|m| m.is_dir()) {
            let dst_gnb = target_dir.join("gnb");
            ensure_tree_no_reparse_points(&dst_gnb)?;
            std::fs::create_dir_all(&dst_gnb)
                .map_err(|e| format!("创建托管目录 {} 失败：{e}", dst_gnb.display()))?;
            let entries = std::fs::read_dir(&src_gnb)
                .map_err(|e| format!("扫描 {} 失败：{e}", src_gnb.display()))?;
            for entry in entries {
                let entry = entry.map_err(|e| format!("读取 gnb 目录项失败：{e}"))?;
                let child = entry.path();
                ensure_not_reparse_point(&child)?;
                if std::fs::symlink_metadata(&child).is_ok_and(|m| m.is_file()) {
                    copy_regular_non_reparse_file(&child, &dst_gnb.join(entry.file_name()))?;
                }
            }
        }
    }

    if apply_sddl {
        let owner_code = crate::acl::preferred_service_owner_code();
        let bin_sddl =
            crate::acl::with_protected_owner_sddl(crate::acl::PROGRAM_FILES_BIN_SDDL, owner_code);
        crate::acl::apply_sddl_to_path(target_dir, &bin_sddl)?;
        let dst_gnb = target_dir.join("gnb");
        if dst_gnb.is_dir() {
            crate::acl::apply_sddl_to_path(&dst_gnb, &bin_sddl)?;
        }
    }

    Ok(staged_exe)
}

/// Builds the SCM binary path (`"<exe>" --service --data-dir "<root>"`) stored
/// in the Windows service configuration.
pub fn build_service_binary_path(exe_path: &Path, root_dir: Option<&Path>) -> String {
    let exe = quote_windows_arg(&exe_path.to_string_lossy());
    match root_dir {
        Some(dir) => {
            let dir_q = quote_windows_arg(&dir.to_string_lossy());
            format!("{exe} --service --data-dir {dir_q}")
        }
        None => format!("{exe} --service"),
    }
}

/// Prints a JSON status report combining read-only SCM state and
/// `service_status.json` to stdout.
pub fn print_status(root_dir: &Path) -> Result<(), String> {
    let scm = yq_ffi::query_scm_service_status();
    let status_file = yq_ffi::read_service_status(root_dir);
    let payload = serde_json::json!({
        "supported": scm.supported,
        "installed": scm.installed,
        "running": scm.running,
        "state": scm.state,
        "scmPid": scm.pid,
        "statusFile": status_file,
    });
    let text =
        serde_json::to_string_pretty(&payload).map_err(|e| format!("序列化状态输出失败：{e}"))?;
    println!("{text}");
    Ok(())
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{
        CloseHandle, ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_ALREADY_RUNNING,
        ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_EXISTS, ERROR_SERVICE_NOT_ACTIVE, HANDLE,
        NO_ERROR,
    };
    use windows::Win32::System::Services::{
        ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService,
        CreateServiceW, DeleteService, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx,
        RegisterServiceCtrlHandlerExW, SC_ACTION, SC_ACTION_RESTART, SC_HANDLE,
        SC_MANAGER_ALL_ACCESS, SC_STATUS_PROCESS_INFO, SERVICE_ACCEPT_SESSIONCHANGE,
        SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS, SERVICE_AUTO_START,
        SERVICE_CONFIG_DESCRIPTION, SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_CONTROL_INTERROGATE,
        SERVICE_CONTROL_SESSIONCHANGE, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP,
        SERVICE_DESCRIPTIONW, SERVICE_ERROR_NORMAL, SERVICE_FAILURE_ACTIONSW, SERVICE_NO_CHANGE,
        SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE,
        SERVICE_STATUS_HANDLE, SERVICE_STATUS_PROCESS, SERVICE_STOP_PENDING, SERVICE_STOPPED,
        SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus,
        StartServiceCtrlDispatcherW, StartServiceW,
    };
    use windows::Win32::System::Threading::{CreateEventW, SetEvent};
    use windows::core::{PCWSTR, PWSTR};

    use crate::acl::{
        PRIVATE_DIR_SDDL, apply_sddl_to_path, preferred_service_owner_code, seed_user_data,
        setup_program_data_layout, with_protected_owner_sddl,
    };
    use crate::supervisor::{mark_service_stopped, run_supervisor_loop};

    const WAIT_START_TIMEOUT: Duration = Duration::from_secs(15);
    const WAIT_STOP_TIMEOUT: Duration = Duration::from_secs(10);

    fn to_wide_nul(s: &str) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    struct ScmGuard(SC_HANDLE);
    impl Drop for ScmGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseServiceHandle(self.0);
                }
            }
        }
    }

    fn query_state(svc: SC_HANDLE) -> Result<SERVICE_STATUS_CURRENT_STATE, String> {
        let mut buf = [0u8; size_of::<SERVICE_STATUS_PROCESS>()];
        let mut needed = 0u32;
        unsafe { QueryServiceStatusEx(svc, SC_STATUS_PROCESS_INFO, Some(&mut buf), &mut needed) }
            .map_err(|e| format!("QueryServiceStatusEx 失败：{e}"))?;
        let status: SERVICE_STATUS_PROCESS =
            unsafe { std::ptr::read_unaligned(buf.as_ptr().cast()) };
        Ok(status.dwCurrentState)
    }

    fn wait_for_state(
        svc: SC_HANDLE,
        desired: SERVICE_STATUS_CURRENT_STATE,
        timeout: Duration,
    ) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            let cur = query_state(svc)?;
            if cur == desired {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "等待服务进入目标状态 {:?} 超时（当前状态 {:?}）",
                    desired, cur
                ));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn configure_service_metadata(svc: SC_HANDLE) {
        let mut desc_wide = to_wide_nul(yq_ffi::SERVICE_DESCRIPTION);
        let desc = SERVICE_DESCRIPTIONW {
            lpDescription: PWSTR(desc_wide.as_mut_ptr()),
        };
        let _ = unsafe {
            ChangeServiceConfig2W(
                svc,
                SERVICE_CONFIG_DESCRIPTION,
                Some((&desc as *const SERVICE_DESCRIPTIONW).cast::<c_void>()),
            )
        };

        let mut actions = [
            SC_ACTION {
                Type: SC_ACTION_RESTART,
                Delay: 5_000,
            },
            SC_ACTION {
                Type: SC_ACTION_RESTART,
                Delay: 10_000,
            },
            SC_ACTION {
                Type: SC_ACTION_RESTART,
                Delay: 30_000,
            },
        ];
        let failure_actions = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: 86_400,
            lpRebootMsg: PWSTR::null(),
            lpCommand: PWSTR::null(),
            cActions: actions.len() as u32,
            lpsaActions: actions.as_mut_ptr(),
        };
        let _ = unsafe {
            ChangeServiceConfig2W(
                svc,
                SERVICE_CONFIG_FAILURE_ACTIONS,
                Some((&failure_actions as *const SERVICE_FAILURE_ACTIONSW).cast::<c_void>()),
            )
        };
    }

    pub fn install_service(
        exe_path: &Path,
        root_dir: &Path,
        seed_from: Option<&Path>,
        owner_sid: Option<&str>,
        custom_data_dir: bool,
    ) -> Result<(), String> {
        setup_program_data_layout(root_dir, owner_sid)?;
        if let Some(seed_dir) = seed_from {
            let private_dir = service_private_dir(root_dir);
            seed_user_data(seed_dir, &private_dir)?;
            let priv_sddl =
                with_protected_owner_sddl(PRIVATE_DIR_SDDL, preferred_service_owner_code());
            apply_sddl_to_path(&private_dir, &priv_sddl)?;
        }

        let effective_exe = if !custom_data_dir {
            let target_dir = default_program_files_install_dir();
            let target_exe = target_dir.join("yq-service.exe");
            if should_stop_service_before_staging(
                exe_path,
                &target_exe,
                yq_ffi::query_scm_service_status().running,
            ) {
                stop_service(root_dir)?;
            }
            stage_service_binaries_to_dir(exe_path, &target_dir, true)?
        } else {
            ensure_not_reparse_point(exe_path)?;
            exe_path.to_path_buf()
        };

        let scm = ScmGuard(
            unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS) }
                .map_err(|e| format!("打开 Windows 服务管理器失败（需要管理员权限）：{e}"))?,
        );

        let name_wide = to_wide_nul(yq_ffi::SERVICE_NAME);
        let display_wide = to_wide_nul(yq_ffi::SERVICE_DISPLAY_NAME);
        let bin_cmd = build_service_binary_path(
            &effective_exe,
            if custom_data_dir {
                Some(root_dir)
            } else {
                None
            },
        );
        let bin_wide = to_wide_nul(&bin_cmd);

        let svc = match unsafe {
            CreateServiceW(
                scm.0,
                PCWSTR(name_wide.as_ptr()),
                PCWSTR(display_wide.as_ptr()),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                PCWSTR(bin_wide.as_ptr()),
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::null(),
            )
        } {
            Ok(h) => ScmGuard(h),
            Err(err) if err.code() == ERROR_SERVICE_EXISTS.to_hresult() => {
                let existing = ScmGuard(
                    unsafe { OpenServiceW(scm.0, PCWSTR(name_wide.as_ptr()), SERVICE_ALL_ACCESS) }
                        .map_err(|e| format!("打开已存在服务失败：{e}"))?,
                );
                unsafe {
                    ChangeServiceConfigW(
                        existing.0,
                        SERVICE_WIN32_OWN_PROCESS,
                        SERVICE_AUTO_START,
                        SERVICE_ERROR_NORMAL,
                        PCWSTR(bin_wide.as_ptr()),
                        PCWSTR::null(),
                        None,
                        PCWSTR::null(),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        PCWSTR(display_wide.as_ptr()),
                    )
                }
                .map_err(|e| format!("更新服务配置失败：{e}"))?;
                let _ = SERVICE_NO_CHANGE;
                existing
            }
            Err(err) => return Err(format!("创建 Windows 服务失败：{err}")),
        };

        configure_service_metadata(svc.0);

        // Start service if not already running.
        match unsafe { StartServiceW(svc.0, None) } {
            Ok(()) => wait_for_state(svc.0, SERVICE_RUNNING, WAIT_START_TIMEOUT)?,
            Err(err) if err.code() == ERROR_SERVICE_ALREADY_RUNNING.to_hresult() => {}
            Err(err) => return Err(format!("启动系统服务失败：{err}")),
        }
        Ok(())
    }

    pub fn sync_service(
        exe_path: &Path,
        root_dir: &Path,
        seed_from: Option<&Path>,
        owner_sid: Option<&str>,
        custom_data_dir: bool,
    ) -> Result<(), String> {
        let scm_status = yq_ffi::query_scm_service_status();
        let was_running = scm_status.installed && scm_status.running;
        if was_running {
            stop_service(root_dir)?;
        }

        setup_program_data_layout(root_dir, owner_sid)?;
        if let Some(seed_dir) = seed_from {
            let private_dir = service_private_dir(root_dir);
            seed_user_data(seed_dir, &private_dir)?;
            let priv_sddl =
                with_protected_owner_sddl(PRIVATE_DIR_SDDL, preferred_service_owner_code());
            apply_sddl_to_path(&private_dir, &priv_sddl)?;
        }

        if scm_status.installed && !custom_data_dir {
            let target_dir = default_program_files_install_dir();
            let effective_exe = stage_service_binaries_to_dir(exe_path, &target_dir, true)?;
            let scm = ScmGuard(
                unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS) }
                    .map_err(|e| format!("打开服务管理器失败：{e}"))?,
            );
            let name_wide = to_wide_nul(yq_ffi::SERVICE_NAME);
            let display_wide = to_wide_nul(yq_ffi::SERVICE_DISPLAY_NAME);
            let bin_cmd = build_service_binary_path(&effective_exe, None);
            let bin_wide = to_wide_nul(&bin_cmd);
            if let Ok(svc) =
                unsafe { OpenServiceW(scm.0, PCWSTR(name_wide.as_ptr()), SERVICE_ALL_ACCESS) }
            {
                let svc = ScmGuard(svc);
                let _ = unsafe {
                    ChangeServiceConfigW(
                        svc.0,
                        SERVICE_WIN32_OWN_PROCESS,
                        SERVICE_AUTO_START,
                        SERVICE_ERROR_NORMAL,
                        PCWSTR(bin_wide.as_ptr()),
                        PCWSTR::null(),
                        None,
                        PCWSTR::null(),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        PCWSTR(display_wide.as_ptr()),
                    )
                };
                configure_service_metadata(svc.0);
            }
        }

        if was_running {
            start_service()?;
        }
        Ok(())
    }

    pub fn start_service() -> Result<(), String> {
        let scm = ScmGuard(
            unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS) }
                .map_err(|e| format!("打开服务管理器失败：{e}"))?,
        );
        let name_wide = to_wide_nul(yq_ffi::SERVICE_NAME);
        let svc = ScmGuard(
            unsafe { OpenServiceW(scm.0, PCWSTR(name_wide.as_ptr()), SERVICE_ALL_ACCESS) }
                .map_err(|e| format!("打开系统服务失败：{e}"))?,
        );
        match unsafe { StartServiceW(svc.0, None) } {
            Ok(()) => wait_for_state(svc.0, SERVICE_RUNNING, WAIT_START_TIMEOUT),
            Err(err) if err.code() == ERROR_SERVICE_ALREADY_RUNNING.to_hresult() => Ok(()),
            Err(err) => Err(format!("启动系统服务失败：{err}")),
        }
    }

    pub fn stop_service(root_dir: &Path) -> Result<(), String> {
        let scm = ScmGuard(
            unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS) }
                .map_err(|e| format!("打开服务管理器失败：{e}"))?,
        );
        let name_wide = to_wide_nul(yq_ffi::SERVICE_NAME);
        let svc = ScmGuard(
            unsafe { OpenServiceW(scm.0, PCWSTR(name_wide.as_ptr()), SERVICE_ALL_ACCESS) }
                .map_err(|e| format!("打开系统服务失败：{e}"))?,
        );
        let mut status = SERVICE_STATUS::default();
        match unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status) } {
            Ok(()) => wait_for_state(svc.0, SERVICE_STOPPED, WAIT_STOP_TIMEOUT)?,
            Err(err) if err.code() == ERROR_SERVICE_NOT_ACTIVE.to_hresult() => {}
            Err(err) => return Err(format!("停止系统服务失败：{err}")),
        }
        mark_service_stopped(root_dir);
        Ok(())
    }

    pub fn uninstall_service(root_dir: &Path) -> Result<(), String> {
        let scm = ScmGuard(
            unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS) }
                .map_err(|e| format!("打开服务管理器失败：{e}"))?,
        );
        let name_wide = to_wide_nul(yq_ffi::SERVICE_NAME);
        let svc =
            match unsafe { OpenServiceW(scm.0, PCWSTR(name_wide.as_ptr()), SERVICE_ALL_ACCESS) } {
                Ok(h) => ScmGuard(h),
                Err(err) if err.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => {
                    mark_service_stopped(root_dir);
                    return Ok(());
                }
                Err(err) => return Err(format!("打开系统服务失败：{err}")),
            };

        let mut status = SERVICE_STATUS::default();
        if unsafe { ControlService(svc.0, SERVICE_CONTROL_STOP, &mut status) }.is_ok() {
            let _ = wait_for_state(svc.0, SERVICE_STOPPED, WAIT_STOP_TIMEOUT);
        }

        unsafe { DeleteService(svc.0) }.map_err(|e| format!("删除系统服务失败：{e}"))?;
        mark_service_stopped(root_dir);
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Session 0 SCM Dispatcher (`--service`)
    // -----------------------------------------------------------------------

    struct ScmContext {
        status_handle: isize,
        stop_event: isize,
        wake_event: isize,
    }

    static SCM_CTX: OnceLock<ScmContext> = OnceLock::new();
    static SCM_ROOT_ARG: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();

    fn report_status(
        handle: SERVICE_STATUS_HANDLE,
        current_state: SERVICE_STATUS_CURRENT_STATE,
        controls_accepted: u32,
        wait_hint_ms: u32,
    ) {
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: current_state,
            dwControlsAccepted: controls_accepted,
            dwWin32ExitCode: 0,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: 0,
            dwWaitHint: wait_hint_ms,
        };
        let _ = unsafe { SetServiceStatus(handle, &status) };
    }

    unsafe extern "system" fn service_ctrl_handler(
        control: u32,
        _event_type: u32,
        _event_data: *mut c_void,
        _context: *mut c_void,
    ) -> u32 {
        let Some(ctx) = SCM_CTX.get() else {
            return NO_ERROR.0;
        };
        let status_handle = SERVICE_STATUS_HANDLE(ctx.status_handle as *mut c_void);
        match control {
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
                report_status(status_handle, SERVICE_STOP_PENDING, 0, 3_000);
                let _ = unsafe { SetEvent(HANDLE(ctx.stop_event as *mut c_void)) };
                NO_ERROR.0
            }
            SERVICE_CONTROL_SESSIONCHANGE => {
                let _ = unsafe { SetEvent(HANDLE(ctx.wake_event as *mut c_void)) };
                NO_ERROR.0
            }
            SERVICE_CONTROL_INTERROGATE => NO_ERROR.0,
            _ => ERROR_CALL_NOT_IMPLEMENTED.0,
        }
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
        let Some((exe_path, root_dir)) = SCM_ROOT_ARG.get().cloned() else {
            return;
        };
        let name_wide = to_wide_nul(yq_ffi::SERVICE_NAME);
        let Ok(status_handle) = (unsafe {
            RegisterServiceCtrlHandlerExW(
                PCWSTR(name_wide.as_ptr()),
                Some(service_ctrl_handler),
                None,
            )
        }) else {
            return;
        };

        report_status(status_handle, SERVICE_START_PENDING, 0, 3_000);

        let Ok(stop_event) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else {
            report_status(status_handle, SERVICE_STOPPED, 0, 0);
            return;
        };
        let Ok(wake_event) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else {
            unsafe {
                let _ = CloseHandle(stop_event);
            }
            report_status(status_handle, SERVICE_STOPPED, 0, 0);
            return;
        };

        let _ = SCM_CTX.set(ScmContext {
            status_handle: status_handle.0 as isize,
            stop_event: stop_event.0 as isize,
            wake_event: wake_event.0 as isize,
        });

        let accepted = SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE;
        report_status(status_handle, SERVICE_RUNNING, accepted, 0);

        run_supervisor_loop(&exe_path, &root_dir, stop_event, wake_event);

        report_status(status_handle, SERVICE_STOPPED, 0, 0);
        unsafe {
            let _ = CloseHandle(wake_event);
            let _ = CloseHandle(stop_event);
        }
    }

    pub fn run_scm_service(exe_path: PathBuf, root_dir: PathBuf) -> Result<(), String> {
        let _ = SCM_ROOT_ARG.set((exe_path, root_dir));
        let mut name_wide = to_wide_nul(yq_ffi::SERVICE_NAME);
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: PWSTR(name_wide.as_mut_ptr()),
                lpServiceProc: Some(service_main),
            },
            SERVICE_TABLE_ENTRYW {
                lpServiceName: PWSTR::null(),
                lpServiceProc: None,
            },
        ];
        unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }
            .map_err(|e| format!("StartServiceCtrlDispatcherW 失败：{e}"))
    }
}

#[cfg(windows)]
pub use win_impl::{
    install_service, run_scm_service, start_service, stop_service, sync_service, uninstall_service,
};

#[cfg(not(windows))]
pub fn install_service(
    _exe_path: &Path,
    _root_dir: &Path,
    _seed_from: Option<&Path>,
    _owner_sid: Option<&str>,
    _custom_data_dir: bool,
) -> Result<(), String> {
    Err("仅支持 Windows 平台".to_owned())
}

#[cfg(not(windows))]
pub fn sync_service(
    _exe_path: &Path,
    _root_dir: &Path,
    _seed_from: Option<&Path>,
    _owner_sid: Option<&str>,
    _custom_data_dir: bool,
) -> Result<(), String> {
    Err("仅支持 Windows 平台".to_owned())
}

#[cfg(not(windows))]
pub fn start_service() -> Result<(), String> {
    Err("仅支持 Windows 平台".to_owned())
}

#[cfg(not(windows))]
pub fn stop_service(_root_dir: &Path) -> Result<(), String> {
    Err("仅支持 Windows 平台".to_owned())
}

#[cfg(not(windows))]
pub fn uninstall_service(_root_dir: &Path) -> Result<(), String> {
    Err("仅支持 Windows 平台".to_owned())
}

#[cfg(not(windows))]
pub fn run_scm_service(_exe_path: PathBuf, _root_dir: PathBuf) -> Result<(), String> {
    Err("仅支持 Windows 平台".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_binary_path_formats_with_and_without_data_dir() {
        assert_eq!(
            build_service_binary_path(Path::new(r"C:\Program Files\YQdesk\yq-service.exe"), None),
            r#""C:\Program Files\YQdesk\yq-service.exe" --service"#
        );
        assert_eq!(
            build_service_binary_path(
                Path::new(r"C:\YQdesk\yq-service.exe"),
                Some(Path::new(r"C:\ProgramData\YQdesk Custom")),
            ),
            r#"C:\YQdesk\yq-service.exe --service --data-dir "C:\ProgramData\YQdesk Custom""#
        );
    }

    #[test]
    fn stage_service_binaries_copies_service_cli_gnb_and_rejects_junctions() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("portable");
        std::fs::create_dir_all(src_dir.join("gnb")).unwrap();
        let src_svc = src_dir.join("yq-service.exe");
        std::fs::write(&src_svc, b"svc-bytes").unwrap();
        std::fs::write(src_dir.join("yq-cli.exe"), b"cli-bytes").unwrap();
        std::fs::write(src_dir.join("gnb").join("gnb.exe"), b"gnb-bytes").unwrap();
        std::fs::write(src_dir.join("gnb").join("gnb_ctl.exe"), b"ctl-bytes").unwrap();
        std::fs::write(src_dir.join("gnb").join("wintun.dll"), b"wintun-bytes").unwrap();

        let target_dir = tmp.path().join("ProgramFiles_YQdesk");
        let staged_exe = stage_service_binaries_to_dir(&src_svc, &target_dir, false).unwrap();
        assert_eq!(staged_exe, target_dir.join("yq-service.exe"));
        assert_eq!(std::fs::read(&staged_exe).unwrap(), b"svc-bytes");
        assert_eq!(
            std::fs::read(target_dir.join("yq-cli.exe")).unwrap(),
            b"cli-bytes"
        );
        assert_eq!(
            std::fs::read(target_dir.join("gnb").join("gnb.exe")).unwrap(),
            b"gnb-bytes"
        );
        assert_eq!(
            std::fs::read(target_dir.join("gnb").join("wintun.dll")).unwrap(),
            b"wintun-bytes"
        );

        // Idempotent re-staging from the already-staged location succeeds cleanly.
        let staged_again = stage_service_binaries_to_dir(&staged_exe, &target_dir, false).unwrap();
        assert_eq!(staged_again, staged_exe);

        // Stopping before staging is required only when upgrading from a
        // different source binary while the service is currently running.
        assert!(should_stop_service_before_staging(
            &src_svc,
            &staged_exe,
            true
        ));
        assert!(!should_stop_service_before_staging(
            &src_svc,
            &staged_exe,
            false
        ));
        assert!(!should_stop_service_before_staging(
            &staged_exe,
            &staged_exe,
            true
        ));

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let victim = tmp.path().join("victim");
            std::fs::create_dir_all(&victim).unwrap();
            let junc_target = tmp.path().join("junc_program_files");
            let st = std::process::Command::new("cmd.exe")
                .args([
                    "/C",
                    "mklink",
                    "/J",
                    &junc_target.to_string_lossy(),
                    &victim.to_string_lossy(),
                ])
                .creation_flags(0x0800_0000)
                .status()
                .unwrap();
            assert!(st.success());
            let err = stage_service_binaries_to_dir(&src_svc, &junc_target, false).unwrap_err();
            assert!(err.contains("重解析点"), "unexpected err: {err}");
            std::fs::remove_dir(&junc_target).unwrap();
        }
    }
}
