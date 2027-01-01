//! OpenGNB (`gnb`) client coordinator for `yq-ffi`:
//! binary & WHQL `wintun.dll` discovery, `<data_dir>/gnb_settings.json`
//! zero-plaintext persistence, `/api/v1/gnb/{account,room}` route coordination,
//! zero-UAC `YQdeskService` delegation, non-service elevated/UAC runner,
//! device `gnb_ip` enrichment, and `2.5s` zero-relay direct-dial priority.

use std::collections::{HashMap, HashSet};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use iroh::{EndpointId, SecretKey};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, watch};
use yq_core::directory::{DirectoryError, GnbAccountRequest, GnbRoomRequest};
use yq_core::gnb::{
    DEFAULT_GNB_INDEX_ADDR, DEFAULT_GNB_LISTEN_PORT, DEFAULT_GNB_WIRE_PASSCODE_HEX, GnbBinaryProbe,
    GnbCtlStatus, GnbMeshLease, GnbMeshPeer, GnbMode, build_validated_gnb_args, clear_gnb_ctl_map,
    compute_gnb_room_proof, derive_gnb_wire_passcode_hex, ensure_path_not_reparse_point,
    normalize_and_validate_gnb_index_addr, parse_gnb_conf_dir, sample_gnb_ctl_on_interface,
    validate_gnb_node_id, validate_gnb_node_route, validate_gnb_passcode_hex, validate_gnb_room_id,
    validate_gnb_room_proof,
};
use yq_core::settings::{AccountSessionStore, SettingsStore};

use crate::auth_store::DirectoryHandle;
use crate::presence_host::LanDiscoveryCache;
use crate::service_host::{ServiceCoordinator, read_service_gnb_status};
use crate::service_ipc::{
    OwnerGnbBindings, OwnerGnbSpec, invalidate_owner_gnb_bindings, owner_control_path,
    record_owner_gnb_lease, record_owner_gnb_spec,
};
use crate::state::{
    AppState, DeviceSnapshot, GnbPeerSnapshot, GnbSnapshot, LanDeviceSnapshot, local_host_name,
    normalize_short_id,
};

pub const GNB_CTL_POLL_INTERVAL: Duration = Duration::from_millis(2_500);
/// Hard wall-clock timeout for a single `gnb_ctl.exe` invocation (`2s`).
pub const GNB_CTL_TIMEOUT: Duration = Duration::from_secs(2);
const GNB_LEASE_REFRESH_INTERVAL: Duration = Duration::from_secs(15);

// A failed launch and a process that exits before giving stable samples
// consume the same budget. Clicking Apply starts a new explicit attempt.
#[derive(Default)]
struct LocalStarts {
    attempts: u8,
    retry_at: Option<Instant>,
    healthy_since: Option<Instant>,
}

impl LocalStarts {
    fn blocked(&self, now: Instant) -> bool {
        self.attempts >= 5 || self.retry_at.is_some_and(|t| now < t)
    }

    fn reserve(&mut self, now: Instant) -> bool {
        self.healthy_since = None;
        if self.blocked(now) {
            return false;
        }
        self.retry_at = Some(now + Duration::from_secs(5 << self.attempts));
        self.attempts += 1;
        true
    }

    fn sample(&mut self, now: Instant, ready: bool) {
        if !ready {
            self.healthy_since = None;
        } else if now.duration_since(*self.healthy_since.get_or_insert(now))
            >= Duration::from_secs(30)
        {
            *self = Self::default();
        }
    }
}

fn default_mode_string() -> String {
    GnbMode::Account.as_str().to_owned()
}
fn default_index_addr_string() -> String {
    DEFAULT_GNB_INDEX_ADDR.to_owned()
}
fn default_listen_port() -> u16 {
    DEFAULT_GNB_LISTEN_PORT
}

/// Persisted GNB client configuration at `<data_dir>/gnb_settings.json` (zero plaintext passcodes).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GnbSettingsFile {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_mode_string")]
    pub mode: String,
    #[serde(default)]
    pub room_id: String,
    #[serde(default)]
    pub passcode_set: bool,
    #[serde(default)]
    pub proof_room_id: String,
    #[serde(default)]
    pub room_proof: String,
    #[serde(default)]
    pub room_wire_passcode: String,
    #[serde(default)]
    pub custom_conf_dir: String,
    #[serde(default = "default_index_addr_string")]
    pub index_addr: String,
    #[serde(default = "default_listen_port")]
    pub listen_port: u16,
}

impl Default for GnbSettingsFile {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: default_mode_string(),
            room_id: String::new(),
            passcode_set: false,
            proof_room_id: String::new(),
            room_proof: String::new(),
            room_wire_passcode: String::new(),
            custom_conf_dir: String::new(),
            index_addr: default_index_addr_string(),
            listen_port: default_listen_port(),
        }
    }
}

pub fn gnb_settings_path(data_dir: &Path) -> PathBuf {
    data_dir.join("gnb_settings.json")
}

pub fn load_gnb_settings(data_dir: &Path) -> GnbSettingsFile {
    read_saved_settings(data_dir).unwrap_or_default()
}

fn read_saved_settings(data_dir: &Path) -> Option<GnbSettingsFile> {
    if ensure_path_not_reparse_point(data_dir).is_err() {
        return None;
    }
    let path = gnb_settings_path(data_dir);
    if ensure_path_not_reparse_point(&path).is_err() {
        return None;
    }
    std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<GnbSettingsFile>(&bytes).ok())
}

// An old service builds its own command line and cannot inherit the new
// probing policy from the GUI. Never give it a new lease. Stop stays available.
fn require_bounded_service(root: &Path, now: u64) -> Result<(), String> {
    let status = crate::service_host::read_service_status(root)
        .filter(|s| crate::service_host::is_status_fresh(s, now))
        .ok_or("系统服务状态已过期，等待刷新。仍可使用局域网直连")?;
    if !status.bounded_gnb_probes {
        return Err("系统服务未确认 GNB 探测限制，已暂停交接。请用同一安装包升级系统服务，仍可使用局域网直连".into());
    }
    Ok(())
}

const STOP_PENDING: &str = "本地 GNB 已停用，系统服务关闭请求写入失败，正在重试";

fn send_service_stop(root: &Path, mode: &str) -> Result<OwnerGnbSpec, String> {
    let off = OwnerGnbSpec {
        enabled: false,
        mode: mode.to_owned(),
        ..Default::default()
    };
    record_owner_gnb_spec(root, Some(off.clone())).map_err(|_| STOP_PENDING.to_owned())?;
    Ok(off)
}

pub fn save_gnb_settings(data_dir: &Path, settings: &GnbSettingsFile) -> Result<(), String> {
    ensure_path_not_reparse_point(data_dir)?;
    std::fs::create_dir_all(data_dir).map_err(|e| format!("无法创建数据目录：{e}"))?;
    ensure_path_not_reparse_point(data_dir)?;
    let path = gnb_settings_path(data_dir);
    ensure_path_not_reparse_point(&path)?;
    let tmp = data_dir.join("gnb_settings.json.tmp");
    ensure_path_not_reparse_point(&tmp)?;
    let bytes = serde_json::to_vec_pretty(settings)
        .map_err(|e| format!("序列化 gnb_settings.json 失败：{e}"))?;
    std::fs::write(&tmp, &bytes).map_err(|e| format!("写入 gnb_settings.json.tmp 失败：{e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("保存 gnb_settings.json 失败：{e}")
    })
}

/// Probes the packaged GNB directory, then the executable directory (plus the
/// versioned release runtime cache, isolated from older Dev binaries,
/// in debug builds only).
#[cfg(not(target_os = "macos"))]
pub fn probe_gnb_binaries_for_gui() -> GnbBinaryProbe {
    let mut dirs = Vec::with_capacity(3);
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        dirs.push(exe_dir.join("gnb"));
        dirs.push(exe_dir.to_path_buf());
    }
    #[cfg(debug_assertions)]
    dirs.push(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/gnb-win64-1.7.0-winthreads"),
    );

    let mut fallback = GnbBinaryProbe::default();
    for dir in dirs {
        if let Some(found) = yq_core::gnb::probe_gnb_in_dir(&dir) {
            if found.binary_found && found.wintun_found {
                return found;
            }
            if (found.binary_found && !fallback.binary_found) || fallback.gnb_exe.is_none() {
                fallback = found;
            }
        }
    }
    fallback
}

#[cfg(target_os = "macos")]
pub fn probe_gnb_binaries_for_gui() -> GnbBinaryProbe {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(crate::macos_gnb::probe))
        .unwrap_or_default()
}

/// Builds validated `gnb.exe` CLI argument vector (never passed through `cmd /c`).
pub fn build_validated_gnb_cli_args(
    spec: &OwnerGnbSpec,
    ctl_block_path: &Path,
) -> Result<Vec<String>, String> {
    build_validated_gnb_args(
        &spec.mode,
        spec.node_id,
        &spec.index_addr,
        &spec.node_route,
        &spec.passcode,
        spec.listen_port,
        &spec.custom_conf_dir,
        ctl_block_path,
    )
}

// Routes and lease identities live in one snapshot, scoped to this runtime.
// Never union an old process-wide index with a newer room or service sample.
fn mesh_ips(gnb: &GnbSnapshot) -> HashSet<Ipv4Addr> {
    let local = gnb.virtual_ip.trim().parse().ok();
    let mut result = HashSet::new();
    let mut add = |node, ip: &str| {
        if (node == 0 || node != gnb.local_node_id)
            && let Ok(ip) = ip.trim().parse::<Ipv4Addr>()
            && Some(ip) != local
            && !ip.is_unspecified()
        {
            result.insert(ip);
        }
    };
    if gnb.lease_peers.is_empty() {
        for p in &gnb.peers {
            add(p.node_id, &p.virtual_ip);
        }
    } else {
        for p in gnb.lease_peers.iter() {
            add(p.node_id, &p.virtual_ip);
        }
    }
    result
}

pub(crate) fn configured_gnb_peer_ips(state: &AppState) -> Vec<Ipv4Addr> {
    let s = state.lock();
    if !s.gnb.running && !s.gnb.enabled {
        return Vec::new();
    }
    let mut ips: Vec<_> = mesh_ips(&s.gnb).into_iter().collect();
    ips.sort_unstable();
    ips
}

/// Sorted and unique for the dialer's membership checks.
pub(crate) fn active_gnb_peer_ips(state: &AppState) -> Vec<Ipv4Addr> {
    let s = state.lock();
    if !crate::gnb_dial::should_attempt_gnb_direct(&s.network_route_mode, s.gnb.running) {
        return Vec::new();
    }
    let mut ips: Vec<_> = mesh_ips(&s.gnb).into_iter().collect();
    ips.sort_unstable();
    ips
}

fn reset_overlay(s: &mut crate::state::AppStateSnapshot, cache: &LanDiscoveryCache) {
    cache.invalidate_gnb();
    s.gnb.generation = s.gnb.generation.wrapping_add(1);
    s.gnb.running = false;
    s.gnb.local_node_id = 0;
    s.gnb.virtual_ip.clear();
    s.gnb.direct_peer_count = 0;
    s.gnb.peers.clear();
    s.gnb.lease_peers = Default::default();
    for d in &mut s.devices {
        d.gnb_ip.clear();
        d.gnb_direct = false;
    }
    for d in &mut s.lan_devices {
        d.gnb_ip.clear();
        d.gnb_direct = false;
    }
    s.session.hud_local_gnb_ip.clear();
    s.session.hud_peer_gnb_ip.clear();
    s.session.hud_gnb_upgrade_ready = false;
    if s.session.hud_path_kind == "gnb" {
        s.session.hud_path_kind = "unknown".into();
    }
}

