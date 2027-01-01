//! `YQdeskService` (`LocalSystem`) zero-UAC OpenGNB (`gnb.exe`) process runner
//! and `gnb_ctl.exe` shared-memory status sampler.
//!
//! Security invariants (`SYSTEM` privilege boundary):
//! 1. **Strict binary path lock**: ONLY executes `<service_exe_dir>\gnb\gnb.exe`
//!    (or `<service_exe_dir>\gnb.exe`) and sibling `gnb_ctl.exe` + `wintun.dll`.
//!    NEVER accepts executable paths from `owner_control.json`, IPC, or env vars.
//! 2. **Hard-locked `-b` control block & `PRIVATE_DIR_SDDL`**: ALWAYS locks
//!    `%ProgramData%\YQdesk\gnb` with `PRIVATE_DIR_SDDL` (`SYSTEM` + `Administrators`
//!    only) and binds `-b %ProgramData%\YQdesk\gnb\gnb.map` after `symlink_metadata`
//!    reparse-point verification; zero-secret status is published outside `gnb\`
//!    at `%ProgramData%\YQdesk\gnb_status.json` + `service_status.json`.
//! 3. **TOCTOU-proof `custom_conf` staging**: copies validated non-reparse regular
//!    files (`<= 1 MiB` total) into `%ProgramData%\YQdesk\gnb\staged_conf`,
//!    re-runs `parse_gnb_conf_dir` (blocking `ctl-block`/`log-file-path`/`pid-file`)
//!    on the `SYSTEM`-owned copy, and passes `-c <staged_conf>` via `Command::args`.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use yq_core::gnb::{GnbCtlStatus, GnbMode, clear_gnb_ctl_map, parse_gnb_conf_dir, sample_gnb_ctl};
use yq_ffi::{
    GnbPeerSnapshot, OwnerGnbSpec, ServiceGnbStatus, build_validated_gnb_cli_args,
    ensure_not_reparse_point, ensure_tree_no_reparse_points, read_owner_control, service_gnb_dir,
    write_service_gnb_status,
};

use crate::acl::{PRIVATE_DIR_SDDL, apply_sddl_to_path};

/// Interval between `gnb_ctl.exe -b <map> -s --address-secure=off` samples (`2.5s`).
pub const GNB_SERVICE_SAMPLE_INTERVAL: Duration = Duration::from_millis(2_500);
/// Hard wall-clock timeout for a single `gnb_ctl.exe` invocation (`2s`).
pub const GNB_CTL_TIMEOUT: Duration = Duration::from_secs(2);

/// Hard cap (`1 MiB`) on total bytes staged from a `custom_conf` directory.
pub const MAX_CUSTOM_CONF_STAGED_BYTES: u64 = 1024 * 1024;

const MAX_CUSTOM_CONF_FILES: usize = 128;
const MAX_CUSTOM_CONF_DEPTH: usize = 4;
const GNB_RESPAWN_BACKOFF: Duration = Duration::from_secs(5);
const GNB_MAX_FAILURES: u32 = 5;
const GNB_STABLE_INTERVAL: Duration = Duration::from_secs(30);

// Poll identically before and after sampling. A fast startup failure can happen
// while gnb_ctl runs. Keep the exit code without exposing child output or args.
fn child_failure(result: std::io::Result<Option<std::process::ExitStatus>>) -> Option<String> {
    let status = match result {
        Ok(None) => return None,
        Ok(Some(status)) => status,
        Err(e) => return Some(format!("检查 OpenGNB 进程状态失败 ({e})")),
    };
    Some(match status.code().map(|code| code as u32) {
        Some(0xc0000374) => {
            "OpenGNB 进程崩溃 (0xc0000374)，请升级或修复已安装的 Windows 组网组件".into()
        }
        Some(255) => {
            "OpenGNB 进程意外退出 (255)，请查看 Windows 事件查看器中同一时间的 gnb.exe 应用程序错误"
                .into()
        }
        _ => format!("OpenGNB 虚拟网卡进程意外退出 ({status})"),
    })
}

/// A successful CreateProcess does not prove the adapter came up. Keep the
/// budget across short-lived children, including ones with a single good sample.
struct LaunchFailure {
    spec: OwnerGnbSpec,
    count: u32,
    failed_at: Instant,
    cause: String,
    ready_since: Option<Instant>,
}

impl LaunchFailure {
    fn delay(&self) -> Option<Duration> {
        (self.count < GNB_MAX_FAILURES).then(|| GNB_RESPAWN_BACKOFF * (1 << (self.count - 1)))
    }

    fn blocked(&self, now: Instant) -> bool {
        self.delay()
            .is_none_or(|delay| now.duration_since(self.failed_at) < delay)
    }

