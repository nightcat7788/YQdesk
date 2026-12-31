//! Windows Service Control Manager (SCM) lifecycle management (`install`,
//! `uninstall`, `start`, `stop`, `sync-config`, `upgrade-binaries`, `status`) and Session 0 service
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
    if a == b {
        return true;
    }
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

/// Publish a set of files only after every replacement is ready. Both the
/// staging files and rollback copies stay inside the protected destination.
pub(crate) fn replace_file_set(
    root: &Path,
    files: &[(PathBuf, PathBuf)],
    prepare: impl Fn(&Path, &Path) -> Result<(), String>,
) -> Result<(), String> {
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_BATCH: AtomicU64 = AtomicU64::new(0);

    if files.is_empty() {
        return Ok(());
    }
    let scratch = root.join(format!(
        ".yq-update-{}-{}",
        std::process::id(),
        NEXT_BATCH.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&scratch).map_err(|e| format!("创建临时更新目录失败：{e}"))?;
    let mut changed = Vec::new();
    let result = (|| -> Result<(), String> {
        for (index, (src, dst)) in files.iter().enumerate() {
            if !dst.strip_prefix(root).is_ok_and(|p| {
                p.components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
            }) {
                return Err("更新目标超出托管目录".into());
            }
            ensure_not_reparse_point(src)?;
            ensure_not_reparse_point(dst)?;
            let staged = scratch.join(format!("new-{index}"));
            prepare(src, &staged)?;
            if !staged.is_file() {
                return Err(format!("未生成待更新文件 {}", dst.display()));
            }
        }
        for (index, (_, dst)) in files.iter().enumerate() {
            ensure_not_reparse_point(dst)?;
            let exists = dst
                .try_exists()
                .map_err(|e| format!("检查 {} 失败：{e}", dst.display()))?;
            if exists {
                if !dst.is_file() {
                    return Err(format!("更新目标不是常规文件：{}", dst.display()));
                }
                let backup = scratch.join(format!("old-{index}"));
                fs::rename(dst, &backup)
                    .map_err(|e| format!("备份 {} 失败：{e}", dst.display()))?;
                changed.push((dst, Some(backup)));
            }
            fs::rename(scratch.join(format!("new-{index}")), dst)
                .map_err(|e| format!("替换 {} 失败：{e}", dst.display()))?;
            if !exists {
                changed.push((dst, None));
            }
        }
        Ok(())
    })();
    if let Err(err) = &result {
        let mut failures = Vec::new();
        for (dst, backup) in changed.into_iter().rev() {
            let restored = match backup {
                Some(old) => fs::rename(old, dst),
                None => fs::remove_file(dst),
            };
            if let Err(e) = restored {
                failures.push(format!("{}：{e}", dst.display()));
            }
        }
        if !failures.is_empty() {
            return Err(format!(
                "{err}；回滚失败，保留 {}：{}",
                scratch.display(),
                failures.join("，")
            ));
        }
    }
    if let Err(e) = fs::remove_dir_all(&scratch) {
        return Err(format!(
            "{}清理 {} 失败：{e}",
            result.err().map(|s| format!("{s}；")).unwrap_or_default(),
            scratch.display()
        ));
    }
    result
}

fn copy_component(src: &Path, dst: &Path) -> Result<(), String> {
    let size = std::fs::metadata(src)
        .map_err(|e| format!("读取 {} 失败：{e}", src.display()))?
        .len();
    let copied =
        std::fs::copy(src, dst).map_err(|e| format!("托管复制 {} 失败：{e}", src.display()))?;
    if size == 0 || copied != size || std::fs::metadata(dst).map(|m| m.len()).ok() != Some(size) {
        return Err(format!("托管复制不完整：{}", src.display()));
    }
    Ok(())
}

/// Only package components belong beside the privileged service. Keep
/// user configuration, live maps, and unrelated portable files out.
pub fn stage_service_binaries_to_dir(
    exe_path: &Path,
    target_dir: &Path,
    apply_sddl: bool,
) -> Result<PathBuf, String> {
    let src_dir = exe_path
        .parent()
        .ok_or_else(|| format!("无法确定 {} 所在目录", exe_path.display()))?;
    ensure_not_reparse_point(src_dir)?;
    ensure_tree_no_reparse_points(target_dir)?;
    let staged_exe = target_dir.join("yq-service.exe");
    let mut files = Vec::new();
    let mut include = |src: PathBuf, dst: PathBuf, required: bool| -> Result<(), String> {
        ensure_not_reparse_point(&src)?;
        if !required
            && !src
                .try_exists()
                .map_err(|e| format!("检查 {} 失败：{e}", src.display()))?
        {
            return Ok(());
        }
        let md = std::fs::symlink_metadata(&src)
            .map_err(|e| format!("读取组件 {} 失败：{e}", src.display()))?;
        if !md.is_file() || md.len() == 0 {
            return Err(format!("组件缺失或不是非空常规文件：{}", src.display()));
        }
        if !same_canonical_path(&src, &dst) {
            files.push((src, dst));
        }
        Ok(())
    };
    include(exe_path.to_owned(), staged_exe.clone(), true)?;
    for name in [
        "LICENSE",
        "yq-cli.exe",
        "msvcp140.dll",
        "vcruntime140.dll",
        "vcruntime140_1.dll",
    ] {
        include(src_dir.join(name), target_dir.join(name), false)?;
    }

    let src_gnb = src_dir.join("gnb");
    let dst_gnb = target_dir.join("gnb");
    ensure_not_reparse_point(&src_gnb)?;
    let has_gnb = src_gnb
        .try_exists()
        .map_err(|e| format!("检查组网目录失败：{e}"))?;
    if has_gnb {
        for name in ["gnb.exe", "gnb_ctl.exe", "wintun.dll"] {
            include(src_gnb.join(name), dst_gnb.join(name), true)?;
        }
        for name in [
            "gnb_crypto.exe",
            "gnb_es.exe",
            "LICENSE.txt",
            "WINTUN-LICENSE.txt",
            "NOTICE.txt",
        ] {
            include(src_gnb.join(name), dst_gnb.join(name), false)?;
        }
    }
    std::fs::create_dir_all(target_dir).map_err(|e| format!("创建托管目录失败：{e}"))?;
    if has_gnb {
        std::fs::create_dir_all(&dst_gnb).map_err(|e| format!("创建组网目录失败：{e}"))?;
    }
    ensure_tree_no_reparse_points(target_dir)?;
    if apply_sddl {
        let bin_sddl = crate::acl::with_protected_owner_sddl(
            crate::acl::PROGRAM_FILES_BIN_SDDL,
            crate::acl::preferred_service_owner_code(),
        );
        crate::acl::apply_sddl_to_path(target_dir, &bin_sddl)?;
        if dst_gnb.is_dir() {
            crate::acl::apply_sddl_to_path(&dst_gnb, &bin_sddl)?;
        }
    }
    replace_file_set(target_dir, &files, copy_component)?;
    Ok(staged_exe)
}

/// Stop failures must abort before any mutation. If a running service was
/// stopped for an update, attempt to restore it even when that update failed.
#[cfg(any(windows, test))]
fn run_service_update(
    stop_first: bool,
    start_after: bool,
    stop: impl FnOnce() -> Result<(), String>,
    update: impl FnOnce() -> Result<(), String>,
    start: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if stop_first {
        stop()?;
    }
    let result = update();
    if start_after
        && (result.is_ok() || stop_first)
        && let Err(start_err) = start()
    {
        return Err(match result {
            Err(err) => format!("{err}；恢复原服务运行状态失败：{start_err}"),
            Ok(()) => start_err,
        });
    }
    result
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
        ERROR_SERVICE_CANNOT_ACCEPT_CTRL, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_NOT_ACTIVE,
        HANDLE, NO_ERROR,
    };
    use windows::Win32::System::Services::{
        ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService,
        CreateServiceW, DeleteService, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx,
        RegisterServiceCtrlHandlerExW, SC_ACTION, SC_ACTION_RESTART, SC_HANDLE,
        SC_MANAGER_ALL_ACCESS, SC_STATUS_PROCESS_INFO, SERVICE_ACCEPT_SESSIONCHANGE,
        SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS, SERVICE_AUTO_START,
        SERVICE_CONFIG_DESCRIPTION, SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_CONTROL_INTERROGATE,
        SERVICE_CONTROL_SESSIONCHANGE, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP,
        SERVICE_DESCRIPTIONW, SERVICE_ERROR_NORMAL, SERVICE_FAILURE_ACTIONSW, SERVICE_RUNNING,
        SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE,
        SERVICE_STATUS_PROCESS, SERVICE_STOP_PENDING, SERVICE_STOPPED, SERVICE_TABLE_ENTRYW,
        SERVICE_WIN32_OWN_PROCESS, SetServiceStatus, StartServiceCtrlDispatcherW, StartServiceW,
    };
    use windows::Win32::System::Threading::{CreateEventW, SetEvent};
    use windows::core::{PCWSTR, PWSTR};

    use crate::acl::{
        PRIVATE_DIR_SDDL, apply_sddl_to_path, preferred_service_owner_code, seed_new_service_store,
        seed_user_data, setup_program_data_layout, with_protected_owner_sddl,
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

    fn configure_service_metadata(svc: SC_HANDLE) -> Result<(), String> {
        let mut desc_wide = to_wide_nul(yq_ffi::SERVICE_DESCRIPTION);
        let desc = SERVICE_DESCRIPTIONW {
            lpDescription: PWSTR(desc_wide.as_mut_ptr()),
        };
        unsafe {
            ChangeServiceConfig2W(
                svc,
                SERVICE_CONFIG_DESCRIPTION,
                Some((&desc as *const SERVICE_DESCRIPTIONW).cast::<c_void>()),
            )
        }
        .map_err(|e| format!("更新服务说明失败：{e}"))?;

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
        unsafe {
            ChangeServiceConfig2W(
                svc,
                SERVICE_CONFIG_FAILURE_ACTIONS,
                Some((&failure_actions as *const SERVICE_FAILURE_ACTIONSW).cast::<c_void>()),
            )
        }
        .map_err(|e| format!("更新服务故障恢复策略失败：{e}"))
    }

    fn open_manager() -> Result<ScmGuard, String> {
        unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ALL_ACCESS) }
            .map(ScmGuard)
            .map_err(|e| format!("打开服务管理器失败（需要管理员权限）：{e}"))
    }

    // The read-only UI snapshot deliberately treats SCM failures as missing.
    // A mutating operation must distinguish those cases before changing files.
    fn existing_service(scm: &ScmGuard) -> Result<Option<ScmGuard>, String> {
        let name = to_wide_nul(yq_ffi::SERVICE_NAME);
        match unsafe { OpenServiceW(scm.0, PCWSTR(name.as_ptr()), SERVICE_ALL_ACCESS) } {
            Ok(h) => Ok(Some(ScmGuard(h))),
            Err(err) if err.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => Ok(None),
            Err(err) => Err(format!("打开系统服务失败：{err}")),
        }
    }

    fn running_before_update(svc: Option<&ScmGuard>) -> Result<bool, String> {
        let Some(svc) = svc else { return Ok(false) };
        match query_state(svc.0)? {
            SERVICE_RUNNING | SERVICE_START_PENDING => Ok(true),
            SERVICE_STOPPED => Ok(false),
            SERVICE_STOP_PENDING => {
                wait_for_state(svc.0, SERVICE_STOPPED, WAIT_STOP_TIMEOUT)?;
                Ok(false)
            }
            other => Err(format!("系统服务状态异常，拒绝覆盖运行文件：{other:?}")),
        }
    }

    fn update_service_config(svc: SC_HANDLE, binary: &str) -> Result<(), String> {
        let display = to_wide_nul(yq_ffi::SERVICE_DISPLAY_NAME);
        let bin = to_wide_nul(binary);
        unsafe {
            ChangeServiceConfigW(
                svc,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                PCWSTR(bin.as_ptr()),
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR(display.as_ptr()),
            )
        }
        .map_err(|e| format!("更新服务配置失败：{e}"))?;
        configure_service_metadata(svc)
    }

    pub fn install_service(
        exe_path: &Path,
        root_dir: &Path,
        seed_from: Option<&Path>,
        owner_sid: Option<&str>,
        custom_data_dir: bool,
    ) -> Result<(), String> {
        let scm = open_manager()?;
        let existing = existing_service(&scm)?;
        let running = running_before_update(existing.as_ref())?;
        let target_dir = default_program_files_install_dir();
        let stop_first = !custom_data_dir
            && should_stop_service_before_staging(
                exe_path,
                &target_dir.join("yq-service.exe"),
                running,
            );
        run_service_update(
            stop_first,
            true,
            || stop_service(root_dir),
            || {
                let inferred_owner_sid = owner_sid
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| seed_from.and_then(crate::acl::path_owner_sid_string));
                setup_program_data_layout(root_dir, inferred_owner_sid.as_deref())?;
                if let Some(seed_dir) = seed_from {
                    let private_dir = service_private_dir(root_dir);
                    seed_new_service_store(seed_dir, &private_dir)?;
                    let priv_sddl =
                        with_protected_owner_sddl(PRIVATE_DIR_SDDL, preferred_service_owner_code());
                    apply_sddl_to_path(&private_dir, &priv_sddl)?;
                }
                let effective_exe = if custom_data_dir {
                    ensure_not_reparse_point(exe_path)?;
                    exe_path.to_path_buf()
                } else {
                    stage_service_binaries_to_dir(exe_path, &target_dir, true)?
                };
                let command =
                    build_service_binary_path(&effective_exe, custom_data_dir.then_some(root_dir));
                if let Some(svc) = existing.as_ref() {
                    return update_service_config(svc.0, &command);
                }
                let name = to_wide_nul(yq_ffi::SERVICE_NAME);
                let display = to_wide_nul(yq_ffi::SERVICE_DISPLAY_NAME);
                let bin = to_wide_nul(&command);
                let svc = ScmGuard(
                    unsafe {
                        CreateServiceW(
                            scm.0,
                            PCWSTR(name.as_ptr()),
                            PCWSTR(display.as_ptr()),
                            SERVICE_ALL_ACCESS,
                            SERVICE_WIN32_OWN_PROCESS,
                            SERVICE_AUTO_START,
                            SERVICE_ERROR_NORMAL,
                            PCWSTR(bin.as_ptr()),
                            PCWSTR::null(),
                            None,
                            PCWSTR::null(),
                            PCWSTR::null(),
                            PCWSTR::null(),
                        )
                    }
                    .map_err(|e| format!("创建 Windows 服务失败：{e}"))?,
                );
                configure_service_metadata(svc.0)
            },
            start_service,
        )
    }

    pub fn sync_service_config(
        root_dir: &Path,
        seed_dir: &Path,
        owner_sid: Option<&str>,
    ) -> Result<(), String> {
        let scm = open_manager()?;
        let svc = existing_service(&scm)?.ok_or_else(|| "系统服务尚未安装".to_owned())?;
        let was_running = running_before_update(Some(&svc))?;
        run_service_update(
            was_running,
            was_running,
            || stop_service(root_dir),
            || {
                setup_program_data_layout(root_dir, owner_sid)?;
                let private_dir = service_private_dir(root_dir);
                seed_user_data(seed_dir, &private_dir)?;
                let priv_sddl =
                    with_protected_owner_sddl(PRIVATE_DIR_SDDL, preferred_service_owner_code());
                apply_sddl_to_path(&private_dir, &priv_sddl)
            },
            start_service,
        )
    }

    // The installer checks the incoming build and owns stop/restore. If the
    // service has been removed or started since then, abort before staging.
    pub fn upgrade_service_binaries(exe_path: &Path) -> Result<(), String> {
        let scm = open_manager()?;
        let svc = existing_service(&scm)?.ok_or_else(|| "系统服务尚未安装".to_owned())?;
        if query_state(svc.0)? != SERVICE_STOPPED {
            return Err("升级前需要停止系统服务".to_owned());
        }
        // The registered path was checked by Setup. A different administrator
        // may be running this upgrade. Reinitializing ProgramData here would
        // grant that account the original desktop user's owner files.
        let target_dir = default_program_files_install_dir();
        stage_service_binaries_to_dir(exe_path, &target_dir, true)?;
        Ok(())
    }

    pub fn start_service() -> Result<(), String> {
        let scm = open_manager()?;
        let svc = existing_service(&scm)?.ok_or("系统服务尚未安装")?;
        if query_state(svc.0)? == SERVICE_STOP_PENDING {
            wait_for_state(svc.0, SERVICE_STOPPED, WAIT_STOP_TIMEOUT)?;
        }
        match unsafe { StartServiceW(svc.0, None) } {
            Ok(()) => {}
            Err(err) if err.code() == ERROR_SERVICE_ALREADY_RUNNING.to_hresult() => {}
            Err(err) => return Err(format!("启动系统服务失败：{err}")),
        }
        wait_for_state(svc.0, SERVICE_RUNNING, WAIT_START_TIMEOUT)
    }

    // A pending start cannot accept STOP yet. Keep one deadline across both
    // pending transitions and never report success without observing STOPPED.
    fn stop_and_wait(svc: SC_HANDLE) -> Result<(), String> {
        let deadline = Instant::now() + WAIT_STOP_TIMEOUT;
        let mut requested = false;
        loop {
            let current = query_state(svc)?;
            if current == SERVICE_STOPPED {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(format!("停止系统服务超时（当前状态 {current:?}）"));
            }
            if !requested && current != SERVICE_START_PENDING && current != SERVICE_STOP_PENDING {
                let mut status = SERVICE_STATUS::default();
                match unsafe { ControlService(svc, SERVICE_CONTROL_STOP, &mut status) } {
                    Ok(()) => requested = true,
                    Err(err)
                        if err.code() == ERROR_SERVICE_CANNOT_ACCEPT_CTRL.to_hresult()
                            || err.code() == ERROR_SERVICE_NOT_ACTIVE.to_hresult() => {}
                    Err(err) => return Err(format!("停止系统服务失败：{err}")),
                }
            }
            std::thread::sleep(
                Duration::from_millis(200).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
    }

    pub fn stop_service(root_dir: &Path) -> Result<(), String> {
        let scm = open_manager()?;
        let svc = existing_service(&scm)?.ok_or("系统服务尚未安装")?;
        stop_and_wait(svc.0)?;
        mark_service_stopped(root_dir);
        Ok(())
    }

    pub fn uninstall_service(root_dir: &Path) -> Result<(), String> {
        let scm = open_manager()?;
        let Some(svc) = existing_service(&scm)? else {
            mark_service_stopped(root_dir);
            return Ok(());
        };
        stop_and_wait(svc.0)?;
        mark_service_stopped(root_dir);
        unsafe { DeleteService(svc.0) }.map_err(|e| format!("删除系统服务失败：{e}"))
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
    install_service, run_scm_service, start_service, stop_service, sync_service_config,
    uninstall_service, upgrade_service_binaries,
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
pub fn sync_service_config(
    _root_dir: &Path,
    _seed_dir: &Path,
    _owner_sid: Option<&str>,
) -> Result<(), String> {
    Err("仅支持 Windows 平台".to_owned())
}

#[cfg(not(windows))]
pub fn upgrade_service_binaries(_exe_path: &Path) -> Result<(), String> {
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
    fn failed_stop_prevents_writes_and_restart() {
        let error = run_service_update(
            true,
            true,
            || Err("stop timed out".into()),
            || panic!("must not replace a running image"),
            || panic!("stop was never confirmed"),
        )
        .unwrap_err();
        assert_eq!(error, "stop timed out");
    }

    #[test]
    fn failed_sync_restores_running_state_and_reports_both_failures() {
        use std::cell::Cell;
        let running = Cell::new(true);
        let error = run_service_update(
            true,
            true,
            || {
                running.set(false);
                Ok(())
            },
            || {
                assert!(!running.get());
                Err("copy failed".into())
            },
            || {
                running.set(true);
                Ok(())
            },
        )
        .unwrap_err();
        assert!(running.get());
        assert_eq!(error, "copy failed");
        let error = run_service_update(
            true,
            true,
            || Ok(()),
            || Err("sync failed".into()),
            || Err("restart failed".into()),
        )
        .unwrap_err();
        assert!(error.contains("sync failed") && error.contains("restart failed"));
        run_service_update(
            false,
            false,
            || panic!("already stopped"),
            || Ok(()),
            || panic!("leave stopped"),
        )
        .unwrap();
    }

    #[test]
    fn binary_upgrade_does_not_import_installers_owner_files() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let service = "yq-service.exe";
        let user_files = ["owner_control.json", "owner_code.json", "settings.json"];
        std::fs::write(src.path().join(service), b"upgrade").unwrap();
        std::fs::write(dst.path().join(service), b"installed").unwrap();
        for file in user_files {
            std::fs::write(src.path().join(file), b"other admin").unwrap();
            std::fs::write(dst.path().join(file), b"original user").unwrap();
        }
        stage_service_binaries_to_dir(&src.path().join(service), dst.path(), false).unwrap();
        assert_eq!(std::fs::read(dst.path().join(service)).unwrap(), b"upgrade");
        for file in user_files {
            assert_eq!(
                std::fs::read(dst.path().join(file)).unwrap(),
                b"original user"
            );
        }
    }

    #[test]
    fn incomplete_mesh_upgrade_keeps_previous_installation_and_ignores_work_files() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        let exe = src.path().join("yq-service.exe");
        std::fs::write(&exe, b"old").unwrap();
        let installed = stage_service_binaries_to_dir(&exe, dst.path(), false).unwrap();
        let user_file = dst.path().join("user-notes.txt");
        std::fs::write(&user_file, b"preserve").unwrap();
        std::fs::write(&exe, b"new").unwrap();
        let gnb = src.path().join("gnb");
        std::fs::create_dir(&gnb).unwrap();
        std::fs::write(gnb.join("gnb.exe"), b"mesh").unwrap();
        std::fs::write(gnb.join("gnb_ctl.exe"), b"ctl").unwrap();
        std::fs::write(gnb.join("gnb.map"), b"runtime").unwrap();
        std::fs::write(gnb.join("node.conf"), b"private").unwrap();
        std::fs::write(gnb.join("opengnb-source.zip"), b"legacy source").unwrap();
        std::fs::write(src.path().join("LICENSE"), b"YQdesk license").unwrap();
        std::fs::write(src.path().join("vcruntime140.dll"), b"runtime").unwrap();
        assert!(stage_service_binaries_to_dir(&exe, dst.path(), false).is_err());
        std::fs::write(gnb.join("wintun.dll"), b"").unwrap();
        assert!(stage_service_binaries_to_dir(&exe, dst.path(), false).is_err());
        assert_eq!(std::fs::read(&installed).unwrap(), b"old");
        assert!(!dst.path().join("vcruntime140.dll").exists());
        std::fs::write(gnb.join("wintun.dll"), b"driver").unwrap();
        stage_service_binaries_to_dir(&exe, dst.path(), false).unwrap();
        assert_eq!(std::fs::read(&installed).unwrap(), b"new");
        assert_eq!(
            std::fs::read(dst.path().join("vcruntime140.dll")).unwrap(),
            b"runtime"
        );
        assert!(!dst.path().join("gnb/gnb.map").exists());
        assert!(!dst.path().join("gnb/node.conf").exists());
        assert!(!dst.path().join("gnb/opengnb-source.zip").exists());
        assert_eq!(
            std::fs::read(dst.path().join("LICENSE")).unwrap(),
            b"YQdesk license"
        );
        assert_eq!(std::fs::read(user_file).unwrap(), b"preserve");
    }

    #[test]
    fn failed_component_publish_restores_replaced_files_and_removes_new_ones() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        for name in ["yq-service.exe", "yq-cli.exe", "vcruntime140.dll"] {
            std::fs::write(src.path().join(name), b"new").unwrap();
        }
        let previous = dst.path().join("yq-service.exe");
        std::fs::write(&previous, b"old").unwrap();
        // The final destination is blocked, after both an upgrade and a new file.
        std::fs::create_dir(dst.path().join("vcruntime140.dll")).unwrap();
        let result =
            stage_service_binaries_to_dir(&src.path().join("yq-service.exe"), dst.path(), false);
        assert!(result.unwrap_err().contains("vcruntime140.dll"));
        assert_eq!(std::fs::read(&previous).unwrap(), b"old");
        assert!(!dst.path().join("yq-cli.exe").exists());
        assert_eq!(std::fs::read_dir(dst.path()).unwrap().count(), 2);
    }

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
