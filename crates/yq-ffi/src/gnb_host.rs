//! OpenGNB (`gnb`) client coordinator for `yq-ffi`:
//! binary & WHQL `wintun.dll` discovery, `<data_dir>/gnb_settings.json`
//! zero-plaintext persistence, `/api/v1/gnb/{account,room}` route coordination,
//! zero-UAC `YQdeskService` delegation, non-service elevated/UAC runner,
//! device `gnb_ip` enrichment, and `2.5s` zero-relay direct-dial priority.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use iroh::{EndpointId, SecretKey};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, watch};
use yq_core::directory::{DirectoryError, GnbAccountRequest, GnbRoomRequest};
use yq_core::gnb::{
    DEFAULT_GNB_INDEX_ADDR, DEFAULT_GNB_LISTEN_PORT, DEFAULT_GNB_WIRE_PASSCODE_HEX, GnbBinaryProbe,
    GnbCtlStatus, GnbMeshLease, GnbMeshPeer, GnbMode, build_validated_gnb_args,
    compute_gnb_room_proof, derive_gnb_wire_passcode_hex, ensure_path_not_reparse_point,
    normalize_and_validate_gnb_index_addr, parse_gnb_conf_dir, parse_gnb_ctl_status,
    probe_gnb_in_dir, validate_gnb_node_id, validate_gnb_node_route, validate_gnb_passcode_hex,
    validate_gnb_room_id, validate_gnb_room_proof,
};
use yq_core::settings::{AccountSessionStore, SettingsStore};

use crate::auth_store::DirectoryHandle;
use crate::presence_host::LanDiscoveryCache;
use crate::service_host::{ServiceCoordinator, read_service_gnb_status};
use crate::service_ipc::{OwnerGnbSpec, owner_control_path, record_owner_gnb_spec};
use crate::state::{
    AppState, DeviceSnapshot, GnbPeerSnapshot, GnbSnapshot, LanDeviceSnapshot, local_host_name,
    normalize_short_id,
};

pub const GNB_CTL_POLL_INTERVAL: Duration = Duration::from_millis(2_500);
/// Hard wall-clock timeout for a single `gnb_ctl.exe` invocation (`2s`).
pub const GNB_CTL_TIMEOUT: Duration = Duration::from_secs(2);
const GNB_CTL_MAX_STDOUT_BYTES: usize = 256 * 1024;
const GNB_LEASE_REFRESH_INTERVAL: Duration = Duration::from_secs(15);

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
    if ensure_path_not_reparse_point(data_dir).is_err() {
        return GnbSettingsFile::default();
    }
    let path = gnb_settings_path(data_dir);
    if ensure_path_not_reparse_point(&path).is_err() {
        return GnbSettingsFile::default();
    }
    std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<GnbSettingsFile>(&bytes).ok())
        .unwrap_or_default()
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