    fn message(&self, now: Instant) -> String {
        let action = match self.delay() {
            Some(delay) => {
                let left = delay.saturating_sub(now.duration_since(self.failed_at));
                format!("将在 {} 秒后重试", left.as_millis().div_ceil(1000).max(1))
            }
            None => "已暂停自动重试，请检查组件和组网配置后重新启用 GNB".to_owned(),
        };
        format!("{}。GNB 连续失败 {} 次，{action}", self.cause, self.count)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServiceGnbBinaries {
    pub gnb_exe: Option<PathBuf>,
    pub gnb_ctl_exe: Option<PathBuf>,
    pub wintun_dll: Option<PathBuf>,
}

impl ServiceGnbBinaries {
    pub fn binary_found(&self) -> bool {
        self.gnb_exe.is_some() && self.gnb_ctl_exe.is_some()
    }

    pub fn wintun_found(&self) -> bool {
        self.wintun_dll.is_some()
    }
}

fn is_safe_regular_file(path: &Path) -> bool {
    ensure_not_reparse_point(path).is_ok()
        && std::fs::symlink_metadata(path).is_ok_and(|md| md.is_file())
}

/// Strictly resolves `gnb.exe`, `gnb_ctl.exe`, and `wintun.dll` next to
/// `service_exe_path` (`<service_exe_dir>\gnb` -> `<service_exe_dir>`).
pub fn resolve_service_gnb_binaries(service_exe_path: &Path) -> ServiceGnbBinaries {
    let Some(exe_dir) = service_exe_path.parent() else {
        return ServiceGnbBinaries::default();
    };
    if ensure_not_reparse_point(exe_dir).is_err() {
        return ServiceGnbBinaries::default();
    }

    for candidate_dir in [exe_dir.join("gnb"), exe_dir.to_path_buf()] {
        if ensure_not_reparse_point(&candidate_dir).is_err() {
            continue;
        }
        if !std::fs::symlink_metadata(&candidate_dir).is_ok_and(|md| md.is_dir()) {
            continue;
        }
        let gnb = candidate_dir.join("gnb.exe");
        let ctl = candidate_dir.join("gnb_ctl.exe");
        let wintun = candidate_dir.join("wintun.dll");
        let has_gnb = is_safe_regular_file(&gnb);
        let has_ctl = is_safe_regular_file(&ctl);
        let has_wintun = is_safe_regular_file(&wintun);
        if has_gnb && has_ctl {
            return ServiceGnbBinaries {
                gnb_exe: Some(gnb),
                gnb_ctl_exe: Some(ctl),
                wintun_dll: has_wintun.then_some(wintun),
            };
        }
    }
    ServiceGnbBinaries::default()
}

/// Prepares `%ProgramData%\YQdesk\gnb` with `gnb_dir_sddl` (`PRIVATE_DIR_SDDL`
/// in production), rejects any symlinks / NTFS junctions, and returns the
/// hard-locked `-b` control block path `%ProgramData%\YQdesk\gnb\gnb.map`.
pub fn locked_service_ctl_block_path_with_sddl(
    root_dir: &Path,
    gnb_dir_sddl: &str,
) -> Result<PathBuf, String> {
    ensure_not_reparse_point(root_dir)?;
    let gnb_dir = service_gnb_dir(root_dir);
    ensure_not_reparse_point(&gnb_dir)?;
    std::fs::create_dir_all(&gnb_dir)
        .map_err(|e| format!("无法创建服务 GNB 目录 {}：{e}", gnb_dir.display()))?;
    ensure_tree_no_reparse_points(&gnb_dir)?;
    apply_sddl_to_path(&gnb_dir, gnb_dir_sddl)?;
    let map_path = gnb_dir.join("gnb.map");
    ensure_not_reparse_point(&map_path)?;
    Ok(map_path)
}

#[cfg(test)]
pub fn locked_service_ctl_block_path(root_dir: &Path, sddl: &str) -> Result<PathBuf, String> {
    locked_service_ctl_block_path_with_sddl(root_dir, sddl)
}

fn is_windows_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim();
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn open_non_reparse_regular_file(path: &Path) -> Result<std::fs::File, String> {
    ensure_not_reparse_point(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .map_err(|e| format!("打开配置文件 {} 失败：{e}", path.display()))?;
        let md = file
            .metadata()
            .map_err(|e| format!("读取已打开文件 {} 元数据失败：{e}", path.display()))?;
        if !md.is_file() || (md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return Err(format!(
                "检测到非常规文件或重解析点，已拒绝暂存：{}",
                path.display()
            ));
        }
        Ok(file)
    }
    #[cfg(not(windows))]
    {
        let file = std::fs::File::open(path)
            .map_err(|e| format!("打开配置文件 {} 失败：{e}", path.display()))?;
        let md = file
            .metadata()
            .map_err(|e| format!("读取已打开文件 {} 元数据失败：{e}", path.display()))?;
        if !md.is_file() || md.file_type().is_symlink() {
            return Err(format!("检测到非常规文件或符号链接：{}", path.display()));
        }
        Ok(file)
    }
}

fn is_protected_service_subdir(user_conf_dir: &Path, gnb_dir: &Path) -> bool {
    let norm = |p: &Path| {
        std::fs::canonicalize(p)
            .unwrap_or_else(|_| p.to_path_buf())
            .to_string_lossy()
            .replace('/', "\\")
            .to_ascii_lowercase()
    };
    let candidate = norm(user_conf_dir);
    let mut forbidden = vec![norm(gnb_dir)];
    if let Some(root) = gnb_dir.parent() {
        forbidden.push(norm(&root.join("private")));
    }
    forbidden
        .iter()
        .any(|f| candidate == *f || candidate.starts_with(&format!("{f}\\")))
}

/// Atomically copies validated non-reparse regular files (`<= 1 MiB` total)
/// from `user_conf_dir` into `gnb_dir\staged_conf` (protected by `PRIVATE_DIR_SDDL`)
/// and re-validates the `SYSTEM`-owned staged directory via [`parse_gnb_conf_dir`]
/// to eliminate user-directory TOCTOU races before launching `gnb.exe -c`.
///
/// On Windows production builds, reading `user_conf_dir` executes under the
/// active console user's NTFS impersonation token so `LocalSystem` never
/// bypasses user ACLs, then reverts to `SYSTEM` before writing `staged_conf`.
pub fn stage_custom_conf_dir_for_service(
    user_conf_dir: &Path,
    gnb_dir: &Path,
) -> Result<PathBuf, String> {
    if is_protected_service_subdir(user_conf_dir, gnb_dir) {
        return Err("拒绝暂存系统服务受保护目录作为自定义配置目录".to_owned());
    }
    ensure_tree_no_reparse_points(gnb_dir)?;

    type StagedConfPayload = (Vec<PathBuf>, Vec<(PathBuf, Vec<u8>)>);
    // Phase 1: Validate and read regular user files into bounded memory (<= 1 MiB)
    // under console-user impersonation so LocalSystem never bypasses NTFS ACLs.
    let (staged_dirs, staged_files) = (|| -> Result<StagedConfPayload, String> {
        #[cfg(all(windows, not(test)))]
        let _imp_guard = {
            use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
            let sid = unsafe { WTSGetActiveConsoleSessionId() };
            if sid == 0xFFFF_FFFF {
                return Err("自定义配置暂存需要交互桌面用户登录以校验文件权限".to_owned());
            }
            yq_platform_windows::sysinfo::ConsoleUserImpersonationGuard::enter(sid)?
        };
        let _ = parse_gnb_conf_dir(user_conf_dir)?;
        let mut dirs: Vec<PathBuf> = Vec::new();
        let mut files: Vec<(PathBuf, Vec<u8>)> = Vec::new();
        let mut stack: Vec<(PathBuf, PathBuf, usize)> =
            vec![(user_conf_dir.to_path_buf(), PathBuf::new(), 0)];
        let mut file_count = 0usize;
        let mut total_bytes = 0u64;

        while let Some((src_dir, rel_dir, depth)) = stack.pop() {
            ensure_not_reparse_point(&src_dir)?;
            let entries = std::fs::read_dir(&src_dir)
                .map_err(|e| format!("读取配置目录 {} 失败：{e}", src_dir.display()))?;
            for entry in entries {
                let entry = entry.map_err(|e| format!("读取目录项失败：{e}"))?;
                let file_name = entry.file_name();
                let name_str = file_name.to_string_lossy();
                if name_str.is_empty()
                    || name_str == "."
                    || name_str == ".."
                    || name_str.contains(['/', '\\', '\0'])
                    || is_windows_reserved_device_name(&name_str)
                {
                    return Err(format!("配置目录包含非法文件名：{name_str}"));
                }
                // Never copy volatile runtime files from user directory.
                if matches!(
                    name_str.to_ascii_lowercase().as_str(),
                    "gnb.map" | "gnb.pid" | "node_cache.dump"
                ) {
                    continue;
                }

                let src_child = entry.path();
                ensure_not_reparse_point(&src_child)?;
                let md = std::fs::symlink_metadata(&src_child)
                    .map_err(|e| format!("读取 {} 元数据失败：{e}", src_child.display()))?;
                let rel_child = rel_dir.join(&file_name);

                if md.is_dir() {
                    if depth + 1 > MAX_CUSTOM_CONF_DEPTH {
                        return Err("自定义配置目录层级过深".to_owned());
                    }
                    dirs.push(rel_child.clone());
                    stack.push((src_child, rel_child, depth + 1));
                } else if md.is_file() {
                    file_count += 1;
                    if file_count > MAX_CUSTOM_CONF_FILES {
                        return Err("自定义配置目录文件数量超过安全上限（128）".to_owned());
                    }
                    let src_file = open_non_reparse_regular_file(&src_child)?;
                    let remaining = MAX_CUSTOM_CONF_STAGED_BYTES.saturating_sub(total_bytes);
                    let mut limited = src_file.take(remaining + 1);
                    let mut buf = Vec::new();
                    limited
                        .read_to_end(&mut buf)
                        .map_err(|e| format!("读取配置文件 {} 失败：{e}", src_child.display()))?;
                    if buf.len() as u64 > remaining {
                        return Err("自定义配置目录总大小超过 1 MiB 安全限额".to_owned());
                    }
                    total_bytes += buf.len() as u64;
                    files.push((rel_child, buf));
                } else {
                    return Err(format!(
                        "配置目录包含不支持的特殊文件类型：{}",
                        src_child.display()
                    ));
                }
            }
        }
        Ok((dirs, files))
    })()?;

    // Phase 2: Write validated buffers into SYSTEM-owned PRIVATE_DIR_SDDL staging dir.
    let staging_tmp = gnb_dir.join("staged_conf.tmp");
    let staged_dir = gnb_dir.join("staged_conf");
    ensure_not_reparse_point(&staging_tmp)?;
    ensure_not_reparse_point(&staged_dir)?;
    if staging_tmp.exists() {
        ensure_tree_no_reparse_points(&staging_tmp)?;
        std::fs::remove_dir_all(&staging_tmp).map_err(|e| format!("清理旧暂存目录失败：{e}"))?;
    }
    std::fs::create_dir_all(&staging_tmp)
        .map_err(|e| format!("创建暂存目录 {} 失败：{e}", staging_tmp.display()))?;

    let copy_res = (|| -> Result<(), String> {
        for rel_dir in staged_dirs {
            std::fs::create_dir_all(staging_tmp.join(rel_dir))
                .map_err(|e| format!("创建暂存子目录失败：{e}"))?;
        }
        for (rel_file, buf) in staged_files {
            let dst_child = staging_tmp.join(rel_file);
            let mut dst_file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&dst_child)
                .map_err(|e| format!("写入暂存文件 {} 失败：{e}", dst_child.display()))?;
            dst_file
                .write_all(&buf)
                .map_err(|e| format!("落盘暂存文件失败：{e}"))?;
            dst_file
                .flush()
                .map_err(|e| format!("刷新暂存文件失败：{e}"))?;
        }
        Ok(())
    })();

    if let Err(err) = copy_res {
        let _ = std::fs::remove_dir_all(&staging_tmp);
        return Err(err);
    }

    if staged_dir.exists() {
        ensure_tree_no_reparse_points(&staged_dir)?;
        std::fs::remove_dir_all(&staged_dir)
            .map_err(|e| format!("替换旧 staged_conf 失败：{e}"))?;
    }
    std::fs::rename(&staging_tmp, &staged_dir).map_err(|e| {
        let _ = std::fs::remove_dir_all(&staging_tmp);
        format!("原子切换 staged_conf 失败：{e}")
    })?;

    // Re-validate the SYSTEM-owned staged copy to guarantee zero TOCTOU drift.
    if let Err(err) = parse_gnb_conf_dir(&staged_dir) {
        let _ = std::fs::remove_dir_all(&staged_dir);
        return Err(err);
    }

    Ok(staged_dir)
}

fn unix_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Session-0 `LocalSystem` GNB process supervisor driven by `supervisor.rs`.
pub struct GnbServiceRunner {
    service_exe_path: PathBuf,
    root_dir: PathBuf,
    gnb_dir_sddl: String,
    child: Option<Child>,
    #[cfg(windows)]
    child_job: Option<yq_platform_windows::job_object::KillOnCloseJob>,
    active_spec: Option<OwnerGnbSpec>,
    last_sample_at: Option<Instant>,
    failure: Option<LaunchFailure>,
    was_active: bool,
}

impl GnbServiceRunner {
    pub fn new(service_exe_path: PathBuf, root_dir: PathBuf) -> Self {
        Self::new_with_sddl(service_exe_path, root_dir, PRIVATE_DIR_SDDL.to_owned())
    }