// The same endpoint may have multiple interfaces. A short ID, an ordinary
// mDNS announcement or a physical LAN refresh cannot prove an overlay path.
pub(crate) fn enrich_gnb_ips_on_snapshots(
    state: &AppState,
    lan_cache: &LanDiscoveryCache,
    directory_base: &[(DeviceSnapshot, String)],
    lan_snaps: &mut [LanDeviceSnapshot],
    devices: &mut [DeviceSnapshot],
) {
    let gnb = state.lock().gnb.clone();
    let active = mesh_ips(&gnb);
    let mut bindings: HashMap<String, (String, bool)> = HashMap::new();
    let mut by_lan = HashMap::new();
    let mut by_sid = HashMap::new();

    if gnb.enabled || gnb.running {
        for lp in gnb.lease_peers.iter() {
            let Ok(ip) = lp.virtual_ip.trim().parse::<Ipv4Addr>() else {
                continue;
            };
            if !active.contains(&ip) {
                continue;
            }
            let direct = gnb.running
                && gnb.peers.iter().any(|p| {
                    p.node_id == lp.node_id
                        && p.virtual_ip.trim() == lp.virtual_ip.trim()
                        && p.direct
                });
            let binding = (ip.to_string(), direct);
            if !lp.public_key.trim().is_empty() {
                bindings.insert(lp.public_key.trim().to_ascii_lowercase(), binding.clone());
            }
            // A short ID alone is just a label for an assigned address.
            let sid = normalize_short_id(&lp.short_id);
            if !sid.is_empty() {
                by_sid.insert(sid, (binding.0, false));
            }
        }
    }

    for lan in lan_snaps {
        lan.gnb_ip.clear();
        lan.gnb_direct = false;
        if !gnb.enabled && !gnb.running {
            continue;
        }
        let id = lan.id.strip_prefix("lan:").unwrap_or(&lan.id);
        let pk = lan.endpoint_id.trim().to_ascii_lowercase();
        if gnb.running
            && !pk.is_empty()
            && yq_core::discovery::id_from_txt(id).is_some_and(|v| v.to_string() == pk)
            && let Some(ip) = lan_cache
                .verified_gnb_addrs(id)
                .into_iter()
                .find_map(|sock| {
                    let std::net::IpAddr::V4(ip) = sock.ip().to_canonical() else {
                        return None;
                    };
                    (active.contains(&ip) && allows_peer(&gnb, &pk, ip)).then_some(ip)
                })
        {
            bindings.insert(pk.clone(), (ip.to_string(), true));
        }
        let found = if pk.is_empty() {
            by_sid.get(&normalize_short_id(&lan.short_id))
        } else {
            bindings.get(&pk)
        };
        if let Some(binding) = found {
            lan.gnb_ip.clone_from(&binding.0);
            lan.gnb_direct = binding.1;
            by_lan.insert(lan.id.clone(), binding.clone());
        }
    }
    let pk_by_id: HashMap<_, _> = directory_base
        .iter()
        .filter(|(_, pk)| !pk.trim().is_empty())
        .map(|(d, pk)| (normalize_short_id(&d.id), pk.trim().to_ascii_lowercase()))
        .collect();
    for dev in devices {
        dev.gnb_ip.clear();
        dev.gnb_direct = false;
        if !gnb.enabled && !gnb.running {
            continue;
        }
        if dev.is_self {
            dev.gnb_ip = gnb.virtual_ip.trim().to_owned();
            dev.gnb_direct = gnb.running && !dev.gnb_ip.is_empty();
            continue;
        }
        let sid = normalize_short_id(&dev.id);
        let found = if let Some(pk) = pk_by_id.get(&sid) {
            bindings.get(pk)
        } else {
            by_lan
                .get(&dev.lan_target)
                .or_else(|| by_lan.get(&dev.id))
                .or_else(|| by_sid.get(&sid))
        };
        if let Some((ip, direct)) = found {
            dev.gnb_ip.clone_from(ip);
            dev.gnb_direct = *direct;
        }
    }
}

/// Reject contradictory leases even if a discovery record claims the same short ID.
pub(crate) fn allows_peer(gnb: &GnbSnapshot, pk: &str, ip: Ipv4Addr) -> bool {
    gnb.lease_peers.iter().all(|p| {
        let key = p.public_key.trim();
        key.is_empty()
            || (key.eq_ignore_ascii_case(pk) == (p.virtual_ip.trim().parse::<Ipv4Addr>() == Ok(ip)))
    })
}

/// A lease can bind an endpoint to an overlay address, never just a short ID.
pub(crate) fn lease_ip(gnb: &GnbSnapshot, target_id: &EndpointId) -> Option<Ipv4Addr> {
    let pk = target_id.to_string();
    let ip = gnb
        .lease_peers
        .iter()
        .find(|p| p.public_key.trim().eq_ignore_ascii_case(&pk))?
        .virtual_ip
        .trim()
        .parse::<Ipv4Addr>()
        .ok()?;
    (!ip.is_unspecified()
        && Some(ip) != gnb.virtual_ip.trim().parse().ok()
        && allows_peer(gnb, &pk, ip))
    .then_some(ip)
}

pub trait GnbProcessBackend: Send + Sync {
    fn probe_binaries(&self) -> GnbBinaryProbe;
    fn is_running(&self) -> bool;
    fn start_or_restart(
        &self,
        probe: &GnbBinaryProbe,
        spec: &OwnerGnbSpec,
        ctl_block_path: &Path,
        user_initiated: bool,
    ) -> Result<(), String>;
    fn stop(&self);
    fn query_status(
        &self,
        probe: &GnbBinaryProbe,
        ctl_block_path: &Path,
    ) -> Result<GnbCtlStatus, String>;
}

enum RunningLocalGnb {
    Child {
        child: std::process::Child,
        #[cfg(target_os = "macos")]
        tunnel: Arc<crate::macos_gnb::Tunnel>,
        #[cfg(windows)]
        _job: Option<yq_platform_windows::job_object::KillOnCloseJob>,
        spec: OwnerGnbSpec,
    },
    #[cfg(windows)]
    Elevated {
        process_handle: usize,
        pid: u32,
        spec: OwnerGnbSpec,
    },
}

#[derive(Default)]
struct OsGnbProcessBackend {
    running: Mutex<Option<RunningLocalGnb>>,
    #[cfg(target_os = "macos")]
    stop_epoch: std::sync::atomic::AtomicUsize,
}