/// Probes `<exe_dir>\gnb` -> `<exe_dir>` (plus `CARGO_MANIFEST_DIR/../../vendor/gnb-win64`
/// in debug builds only).
pub fn probe_gnb_binaries_for_gui() -> GnbBinaryProbe {
    let mut dirs = Vec::with_capacity(3);
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        dirs.push(exe_dir.join("gnb"));
        dirs.push(exe_dir.to_path_buf());
    }
    #[cfg(debug_assertions)]
    dirs.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/gnb-win64"));

    let mut fallback = GnbBinaryProbe::default();
    for dir in dirs {
        if let Some(found) = probe_gnb_in_dir(&dir) {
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

#[derive(Clone, Debug, Default)]
struct GnbOverlayIndex {
    running: bool,
    local_ip: Option<Ipv4Addr>,
    peer_ips: HashSet<Ipv4Addr>,
    direct_ips: HashSet<Ipv4Addr>,
    lease_peers: Vec<GnbMeshPeer>,
}

static GLOBAL_GNB_INDEX: OnceLock<Mutex<GnbOverlayIndex>> = OnceLock::new();

fn lock_gnb_index() -> std::sync::MutexGuard<'static, GnbOverlayIndex> {
    GLOBAL_GNB_INDEX
        .get_or_init(|| Mutex::new(GnbOverlayIndex::default()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

fn update_global_gnb_index(
    running: bool,
    local_ip: Option<Ipv4Addr>,
    peers: &[GnbPeerSnapshot],
    lease_peers: &[GnbMeshPeer],
) {
    let mut guard = lock_gnb_index();
    guard.running = running;
    guard.local_ip = if running { local_ip } else { None };
    guard.peer_ips.clear();
    guard.direct_ips.clear();
    guard.lease_peers.clear();
    if !running {
        return;
    }
    for p in peers {
        if let Ok(ip) = p.virtual_ip.trim().parse::<Ipv4Addr>()
            && Some(ip) != local_ip
            && !ip.is_unspecified()
        {
            guard.peer_ips.insert(ip);
            if p.direct {
                guard.direct_ips.insert(ip);
            }
        }
    }
    for lp in lease_peers {
        if let Ok(ip) = lp.virtual_ip.trim().parse::<Ipv4Addr>()
            && Some(ip) != local_ip
            && !ip.is_unspecified()
        {
            guard.peer_ips.insert(ip);
        }
    }
    guard.lease_peers = lease_peers.to_vec();
}

pub(crate) fn active_gnb_peer_ips(state: &AppState) -> Vec<Ipv4Addr> {
    let mut set = HashSet::new();
    let local_ip: Option<Ipv4Addr>;
    {
        let snap = state.lock();
        if !snap.gnb.running {
            return Vec::new();
        }
        local_ip = snap.gnb.virtual_ip.trim().parse::<Ipv4Addr>().ok();
        for p in &snap.gnb.peers {
            if let Ok(ip) = p.virtual_ip.trim().parse::<Ipv4Addr>()
                && Some(ip) != local_ip
                && !ip.is_unspecified()
            {
                set.insert(ip);
            }
        }
    }
    let idx = lock_gnb_index();
    if idx.running {
        for &ip in &idx.peer_ips {
            if Some(ip) != local_ip {
                set.insert(ip);
            }
        }
    }
    let mut out: Vec<Ipv4Addr> = set.into_iter().collect();
    out.sort();
    out
}

pub(crate) fn enrich_gnb_ips_on_snapshots(
    state: &AppState,
    lan_cache: &LanDiscoveryCache,
    directory_base: &[(DeviceSnapshot, String)],
    lan_snaps: &mut [LanDeviceSnapshot],
    devices: &mut [DeviceSnapshot],
) {
    let (running, local_ip, snap_peers) = {
        let guard = state.lock();
        (
            guard.gnb.running,
            guard.gnb.virtual_ip.trim().parse::<Ipv4Addr>().ok(),
            guard.gnb.peers.clone(),
        )
    };
    if !running {
        for lan in lan_snaps {
            lan.gnb_ip.clear();
        }
        for dev in devices {
            dev.gnb_ip.clear();
        }
        return;
    }

    let mut active_ips = HashSet::new();
    let mut direct_ips = HashSet::new();
    for p in &snap_peers {
        if let Ok(ip) = p.virtual_ip.trim().parse::<Ipv4Addr>()
            && Some(ip) != local_ip
            && !ip.is_unspecified()
        {
            active_ips.insert(ip);
            if p.direct {
                direct_ips.insert(ip);
            }
        }
    }
    let lease_peers = {
        let idx = lock_gnb_index();
        active_ips.extend(
            idx.peer_ips
                .iter()
                .copied()
                .filter(|&ip| Some(ip) != local_ip),
        );
        direct_ips.extend(
            idx.direct_ips
                .iter()
                .copied()
                .filter(|&ip| Some(ip) != local_ip),
        );
        idx.lease_peers.clone()
    };

    let mut lan_id_to_gnb = HashMap::new();
    let mut endpoint_to_gnb = HashMap::new();
    let mut sid_to_gnb = HashMap::new();

    for lan in lan_snaps.iter_mut() {
        lan.gnb_ip.clear();
        let id_b64 = lan.id.strip_prefix("lan:").unwrap_or(&lan.id);
        let matched = lan
            .ip
            .parse::<Ipv4Addr>()
            .ok()
            .filter(|v4| active_ips.contains(v4))
            .or_else(|| {
                lan_cache.get_by_id_b64(id_b64).and_then(|dev| {
                    dev.addrs.iter().find_map(|s| match s.ip() {
                        IpAddr::V4(v4) if active_ips.contains(&v4) => Some(v4),
                        _ => None,
                    })
                })
            });
        if let Some(v4) = matched {
            let ip_str = v4.to_string();
            lan.gnb_ip = ip_str.clone();
            lan_id_to_gnb.insert(lan.id.clone(), ip_str.clone());
            if !lan.endpoint_id.is_empty() {
                endpoint_to_gnb.insert(lan.endpoint_id.to_ascii_lowercase(), ip_str.clone());
            }
            let norm_sid = normalize_short_id(&lan.short_id);
            if !norm_sid.is_empty() {
                sid_to_gnb.insert(norm_sid, ip_str);
            }
        }
    }

    for lp in &lease_peers {
        if let Ok(v4) = lp.virtual_ip.trim().parse::<Ipv4Addr>()
            && direct_ips.contains(&v4)
        {
            let ip_str = v4.to_string();
            if !lp.public_key.trim().is_empty() {
                endpoint_to_gnb
                    .entry(lp.public_key.trim().to_ascii_lowercase())
                    .or_insert_with(|| ip_str.clone());
            }
            let norm_sid = normalize_short_id(&lp.short_id);
            if !norm_sid.is_empty() {
                sid_to_gnb.entry(norm_sid).or_insert(ip_str);
            }
        }
    }

    let dir_pk_by_id: HashMap<String, String> = directory_base
        .iter()
        .filter(|(_, pk)| !pk.trim().is_empty())
        .map(|(d, pk)| (normalize_short_id(&d.id), pk.trim().to_ascii_lowercase()))
        .collect();

    for dev in devices.iter_mut() {
        dev.gnb_ip.clear();
        if dev.is_self {
            continue;
        }
        let norm_id = normalize_short_id(&dev.id);
        if let Some(ip) = (!dev.lan_target.is_empty())
            .then(|| lan_id_to_gnb.get(&dev.lan_target))
            .flatten()
            .or_else(|| lan_id_to_gnb.get(&dev.id))
            .or_else(|| {
                (!norm_id.is_empty())
                    .then(|| sid_to_gnb.get(&norm_id))
                    .flatten()
            })
            .or_else(|| {
                dir_pk_by_id
                    .get(&norm_id)
                    .and_then(|pk| endpoint_to_gnb.get(pk))
            })
        {
            dev.gnb_ip = ip.clone();
        }
    }
}

/// Looks up a lease peer's `virtual_ip` by `EndpointId` or normalized `short_id`.
pub(crate) fn lookup_lease_peer_virtual_ip(
    target_id: &EndpointId,
    short_id: &str,
) -> Option<Ipv4Addr> {
    let target_pk_lower = target_id.to_string().to_ascii_lowercase();
    let norm_sid = normalize_short_id(short_id);
    let idx = lock_gnb_index();
    idx.lease_peers.iter().find_map(|lp| {
        let pk_ok = !lp.public_key.is_empty()
            && lp.public_key.trim().to_ascii_lowercase() == target_pk_lower;
        let sid_ok = !norm_sid.is_empty() && normalize_short_id(&lp.short_id) == norm_sid;
        (pk_ok || sid_ok)
            .then(|| lp.virtual_ip.trim().parse::<Ipv4Addr>().ok())
            .flatten()
    })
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
                let file_wide = to_wide_nul(r"C:\Windows\System32\taskkill.exe");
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
            let _ = (probe, spec, ctl_block_path, user_initiated);
            Err("当前平台暂不支持 WinTun 虚拟网卡托管".to_owned())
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
                    return Ok(());
                }
                stop_slot(&mut guard);
            }
            let _ = std::fs::remove_file(ctl_block_path);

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
        let mut guard = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        stop_slot(&mut guard);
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
        ensure_path_not_reparse_point(ctl_exe)?;
        ensure_path_not_reparse_point(ctl_block_path)?;
        if !ctl_block_path.is_file() {
            return Err("GNB 共享内存控制块尚未生成".to_owned());
        }
        let mut cmd = std::process::Command::new(ctl_exe);
        cmd.arg("-b")
            .arg(ctl_block_path)
            .arg("-s")
            .arg("--address-secure=off")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let stdout = run_gnb_ctl_with_timeout(cmd, GNB_CTL_TIMEOUT)?;
        parse_gnb_ctl_status(&stdout)
    }
}

fn run_gnb_ctl_with_timeout(
    mut cmd: std::process::Command,
    timeout: Duration,
) -> Result<String, String> {
    use std::io::Read;
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("执行 gnb_ctl.exe 失败：{e}"))?;
    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| "无法捕获 gnb_ctl.exe stdout".to_owned())?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe
            .take(GNB_CTL_MAX_STDOUT_BYTES as u64)
            .read_to_end(&mut buf);
        buf
    });
    let deadline = Instant::now() + timeout;
    let timed_out = loop {
        match child.try_wait() {
            Ok(Some(_)) => break false,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("等待 gnb_ctl.exe 退出失败：{e}"));
            }
        }
    };
    let bytes = reader.join().unwrap_or_default();
    if timed_out {
        return Err(format!("gnb_ctl.exe 超时（>{}ms）", timeout.as_millis()));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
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
        let ready = cfg!(windows) && probe.binary_found && probe.wintun_found;
        let msg = if !cfg!(windows) {
            "当前平台暂不支持 OpenGNB WinTun 虚拟专网"
        } else if !ready {
            "未检测到完整的 OpenGNB / WinTun 组件"
        } else if saved.enabled {
            "正在准备 OpenGNB 虚拟专网…"
        } else {
            "WinTun 微软签名虚拟网卡组件已就绪"
        };
        state.update(|s| {
            s.gnb = GnbSnapshot {
                supported: cfg!(windows),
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
        update_global_gnb_index(false, None, &[], &[]);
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
        let probe = self.backend.probe_binaries();
        let delegated = self.service.is_delegated();

        if !enabled {
            self.backend.stop();
            if delegated || owner_control_path(self.service.status_root()).is_file() {
                let _ = record_owner_gnb_spec(
                    self.service.status_root(),
                    Some(OwnerGnbSpec {
                        enabled: false,
                        mode: next.mode.clone(),
                        ..OwnerGnbSpec::default()
                    }),
                );
            }
            update_global_gnb_index(false, None, &[], &[]);
            self.state.update(|s| {
                s.gnb.binary_found = probe.binary_found;
                s.gnb.wintun_found = probe.wintun_found;
                s.gnb.enabled = false;
                s.gnb.running = false;
                s.gnb.busy = false;
                s.gnb.service_managed = delegated;
                s.gnb.mode = next.mode.clone();
                s.gnb.room_id = next.room_id.clone();
                s.gnb.passcode_set = next.passcode_set;
                s.gnb.custom_conf_dir = next.custom_conf_dir.clone();
                s.gnb.index_addr = next.index_addr.clone();
                s.gnb.local_node_id = 0;
                s.gnb.virtual_ip.clear();
                s.gnb.direct_peer_count = 0;
                s.gnb.peers.clear();
                s.gnb.status_message = "OpenGNB 虚拟专网已关闭".to_owned();
                s.gnb.status_kind = "info".to_owned();
            });
            self.lan_cache
                .sync_to_state(&self.data_dir, &self.state, &self.controlling_short_id);
            self.wake_notify.notify_one();
            return Ok("OpenGNB 虚拟专网已关闭".to_owned());
        }

        self.state.update(|s| {
            s.gnb.binary_found = probe.binary_found;
            s.gnb.wintun_found = probe.wintun_found;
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
        });
        self.user_trigger.store(true, Ordering::Release);
        self.force_lease_refresh.store(true, Ordering::Release);
        self.wake_notify.notify_one();
        let _ = &self.runtime;
        Ok("已保存 OpenGNB 配置，正在启动虚拟专网…".to_owned())
    }

    fn set_error_snapshot(&self, settings: &GnbSettingsFile, err: &str) {
        let probe = self.backend.probe_binaries();
        let delegated = self.service.is_delegated();
        self.state.update(|s| {
            s.gnb.binary_found = probe.binary_found;
            s.gnb.wintun_found = probe.wintun_found;
            s.gnb.service_managed = delegated;
            s.gnb.mode = settings.mode.clone();
            s.gnb.room_id = settings.room_id.clone();
            s.gnb.passcode_set = settings.passcode_set;
            s.gnb.custom_conf_dir = settings.custom_conf_dir.clone();
            s.gnb.index_addr = settings.index_addr.clone();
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

            loop {
                if *shutdown_rx.borrow_and_update() {
                    break;
                }
                let user_initiated = user_trigger.swap(false, Ordering::AcqRel);
                let force_lease = force_lease_refresh.swap(false, Ordering::AcqRel);
                let settings = load_gnb_settings(&data_dir);
                let probe = backend.probe_binaries();
                let delegated = service.is_delegated();

                if !settings.enabled {
                    backend.stop();
                    if last_service_spec.as_ref().is_some_and(|s| s.enabled) {
                        let off_spec = OwnerGnbSpec {
                            enabled: false,
                            mode: settings.mode.clone(),
                            ..OwnerGnbSpec::default()
                        };
                        let _ =
                            record_owner_gnb_spec(service.status_root(), Some(off_spec.clone()));
                        last_service_spec = Some(off_spec);
                    }
                    cached_lease = None;
                    update_global_gnb_index(false, None, &[], &[]);
                    state.update(|s| {
                        s.gnb.binary_found = probe.binary_found;
                        s.gnb.wintun_found = probe.wintun_found;
                        s.gnb.enabled = false;
                        s.gnb.running = false;
                        s.gnb.busy = false;
                        s.gnb.service_managed = delegated;
                        s.gnb.local_node_id = 0;
                        s.gnb.virtual_ip.clear();
                        s.gnb.direct_peer_count = 0;
                        s.gnb.peers.clear();
                    });
                } else {
                    busy.store(true, Ordering::Release);
                    let step_res = reconcile_enabled_step(
                        &data_dir,
                        &secret_key,
                        &settings,
                        &probe,
                        delegated,
                        user_initiated,
                        force_lease,
                        &mut cached_lease,
                        &mut last_service_spec,
                        &service,
                        &backend,
                    )
                    .await;
                    busy.store(false, Ordering::Release);

                    match step_res {
                        Ok(outcome) => {
                            let (prev_running, prev_direct) = {
                                let g = state.lock();
                                (g.gnb.running, g.gnb.direct_peer_count)
                            };
                            let local_v4 = outcome.virtual_ip.parse::<Ipv4Addr>().ok();
                            update_global_gnb_index(
                                outcome.running,
                                local_v4,
                                &outcome.peers,
                                &outcome.lease_peers,
                            );
                            state.update(|s| {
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
                            });
                            lan_cache.sync_to_state(&data_dir, &state, &controlling_short_id);
                            if (outcome.running && !prev_running)
                                || outcome.direct_peer_count > prev_direct
                            {
                                lan_cache.trigger_refresh();
                            }
                        }
                        Err(err) => {
                            update_global_gnb_index(false, None, &[], &[]);
                            state.update(|s| {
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
            backend.stop();
            update_global_gnb_index(false, None, &[], &[]);
        });
    }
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
    service: &ServiceCoordinator,
    backend: &Arc<dyn GnbProcessBackend>,
) -> Result<ReconcileOutcome, String> {
    let mode = GnbMode::parse(&settings.mode)
        .ok_or_else(|| format!("无效的组网模式：{}", settings.mode))?;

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
            let cache_key = format!(
                "{}:{}:{}",
                mode.as_str(),
                settings.room_id,
                settings.room_proof
            );
            let need_fetch = force_lease
                || cached_lease.as_ref().is_none_or(|(k, _, ts)| {
                    k != &cache_key || ts.elapsed() >= GNB_LEASE_REFRESH_INTERVAL
                });
            let lease = if need_fetch {
                let fetched =
                    fetch_directory_gnb_lease(data_dir, secret_key, mode, settings).await?;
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
        backend.stop();
        if last_service_spec.as_ref() != Some(&spec) {
            record_owner_gnb_spec(service.status_root(), Some(spec.clone()))?;
            *last_service_spec = Some(spec.clone());
        }
        if let Some(svc_gnb) = read_service_gnb_status(service.status_root()) {
            let mut peers = svc_gnb.peers;
            for p in &mut peers {
                if (p.label.is_empty() || p.label.starts_with("Node "))
                    && let Some(lbl) = labels_by_node.get(&p.node_id)
                {
                    p.label = lbl.clone();
                }
            }
            if peers.is_empty() {
                peers = fallback_peers_from_lease(spec.node_id, &lease_peers);
            }
            let direct_count = peers.iter().filter(|p| p.direct).count() as u32;
            let local_id = if svc_gnb.local_node_id > 0 {
                svc_gnb.local_node_id
            } else {
                spec.node_id
            };
            let vip = if !svc_gnb.virtual_ip.is_empty() {
                svc_gnb.virtual_ip
            } else {
                spec.virtual_ip.clone()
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
                binary_found: svc_gnb.binary_found || probe.binary_found,
                wintun_found: svc_gnb.wintun_found || probe.wintun_found,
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
            local_node_id: spec.node_id,
            virtual_ip: spec.virtual_ip,
            effective_index_addr: spec.index_addr,
            direct_peer_count: 0,
            peers: fallback_peers_from_lease(spec.node_id, &lease_peers),
            lease_peers,
            status_message: "已下发配置至系统服务，等待 OpenGNB 隧道就绪…".to_owned(),
            status_kind: "info".to_owned(),
        });
    }

    let ctl_map_path = data_dir.join("gnb").join("gnb.map");
    backend.start_or_restart(probe, &spec, &ctl_map_path, user_initiated)?;
    let proc_running = backend.is_running();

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

    let (local_id, vip, peers, direct_count, msg, kind) = match query_res {
        Ok(ctl) => {
            let lid = ctl.local_node_id.unwrap_or(spec.node_id);
            let lvip = ctl
                .local_virtual_ip
                .map(|ip| ip.to_string())
                .unwrap_or_else(|| spec.virtual_ip.clone());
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
        Err(_) if proc_running => (
            spec.node_id,
            spec.virtual_ip.clone(),
            fallback_peers_from_lease(spec.node_id, &lease_peers),
            0,
            format!(
                "OpenGNB 正在初始化 WinTun 网卡 · 本机 {} (Node {})…",
                spec.virtual_ip, spec.node_id
            ),
            "info".to_owned(),
        ),
        Err(err) => return Err(format!("OpenGNB 进程未就绪：{err}")),
    };

    Ok(ReconcileOutcome {
        binary_found: probe.binary_found,
        wintun_found: probe.wintun_found,
        running: proc_running,
        local_node_id: local_id,
        virtual_ip: vip,
        effective_index_addr: spec.index_addr,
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
    use std::sync::atomic::AtomicUsize;

    struct FakeGnbBackend {
        running: AtomicBool,
        starts: AtomicUsize,
        active_spec: Mutex<Option<OwnerGnbSpec>>,
        last_args: Mutex<Vec<String>>,
        ctl_dump: String,
    }

    impl FakeGnbBackend {
        fn new(ctl_dump: &str) -> Self {
            Self {
                running: AtomicBool::new(false),
                starts: AtomicUsize::new(0),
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
            _user_initiated: bool,
        ) -> Result<(), String> {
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
            parse_gnb_ctl_status(&self.ctl_dump)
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
        let (prompt_tx, _prompt_rx) = tokio::sync::mpsc::channel(1);
        let (presence_reload_tx, _presence_reload_rx) = watch::channel(0u64);
        let (ctrl_shut_tx, _ctrl_shut_rx) = watch::channel(false);
        let controlled = Arc::new(crate::controlled_host::ControlledBridge {
            allow_tx,
            cmd_tx,
            prompt_tx,
            prompt_trust: Arc::new(AtomicBool::new(false)),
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
        let args = backend.last_args.lock().unwrap().clone();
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