    fn new_with_sddl(service_exe_path: PathBuf, root_dir: PathBuf, gnb_dir_sddl: String) -> Self {
        Self {
            service_exe_path,
            root_dir,
            gnb_dir_sddl,
            child: None,
            #[cfg(windows)]
            child_job: None,
            active_spec: None,
            last_sample_at: None,
            failure: None,
            was_active: false,
        }
    }

    fn record_failure(&mut self, spec: OwnerGnbSpec, cause: String, now: Instant) {
        let count = self
            .failure
            .as_ref()
            .filter(|f| f.spec == spec)
            .map_or(1, |f| (f.count + 1).min(GNB_MAX_FAILURES));
        self.stop_process_only();
        self.failure = Some(LaunchFailure {
            spec,
            count,
            failed_at: now,
            cause,
            ready_since: None,
        });
        self.publish_failure(now);
    }

    fn publish_failure(&mut self, now: Instant) {
        let Some(failure) = &self.failure else { return };
        // The desktop discards stale status. Refresh only the local status,
        // never start a child or probe the network while waiting or paused.
        if self
            .last_sample_at
            .is_some_and(|at| now.duration_since(at) < GNB_SERVICE_SAMPLE_INTERVAL)
        {
            return;
        }
        self.last_sample_at = Some(now);
        let bins = resolve_service_gnb_binaries(&self.service_exe_path);
        let _ = write_service_gnb_status(
            &self.root_dir,
            &ServiceGnbStatus {
                configuration_id: failure.spec.configuration_id,
                binary_found: bins.binary_found(),
                wintun_found: bins.wintun_found(),
                status_message: failure.message(now),
                status_kind: "error".into(),
                updated_unix_ms: unix_ms_now(),
                ..Default::default()
            },
        );
    }