impl Drop for OsGnbProcessBackend {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
fn is_current_process_elevated() -> bool {
    use std::mem::size_of;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut token = HANDLE::default();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let mut elevation = TOKEN_ELEVATION::default();
    let mut ret_len = 0u32;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
    }
    .is_ok();
    unsafe {
        let _ = CloseHandle(token);
    }
    ok && elevation.TokenIsElevated != 0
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
fn spawn_gnb_via_uac_runas(gnb_exe: &Path, args: &[String]) -> Result<(usize, u32), String> {
    use std::mem::size_of;
    use windows::Win32::Foundation::ERROR_CANCELLED;
    use windows::Win32::System::Threading::GetProcessId;
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{PCWSTR, w};

    let file_wide = to_wide_nul(&gnb_exe.to_string_lossy());
    let quoted = args
        .iter()
        .map(|a| crate::service_host::quote_windows_arg(a))
        .collect::<Vec<_>>()
        .join(" ");
    let params_wide = to_wide_nul(&quoted);
    let dir_wide = to_wide_nul(
        &gnb_exe
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default(),
    );
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file_wide.as_ptr()),
        lpParameters: PCWSTR(params_wide.as_ptr()),
        lpDirectory: PCWSTR(dir_wide.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    if let Err(err) = unsafe { ShellExecuteExW(&mut sei) } {
        if err.code() == ERROR_CANCELLED.to_hresult() {
            return Err("已取消管理员授权弹窗（建议开启系统服务以免 UAC 托管）".to_owned());
        }
        return Err(format!("管理员权限拉起 gnb.exe 失败：{err}"));
    }
    if sei.hProcess.is_invalid() {
        return Err("gnb.exe 启动后未返回进程句柄".to_owned());
    }
    let pid = unsafe { GetProcessId(sei.hProcess) };
    Ok((sei.hProcess.0 as usize, pid))
}

#[cfg(windows)]
fn terminate_elevated_handle_and_close(raw_handle: usize, pid: u32) {
    use std::ffi::c_void;
    use std::mem::size_of;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{TerminateProcess, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{PCWSTR, w};

    let h = HANDLE(raw_handle as *mut c_void);
    if h.is_invalid() {
        return;
    }
    unsafe {
        if WaitForSingleObject(h, 0) != WAIT_OBJECT_0 {
            let _ = TerminateProcess(h, 1);
            if WaitForSingleObject(h, 250) != WAIT_OBJECT_0 && pid > 0 {
                let sys_root = std::env::var_os("SystemRoot")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
                let taskkill_path = sys_root.join("System32").join("taskkill.exe");
                let file_wide = to_wide_nul(&taskkill_path.to_string_lossy());
                let params_wide = to_wide_nul(&format!("/PID {pid} /T /F"));
                let mut sei = SHELLEXECUTEINFOW {
                    cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                    fMask: SEE_MASK_NOCLOSEPROCESS,
                    lpVerb: w!("runas"),
                    lpFile: PCWSTR(file_wide.as_ptr()),
                    lpParameters: PCWSTR(params_wide.as_ptr()),
                    nShow: SW_HIDE.0,
                    ..Default::default()
                };
                if ShellExecuteExW(&mut sei).is_ok() && !sei.hProcess.is_invalid() {
                    let _ = WaitForSingleObject(sei.hProcess, 3_000);
                    let _ = CloseHandle(sei.hProcess);
                }
            }
        }
        let _ = CloseHandle(h);
    }
}

fn check_alive_in_slot(slot: &mut Option<RunningLocalGnb>) -> bool {
    match slot {
        Some(RunningLocalGnb::Child { child, .. }) => match child.try_wait() {
            Ok(None) => true,
            _ => {
                *slot = None;
                false
            }
        },
        #[cfg(windows)]
        Some(RunningLocalGnb::Elevated { process_handle, .. }) => {
            use std::ffi::c_void;
            use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
            use windows::Win32::System::Threading::WaitForSingleObject;
            let h = HANDLE(*process_handle as *mut c_void);
            if !h.is_invalid() && unsafe { WaitForSingleObject(h, 0) != WAIT_OBJECT_0 } {
                true
            } else {
                if !h.is_invalid() {
                    unsafe {
                        let _ = CloseHandle(h);
                    }
                }
                *slot = None;
                false
            }
        }
        None => false,
    }
}

fn stop_slot(slot: &mut Option<RunningLocalGnb>) {
    let Some(running) = slot.take() else {
        return;
    };
    match running {
        RunningLocalGnb::Child { mut child, .. } => {
            let _ = child.kill();
            let _ = child.wait();
        }
        #[cfg(windows)]
        RunningLocalGnb::Elevated {
            process_handle,
            pid,
            ..
        } => {
            terminate_elevated_handle_and_close(process_handle, pid);
        }
    }
}

impl GnbProcessBackend for OsGnbProcessBackend {
    fn probe_binaries(&self) -> GnbBinaryProbe {
        probe_gnb_binaries_for_gui()
    }

    fn is_running(&self) -> bool {
        let mut guard = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        check_alive_in_slot(&mut guard)
    }

    fn start_or_restart(
        &self,
        probe: &GnbBinaryProbe,
        spec: &OwnerGnbSpec,
        ctl_block_path: &Path,
        user_initiated: bool,
    ) -> Result<(), String> {
        #[cfg(not(windows))]
        {
            #[cfg(not(target_os = "macos"))]
            let _ = user_initiated;
            #[cfg(target_os = "macos")]
            let ip = crate::macos_gnb::lease_address(spec)?;
            let gnb_bin = probe
                .gnb_exe
                .as_ref()
                .ok_or_else(|| "未找到同目录 OpenGNB 可执行文件 (gnb)".to_owned())?;
            ensure_path_not_reparse_point(gnb_bin)?;
            if let Some(parent) = ctl_block_path.parent() {
                ensure_path_not_reparse_point(parent)?;
                std::fs::create_dir_all(parent).map_err(|e| format!("无法创建控制块目录：{e}"))?;
                ensure_path_not_reparse_point(parent)?;
            }
            let args = build_validated_gnb_cli_args(spec, ctl_block_path)?;
            let mut guard = self.running.lock().unwrap_or_else(PoisonError::into_inner);
            #[cfg(target_os = "macos")]
            let mut cached = None;
            if check_alive_in_slot(&mut guard) {
                #[cfg(not(target_os = "macos"))]
                if matches!(guard.as_ref(), Some(RunningLocalGnb::Child { spec: cur, .. }) if cur == spec)
                {
                    return Ok(());
                }
                #[cfg(target_os = "macos")]
                if let Some(RunningLocalGnb::Child {
                    spec: cur, tunnel, ..
                }) = guard.as_ref()
                {
                    use crate::macos_gnb::{Reuse, reuse};
                    match reuse(cur, spec, user_initiated, ctl_block_path, || {
                        yq_core::gnb::gnb_interface_up(ip, Some(&tunnel.name))
                    })? {
                        Reuse::Process => return Ok(()),
                        Reuse::Tunnel => cached = Some(Arc::clone(tunnel)),
                        Reuse::Neither => {}
                    }
                }
                stop_slot(&mut guard);
            }
            #[cfg(target_os = "macos")]
            let tunnel = if let Some(tunnel) = cached {
                tunnel
            } else {
                if !user_initiated {
                    return Err(crate::macos_gnb::APPLY.into());
                }
                let epoch = self.stop_epoch.load(Ordering::Acquire);
                let cancelled = || self.stop_epoch.load(Ordering::Acquire) != epoch;
                drop(guard);
                let tunnel = Arc::new(crate::macos_gnb::authorize(ip, cancelled)?);
                guard = self.running.lock().unwrap_or_else(PoisonError::into_inner);
                if cancelled() || guard.is_some() {
                    return Err("组网已更改，取消上次启动".into());
                }
                tunnel
            };
            clear_gnb_ctl_map(ctl_block_path)?;
            let mut cmd = std::process::Command::new(gnb_bin);
            cmd.args(&args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            #[cfg(target_os = "macos")]
            cmd.stdin(tunnel.file.try_clone().map_err(|e| e.to_string())?);
            if let Some(bin_dir) = gnb_bin.parent() {
                cmd.current_dir(bin_dir);
            }
            let child = cmd.spawn().map_err(|e| format!("启动 OpenGNB 失败：{e}"))?;
            *guard = Some(RunningLocalGnb::Child {
                child,
                #[cfg(target_os = "macos")]
                tunnel,
                spec: spec.clone(),
            });
            Ok(())
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let gnb_exe = probe
                .gnb_exe
                .as_ref()
                .ok_or_else(|| "未找到 gnb.exe 组件".to_owned())?;
            if !probe.wintun_found {
                return Err("未找到微软签名驱动组件 wintun.dll".to_owned());
            }
            ensure_path_not_reparse_point(gnb_exe)?;
            if let Some(parent) = ctl_block_path.parent() {
                ensure_path_not_reparse_point(parent)?;
                std::fs::create_dir_all(parent).map_err(|e| format!("无法创建控制块目录：{e}"))?;
                ensure_path_not_reparse_point(parent)?;
            }
            let args = build_validated_gnb_cli_args(spec, ctl_block_path)?;

            let mut guard = self.running.lock().unwrap_or_else(PoisonError::into_inner);
            if check_alive_in_slot(&mut guard) {
                let same_spec = match guard.as_ref() {
                    Some(RunningLocalGnb::Child { spec: cur, .. }) => cur == spec,
                    Some(RunningLocalGnb::Elevated { spec: cur, .. }) => cur == spec,
                    None => false,
                };
                if same_spec {
                    return Ok(());
                }
                if matches!(guard.as_ref(), Some(RunningLocalGnb::Elevated { .. }))
                    && !is_current_process_elevated()
                    && !user_initiated
                {
                    return Err("组网配置已更新，请点击「保存并应用」授权重启 GNB".into());
                }
                stop_slot(&mut guard);
            }
            yq_core::gnb::verify_windows_gnb_runtime(gnb_exe)?;
            clear_gnb_ctl_map(ctl_block_path)?;

            if is_current_process_elevated() {
                let mut cmd = std::process::Command::new(gnb_exe);
                cmd.args(&args)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .creation_flags(0x0800_0000);
                if let Some(bin_dir) = gnb_exe.parent() {
                    cmd.current_dir(bin_dir);
                }
                let child = cmd
                    .spawn()
                    .map_err(|e| format!("启动 gnb.exe 子进程失败：{e}"))?;
                let job = match yq_platform_windows::job_object::KillOnCloseJob::new() {
                    Ok(j) => {
                        if let Err(err) = j.assign_child(&child) {
                            tracing::warn!(error = %err, "绑定本地 gnb.exe 至 Job Object 失败");
                            None
                        } else {
                            Some(j)
                        }
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "创建本地 gnb.exe Job Object 失败");
                        None
                    }
                };
                *guard = Some(RunningLocalGnb::Child {
                    child,
                    _job: job,
                    spec: spec.clone(),
                });
                Ok(())
            } else {
                if !user_initiated {
                    return Err(
                        "未开启系统服务：请点击「保存并应用」授权管理员启动 WinTun 网卡（推荐开启系统服务免 UAC 自动组网）"
                            .to_owned(),
                    );
                }
                let (handle, pid) = spawn_gnb_via_uac_runas(gnb_exe, &args)?;
                *guard = Some(RunningLocalGnb::Elevated {
                    process_handle: handle,
                    pid,
                    spec: spec.clone(),
                });
                Ok(())
            }
        }
    }

    fn stop(&self) {
        let mut taken = {
            let mut guard = self.running.lock().unwrap_or_else(PoisonError::into_inner);
            #[cfg(target_os = "macos")]
            self.stop_epoch.fetch_add(1, Ordering::Release);
            guard.take()
        };
        stop_slot(&mut taken);
    }

    fn query_status(
        &self,
        probe: &GnbBinaryProbe,
        ctl_block_path: &Path,
    ) -> Result<GnbCtlStatus, String> {
        let ctl_exe = probe
            .gnb_ctl_exe
            .as_ref()
            .ok_or_else(|| "未找到 gnb_ctl.exe".to_owned())?;
        #[cfg(target_os = "macos")]
        let name = match self
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            Some(RunningLocalGnb::Child { tunnel, .. }) => Some(tunnel.name.clone()),
            None => return Err("Mac 虚拟网卡尚未就绪".into()),
        };
        #[cfg(not(target_os = "macos"))]
        let name: Option<String> = None;
        sample_gnb_ctl_on_interface(ctl_exe, ctl_block_path, GNB_CTL_TIMEOUT, name.as_deref())
    }
}

pub struct GnbHost {
    runtime: tokio::runtime::Handle,
    data_dir: PathBuf,
    secret_key: SecretKey,
    state: Arc<AppState>,
    controlling_short_id: Arc<Mutex<Option<String>>>,
    lan_cache: Arc<LanDiscoveryCache>,
    service: Arc<ServiceCoordinator>,
    backend: Arc<dyn GnbProcessBackend>,
    busy: Arc<AtomicBool>,
    user_trigger: Arc<AtomicBool>,
    force_lease_refresh: Arc<AtomicBool>,
    wake_notify: Arc<Notify>,
    shutdown_tx: watch::Sender<bool>,
}

impl GnbHost {
    pub(crate) fn new(
        runtime: tokio::runtime::Handle,
        data_dir: PathBuf,
        secret_key: SecretKey,
        state: Arc<AppState>,
        controlling_short_id: Arc<Mutex<Option<String>>>,
        lan_cache: Arc<LanDiscoveryCache>,
        service: Arc<ServiceCoordinator>,
    ) -> Self {
        Self::new_with_backend(
            runtime,
            data_dir,
            secret_key,
            state,
            controlling_short_id,
            lan_cache,
            service,
            Arc::new(OsGnbProcessBackend::default()),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_with_backend(
        runtime: tokio::runtime::Handle,
        data_dir: PathBuf,
        secret_key: SecretKey,
        state: Arc<AppState>,
        controlling_short_id: Arc<Mutex<Option<String>>>,
        lan_cache: Arc<LanDiscoveryCache>,
        service: Arc<ServiceCoordinator>,
        backend: Arc<dyn GnbProcessBackend>,
    ) -> Self {
        let saved = load_gnb_settings(&data_dir);
        let probe = backend.probe_binaries();
        let delegated = service.is_delegated();
        let supported = cfg!(any(windows, target_os = "macos"));
        let ready = supported && probe.binary_found && (!cfg!(windows) || probe.wintun_found);
        let msg = if !supported {
            "当前平台暂不支持 OpenGNB 虚拟专网"
        } else if cfg!(target_os = "macos") && !ready {
            "未检测到兼容的 Mac 版 OpenGNB 组件"
        } else if !ready {
            "未检测到完整的 OpenGNB / WinTun 组件"
        } else if cfg!(target_os = "macos") {
            "Mac 版 OpenGNB 已就绪，点击「保存并应用」授权创建虚拟网卡"
        } else if saved.enabled {
            "正在准备 OpenGNB 虚拟专网…"
        } else {
            "WinTun 微软签名虚拟网卡组件已就绪"
        };
        state.update(|s| {
            s.gnb = GnbSnapshot {
                supported,
                binary_found: probe.binary_found,
                wintun_found: probe.wintun_found,
                enabled: saved.enabled,
                service_managed: delegated,
                mode: saved.mode.clone(),
                room_id: saved.room_id.clone(),
                passcode_set: saved.passcode_set,
                custom_conf_dir: saved.custom_conf_dir.clone(),
                index_addr: if saved.index_addr.trim().is_empty() {
                    DEFAULT_GNB_INDEX_ADDR.to_owned()
                } else {
                    saved.index_addr.clone()
                },
                status_message: msg.to_owned(),
                status_kind: if ready { "info" } else { "error" }.to_owned(),
                ..GnbSnapshot::default()
            };
        });

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let host = Self {
            runtime: runtime.clone(),
            data_dir,
            secret_key,
            state,
            controlling_short_id,
            lan_cache,
            service,
            backend,
            busy: Arc::new(AtomicBool::new(false)),
            user_trigger: Arc::new(AtomicBool::new(false)),
            force_lease_refresh: Arc::new(AtomicBool::new(true)),
            wake_notify: Arc::new(Notify::new()),
            shutdown_tx,
        };
        host.spawn_supervisor(shutdown_rx);
        host
    }

    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        self.backend.stop();
        self.state.update(|s| reset_overlay(s, &self.lan_cache));
    }

    pub fn refresh(&self) -> Result<String, String> {
        self.force_lease_refresh.store(true, Ordering::Release);
        self.wake_notify.notify_one();
        self.lan_cache.trigger_refresh();
        Ok("正在刷新 OpenGNB 节点与直连状态…".to_owned())
    }

    pub fn save_and_toggle(
        &self,
        enabled: bool,
        mode_raw: &str,
        room_id_raw: &str,
        passcode_raw: &str,
        custom_conf_dir_raw: &str,
        index_addr_raw: &str,
    ) -> Result<String, String> {
        let Some(mode) = GnbMode::parse(mode_raw) else {
            return Err(format!("不支持的 OpenGNB 组网模式：{mode_raw}"));
        };
        #[cfg(target_os = "macos")]
        if enabled {
            crate::macos_gnb::check_config(mode, &self.backend.probe_binaries())?;
        }
        let index_addr = normalize_and_validate_gnb_index_addr(index_addr_raw)?;
        let prev = load_gnb_settings(&self.data_dir);
        let mut next = GnbSettingsFile {
            enabled,
            mode: mode.as_str().to_owned(),
            room_id: room_id_raw.trim().to_owned(),
            passcode_set: prev.passcode_set,
            proof_room_id: prev.proof_room_id.clone(),
            room_proof: prev.room_proof.clone(),
            room_wire_passcode: prev.room_wire_passcode.clone(),
            custom_conf_dir: custom_conf_dir_raw.trim().to_owned(),
            index_addr: index_addr.clone(),
            listen_port: prev.listen_port,
        };

        match mode {
            GnbMode::Account => {
                if enabled {
                    let acct = AccountSessionStore::open(&self.data_dir)
                        .and_then(|s| s.load())
                        .unwrap_or_default();
                    if !acct.is_logged_in() {
                        let msg = "同账号自动组网需要先登录 YQdesk 账号（或改用「房间号组网」）"
                            .to_owned();
                        self.set_error_snapshot(&next, &msg);
                        return Err(msg);
                    }
                }
            }
            GnbMode::Room => {
                if enabled || !room_id_raw.trim().is_empty() {
                    match validate_gnb_room_id(room_id_raw) {
                        Ok(valid_room) => next.room_id = valid_room,
                        Err(err) => {
                            self.set_error_snapshot(&next, &err);
                            return Err(err);
                        }
                    }
                }
                let trimmed_pass = passcode_raw.trim();
                if !trimmed_pass.is_empty() {
                    if !next.room_id.is_empty() {
                        next.room_proof = compute_gnb_room_proof(&next.room_id, trimmed_pass);
                        next.proof_room_id = next.room_id.clone();
                    }
                    next.room_wire_passcode = derive_gnb_wire_passcode_hex(trimmed_pass);
                    next.passcode_set = true;
                } else if next.passcode_set {
                    if enabled
                        && (next.proof_room_id != next.room_id
                            || validate_gnb_room_proof(&next.room_proof).is_err())
                    {
                        let msg = "切换房间号后请重新输入该房间的组网口令".to_owned();
                        self.set_error_snapshot(&next, &msg);
                        return Err(msg);
                    }
                } else if !next.room_id.is_empty() {
                    next.room_proof = compute_gnb_room_proof(&next.room_id, "");
                    next.proof_room_id = next.room_id.clone();
                    next.room_wire_passcode = DEFAULT_GNB_WIRE_PASSCODE_HEX.to_owned();
                }
            }
            GnbMode::CustomConf => {
                if enabled && let Err(err) = parse_gnb_conf_dir(Path::new(&next.custom_conf_dir)) {
                    self.set_error_snapshot(&next, &err);
                    return Err(err);
                }
            }
        }

        save_gnb_settings(&self.data_dir, &next)?;
        // A replacement lease may involve a directory round trip. Never
        // authorize the previous room's peers while waiting for that result.
        if next != prev {
            invalidate_owner_gnb_bindings(self.service.status_root());
        }
        let probe = self.backend.probe_binaries();
        let delegated = self.service.is_delegated();

        if !enabled {
            self.backend.stop();
            let stop = if delegated || owner_control_path(self.service.status_root()).is_file() {
                send_service_stop(self.service.status_root(), &next.mode).map(|_| ())
            } else {
                Ok(())
            };
            self.state.update(|s| {
                s.gnb.binary_found = probe.binary_found;
                s.gnb.wintun_found = probe.wintun_found;
                s.gnb.enabled = false;
                reset_overlay(s, &self.lan_cache);
                s.gnb.busy = false;
                s.gnb.service_managed = delegated;
                s.gnb.mode = next.mode.clone();
                s.gnb.room_id = next.room_id.clone();
                s.gnb.passcode_set = next.passcode_set;
                s.gnb.custom_conf_dir = next.custom_conf_dir.clone();
                s.gnb.index_addr = next.index_addr.clone();
                if let Err(message) = &stop {
                    s.gnb.status_message = message.clone();
                    s.gnb.status_kind = "error".to_owned();
                } else {
                    s.gnb.status_message = "OpenGNB 虚拟专网已关闭".to_owned();
                    s.gnb.status_kind = "info".to_owned();
                }
            });
            self.lan_cache
                .sync_to_state(&self.data_dir, &self.state, &self.controlling_short_id);
            self.wake_notify.notify_one();
            return stop.map(|()| "OpenGNB 虚拟专网已关闭".to_owned());
        }

        self.state.update(|s| {
            s.gnb.binary_found = probe.binary_found;
            s.gnb.wintun_found = probe.wintun_found;
            reset_overlay(s, &self.lan_cache);
            s.gnb.enabled = true;
            s.gnb.busy = true;
            s.gnb.service_managed = delegated;
            s.gnb.mode = next.mode.clone();
            s.gnb.room_id = next.room_id.clone();
            s.gnb.passcode_set = next.passcode_set;
            s.gnb.custom_conf_dir = next.custom_conf_dir.clone();
            s.gnb.index_addr = next.index_addr.clone();
            s.gnb.status_message = "正在协调虚拟网段并拉起 OpenGNB 隧道…".to_owned();
            s.gnb.status_kind = "info".to_owned();
            // Publish the Apply request with the generation advanced by reset_overlay.
            self.user_trigger.store(true, Ordering::Release);
            self.force_lease_refresh.store(true, Ordering::Release);
        });
        self.wake_notify.notify_one();
        let _ = &self.runtime;
        Ok("已保存 OpenGNB 配置，正在启动虚拟专网…".to_owned())
    }

    fn set_error_snapshot(&self, _settings: &GnbSettingsFile, err: &str) {
        let probe = self.backend.probe_binaries();
        let delegated = self.service.is_delegated();
        self.state.update(|s| {
            s.gnb.binary_found = probe.binary_found;
            s.gnb.wintun_found = probe.wintun_found;
            s.gnb.service_managed = delegated;
            // A rejected edit must not relabel a still-running mesh.
            s.gnb.busy = false;
            s.gnb.status_message = err.to_owned();
            s.gnb.status_kind = "error".to_owned();
        });
    }

    fn spawn_supervisor(&self, mut shutdown_rx: watch::Receiver<bool>) {
        let data_dir = self.data_dir.clone();
        let secret_key = self.secret_key.clone();
        let state = Arc::clone(&self.state);
        let controlling_short_id = Arc::clone(&self.controlling_short_id);
        let lan_cache = Arc::clone(&self.lan_cache);
        let service = Arc::clone(&self.service);
        let backend = Arc::clone(&self.backend);
        let busy = Arc::clone(&self.busy);
        let user_trigger = Arc::clone(&self.user_trigger);
        let force_lease_refresh = Arc::clone(&self.force_lease_refresh);
        let wake_notify = Arc::clone(&self.wake_notify);

        self.runtime.spawn(async move {
            let mut ticker = tokio::time::interval(GNB_CTL_POLL_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut cached_lease: Option<(String, GnbMeshLease, Instant)> = None;
            let mut last_service_spec: Option<OwnerGnbSpec> = None;
            let mut starts = LocalStarts::default();

            loop {
                if *shutdown_rx.borrow_and_update() {
                    break;
                }
                // An older poll must not consume the next generation's one-shot Apply.
                let (generation, was_delegated, user_initiated, force_lease) = {
                    let g = state.lock();
                    (
                        g.gnb.generation,
                        g.gnb.service_managed,
                        user_trigger.swap(false, Ordering::AcqRel),
                        force_lease_refresh.swap(false, Ordering::AcqRel),
                    )
                };
                let saved = read_saved_settings(&data_dir);
                let explicit_off = saved.as_ref().is_some_and(|s| !s.enabled);
                let settings = saved.unwrap_or_default();
                let probe = backend.probe_binaries();
                let delegated = service.is_delegated();

                if user_initiated || !settings.enabled || delegated {
                    starts = LocalStarts::default();
                }
                if !settings.enabled {
                    let b = Arc::clone(&backend);
                    let _ = tokio::task::spawn_blocking(move || b.stop()).await;
                    // A previous client may have saved "off" but failed to
                    // notify the service. A fresh profile is not a stop request.
                    let retry_stop = last_service_spec.as_ref().is_some_and(|s| s.enabled)
                        || (explicit_off && (state.lock().gnb.status_message == STOP_PENDING
                            || (last_service_spec.is_none()
                                && crate::service_ipc::read_owner_control(service.status_root())
                                    .and_then(|c| c.gnb).is_some_and(|spec| spec.enabled))));
                    if retry_stop && load_gnb_settings(&data_dir) == settings {
                        let result = send_service_stop(service.status_root(), &settings.mode);
                        let mut snapshot = state.lock();
                        if snapshot.gnb.generation == generation {
                            let g = &mut snapshot.gnb;
                            if let Ok(off) = result {
                                last_service_spec = Some(off);
                                g.status_message = "OpenGNB 虚拟专网已关闭".into();
                                g.status_kind = "info".into();
                            } else {
                                g.status_message = STOP_PENDING.into();
                                g.status_kind = "error".into();
                            }
                        }
                    }
                    cached_lease = None;
                    let mut s = state.lock();
                    let g = &s.gnb;
                    if g.generation == generation
                        && (g.running
                            || g.enabled
                            || g.busy
                            || g.binary_found != probe.binary_found
                            || g.wintun_found != probe.wintun_found
                            || g.service_managed != delegated)
                    {
                        if g.running || g.enabled {
                            reset_overlay(&mut s, &lan_cache);
                        }
                        s.gnb.binary_found = probe.binary_found;
                        s.gnb.wintun_found = probe.wintun_found;
                        s.gnb.enabled = false;
                        s.gnb.running = false;
                        s.gnb.busy = false;
                        s.gnb.service_managed = delegated;
                    }
                } else if cfg!(target_os = "macos") && !user_initiated && !backend.is_running() && {
                    // A timer cannot authorize utun. Preserve the specific error until the next Apply.
                    let s = state.lock();
                    s.gnb.status_kind == "error" && !s.gnb.running && !s.gnb.busy
                        && s.gnb.binary_found == probe.binary_found
                } {
                    cached_lease = None;
                } else if !delegated && !backend.is_running() && starts.blocked(Instant::now()) {
                    state.update(|s| {
                        if s.gnb.generation != generation {
                            return;
                        }
                        if s.gnb.running {
                            reset_overlay(s, &lan_cache);
                        }
                        s.gnb.busy = false;
                        if starts.attempts >= 5 && !s.gnb.status_message.contains("已暂停自动启动") {
                            s.gnb.status_message.push_str("。GNB 连续启动失败，已暂停自动启动。请检查配置后点击保存并应用。");
                            s.gnb.status_kind = "error".into();
                        }
                    });
                } else {
                    busy.store(true, Ordering::Release);
                    let step_res = reconcile_enabled_step(
                        &data_dir,
                        &secret_key,
                        &settings,
                        &probe,
                        delegated,
                        user_initiated || (delegated && !was_delegated),
                        force_lease,
                        &mut cached_lease,
                        &mut last_service_spec,
                        &mut starts,
                        &service,
                        &backend,
                    )
                    .await;
                    busy.store(false, Ordering::Release);
                    if !delegated {
                        starts.sample(Instant::now(), step_res.as_ref().is_ok_and(|outcome| outcome.running));
                    }

                    match step_res {
                        Ok(outcome) => {
                            let mut refresh_routes = false;
                            state.update(|s| {
                                // A saved configuration can change while the network/ctl query
                                // is awaiting I/O. Never publish the previous room's result.
                                if s.gnb.generation != generation {
                                    return;
                                }
                                let changed = outcome.bindings_changed(&s.gnb, delegated);
                                // A lease can move to another IP while the number of
                                // direct peers and the process state stay unchanged.
                                refresh_routes = outcome.running
                                    && (changed
                                        || outcome.direct_peer_count > s.gnb.direct_peer_count);
                                if changed {
                                    reset_overlay(s, &lan_cache);
                                }
                                s.gnb.lease_peers = outcome.lease_peers.into();
                                s.gnb.binary_found = outcome.binary_found;
                                s.gnb.wintun_found = outcome.wintun_found;
                                s.gnb.enabled = true;
                                s.gnb.running = outcome.running;
                                s.gnb.busy = false;
                                s.gnb.service_managed = delegated;
                                s.gnb.mode = settings.mode.clone();
                                s.gnb.room_id = settings.room_id.clone();
                                s.gnb.passcode_set = settings.passcode_set;
                                s.gnb.custom_conf_dir = settings.custom_conf_dir.clone();
                                s.gnb.index_addr = outcome.effective_index_addr;
                                s.gnb.local_node_id = outcome.local_node_id;
                                s.gnb.virtual_ip = outcome.virtual_ip;
                                s.gnb.direct_peer_count = outcome.direct_peer_count;
                                s.gnb.peers = outcome.peers;
                                s.gnb.status_message = outcome.status_message;
                                s.gnb.status_kind = outcome.status_kind;
                                if s.gnb.running && lan_cache.gnb_refresh_paused() {
                                    s.gnb.status_message.push_str("。部分设备未响应，已暂停后台探测。同一网络下可使用局域网直连。");
                                }
                            });
                            lan_cache.sync_to_state(&data_dir, &state, &controlling_short_id);
                            if refresh_routes {
                                lan_cache.trigger_gnb_network_change();
                            }
                        }
                        Err(err) => {
                            cached_lease = None;
                            if delegated {
                                invalidate_owner_gnb_bindings(service.status_root());
                            }
                            state.update(|s| {
                                if s.gnb.generation != generation {
                                    return;
                                }
                                reset_overlay(s, &lan_cache);
                                s.gnb.binary_found = probe.binary_found;
                                s.gnb.wintun_found = probe.wintun_found;
                                s.gnb.enabled = true;
                                s.gnb.running = false;
                                s.gnb.busy = false;
                                s.gnb.service_managed = delegated;
                                s.gnb.status_message = err;
                                s.gnb.status_kind = "error".to_owned();
                            });
                            lan_cache.sync_to_state(&data_dir, &state, &controlling_short_id);
                        }
                    }
                }

                tokio::select! {
                    _ = shutdown_rx.changed() => break,
                    _ = wake_notify.notified() => {}
                    _ = ticker.tick() => {}
                }
            }
            let b = Arc::clone(&backend);
            let _ = tokio::task::spawn_blocking(move || b.stop()).await;
            state.update(|s| reset_overlay(s, &lan_cache));
        });
    }
}

pub(crate) fn service_sample_matches(
    spec: &OwnerGnbSpec,
    sample: &crate::service_host::ServiceGnbStatus,
    now: u64,
) -> bool {
    spec.enabled
        && sample.configuration_id != 0
        && sample.configuration_id == spec.configuration_id
        && sample.updated_unix_ms != 0
        && now
            .checked_sub(sample.updated_unix_ms)
            .is_some_and(|age| age <= crate::service_host::STATUS_FRESHNESS_MS)
        && (!sample.running
            || (sample.pid != 0
                && sample.binary_found
                && sample.wintun_found
                && sample.status_kind == "ok"
                && sample.local_node_id != 0
                && sample.local_node_id == spec.node_id
                && sample
                    .virtual_ip
                    .trim()
                    .parse::<Ipv4Addr>()
                    .is_ok_and(|ip| !ip.is_unspecified())
                && sample.virtual_ip.trim() == spec.virtual_ip.trim()))
}

struct ReconcileOutcome {
    binary_found: bool,
    wintun_found: bool,
    running: bool,
    local_node_id: u64,
    virtual_ip: String,
    effective_index_addr: String,
    direct_peer_count: u32,
    peers: Vec<GnbPeerSnapshot>,
    lease_peers: Vec<GnbMeshPeer>,
    status_message: String,
    status_kind: String,
}

impl ReconcileOutcome {
    fn bindings_changed(&self, previous: &GnbSnapshot, delegated: bool) -> bool {
        if previous.running != self.running
            || previous.service_managed != delegated
            || previous.local_node_id != self.local_node_id
            || previous.virtual_ip != self.virtual_ip
        {
            return true;
        }
        if !self.lease_peers.is_empty() || !previous.lease_peers.is_empty() {
            // Renaming a device or reordering a lease must not discard signed
            // paths, cancel a dial, or reset the silent-peer probe budget.
            fn binding(p: &GnbMeshPeer) -> (u64, &str, &str, &str) {
                (
                    p.node_id,
                    p.virtual_ip.trim(),
                    p.public_key.trim(),
                    p.short_id.trim(),
                )
            }
            let old = previous.lease_peers.iter().map(binding);
            let new = self.lease_peers.iter().map(binding);
            if old.len() != new.len() {
                return true;
            }
            if old.clone().eq(new.clone()) {
                return false;
            }
            // Preserve multiplicity so an ambiguous duplicate is never hidden.
            let mut old: Vec<_> = old.collect();
            let mut new: Vec<_> = new.collect();
            old.sort_unstable();
            new.sort_unstable();
            return old != new;
        }
        // In the absence of a lease the control sample *is* the mesh.
        // Ignore latency, byte counters, labels and changes in row ordering.
        fn binding(p: &GnbPeerSnapshot) -> (u64, &str) {
            (p.node_id, p.virtual_ip.trim())
        }
        let old = previous.peers.iter().map(binding);
        let new = self.peers.iter().map(binding);
        !old.clone().eq(new.clone()) && old.collect::<HashSet<_>>() != new.collect::<HashSet<_>>()
    }
}

#[allow(clippy::too_many_arguments)]
async fn reconcile_enabled_step(
    data_dir: &Path,
    secret_key: &SecretKey,
    settings: &GnbSettingsFile,
    probe: &GnbBinaryProbe,
    delegated: bool,
    user_initiated: bool,
    force_lease: bool,
    cached_lease: &mut Option<(String, GnbMeshLease, Instant)>,
    last_service_spec: &mut Option<OwnerGnbSpec>,
    starts: &mut LocalStarts,
    service: &ServiceCoordinator,
    backend: &Arc<dyn GnbProcessBackend>,
) -> Result<ReconcileOutcome, String> {
    let mode = GnbMode::parse(&settings.mode)
        .ok_or_else(|| format!("无效的组网模式：{}", settings.mode))?;
    #[cfg(target_os = "macos")]
    {
        crate::macos_gnb::check_config(mode, probe)?;
        if !user_initiated && !backend.is_running() {
            return Err(crate::macos_gnb::APPLY.into());
        }
    }

    let mut refreshed = false;
    let mut expires_unix_ms = 0;
    let (spec, lease_peers) = match mode {
        GnbMode::CustomConf => {
            let parsed = parse_gnb_conf_dir(Path::new(&settings.custom_conf_dir))?;
            let peers: Vec<GnbMeshPeer> = parsed
                .routes
                .iter()
                .map(|r| GnbMeshPeer {
                    node_id: r.node_id,
                    virtual_ip: r.virtual_ip.to_string(),
                    name: format!("Node {}", r.node_id),
                    ..GnbMeshPeer::default()
                })
                .collect();
            (
                OwnerGnbSpec {
                    enabled: true,
                    mode: mode.as_str().to_owned(),
                    node_id: parsed.local_node_id,
                    virtual_ip: parsed.local_virtual_ip.to_string(),
                    index_addr: settings.index_addr.clone(),
                    listen_port: parsed.listen_port.unwrap_or(settings.listen_port),
                    custom_conf_dir: settings.custom_conf_dir.trim().to_owned(),
                    ..OwnerGnbSpec::default()
                },
                peers,
            )
        }
        GnbMode::Account | GnbMode::Room => {
            // A user or directory change invalidates an account lease even if
            // the room fields and local virtual address happen to be identical.
            let directory = SettingsStore::open(data_dir)
                .and_then(|store| store.load())
                .map_err(|e| format!("读取组网目录设置失败：{e}"))?;
            let identity = if mode == GnbMode::Account {
                let account = AccountSessionStore::open(data_dir)
                    .and_then(|store| store.load())
                    .map_err(|e| format!("读取组网账号失败：{e}"))?;
                if !account.is_logged_in() {
                    return Err("同账号自动组网需要先登录 YQdesk 账号".to_owned());
                }
                expires_unix_ms = account.expires_unix_ms;
                (account.username, account.expires_unix_ms)
            } else {
                // Mirrors GNB_ROOM_IDLE_TTL_MS on the directory. Only a
                // successful directory refresh may extend an idle room.
                expires_unix_ms = crate::state::unix_ms_now().saturating_add(86_400_000);
                Default::default()
            };
            let cache_key = format!(
                "{:?}",
                (
                    mode.as_str(),
                    &directory.server_url,
                    identity,
                    &settings.room_id,
                    &settings.room_proof
                )
            );
            let need_fetch = force_lease
                || cached_lease.as_ref().is_none_or(|(k, _, ts)| {
                    k != &cache_key || ts.elapsed() >= GNB_LEASE_REFRESH_INTERVAL
                });
            let lease = if need_fetch {
                let fetched =
                    fetch_directory_gnb_lease(data_dir, secret_key, mode, settings).await?;
                refreshed = true;
                *cached_lease = Some((cache_key, fetched.clone(), Instant::now()));
                fetched
            } else {
                cached_lease.as_ref().unwrap().1.clone()
            };
            let custom_idx = normalize_and_validate_gnb_index_addr(&settings.index_addr)?;
            let effective_idx = if custom_idx != DEFAULT_GNB_INDEX_ADDR {
                custom_idx
            } else {
                normalize_and_validate_gnb_index_addr(&lease.index_addr)
                    .unwrap_or_else(|_| DEFAULT_GNB_INDEX_ADDR.to_owned())
            };
            let wire_pass = if mode == GnbMode::Account {
                validate_gnb_passcode_hex(&lease.passcode)?
            } else if settings.room_wire_passcode.trim().is_empty() {
                DEFAULT_GNB_WIRE_PASSCODE_HEX.to_owned()
            } else {
                validate_gnb_passcode_hex(&settings.room_wire_passcode)?
            };
            (
                OwnerGnbSpec {
                    configuration_id: 0,
                    enabled: true,
                    mode: mode.as_str().to_owned(),
                    node_id: validate_gnb_node_id(lease.node_id)?,
                    virtual_ip: lease.virtual_ip.clone(),
                    index_addr: effective_idx,
                    node_route: validate_gnb_node_route(&lease.node_route)?,
                    passcode: wire_pass,
                    listen_port: settings.listen_port,
                    custom_conf_dir: String::new(),
                },
                lease.peers,
            )
        }
    };

    let labels_by_node: HashMap<u64, String> = lease_peers
        .iter()
        .map(|p| {
            let lbl = if p.name.trim().is_empty() {
                format!("Node {}", p.node_id)
            } else {
                p.name.trim().to_owned()
            };
            (p.node_id, lbl)
        })
        .collect();

    if delegated {
        let b = Arc::clone(backend);
        let _ = tokio::task::spawn_blocking(move || b.stop()).await;
        if let Err(reason) =
            require_bounded_service(service.status_root(), crate::state::unix_ms_now())
        {
            *last_service_spec = None;
            return Err(reason);
        }
        let mut spec = spec;
        if let Some(last) = last_service_spec.as_ref() {
            spec.configuration_id = last.configuration_id;
        }
        let changed = user_initiated || last_service_spec.as_ref() != Some(&spec);
        if changed {
            spec.configuration_id =
                crate::state::unix_ms_now().max(spec.configuration_id.saturating_add(1));
        }
        if changed || refreshed {
            if load_gnb_settings(data_dir) != *settings {
                return Err("组网设置已更改，等待新配置".into());
            }
            let bindings = (mode != GnbMode::CustomConf).then(|| OwnerGnbBindings {
                configuration_id: spec.configuration_id,
                expires_unix_ms,
                peers: lease_peers
                    .iter()
                    .map(|p| GnbMeshPeer {
                        node_id: p.node_id,
                        virtual_ip: p.virtual_ip.clone(),
                        public_key: p.public_key.clone(),
                        ..Default::default()
                    })
                    .collect(),
            });
            record_owner_gnb_lease(service.status_root(), &spec, bindings)?;
            *last_service_spec = Some(spec.clone());
        }
        if let Some(svc_gnb) = read_service_gnb_status(service.status_root())
            && service_sample_matches(&spec, &svc_gnb, crate::state::unix_ms_now())
        {
            let mut peers = if svc_gnb.running {
                svc_gnb.peers
            } else {
                vec![]
            };
            for p in &mut peers {
                if (p.label.is_empty() || p.label.starts_with("Node "))
                    && let Some(lbl) = labels_by_node.get(&p.node_id)
                {
                    p.label = lbl.clone();
                }
            }
            if svc_gnb.running && peers.is_empty() {
                peers = fallback_peers_from_lease(spec.node_id, &lease_peers);
            }
            let direct_count = peers.iter().filter(|p| p.direct).count() as u32;
            let local_id = if svc_gnb.running {
                svc_gnb.local_node_id
            } else {
                0
            };
            let vip = if svc_gnb.running {
                svc_gnb.virtual_ip
            } else {
                String::new()
            };
            let msg = if !svc_gnb.status_message.is_empty() {
                svc_gnb.status_message
            } else if svc_gnb.running {
                format!("系统服务免 UAC 托管中 · 本机 {vip} (Node {local_id})")
            } else {
                "正在由系统服务拉起 OpenGNB 虚拟网卡…".to_owned()
            };
            let kind = if !svc_gnb.status_kind.is_empty() {
                svc_gnb.status_kind
            } else if svc_gnb.running {
                "ok".to_owned()
            } else {
                "info".to_owned()
            };
            return Ok(ReconcileOutcome {
                binary_found: svc_gnb.binary_found,
                wintun_found: svc_gnb.wintun_found,
                running: svc_gnb.running,
                local_node_id: local_id,
                virtual_ip: vip,
                effective_index_addr: spec.index_addr,
                direct_peer_count: direct_count,
                peers,
                lease_peers,
                status_message: msg,
                status_kind: kind,
            });
        }
        return Ok(ReconcileOutcome {
            binary_found: probe.binary_found,
            wintun_found: probe.wintun_found,
            running: false,
            local_node_id: 0,
            virtual_ip: String::new(),
            effective_index_addr: spec.index_addr,
            direct_peer_count: 0,
            peers: Vec::new(),
            lease_peers,
            status_message: "已下发配置至系统服务，等待 OpenGNB 隧道就绪…".to_owned(),
            status_kind: "info".to_owned(),
        });
    }

    // The owner may have turned GNB off while we awaited a lease.
    if load_gnb_settings(data_dir) != *settings {
        return Err("组网设置已更改，取消上次启动".into());
    }
    // Directory or lease errors before this point are not process failures.
    if !backend.is_running() && !starts.reserve(Instant::now()) {
        return Err("等待 GNB 启动重试".into());
    }
    let ctl_map_path = data_dir.join("gnb").join("gnb.map");
    {
        let backend_start = Arc::clone(backend);
        let probe_start = probe.clone();
        let spec_start = spec.clone();
        let ctl_start = ctl_map_path.clone();
        tokio::task::spawn_blocking(move || {
            backend_start.start_or_restart(&probe_start, &spec_start, &ctl_start, user_initiated)
        })
        .await
        .map_err(|e| format!("启动 OpenGNB 任务异常：{e}"))??;
    }
    if load_gnb_settings(data_dir) != *settings {
        let b = Arc::clone(backend);
        let _ = tokio::task::spawn_blocking(move || b.stop()).await;
        return Err("组网设置已更改，已停止上次启动".into());
    }
    let query_res = {
        let backend_bg = Arc::clone(backend);
        let probe_bg = probe.clone();
        let ctl_bg = ctl_map_path.clone();
        match tokio::time::timeout(
            GNB_CTL_TIMEOUT,
            tokio::task::spawn_blocking(move || backend_bg.query_status(&probe_bg, &ctl_bg)),
        )
        .await
        {
            Ok(Ok(res)) => res,
            Ok(Err(join_err)) => Err(format!("采样 gnb_ctl 任务异常：{join_err}")),
            Err(_) => Err(format!(
                "gnb_ctl 采样超时（>{}ms）",
                GNB_CTL_TIMEOUT.as_millis()
            )),
        }
    };

    local_ctl_outcome(
        &spec,
        probe,
        backend.is_running(),
        query_res,
        lease_peers,
        &labels_by_node,
    )
}

fn local_ctl_outcome(
    spec: &OwnerGnbSpec,
    probe: &GnbBinaryProbe,
    process_alive: bool,
    query_res: Result<GnbCtlStatus, String>,
    lease_peers: Vec<GnbMeshPeer>,
    labels_by_node: &HashMap<u64, String>,
) -> Result<ReconcileOutcome, String> {
    if !process_alive {
        return Err("OpenGNB 进程未运行，等待重新启动".into());
    }
    let ready = query_res
        .as_ref()
        .is_ok_and(|ctl| ctl.matches_local(spec.node_id, &spec.virtual_ip));
    let (local_id, vip, peers, direct_count, msg, kind) = match query_res {
        Ok(ctl) => {
            if !ready {
                return Err("OpenGNB 采样与当前组网配置不匹配，等待新状态".to_owned());
            }
            let lid = spec.node_id;
            let lvip = spec.virtual_ip.clone();
            let mut peer_snaps: Vec<GnbPeerSnapshot> = ctl
                .peers()
                .map(|n| GnbPeerSnapshot {
                    node_id: n.node_id,
                    label: labels_by_node
                        .get(&n.node_id)
                        .cloned()
                        .unwrap_or_else(|| format!("Node {}", n.node_id)),
                    virtual_ip: n.tun_ipv4.map(|ip| ip.to_string()).unwrap_or_default(),
                    direct: n.direct,
                    latency_ms: n.latency_ms,
                    rx_bytes: n.in_bytes,
                    tx_bytes: n.out_bytes,
                })
                .collect();
            peer_snaps.sort_by_key(|p| p.node_id);
            let d_count = peer_snaps.iter().filter(|p| p.direct).count() as u32;
            let text = format!(
                "OpenGNB 运行中 · 本机 {lvip} (Node {lid}) · 直连 {d_count}/{} 台",
                peer_snaps.len()
            );
            (lid, lvip, peer_snaps, d_count, text, "ok".to_owned())
        }
        Err(err) => (
            0,
            String::new(),
            Vec::new(),
            0,
            format!("GNB 尚未就绪，正在重试。{err}"),
            "info".to_owned(),
        ),
    };

    Ok(ReconcileOutcome {
        binary_found: probe.binary_found,
        wintun_found: probe.wintun_found,
        running: ready,
        local_node_id: local_id,
        virtual_ip: vip,
        effective_index_addr: spec.index_addr.clone(),
        direct_peer_count: direct_count,
        peers,
        lease_peers,
        status_message: msg,
        status_kind: kind,
    })
}

fn fallback_peers_from_lease(
    local_node_id: u64,
    lease_peers: &[GnbMeshPeer],
) -> Vec<GnbPeerSnapshot> {
    lease_peers
        .iter()
        .filter(|p| p.node_id != local_node_id)
        .map(|p| GnbPeerSnapshot {
            node_id: p.node_id,
            label: if p.name.trim().is_empty() {
                format!("Node {}", p.node_id)
            } else {
                p.name.trim().to_owned()
            },
            virtual_ip: p.virtual_ip.clone(),
            ..GnbPeerSnapshot::default()
        })
        .collect()
}

async fn fetch_directory_gnb_lease(
    data_dir: &Path,
    secret_key: &SecretKey,
    mode: GnbMode,
    settings: &GnbSettingsFile,
) -> Result<GnbMeshLease, String> {
    let sf = SettingsStore::open(data_dir)
        .and_then(|s| s.load())
        .unwrap_or_default();
    let Some(dir_handle) = DirectoryHandle::from_data_dir(data_dir, &sf, secret_key.clone()) else {
        return Err("尚未配置目录服务器地址，无法自动协调虚拟网段".to_owned());
    };
    let device_name = if sf.device_alias.trim().is_empty() {
        local_host_name()
    } else {
        sf.device_alias.trim().to_owned()
    };
    let short_id = sf.short_id.unwrap_or_default().trim().to_owned();
    let pk_str = secret_key.public().to_string();

    match mode {
        GnbMode::Account => {
            let acct = AccountSessionStore::open(data_dir)
                .and_then(|s| s.load())
                .unwrap_or_default();
            if !acct.is_logged_in() {
                return Err("同账号自动组网需要先登录 YQdesk 账号".to_owned());
            }
            dir_handle
                .dir
                .gnb_account(
                    &acct.session_token,
                    &GnbAccountRequest {
                        device_public_key: pk_str,
                        short_id,
                        device_name,
                    },
                )
                .await
                .map_err(map_gnb_dir_err)
        }
        GnbMode::Room => {
            let room_id = validate_gnb_room_id(&settings.room_id)?;
            let room_proof = if !settings.room_proof.is_empty() && settings.proof_room_id == room_id
            {
                validate_gnb_room_proof(&settings.room_proof)?
            } else {
                compute_gnb_room_proof(&room_id, "")
            };
            dir_handle
                .dir
                .gnb_room(&GnbRoomRequest {
                    room_id,
                    room_proof,
                    device_public_key: pk_str,
                    short_id,
                    device_name,
                })
                .await
                .map_err(map_gnb_dir_err)
        }
        GnbMode::CustomConf => unreachable!(),
    }
}

fn map_gnb_dir_err(err: DirectoryError) -> String {
    match err {
        DirectoryError::Status(401) => {
            "账号登录状态已失效，请重新登录后再启用同账号组网".to_owned()
        }
        DirectoryError::Status(409) => "当前虚拟网段节点池已满（最多 250 台设备）".to_owned(),
        DirectoryError::Status(429) => "组网协调请求过于频繁，请稍后再试".to_owned(),
        DirectoryError::Status(code) => format!("组网协调服务器返回错误（HTTP {code}）"),
        DirectoryError::Http(_) | DirectoryError::Config(_) => {
            "无法连接目录服务器协调虚拟 IP，请检查网络或改用自定义 conf 模式".to_owned()
        }
        other => format!("协调虚拟网段失败：{other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_or_stale_service_cannot_receive_new_gnb_lease_but_can_stop() {
        use crate::service_host::{ServiceStatusFile, service_status_path, write_service_status};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let status = ServiceStatusFile {
            running: true,
            updated_unix_ms: 100,
            bounded_gnb_probes: true,
            ..Default::default()
        };
        let mut legacy = serde_json::to_value(&status).unwrap();
        assert_eq!(
            legacy.as_object_mut().unwrap().remove("boundedGnbProbes"),
            Some(true.into())
        );
        std::fs::write(service_status_path(root), legacy.to_string()).unwrap();
        assert!(
            require_bounded_service(root, 101)
                .unwrap_err()
                .contains("升级")
        );
        assert!(!send_service_stop(root, "room").unwrap().enabled);
        write_service_status(root, &status).unwrap();
        assert!(require_bounded_service(root, 99).is_err());
        assert!(require_bounded_service(root, 6000).is_err());
        require_bounded_service(root, 101).unwrap();
    }

    #[test]
    fn stop_write_failures_are_visible_and_the_request_can_be_replayed() {
        let root = tempfile::tempdir().unwrap();
        let bad = root.path().join("not-a-directory");
        std::fs::write(&bad, b"x").unwrap();
        assert_eq!(send_service_stop(&bad, "room").unwrap_err(), STOP_PENDING);
        assert!(read_saved_settings(root.path()).is_none());
        save_gnb_settings(root.path(), &GnbSettingsFile::default()).unwrap();
        assert!(!read_saved_settings(root.path()).unwrap().enabled);
        record_owner_gnb_spec(
            root.path(),
            Some(OwnerGnbSpec {
                enabled: true,
                ..Default::default()
            }),
        )
        .unwrap();
        send_service_stop(root.path(), "room").unwrap();
        let owner = crate::service_ipc::read_owner_control(root.path()).unwrap();
        assert!(!owner.gnb.unwrap().enabled);
        assert!(owner.gnb_bindings.is_none());
    }

    #[test]
    fn short_lived_local_processes_cannot_restart_forever() {
        let mut starts = LocalStarts::default();
        let start = Instant::now();
        for second in [0, 5, 15, 35, 75] {
            let now = start + Duration::from_secs(second);
            assert!(starts.reserve(now));
            starts.sample(now, true);
            assert!(!starts.reserve(now + Duration::from_secs(1)));
        }
        let later = start + Duration::from_secs(3600);
        assert!(!starts.reserve(later));
        starts.sample(later, true);
        starts.sample(later + Duration::from_secs(30), true);
        assert!(starts.reserve(later + Duration::from_secs(31)));
    }
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn service_samples_require_the_current_configuration_node_and_time() {
        let spec = OwnerGnbSpec {
            configuration_id: 22,
            enabled: true,
            node_id: 1001,
            virtual_ip: "10.199.1.1".into(),
            ..Default::default()
        };
        let now = 80_000;
        let good = crate::service_host::ServiceGnbStatus {
            configuration_id: 22,
            pid: 8123,
            binary_found: true,
            wintun_found: true,
            status_kind: "ok".into(),
            local_node_id: 1001,
            virtual_ip: spec.virtual_ip.clone(),
            running: true,
            updated_unix_ms: now,
            ..Default::default()
        };
        assert!(service_sample_matches(&spec, &good, now));
        assert!(service_sample_matches(
            &spec,
            &good,
            now + crate::service_host::STATUS_FRESHNESS_MS
        ));
        for invalid in [
            crate::service_host::ServiceGnbStatus {
                pid: 0,
                ..good.clone()
            },
            crate::service_host::ServiceGnbStatus {
                status_kind: "info".into(),
                ..good.clone()
            },
            crate::service_host::ServiceGnbStatus {
                status_kind: "error".into(),
                ..good.clone()
            },
            crate::service_host::ServiceGnbStatus {
                wintun_found: false,
                ..good.clone()
            },
        ] {
            assert!(!service_sample_matches(&spec, &invalid, now));
        }
        let mut stopped = spec.clone();
        stopped.enabled = false;
        assert!(!service_sample_matches(&stopped, &good, now));
        let mut old = good.clone();
        old.configuration_id -= 1;
        assert!(!service_sample_matches(&spec, &old, now));
        assert!(!service_sample_matches(&spec, &good, now - 1));
        assert!(!service_sample_matches(
            &spec,
            &good,
            now + crate::service_host::STATUS_FRESHNESS_MS + 1
        ));
        old = good.clone();
        old.local_node_id += 1;
        assert!(!service_sample_matches(&spec, &old, now));
        old = good;
        old.virtual_ip = "10.199.1.9".into();
        assert!(!service_sample_matches(&spec, &old, now));
    }

    #[test]
    fn a_live_local_process_waits_for_ctl_and_recovers_without_a_restart() {
        let spec = OwnerGnbSpec {
            node_id: 1001,
            virtual_ip: "10.199.1.1".into(),
            ..Default::default()
        };
        let ready = yq_core::gnb::parse_gnb_ctl_status(
            "node 1001\ntun_ipv4 10.199.1.1\nipv4 Local node\nnode 1002\ntun_ipv4 10.199.1.2\nipv4 Direct Point to Point"
        ).unwrap();
        let sample = |alive, result| {
            local_ctl_outcome(
                &spec,
                &GnbBinaryProbe {
                    binary_found: true,
                    wintun_found: true,
                    ..Default::default()
                },
                alive,
                result,
                Vec::new(),
                &HashMap::new(),
            )
        };
        assert!(sample(false, Ok(ready.clone())).is_err());
        assert!(sample(true, Ok(GnbCtlStatus::default())).is_err());
        let pending = sample(true, Err("timeout".into())).unwrap();
        assert!(!pending.running);
        assert!(pending.virtual_ip.is_empty());
        assert_eq!(pending.local_node_id, 0);
        assert_eq!(pending.direct_peer_count, 0);
        assert!(pending.peers.is_empty());
        let recovered = sample(true, Ok(ready)).unwrap();
        assert!(recovered.running);
        assert_eq!(recovered.virtual_ip, spec.virtual_ip);
        assert_eq!(recovered.direct_peer_count, 1);
    }

    #[test]
    fn a_running_mesh_detects_reassignment_without_direct_count_changes() {
        let mut previous = GnbSnapshot {
            running: true,
            direct_peer_count: 1,
            peers: vec![
                GnbPeerSnapshot {
                    node_id: 2,
                    virtual_ip: "10.199.0.2".into(),
                    ..Default::default()
                },
                GnbPeerSnapshot {
                    node_id: 3,
                    virtual_ip: "10.199.0.3".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let mut next = ReconcileOutcome {
            binary_found: true,
            wintun_found: true,
            running: true,
            local_node_id: previous.local_node_id,
            virtual_ip: previous.virtual_ip.clone(),
            effective_index_addr: String::new(),
            direct_peer_count: 1,
            peers: previous.peers.clone(),
            lease_peers: Vec::new(),
            status_message: String::new(),
            status_kind: String::new(),
        };
        next.peers.reverse();
        next.peers[0].rx_bytes += 42;
        assert!(!next.bindings_changed(&previous, false));
        next.peers[0].virtual_ip = "10.199.0.4".into();
        assert!(next.bindings_changed(&previous, false));
        next.lease_peers.push(GnbMeshPeer {
            node_id: 3,
            virtual_ip: "10.199.0.3".into(),
            ..Default::default()
        });
        previous.lease_peers = next.lease_peers.clone().into();
        assert!(!next.bindings_changed(&previous, false));
        next.lease_peers[0].virtual_ip = "10.199.0.4".into();
        assert!(next.bindings_changed(&previous, false));
        next.lease_peers.push(GnbMeshPeer {
            node_id: 2,
            virtual_ip: "10.199.0.2".into(),
            public_key: SecretKey::generate().public().to_string(),
            ..Default::default()
        });
        previous.lease_peers = next.lease_peers.clone().into();
        next.lease_peers[1].name = "Renamed".into();
        assert!(!next.bindings_changed(&previous, false));
        next.lease_peers.reverse();
        assert!(!next.bindings_changed(&previous, false));
        next.lease_peers[0].public_key = SecretKey::generate().public().to_string();
        assert!(next.bindings_changed(&previous, false));
        next.lease_peers.clear();
        assert!(next.bindings_changed(&previous, false));
    }

    #[test]
    fn overlay_failure_retires_all_routes_and_old_replies_even_if_ips_are_reused() {
        let cache = LanDiscoveryCache::new();
        let state = AppState::default();
        let epoch = cache.gnb_epoch();
        state.update(|s| {
            s.gnb.enabled = true;
            s.gnb.running = true;
            s.gnb.local_node_id = 1001;
            s.gnb.virtual_ip = "10.199.0.1".into();
            s.gnb.direct_peer_count = 1;
            s.gnb.peers = vec![GnbPeerSnapshot {
                virtual_ip: "10.199.0.2".into(),
                direct: true,
                ..Default::default()
            }];
            s.gnb.lease_peers = vec![GnbMeshPeer {
                virtual_ip: "10.199.0.2".into(),
                ..Default::default()
            }]
            .into();
            s.session.hud_path_kind = "gnb".into();
            s.session.hud_gnb_upgrade_ready = true;
            s.session.hud_peer_gnb_ip = "10.199.0.2".into();
        });
        assert_eq!(active_gnb_peer_ips(&state).len(), 1);
        state.update(|s| reset_overlay(s, &cache));
        assert!(!cache.upsert_gnb_batch(epoch, vec![], None, Instant::now(), 0));
        assert!(active_gnb_peer_ips(&state).is_empty());
        assert!(configured_gnb_peer_ips(&state).is_empty());
        let s = state.lock();
        assert!(!s.gnb.running && s.gnb.enabled);
        assert!(s.gnb.peers.is_empty() && s.gnb.lease_peers.is_empty());
        assert_eq!(s.gnb.direct_peer_count, 0);
        assert!(s.gnb.virtual_ip.is_empty());
        assert_eq!(s.session.hud_path_kind, "unknown");
        assert!(!s.session.hud_gnb_upgrade_ready);
        assert!(s.session.hud_peer_gnb_ip.is_empty());
    }

    struct FakeGnbBackend {
        running: AtomicBool,
        starts: AtomicUsize,
        user_requests: AtomicUsize,
        active_spec: Mutex<Option<OwnerGnbSpec>>,
        last_args: Mutex<Vec<String>>,
        ctl_dump: String,
    }

    impl FakeGnbBackend {
        fn new(ctl_dump: &str) -> Self {
            Self {
                running: AtomicBool::new(false),
                starts: AtomicUsize::new(0),
                user_requests: AtomicUsize::new(0),
                active_spec: Mutex::new(None),
                last_args: Mutex::new(Vec::new()),
                ctl_dump: ctl_dump.to_owned(),
            }
        }
    }

    impl GnbProcessBackend for FakeGnbBackend {
        fn probe_binaries(&self) -> GnbBinaryProbe {
            GnbBinaryProbe {
                gnb_exe: Some(PathBuf::from("fake_gnb.exe")),
                gnb_ctl_exe: Some(PathBuf::from("fake_gnb_ctl.exe")),
                wintun_dll: Some(PathBuf::from("fake_wintun.dll")),
                binary_found: true,
                wintun_found: true,
            }
        }

        fn is_running(&self) -> bool {
            self.running.load(Ordering::Acquire)
        }

        fn start_or_restart(
            &self,
            _probe: &GnbBinaryProbe,
            spec: &OwnerGnbSpec,
            ctl_block_path: &Path,
            user_initiated: bool,
        ) -> Result<(), String> {
            if user_initiated {
                self.user_requests.fetch_add(1, Ordering::AcqRel);
            }
            let args = build_validated_gnb_cli_args(spec, ctl_block_path)?;
            let mut cur = self.active_spec.lock().unwrap();
            if self.running.load(Ordering::Acquire) && cur.as_ref() == Some(spec) {
                return Ok(());
            }
            *cur = Some(spec.clone());
            *self.last_args.lock().unwrap() = args;
            self.starts.fetch_add(1, Ordering::AcqRel);
            self.running.store(true, Ordering::Release);
            Ok(())
        }

        fn stop(&self) {
            self.running.store(false, Ordering::Release);
            *self.active_spec.lock().unwrap() = None;
        }

        fn query_status(
            &self,
            _probe: &GnbBinaryProbe,
            _ctl_block_path: &Path,
        ) -> Result<GnbCtlStatus, String> {
            yq_core::gnb::parse_gnb_ctl_status(&self.ctl_dump)
        }
    }

    #[test]
    fn settings_persistence_never_writes_plaintext_passcode_to_disk() {
        let dir = tempfile::tempdir().unwrap();
        let proof = compute_gnb_room_proof("room-alpha", "TopSecretRoomPass!");
        let wire = derive_gnb_wire_passcode_hex("TopSecretRoomPass!");
        let file = GnbSettingsFile {
            enabled: false,
            mode: "room".to_owned(),
            room_id: "room-alpha".to_owned(),
            passcode_set: true,
            proof_room_id: "room-alpha".to_owned(),
            room_proof: proof.clone(),
            room_wire_passcode: wire,
            custom_conf_dir: String::new(),
            index_addr: DEFAULT_GNB_INDEX_ADDR.to_owned(),
            listen_port: 9002,
        };
        save_gnb_settings(dir.path(), &file).unwrap();
        let raw_on_disk = std::fs::read_to_string(gnb_settings_path(dir.path())).unwrap();
        assert!(!raw_on_disk.contains("TopSecretRoomPass"));
        let loaded = load_gnb_settings(dir.path());
        assert_eq!(loaded.room_proof, proof);
        assert!(loaded.passcode_set);
    }

    #[tokio::test]
    async fn gnb_host_coordinates_room_lease_auto_reloads_route_and_never_touches_wintun() {
        let srv_dir = tempfile::tempdir().unwrap();
        let (srv, _) = yq_server::run_api(yq_server::ServerOpts {
            http_bind: "127.0.0.1:0".parse().unwrap(),
            db_path: srv_dir.path().join("srv.sqlite"),
            registration_code: Some("reg-123".to_owned()),
            relay: None,
            trust_proxy: false,
        })
        .await
        .unwrap();
        let base_url = format!("http://{}", srv.http_addr);

        let client_dir = tempfile::tempdir().unwrap();
        let store = SettingsStore::open(client_dir.path()).unwrap();
        let mut sf = store.load().unwrap();
        sf.server_url = base_url.clone();
        sf.registration_code = "reg-123".to_owned();
        sf.device_alias = "Dev-1".to_owned();
        store.save(&sf).unwrap();

        let state = Arc::new(AppState::default());
        let controlling = Arc::new(Mutex::new(None));
        let lan_cache = Arc::new(LanDiscoveryCache::new());
        let secret_1 = SecretKey::from_bytes(&[31u8; 32]);
        let secret_2 = SecretKey::from_bytes(&[32u8; 32]);

        let (allow_tx, _allow_rx) = watch::channel(true);
        let (cmd_tx, _cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let (presence_reload_tx, _presence_reload_rx) = watch::channel(0u64);
        let (ctrl_shut_tx, _ctrl_shut_rx) = watch::channel(false);
        let controlled = Arc::new(crate::controlled_host::ControlledBridge {
            allow_tx,
            cmd_tx,
            pending_prompt: Default::default(),
            presence_reload_tx,
            shutdown_tx: ctrl_shut_tx,
            host_task: Mutex::new(None),
            #[cfg(windows)]
            overlay: None,
        });
        let (temp_code, temp_rec) = crate::auth_store::generate_temp_code().unwrap();
        let auth_state = Arc::new(crate::auth_store::FfiAuthState::new(
            temp_rec,
            temp_code,
            yq_core::auth::RateLimiterState::new(yq_core::auth::RateLimitConfig::default()),
            secret_1.public(),
            1000,
        ));
        let (del_tx, _del_rx) = watch::channel(false);
        let svc = ServiceCoordinator::spawn(
            &tokio::runtime::Handle::current(),
            client_dir.path().to_path_buf(),
            client_dir.path().join("svc_root"),
            Arc::clone(&state),
            controlled,
            auth_state,
            del_tx,
            false,
        );

        let fake_dump = "wan4_port[9002]\n====================\nnode 1001\ntun_ipv4 10.199.1.1\nipv4 Local node\n====================\nnode 1002\ntun_ipv4 10.199.1.2\nin  4096 (4.000K bytes)\nout 8192 (8.000K bytes)\nipv4 Direct Point to Point\naddr4_ping_latency_usec:6200\n";
        let backend = Arc::new(FakeGnbBackend::new(fake_dump));

        let host = GnbHost::new_with_backend(
            tokio::runtime::Handle::current(),
            client_dir.path().to_path_buf(),
            secret_1,
            Arc::clone(&state),
            controlling,
            lan_cache,
            Arc::clone(&svc),
            backend.clone(),
        );

        assert!(
            host.save_and_toggle(true, "room", "", "myRoomSecret", "", "")
                .is_err()
        );
        host.save_and_toggle(true, "room", "dev-team", "myRoomSecret", "", "")
            .expect("enable room gnb");
        // Queue a refresh before yielding to the supervisor. It must not swallow Apply.
        host.refresh().unwrap();

        for _ in 0..30 {
            if state.lock().gnb.running {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }

        let snap = state.snapshot().gnb;
        assert!(snap.enabled && snap.running && snap.passcode_set);
        assert_eq!(snap.mode, "room");
        assert_eq!(snap.room_id, "dev-team");
        assert_eq!(snap.local_node_id, 1001);
        assert_eq!(snap.virtual_ip, "10.199.1.1");
        assert_eq!(snap.direct_peer_count, 1);
        assert_eq!(snap.peers.len(), 1);
        assert_eq!(snap.peers[0].node_id, 1002);
        assert_eq!(snap.peers[0].latency_ms, 6);
        assert_eq!(backend.starts.load(Ordering::Acquire), 1);
        assert_eq!(backend.user_requests.load(Ordering::Acquire), 1);

        let http_dir = yq_core::directory::HttpDirectory::new(&base_url, "reg-123").unwrap();
        use yq_core::directory::Directory;
        let _ = http_dir
            .gnb_room(&GnbRoomRequest {
                room_id: "dev-team".to_owned(),
                room_proof: compute_gnb_room_proof("dev-team", "myRoomSecret"),
                device_public_key: secret_2.public().to_string(),
                short_id: "222333444".to_owned(),
                device_name: "Dev-2".to_owned(),
            })
            .await
            .unwrap();

        host.refresh().unwrap();
        for _ in 0..30 {
            if backend.starts.load(Ordering::Acquire) >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert!(backend.starts.load(Ordering::Acquire) >= 2);
        // A later route refresh must not replay the user's request.
        assert_eq!(backend.user_requests.load(Ordering::Acquire), 1);
        let args = backend.last_args.lock().unwrap().clone();
        assert!(args.iter().any(|a| a == "--node-detect-worker=off"));
        assert!(args.iter().any(|a| a == "--multi-socket=off"));
        assert!(args.iter().any(|a| a == "--port-detect=0,1024,65535"));
        assert!(!args.iter().any(|a| a == "-E"));
        assert!(
            args.iter()
                .any(|a| a == "1001|10.199.1.1|255.255.0.0,1002|10.199.1.2|255.255.0.0")
        );

        host.save_and_toggle(false, "room", "dev-team", "", "", "")
            .expect("disable gnb");
        assert!(!state.snapshot().gnb.running);
        assert!(state.snapshot().gnb.passcode_set);

        host.shutdown();
        svc.shutdown();
        srv.shutdown().await;
    }
}