    fn observe_readiness(&mut self, running: bool, now: Instant) {
        if let Some(failure) = &mut self.failure {
            if !running {
                failure.ready_since = None;
            } else if now.duration_since(*failure.ready_since.get_or_insert(now))
                >= GNB_STABLE_INTERVAL
            {
                self.failure = None;
            }
        }
    }

    /// Polls `owner_control.json`, manages `gnb.exe` lifecycle (including smooth
    /// route-change restarts), and samples `gnb_ctl.exe` every `2.5s`.
    pub fn tick(&mut self) {
        let control = read_owner_control(&self.root_dir);
        // A transient read error must stop the child but cannot grant another
        // retry budget. Only a confirmed change/disable can do that.
        if let Some(owner) = &control
            && self
                .failure
                .as_ref()
                .is_some_and(|f| owner.gnb.as_ref() != Some(&f.spec))
        {
            self.failure = None;
        }
        let desired = control.and_then(|c| c.gnb);
        let Some(spec) = desired.filter(|s| s.enabled) else {
            let has_stale_running = !self.was_active
                && self.child.is_none()
                && yq_ffi::read_service_gnb_status(&self.root_dir).is_some_and(|st| st.running);
            if self.child.is_some() || self.was_active || has_stale_running {
                self.stop_process_only();
                self.was_active = false;
                let bins = resolve_service_gnb_binaries(&self.service_exe_path);
                let _ = write_service_gnb_status(
                    &self.root_dir,
                    &ServiceGnbStatus {
                        binary_found: bins.binary_found(),
                        wintun_found: bins.wintun_found(),
                        running: false,
                        status_message: "OpenGNB 虚拟专网已停止".to_owned(),
                        status_kind: "info".to_owned(),
                        updated_unix_ms: unix_ms_now(),
                        ..ServiceGnbStatus::default()
                    },
                );
            }
            return;
        };

        self.was_active = true;
        let configuration_id = spec.configuration_id;
        if self.child.is_none() {
            let now = Instant::now();
            if self.failure.as_ref().is_some_and(|f| f.blocked(now)) {
                self.publish_failure(now);
                return;
            }
        }

        let bins = resolve_service_gnb_binaries(&self.service_exe_path);
        if !bins.binary_found() || !bins.wintun_found() {
            self.record_failure(
                spec,
                "系统服务目录缺少 gnb\\gnb.exe、gnb_ctl.exe 或 wintun.dll 组件".to_owned(),
                Instant::now(),
            );
            return;
        }

        let ctl_map_path =
            match locked_service_ctl_block_path_with_sddl(&self.root_dir, &self.gnb_dir_sddl) {
                Ok(p) => p,
                Err(err) => {
                    self.record_failure(spec, err, Instant::now());
                    return;
                }
            };

        if self.active_spec.as_ref() != Some(&spec) {
            // Don't charge an old child's exit to a new configuration.
            self.stop_process_only();
        }
        if let Some(cause) = self
            .child
            .as_mut()
            .and_then(|c| child_failure(c.try_wait()))
        {
            self.record_failure(spec, cause, Instant::now());
            return;
        }

        if self.child.is_none() {
            // A service restart can reuse the configuration ID. Retire any
            // previous successful sample before staging or spawning a child.
            let _ = write_service_gnb_status(
                &self.root_dir,
                &ServiceGnbStatus {
                    configuration_id,
                    binary_found: true,
                    wintun_found: true,
                    status_message: "系统服务正在启动 GNB 虚拟网卡…".into(),
                    status_kind: "info".into(),
                    updated_unix_ms: unix_ms_now(),
                    ..Default::default()
                },
            );
            let gnb_dir = service_gnb_dir(&self.root_dir);
            match spawn_service_gnb_child(&bins, &spec, &gnb_dir, &ctl_map_path) {
                Ok(child) => {
                    #[cfg(windows)]
                    {
                        self.child_job = match yq_platform_windows::job_object::KillOnCloseJob::new(
                        ) {
                            Ok(job) => {
                                if let Err(err) = job.assign_child(&child) {
                                    tracing::warn!(error = %err, "绑定服务 gnb.exe 至 Job Object 失败");
                                    None
                                } else {
                                    Some(job)
                                }
                            }
                            Err(err) => {
                                tracing::warn!(error = %err, "创建服务 gnb.exe Job Object 失败");
                                None
                            }
                        };
                    }
                    self.child = Some(child);
                    self.active_spec = Some(spec.clone());
                    self.last_sample_at = None;
                }
                Err(err) => {
                    self.record_failure(spec, err, Instant::now());
                    return;
                }
            }
        }

        let due_sample = self
            .last_sample_at
            .is_none_or(|t| t.elapsed() >= GNB_SERVICE_SAMPLE_INTERVAL);
        if !due_sample {
            return;
        }
        self.last_sample_at = Some(Instant::now());

        let Some(child) = self.child.as_mut() else {
            self.record_failure(spec, "无法确认 GNB 进程状态".into(), Instant::now());
            return;
        };
        let pid = child.id();
        let status = sample_service_gnb_ctl(&bins, &spec, &ctl_map_path, pid);
        if let Some(cause) = child_failure(child.try_wait()) {
            self.record_failure(spec, cause, Instant::now());
            return;
        }
        self.observe_readiness(status.running, Instant::now());
        let _ = write_service_gnb_status(&self.root_dir, &status);
    }

    pub fn stop_and_clear(&mut self) {
        let had_child = self.child.is_some() || self.was_active;
        self.stop_process_only();
        self.failure = None;
        self.was_active = false;
        if had_child {
            let bins = resolve_service_gnb_binaries(&self.service_exe_path);
            let _ = write_service_gnb_status(
                &self.root_dir,
                &ServiceGnbStatus {
                    binary_found: bins.binary_found(),
                    wintun_found: bins.wintun_found(),
                    running: false,
                    status_message: "系统服务已停止 OpenGNB 虚拟专网".to_owned(),
                    status_kind: "info".to_owned(),
                    updated_unix_ms: unix_ms_now(),
                    ..ServiceGnbStatus::default()
                },
            );
        }
    }

    fn stop_process_only(&mut self) {
        if let Some(failure) = &mut self.failure {
            failure.ready_since = None;
        }
        self.active_spec = None;
        self.last_sample_at = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        #[cfg(windows)]
        {
            self.child_job = None;
        }
    }
}

impl Drop for GnbServiceRunner {
    fn drop(&mut self) {
        self.stop_process_only();
    }
}

fn spawn_service_gnb_child(
    bins: &ServiceGnbBinaries,
    spec: &OwnerGnbSpec,
    gnb_dir: &Path,
    ctl_map_path: &Path,
) -> Result<Child, String> {
    let gnb_exe = bins
        .gnb_exe
        .as_ref()
        .ok_or_else(|| "服务目录未找到 gnb.exe".to_owned())?;
    ensure_not_reparse_point(gnb_exe)?;

    let effective_spec = if GnbMode::parse(&spec.mode) == Some(GnbMode::CustomConf) {
        let staged =
            stage_custom_conf_dir_for_service(Path::new(spec.custom_conf_dir.trim()), gnb_dir)?;
        let mut s = spec.clone();
        s.custom_conf_dir = staged.to_string_lossy().into_owned();
        s
    } else {
        spec.clone()
    };

    let args = build_validated_gnb_cli_args(&effective_spec, ctl_map_path)?;
    // Report configuration errors before checking the runtime. Both checks
    // must finish before clearing the old control block or spawning anything.
    yq_core::gnb::verify_windows_gnb_runtime(gnb_exe)?;
    clear_gnb_ctl_map(ctl_map_path)?;

    let mut cmd = Command::new(gnb_exe);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(bin_dir) = gnb_exe.parent() {
        cmd.current_dir(bin_dir);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd.spawn()
        .map_err(|e| format!("系统服务启动 gnb.exe 失败：{e}"))
}

fn sample_service_gnb_ctl(
    bins: &ServiceGnbBinaries,
    spec: &OwnerGnbSpec,
    ctl_map_path: &Path,
    pid: u32,
) -> ServiceGnbStatus {
    let sample = bins
        .gnb_ctl_exe
        .as_deref()
        .ok_or_else(|| "未找到 gnb_ctl.exe".to_owned())
        .and_then(|ctl| sample_gnb_ctl(ctl, ctl_map_path, GNB_CTL_TIMEOUT));
    service_ctl_status(bins, spec, pid, sample)
}

fn service_ctl_status(
    bins: &ServiceGnbBinaries,
    spec: &OwnerGnbSpec,
    pid: u32,
    sample: Result<GnbCtlStatus, String>,
) -> ServiceGnbStatus {
    let mut status = ServiceGnbStatus {
        configuration_id: spec.configuration_id,
        binary_found: bins.binary_found(),
        wintun_found: bins.wintun_found(),
        pid,
        updated_unix_ms: unix_ms_now(),
        status_kind: "info".into(),
        ..Default::default()
    };
    let parsed = match sample {
        Ok(parsed)
            if status.binary_found
                && status.wintun_found
                && pid != 0
                && parsed.matches_local(spec.node_id, &spec.virtual_ip) =>
        {
            parsed
        }
        Ok(_) => {
            status.status_message = "等待与当前配置匹配的 GNB 本机节点和虚拟地址".into();
            return status;
        }
        Err(err) => {
            status.status_message = format!("GNB 尚未就绪，正在重试。{err}");
            return status;
        }
    };
    status.running = true;
    status.local_node_id = spec.node_id;
    status.virtual_ip = spec.virtual_ip.clone();
    status.wan4_port = parsed.wan4_port;
    status.peers = parsed
        .peers()
        .map(|n| GnbPeerSnapshot {
            node_id: n.node_id,
            label: format!("Node {}", n.node_id),
            virtual_ip: n.tun_ipv4.map(|ip| ip.to_string()).unwrap_or_default(),
            direct: n.direct,
            latency_ms: n.latency_ms,
            rx_bytes: n.in_bytes,
            tx_bytes: n.out_bytes,
        })
        .collect();
    status.peers.sort_by_key(|p| p.node_id);
    status.direct_peer_count = parsed.direct_peer_count();
    status.status_kind = "ok".into();
    status.status_message = format!(
        "系统服务托管中 · 本机 {} (Node {}) · 直连 {}/{} 台",
        status.virtual_ip,
        status.local_node_id,
        status.direct_peer_count,
        status.peers.len()
    );
    status
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acl::current_user_sid_string;
    use yq_ffi::{read_service_gnb_status, record_owner_gnb_spec, service_gnb_status_path};

    fn test_protected_sddl() -> String {
        match current_user_sid_string() {
            Ok(sid) => format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{sid})"),
            Err(_) => PRIVATE_DIR_SDDL.to_owned(),
        }
    }

    #[cfg(windows)]
    #[test]
    fn fast_exit_preserves_the_observed_windows_status() {
        use std::os::windows::process::ExitStatusExt;
        assert!(child_failure(Ok(None)).is_none());
        for (raw, text) in [(255, "255"), (0xc0000374, "0xc0000374"), (71, "71")] {
            let status = std::process::ExitStatus::from_raw(raw);
            let message = child_failure(Ok(Some(status))).unwrap();
            assert!(message.contains(text), "{message}");
        }
        assert!(
            child_failure(Err(std::io::Error::other("poll")))
                .unwrap()
                .contains("poll")
        );
    }

    #[test]
    fn startup_errors_and_short_lived_children_share_a_bounded_retry_budget() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_owned();
        let mut runner = GnbServiceRunner::new(root.join("missing.exe"), root.clone());
        let spec = OwnerGnbSpec {
            enabled: true,
            configuration_id: 7,
            ..Default::default()
        };
        let mut now = Instant::now();
        for (i, seconds) in [5, 10, 20, 40].into_iter().enumerate() {
            runner.record_failure(spec.clone(), "启动失败".into(), now);
            let failure = runner.failure.as_ref().unwrap();
            assert_eq!(failure.count, i as u32 + 1);
            let next = now + Duration::from_secs(seconds);
            assert!(failure.blocked(next - Duration::from_millis(1)));
            assert!(!failure.blocked(next));
            // A short-lived child can appear healthy before it exits.
            runner.observe_readiness(true, next);
            now = next + Duration::from_secs(1);
        }
        runner.record_failure(spec.clone(), "进程意外退出".into(), now);
        let failed = runner.failure.as_ref().unwrap();
        assert!(failed.blocked(now + Duration::from_secs(86400)));
        let st = read_service_gnb_status(&root).unwrap();
        assert_eq!(st.configuration_id, 7);
        assert!(!st.running);
        assert!(st.status_message.contains("已暂停自动重试"));
        // An unavailable control file is not an explicit request to retry.
        runner.tick();
        assert!(runner.failure.is_some());
        record_owner_gnb_spec(&root, Some(spec.clone())).unwrap();
        runner.tick();
        assert_eq!(runner.failure.as_ref().unwrap().count, GNB_MAX_FAILURES);
        record_owner_gnb_spec(
            &root,
            Some(OwnerGnbSpec {
                enabled: false,
                ..spec.clone()
            }),
        )
        .unwrap();
        runner.tick();
        assert!(runner.failure.is_none());
        assert_eq!(read_service_gnb_status(&root).unwrap().status_kind, "info");
        record_owner_gnb_spec(&root, Some(spec.clone())).unwrap();
        runner.tick();
        assert_eq!(runner.failure.as_ref().unwrap().count, 1);
        assert!(!read_service_gnb_status(&root).unwrap().binary_found);
        record_owner_gnb_spec(
            &root,
            Some(OwnerGnbSpec {
                configuration_id: 8,
                ..spec
            }),
        )
        .unwrap();
        runner.tick();
        assert_eq!(runner.failure.as_ref().unwrap().count, 1);
        assert_eq!(read_service_gnb_status(&root).unwrap().configuration_id, 8);
    }

    #[test]
    fn only_sustained_ready_samples_restore_the_retry_budget() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_owned();
        let mut runner = GnbServiceRunner::new(root.join("missing.exe"), root);
        let now = Instant::now();
        runner.record_failure(OwnerGnbSpec::default(), "启动失败".into(), now);
        let start = now + GNB_RESPAWN_BACKOFF;
        runner.observe_readiness(true, start);
        runner.observe_readiness(false, start + Duration::from_secs(29));
        runner.observe_readiness(true, start + Duration::from_secs(30));
        runner.observe_readiness(true, start + Duration::from_secs(59));
        assert!(runner.failure.is_some());
        runner.observe_readiness(true, start + Duration::from_secs(60));
        assert!(runner.failure.is_none());
    }

    #[test]
    fn resolves_only_sibling_gnb_subdir_or_exe_dir_and_locks_ctl_block() {
        let tmp = tempfile::tempdir().unwrap();
        let svc_dir = tmp.path().join("svc_bin");
        std::fs::create_dir_all(svc_dir.join("gnb")).unwrap();
        let fake_svc_exe = svc_dir.join("yq-service.exe");
        std::fs::write(&fake_svc_exe, b"svc").unwrap();

        let empty = resolve_service_gnb_binaries(&fake_svc_exe);
        assert!(!empty.binary_found());

        std::fs::write(svc_dir.join("gnb").join("gnb.exe"), b"gnb").unwrap();
        std::fs::write(svc_dir.join("gnb").join("gnb_ctl.exe"), b"ctl").unwrap();
        std::fs::write(svc_dir.join("gnb").join("wintun.dll"), b"wintun").unwrap();

        let found = resolve_service_gnb_binaries(&fake_svc_exe);
        assert!(found.binary_found());
        assert!(found.wintun_found());
        assert_eq!(found.gnb_exe.unwrap(), svc_dir.join("gnb").join("gnb.exe"));

        let data_root = tmp.path().join("ProgramData_YQdesk");
        let ctl_path = locked_service_ctl_block_path(&data_root, &test_protected_sddl()).unwrap();
        assert_eq!(ctl_path, data_root.join("gnb").join("gnb.map"));
        // Verify zero-secret gnb_status.json lives at root, outside `gnb\`.
        assert_eq!(
            service_gnb_status_path(&data_root),
            data_root.join("gnb_status.json")
        );
    }

    #[test]
    fn service_never_publishes_a_pid_alone_as_a_ready_interface() {
        let bins = ServiceGnbBinaries {
            gnb_exe: Some("gnb.exe".into()),
            gnb_ctl_exe: Some("gnb_ctl.exe".into()),
            wintun_dll: Some("wintun.dll".into()),
        };
        let spec = OwnerGnbSpec {
            configuration_id: 12,
            enabled: true,
            node_id: 1001,
            virtual_ip: "172.25.0.9".into(),
            ..Default::default()
        };
        let ctl = yq_core::gnb::parse_gnb_ctl_status(
            "node 1001\ntun_ipv4 172.25.0.9\nipv4 Local node\nnode 1002\ntun_ipv4 172.25.0.10\nipv4 Direct Point to Point"
        ).unwrap();
        let mut old = ctl.clone();
        old.local_node_id = Some(9001);
        for failed in [
            service_ctl_status(&bins, &spec, 23, Err("timeout".into())),
            service_ctl_status(&bins, &spec, 23, Ok(Default::default())),
            service_ctl_status(&bins, &spec, 23, Ok(old)),
            service_ctl_status(&bins, &spec, 0, Ok(ctl.clone())),
        ] {
            assert_eq!(failed.configuration_id, 12);
            assert!(!failed.running);
            assert!(failed.virtual_ip.is_empty());
            assert_eq!(failed.local_node_id, 0);
            assert_eq!(failed.direct_peer_count, 0);
            assert!(failed.peers.is_empty());
        }
        let recovered = service_ctl_status(&bins, &spec, 23, Ok(ctl));
        assert!(recovered.running);
        assert_eq!(recovered.virtual_ip, spec.virtual_ip);
        assert_eq!(recovered.direct_peer_count, 1);
    }

    #[test]
    fn runner_rejects_option_injection_and_ctl_block_override_before_spawn() {
        let tmp = tempfile::tempdir().unwrap();
        let svc_dir = tmp.path().join("bin");
        std::fs::create_dir_all(svc_dir.join("gnb")).unwrap();
        let fake_svc_exe = svc_dir.join("yq-service.exe");
        std::fs::write(svc_dir.join("gnb").join("gnb.exe"), b"not-pe").unwrap();
        std::fs::write(svc_dir.join("gnb").join("gnb_ctl.exe"), b"not-pe").unwrap();
        std::fs::write(svc_dir.join("gnb").join("wintun.dll"), b"not-pe").unwrap();

        let root_dir = tmp.path().join("ProgramData");
        record_owner_gnb_spec(
            &root_dir,
            Some(OwnerGnbSpec {
                configuration_id: 1,
                enabled: true,
                mode: "room".to_owned(),
                node_id: 1001,
                virtual_ip: "10.199.1.1".to_owned(),
                index_addr: "-e evil.exe".to_owned(),
                node_route: "1001|10.199.1.1|255.255.0.0".to_owned(),
                passcode: "a1b2c3d4".to_owned(),
                listen_port: 9002,
                custom_conf_dir: String::new(),
            }),
        )
        .unwrap();

        let mut runner =
            GnbServiceRunner::new_with_sddl(fake_svc_exe, root_dir.clone(), test_protected_sddl());
        runner.tick();

        let st = read_service_gnb_status(&root_dir).expect("error status written");
        assert_eq!(st.configuration_id, 1);
        assert!(!st.running);
        assert_eq!(st.status_kind, "error");
        assert!(st.status_message.contains("'-'"));
        assert!(root_dir.join("gnb_status.json").is_file());

        record_owner_gnb_spec(
            &root_dir,
            Some(OwnerGnbSpec {
                enabled: false,
                ..OwnerGnbSpec::default()
            }),
        )
        .unwrap();
        runner.tick();
        let st_off = read_service_gnb_status(&root_dir).unwrap();
        assert!(!st_off.running);
        assert_eq!(st_off.status_kind, "info");
    }

    #[test]
    fn stage_custom_conf_copies_to_system_dir_and_blocks_ctl_block_or_oversize() {
        let tmp = tempfile::tempdir().unwrap();
        let user_conf = tmp.path().join("user_1001");
        std::fs::create_dir_all(user_conf.join("security")).unwrap();
        std::fs::write(user_conf.join("node.conf"), "nodeid 1001\nlisten 9004\n").unwrap();
        std::fs::write(
            user_conf.join("route.conf"),
            "1001|10.1.0.1|255.255.0.0\n1002|10.1.0.2|255.255.0.0\n",
        )
        .unwrap();
        std::fs::write(
            user_conf.join("security").join("1001.private"),
            "aa".repeat(64),
        )
        .unwrap();
        std::fs::write(user_conf.join("gnb.map"), b"volatile-ignored").unwrap();

        let gnb_dir = tmp.path().join("svc_gnb");
        std::fs::create_dir_all(&gnb_dir).unwrap();
        apply_sddl_to_path(&gnb_dir, &test_protected_sddl()).unwrap();

        let staged = stage_custom_conf_dir_for_service(&user_conf, &gnb_dir).expect("stage ok");
        assert_eq!(staged, gnb_dir.join("staged_conf"));
        assert!(staged.join("node.conf").is_file());
        assert!(staged.join("route.conf").is_file());
        assert!(staged.join("security").join("1001.private").is_file());
        assert!(!staged.join("gnb.map").exists());

        // Injecting `ctl-block` into `user_conf/node.conf` must fail staging!
        std::fs::write(
            user_conf.join("node.conf"),
            "nodeid 1001\nctl-block C:\\Windows\\win.ini\n",
        )
        .unwrap();
        assert!(stage_custom_conf_dir_for_service(&user_conf, &gnb_dir).is_err());

        // Oversized (> 1 MiB) directory must fail staging!
        std::fs::write(user_conf.join("node.conf"), "nodeid 1001\n").unwrap();
        std::fs::write(
            user_conf.join("huge.bin"),
            vec![0x41u8; (MAX_CUSTOM_CONF_STAGED_BYTES as usize) + 10],
        )
        .unwrap();
        let err = stage_custom_conf_dir_for_service(&user_conf, &gnb_dir).unwrap_err();
        assert!(err.contains("1 MiB"), "unexpected err: {err}");

        // Protected service private/ and gnb/ directories must be rejected outright.
        let private_dir = tmp.path().join("private");
        std::fs::create_dir_all(&private_dir).unwrap();
        let err = stage_custom_conf_dir_for_service(&private_dir, &gnb_dir).unwrap_err();
        assert!(err.contains("受保护目录"), "unexpected err: {err}");
        let err = stage_custom_conf_dir_for_service(&gnb_dir, &gnb_dir).unwrap_err();
        assert!(err.contains("受保护目录"), "unexpected err: {err}");
    }
}
