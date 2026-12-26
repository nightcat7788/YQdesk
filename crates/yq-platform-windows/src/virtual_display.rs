//! Windows virtual display driver (VDD) read-only detection, bundled `.inf`
//! UAC installation helper, trait-abstracted `MttVDDPipe` / `DEVMODEW` virtual
//! display controller, headless `1920x1080@60` fallback, and atomic
//! `<data_dir>/display_recovery.json` crash self-healing.
//!
//! Safety invariants:
//! - Unit tests NEVER invoke `ChangeDisplaySettingsExW` or open
//!   `\\.\pipe\MttVDDPipe`: all display mutations go through
//!   [`VirtualDisplayBackend`], and every test injects [`FakeVddBackend`].
//! - When no VDD driver is installed on the controlled machine, `MatchClient`
//!   and `ExtendSecond` NEVER forcibly alter the user's physical display mode;
//!   they return a graceful fallback message keeping the native physical screen.
//! - Before any display resolution or virtual monitor topology change, the
//!   pre-session `DEVMODEW` snapshot is persisted atomically via
//!   `.tmp` + `sync_all` + `rename` to `<data_dir>/display_recovery.json`, and
//!   restored + removed on `Off`, session teardown, `Drop`, or next startup
//!   ([`recover_stale_display`]).

use std::io::Write;
use std::mem::size_of;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_CANCELLED, ERROR_SUCCESS, POINTL, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_NOT_FOUND, IDXGIAdapter, IDXGIDevice};
use windows::Win32::Graphics::Gdi::{
    CDS_NORESET, CDS_RESET, CDS_SET_PRIMARY, CDS_TYPE, CDS_UPDATEREGISTRY,
    ChangeDisplaySettingsExW, DEVMODEW, DISP_CHANGE_SUCCESSFUL, DISPLAY_DEVICEW, DM_BITSPERPEL,
    DM_DISPLAYFREQUENCY, DM_PELSHEIGHT, DM_PELSWIDTH, DM_POSITION, ENUM_CURRENT_SETTINGS,
    EnumDisplayDevicesW, EnumDisplaySettingsW, GetMonitorInfoW, MONITORINFOEXW,
};
use windows::Win32::System::Pipes::WaitNamedPipeW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_MULTI_SZ, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
    RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{Interface, PCWSTR, PWSTR, w};

use yq_core::platform::PlatformError;
use yq_core::protocol::VirtualDisplayMode;

use crate::gpu::pick_render_gpu;

/// Recovery file persisted inside `<data_dir>` before modifying any display
/// topology or virtual display resolution.
pub const DISPLAY_RECOVERY_FILENAME: &str = "display_recovery.json";
/// Named pipe exposed by open-source Virtual-Display-Driver (MttVDD).
pub const MTT_VDD_PIPE_PATH: &str = r"\\.\pipe\MttVDDPipe";
/// Standard installation folder of Virtual-Display-Driver (MttVDD).
pub const MTT_VDD_INSTALL_DIR: &str = r"C:\VirtualDisplayDriver";

pub const MIN_VDISPLAY_WIDTH: u16 = 640;
pub const MAX_VDISPLAY_WIDTH: u16 = 3840;
pub const MIN_VDISPLAY_HEIGHT: u16 = 480;
pub const MAX_VDISPLAY_HEIGHT: u16 = 2160;

pub const HEADLESS_DEFAULT_WIDTH: u16 = 1920;
pub const HEADLESS_DEFAULT_HEIGHT: u16 = 1080;
pub const HEADLESS_DEFAULT_REFRESH_HZ: u16 = 60;

pub const MISSING_BUNDLED_VDD_MSG: &str = "未在程序目录 drivers\\vdd 下找到驱动包，请先安装开源 Virtual-Display-Driver (MttVDD) 后点击重新检测";
pub const MATCH_NO_VDD_MSG: &str = "被控端未安装虚拟显示器驱动，已保持原生物理屏幕输出";
pub const EXTEND_NO_VDD_MSG: &str = "被控端未安装虚拟显示器驱动（MttVDD），暂无法开启扩展副屏";

const DD_ATTACHED_TO_DESKTOP: u32 = 0x0000_0001;
const DD_PRIMARY_DEVICE: u32 = 0x0000_0004;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
const PNPUTIL_TIMEOUT_MS: u32 = 60_000;

/// Read-only probe result describing local Windows virtual display driver status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VddDriverInfo {
    pub supported: bool,
    pub installed: bool,
    pub backend: String,
    pub status_message: String,
}

impl VddDriverInfo {
    pub fn ready(backend: impl Into<String>) -> Self {
        let backend = backend.into();
        let status_message = format!(
            "已就绪（检测到 {backend} 虚拟显示器驱动，支持自适应分辨率、无屏保底与无线扩展副屏）"
        );
        Self {
            supported: true,
            installed: true,
            backend,
            status_message,
        }
    }

    pub fn not_installed() -> Self {
        Self {
            supported: true,
            installed: false,
            backend: String::new(),
            status_message:
                "未检测到虚拟显示器驱动（安装开源 MttVDD 后可解锁自适应分辨率、无屏保底与无线扩展副屏）"
                    .to_owned(),
        }
    }
}

/// Matches a display adapter's `DeviceString`, `DeviceID`, `HardwareID`, or
/// PnP service identifier against known Windows virtual display drivers.
pub fn classify_vdd_signature(raw: &str) -> Option<&'static str> {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("mttvdd")
        || lower.contains("virtualdisplaydriver")
        || lower.contains("virtual-display-driver")
        || lower.contains("iddsampledriver\\mtt")
    {
        Some("MttVDD")
    } else if lower.contains("iddsample") {
        Some("IddSampleDriver")
    } else if lower.contains("amyuni") || lower.contains("usbmmidd") {
        Some("usbmmidd")
    } else if lower.contains("parsec") {
        Some("Parsec VDA")
    } else if lower.contains("virtual display") {
        Some("VirtualDisplay")
    } else {
        None
    }
}

/// Clamps `(width, height)` to `640..=3840` × `480..=2160` and even-aligns both
/// dimensions (`& !1`) for YUV 4:2:0 hardware encoder compatibility.
pub fn sanitize_virtual_resolution(width: u16, height: u16) -> (u16, u16) {
    let w = width.clamp(MIN_VDISPLAY_WIDTH, MAX_VDISPLAY_WIDTH) & !1;
    let h = height.clamp(MIN_VDISPLAY_HEIGHT, MAX_VDISPLAY_HEIGHT) & !1;
    (w, h)
}

/// Normalizes a requested refresh rate onto `{60, 120, 144}` Hz.
pub fn sanitize_virtual_refresh_hz(refresh_hz: u16) -> u16 {
    if refresh_hz >= 132 {
        144
    } else if refresh_hz >= 90 {
        120
    } else {
        60
    }
}

fn wide_to_string(wide: &[u16]) -> String {
    let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..end])
}

fn to_wide_nul(s: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

struct OwnedHkey(HKEY);

impl Drop for OwnedHkey {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` was opened via `RegOpenKeyExW` and is closed once.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

fn query_reg_string_blob(key: HKEY, value_name: PCWSTR) -> Option<String> {
    let mut ty = REG_VALUE_TYPE(0);
    let mut byte_len = 0u32;
    // SAFETY: first call probes required byte length for `value_name`.
    let rc = unsafe {
        RegQueryValueExW(
            key,
            value_name,
            None,
            Some(&mut ty),
            None,
            Some(&mut byte_len),
        )
    };
    if rc != ERROR_SUCCESS || byte_len == 0 || byte_len > 16 * 1024 {
        return None;
    }
    if ty != REG_SZ && ty != REG_MULTI_SZ {
        return None;
    }
    let word_len = (byte_len as usize).div_ceil(2) + 1;
    let mut buf = vec![0u16; word_len];
    let mut actual = (buf.len() * 2) as u32;
    // SAFETY: `buf` has `actual` writable bytes.
    let rc2 = unsafe {
        RegQueryValueExW(
            key,
            value_name,
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr().cast()),
            Some(&mut actual),
        )
    };
    if rc2 != ERROR_SUCCESS {
        return None;
    }
    let used_words = (actual as usize / 2).min(buf.len());
    // Replace interior NULs in REG_MULTI_SZ with spaces so all hardware IDs are searchable.
    let text: String = String::from_utf16_lossy(&buf[..used_words])
        .chars()
        .map(|c| if c == '\0' { ' ' } else { c })
        .collect();
    let trimmed = text.trim().to_owned();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn probe_vdd_via_enum_display_devices() -> Option<&'static str> {
    enumerate_gdi_adapters()
        .into_iter()
        .find_map(|a| a.vdd_backend)
}

fn open_reg_subkey(parent: HKEY, subkey: PCWSTR) -> Option<OwnedHkey> {
    let mut raw = HKEY::default();
    let rc = unsafe { RegOpenKeyExW(parent, subkey, Some(0), KEY_READ, &mut raw) };
    (rc == ERROR_SUCCESS).then_some(OwnedHkey(raw))
}

fn enum_reg_subkey_name(parent: HKEY, idx: u32) -> Option<String> {
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    let rc = unsafe {
        RegEnumKeyExW(
            parent,
            idx,
            Some(PWSTR(buf.as_mut_ptr())),
            &mut len,
            None,
            None,
            None,
            None,
        )
    };
    (rc == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

fn probe_vdd_via_pnp_root_registry() -> Option<&'static str> {
    let root = open_reg_subkey(
        HKEY_LOCAL_MACHINE,
        w!(r"SYSTEM\CurrentControlSet\Enum\ROOT"),
    )?;
    for idx in 0..256u32 {
        let Some(sub_name) = enum_reg_subkey_name(root.0, idx) else {
            break;
        };
        let direct_sig = classify_vdd_signature(&sub_name);
        let is_display_branch = sub_name.eq_ignore_ascii_case("DISPLAY") || direct_sig.is_some();
        let sub_wide = to_wide_nul(&sub_name);
        let Some(branch) = open_reg_subkey(root.0, PCWSTR(sub_wide.as_ptr())) else {
            continue;
        };

        for inst_idx in 0..32u32 {
            let Some(inst_name) = enum_reg_subkey_name(branch.0, inst_idx) else {
                break;
            };
            let inst_wide = to_wide_nul(&inst_name);
            let Some(inst) = open_reg_subkey(branch.0, PCWSTR(inst_wide.as_ptr())) else {
                continue;
            };

            let class_ok = is_display_branch
                || query_reg_string_blob(inst.0, w!("Class"))
                    .is_some_and(|c| c.eq_ignore_ascii_case("Display"));
            if !class_ok {
                continue;
            }
            if let Some(sig) = direct_sig {
                return Some(sig);
            }
            for val_name in [
                w!("HardwareID"),
                w!("CompatibleIDs"),
                w!("DeviceDesc"),
                w!("FriendlyName"),
                w!("Service"),
            ] {
                if let Some(blob) = query_reg_string_blob(inst.0, val_name)
                    && let Some(sig) = classify_vdd_signature(&blob)
                {
                    return Some(sig);
                }
            }
        }
    }
    None
}

/// Read-only detection of whether a Windows Virtual Display Driver (MttVDD,
/// IddSampleDriver, usbmmidd, Parsec VDA, etc.) is installed on this host.
///
/// Zero side effects: never modifies display settings or opens driver pipes.
pub fn detect_vdd_driver() -> VddDriverInfo {
    if let Some(backend) = probe_vdd_via_enum_display_devices() {
        return VddDriverInfo::ready(backend);
    }
    if Path::new(MTT_VDD_INSTALL_DIR).is_dir() {
        return VddDriverInfo::ready("MttVDD");
    }
    if let Some(backend) = probe_vdd_via_pnp_root_registry() {
        return VddDriverInfo::ready(backend);
    }
    VddDriverInfo::not_installed()
}

/// Locates `<exe_dir>\drivers\vdd\*.inf` while rejecting NTFS reparse points.
pub fn find_bundled_vdd_inf(exe_dir: &Path) -> Option<PathBuf> {
    let vdd_dir = exe_dir.join("drivers").join("vdd");
    let meta = std::fs::symlink_metadata(&vdd_dir).ok()?;
    if !meta.is_dir() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return None;
    }
    let mut infs: Vec<PathBuf> = std::fs::read_dir(&vdd_dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            std::fs::symlink_metadata(p).is_ok_and(|m| {
                m.is_file()
                    && (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0
                    && p.extension()
                        .and_then(|ext| ext.to_str())
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("inf"))
            })
        })
        .collect();
    infs.sort();
    infs.into_iter().next()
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

fn system32_pnputil_path() -> PathBuf {
    if let Some(sys_root) = std::env::var_os("SystemRoot") {
        let candidate = PathBuf::from(sys_root).join("System32").join("pnputil.exe");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from(r"C:\Windows\System32\pnputil.exe")
}

/// Installs `<exe_dir>\drivers\vdd\*.inf` via UAC-elevated
/// `pnputil.exe /add-driver "<inf>" /install`, or returns a clear friendly
/// prompt if no bundled `.inf` driver package is present.
pub fn install_bundled_vdd_driver(exe_dir: &Path) -> Result<String, String> {
    let Some(inf_path) = find_bundled_vdd_inf(exe_dir) else {
        return Err(MISSING_BUNDLED_VDD_MSG.to_owned());
    };
    install_vdd_inf_via_pnputil(&inf_path)
}

/// Installs an offline or SHA-256 verified `.inf` file via UAC-elevated
/// `System32\pnputil.exe /add-driver "<inf>" /install`.
pub fn install_vdd_inf_via_pnputil(inf_path: &Path) -> Result<String, String> {
    let meta = std::fs::symlink_metadata(inf_path)
        .map_err(|e| format!("无法读取驱动清单文件元数据：{e}"))?;
    if !meta.is_file() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err("驱动清单文件无效或为重解析点，已拒绝安装".to_owned());
    }
    let pnputil = system32_pnputil_path();
    let file_wide = to_wide_nul(&pnputil.to_string_lossy());
    let params = format!(
        "/add-driver {} /install",
        quote_win_arg(&inf_path.to_string_lossy())
    );
    let params_wide = to_wide_nul(&params);

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file_wide.as_ptr()),
        lpParameters: PCWSTR(params_wide.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    // SAFETY: `file_wide` and `params_wide` outlive `ShellExecuteExW`.
    if let Err(err) = unsafe { ShellExecuteExW(&mut sei) } {
        if err.code() == ERROR_CANCELLED.to_hresult() {
            return Err("已取消管理员授权".to_owned());
        }
        return Err(format!("启动虚拟显示器驱动安装失败：{err}"));
    }
    if sei.hProcess.is_invalid() {
        return Err("未能获取驱动安装进程句柄".to_owned());
    }

    // SAFETY: `sei.hProcess` is valid and closed unconditionally below.
    let wait_rc = unsafe { WaitForSingleObject(sei.hProcess, PNPUTIL_TIMEOUT_MS) };
    let outcome = if wait_rc == WAIT_OBJECT_0 {
        let mut code = 0u32;
        match unsafe { GetExitCodeProcess(sei.hProcess, &mut code) } {
            Ok(()) if code == 0 || code == 259 => Ok("虚拟显示器驱动已安装就绪".to_owned()),
            Ok(()) if code == 3010 => Ok("虚拟显示器驱动已安装，重启系统后完全生效".to_owned()),
            Ok(()) => Err(format!("虚拟显示器驱动安装失败（pnputil 退出码 {code}）")),
            Err(err) => Err(format!("读取驱动安装退出码失败：{err}")),
        }
    } else if wait_rc == WAIT_TIMEOUT {
        Err("等待虚拟显示器驱动安装超时（60 秒）".to_owned())
    } else {
        Err("等待驱动安装进程结束失败".to_owned())
    };

    unsafe {
        let _ = CloseHandle(sei.hProcess);
    }
    outcome
}

/// Pre-modification GDI `DEVMODEW` record persisted in `display_recovery.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedDisplayMode {
    pub device_name: String,
    pub width: u32,
    pub height: u32,
    pub bits_per_pel: u32,
    pub refresh_hz: u32,
    pub pos_x: i32,
    pub pos_y: i32,
    pub is_primary: bool,
    pub is_virtual: bool,
}

/// Atomic crash-recovery payload stored at `<data_dir>/display_recovery.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayRecoveryRecord {
    pub vdd_mounted_by_session: bool,
    pub backend: String,
    pub displays: Vec<SavedDisplayMode>,
}

/// One currently active desktop-attached display output reported by [`VirtualDisplayBackend`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackendDisplayOutput {
    pub display_id: u8,
    pub device_name: String,
    pub friendly_name: String,
    pub width: u16,
    pub height: u16,
    pub refresh_hz: u16,
    pub pos_x: i32,
    pub pos_y: i32,
    pub is_primary: bool,
    pub is_virtual: bool,
}

/// Hardware abstraction over Win32 `EnumDisplayDevicesW`, `ChangeDisplaySettingsExW`,
/// and `\\.\pipe\MttVDDPipe` so unit tests run 100% deterministically on
/// [`FakeVddBackend`] without ever touching the host developer's monitor.
pub trait VirtualDisplayBackend: Send {
    fn detect_driver(&self) -> VddDriverInfo;
    fn list_active_outputs(&mut self) -> Result<Vec<BackendDisplayOutput>, PlatformError>;
    fn capture_original_modes(&mut self) -> Result<Vec<SavedDisplayMode>, PlatformError>;
    fn ensure_virtual_output(
        &mut self,
        width: u16,
        height: u16,
        refresh_hz: u16,
        extend_right_of: Option<(i32, i32)>,
    ) -> Result<BackendDisplayOutput, PlatformError>;
    fn restore_display_modes(
        &mut self,
        record: &DisplayRecoveryRecord,
    ) -> Result<(), PlatformError>;
}

/// Production Windows virtual display backend using `MttVDDPipe` and Win32 GDI
/// `DEVMODEW` operations scoped strictly to virtual display outputs.
#[derive(Default)]
pub struct Win32VddBackend;

impl Win32VddBackend {
    pub fn new() -> Self {
        Self
    }
}

#[derive(Clone)]
struct GdiAdapterInfo {
    device_name: String,
    friendly_name: String,
    attached: bool,
    is_primary: bool,
    is_virtual: bool,
    vdd_backend: Option<&'static str>,
}

fn enumerate_gdi_adapters() -> Vec<GdiAdapterInfo> {
    let mut out = Vec::new();
    for idx in 0..64u32 {
        let mut dd = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), idx, &mut dd, 0) }.as_bool() {
            break;
        }
        let device_name = wide_to_string(&dd.DeviceName);
        if device_name.is_empty() {
            continue;
        }
        let dev_str = wide_to_string(&dd.DeviceString);
        let dev_id = wide_to_string(&dd.DeviceID);
        let mut vdd_backend =
            classify_vdd_signature(&dev_str).or_else(|| classify_vdd_signature(&dev_id));
        if vdd_backend.is_none() {
            for mon_idx in 0..8u32 {
                let mut mon = DISPLAY_DEVICEW {
                    cb: size_of::<DISPLAY_DEVICEW>() as u32,
                    ..Default::default()
                };
                if !unsafe {
                    EnumDisplayDevicesW(PCWSTR(dd.DeviceName.as_ptr()), mon_idx, &mut mon, 0)
                }
                .as_bool()
                {
                    break;
                }
                let m_str = wide_to_string(&mon.DeviceString);
                let m_id = wide_to_string(&mon.DeviceID);
                vdd_backend =
                    classify_vdd_signature(&m_str).or_else(|| classify_vdd_signature(&m_id));
                if vdd_backend.is_some() {
                    break;
                }
            }
        }
        out.push(GdiAdapterInfo {
            device_name,
            friendly_name: dev_str,
            attached: (dd.StateFlags.0 & DD_ATTACHED_TO_DESKTOP) != 0,
            is_primary: (dd.StateFlags.0 & DD_PRIMARY_DEVICE) != 0,
            is_virtual: vdd_backend.is_some(),
            vdd_backend,
        });
    }
    out
}

fn read_current_devmode(device_name: &str) -> Option<DEVMODEW> {
    let wide = to_wide_nul(device_name);
    let mut dm = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let ok = unsafe { EnumDisplaySettingsW(PCWSTR(wide.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }
        .as_bool();
    ok.then_some(dm)
}

fn try_write_mtt_vdd_pipe(command: &str) -> bool {
    let pipe_wide = to_wide_nul(MTT_VDD_PIPE_PATH);
    // Non-blocking readiness check (150 ms bound).
    if !unsafe { WaitNamedPipeW(PCWSTR(pipe_wide.as_ptr()), 150) }.as_bool() {
        return false;
    }
    let Ok(mut pipe) = std::fs::OpenOptions::new()
        .write(true)
        .open(MTT_VDD_PIPE_PATH)
    else {
        return false;
    };
    let utf16: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes: Vec<u8> = utf16.iter().flat_map(|u| u.to_le_bytes()).collect();
    pipe.write_all(&bytes).is_ok() && pipe.flush().is_ok()
}

fn stage_virtual_devmode(
    device_name: &str,
    width: u16,
    height: u16,
    refresh_hz: u16,
    pos: Option<(i32, i32)>,
) -> Result<(), PlatformError> {
    let wide = to_wide_nul(device_name);
    let mut dm = read_current_devmode(device_name).unwrap_or(DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        dmBitsPerPel: 32,
        ..Default::default()
    });
    dm.dmSize = size_of::<DEVMODEW>() as u16;
    dm.dmPelsWidth = u32::from(width);
    dm.dmPelsHeight = u32::from(height);
    dm.dmDisplayFrequency = u32::from(refresh_hz);
    let mut fields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
    if dm.dmBitsPerPel == 0 {
        dm.dmBitsPerPel = 32;
        fields |= DM_BITSPERPEL;
    }
    if let Some((x, y)) = pos {
        dm.Anonymous1.Anonymous2.dmPosition = POINTL { x, y };
        fields |= DM_POSITION;
    }
    dm.dmFields = fields;

    let stage_rc = unsafe {
        ChangeDisplaySettingsExW(
            PCWSTR(wide.as_ptr()),
            Some(&dm),
            None,
            CDS_UPDATEREGISTRY | CDS_NORESET,
            None,
        )
    };
    if stage_rc != DISP_CHANGE_SUCCESSFUL {
        // Fallback: try direct live mode change on this virtual display device.
        let direct_rc = unsafe {
            ChangeDisplaySettingsExW(PCWSTR(wide.as_ptr()), Some(&dm), None, CDS_TYPE(0), None)
        };
        if direct_rc != DISP_CHANGE_SUCCESSFUL {
            return Err(PlatformError::Other(format!(
                "ChangeDisplaySettingsExW({device_name} {width}x{height}@{refresh_hz}) failed: {}",
                direct_rc.0
            )));
        }
        return Ok(());
    }
    let commit_rc =
        unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None) };
    if commit_rc != DISP_CHANGE_SUCCESSFUL {
        return Err(PlatformError::Other(format!(
            "ChangeDisplaySettingsExW(commit) failed: {}",
            commit_rc.0
        )));
    }
    Ok(())
}

impl VirtualDisplayBackend for Win32VddBackend {
    fn detect_driver(&self) -> VddDriverInfo {
        detect_vdd_driver()
    }

    fn list_active_outputs(&mut self) -> Result<Vec<BackendDisplayOutput>, PlatformError> {
        let gdi = enumerate_gdi_adapters();
        // Prefer DXGI EnumOutputs order so `display_id` matches `DxgiCapture` 1-for-1.
        if let Ok(gpu) = pick_render_gpu()
            && let Ok(dxgi_dev) = gpu.device.cast::<IDXGIDevice>()
            && let Ok(adapter) = unsafe { dxgi_dev.GetAdapter() }
        {
            let adapter: IDXGIAdapter = adapter;
            let mut outputs = Vec::new();
            let mut idx = 0u32;
            loop {
                let output = match unsafe { adapter.EnumOutputs(idx) } {
                    Ok(o) => o,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(e) => {
                        return Err(PlatformError::Other(format!("EnumOutputs: {e}")));
                    }
                };
                idx += 1;
                let Ok(desc) = (unsafe { output.GetDesc() }) else {
                    continue;
                };
                if !desc.AttachedToDesktop.as_bool() {
                    continue;
                }
                let Ok(display_id) = u8::try_from(outputs.len()) else {
                    break;
                };
                let mut mon_info = MONITORINFOEXW::default();
                mon_info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
                let _ = unsafe {
                    GetMonitorInfoW(desc.Monitor, (&mut mon_info as *mut MONITORINFOEXW).cast())
                };
                let dev_name = wide_to_string(&mon_info.szDevice);
                let matched = gdi
                    .iter()
                    .find(|g| g.device_name.eq_ignore_ascii_case(&dev_name));
                let dm = read_current_devmode(&dev_name);
                let coords = desc.DesktopCoordinates;
                let width = coords
                    .right
                    .saturating_sub(coords.left)
                    .clamp(0, i32::from(u16::MAX)) as u16;
                let height = coords
                    .bottom
                    .saturating_sub(coords.top)
                    .clamp(0, i32::from(u16::MAX)) as u16;
                let refresh_hz = dm
                    .map(|d| d.dmDisplayFrequency.min(u32::from(u16::MAX)) as u16)
                    .unwrap_or(60);
                outputs.push(BackendDisplayOutput {
                    display_id,
                    device_name: dev_name,
                    friendly_name: matched.map(|m| m.friendly_name.clone()).unwrap_or_default(),
                    width,
                    height,
                    refresh_hz: if refresh_hz == 0 { 60 } else { refresh_hz },
                    pos_x: coords.left,
                    pos_y: coords.top,
                    is_primary: matched
                        .map(|m| m.is_primary)
                        .unwrap_or(coords.left == 0 && coords.top == 0),
                    is_virtual: matched.is_some_and(|m| m.is_virtual),
                });
            }
            return Ok(outputs);
        }

        // Fallback to GDI enumeration if DXGI device is unavailable (e.g. headless pre-mount).
        let mut outputs = Vec::new();
        for g in gdi.into_iter().filter(|g| g.attached) {
            let Ok(display_id) = u8::try_from(outputs.len()) else {
                break;
            };
            let Some(dm) = read_current_devmode(&g.device_name) else {
                continue;
            };
            let pos = unsafe { dm.Anonymous1.Anonymous2.dmPosition };
            outputs.push(BackendDisplayOutput {
                display_id,
                device_name: g.device_name,
                friendly_name: g.friendly_name,
                width: dm.dmPelsWidth.min(u32::from(u16::MAX)) as u16,
                height: dm.dmPelsHeight.min(u32::from(u16::MAX)) as u16,
                refresh_hz: dm.dmDisplayFrequency.clamp(1, u32::from(u16::MAX)) as u16,
                pos_x: pos.x,
                pos_y: pos.y,
                is_primary: g.is_primary,
                is_virtual: g.is_virtual,
            });
        }
        Ok(outputs)
    }

    fn capture_original_modes(&mut self) -> Result<Vec<SavedDisplayMode>, PlatformError> {
        let mut saved = Vec::new();
        for g in enumerate_gdi_adapters().into_iter().filter(|g| g.attached) {
            if let Some(dm) = read_current_devmode(&g.device_name) {
                let pos = unsafe { dm.Anonymous1.Anonymous2.dmPosition };
                saved.push(SavedDisplayMode {
                    device_name: g.device_name,
                    width: dm.dmPelsWidth,
                    height: dm.dmPelsHeight,
                    bits_per_pel: if dm.dmBitsPerPel == 0 {
                        32
                    } else {
                        dm.dmBitsPerPel
                    },
                    refresh_hz: if dm.dmDisplayFrequency == 0 {
                        60
                    } else {
                        dm.dmDisplayFrequency
                    },
                    pos_x: pos.x,
                    pos_y: pos.y,
                    is_primary: g.is_primary,
                    is_virtual: g.is_virtual,
                });
            }
        }
        Ok(saved)
    }

    fn ensure_virtual_output(
        &mut self,
        width: u16,
        height: u16,
        refresh_hz: u16,
        extend_right_of: Option<(i32, i32)>,
    ) -> Result<BackendDisplayOutput, PlatformError> {
        // 1. Notify MttVDDPipe when available so an unmounted virtual monitor wakes up.
        let _ = try_write_mtt_vdd_pipe(&format!("setresolution {width} {height} {refresh_hz}"));

        // 2. Locate an attached or attachable VIRTUAL display adapter (NEVER a physical monitor!).
        let deadline = Instant::now() + Duration::from_millis(750);
        let target_vdd = loop {
            let adapters = enumerate_gdi_adapters();
            if let Some(v) = adapters
                .iter()
                .find(|a| a.is_virtual && a.attached)
                .or_else(|| adapters.iter().find(|a| a.is_virtual))
                .cloned()
            {
                break v;
            }
            if Instant::now() >= deadline {
                return Err(PlatformError::Unsupported(
                    "虚拟显示器驱动未激活可用虚拟屏幕输出".into(),
                ));
            }
            std::thread::sleep(Duration::from_millis(120));
        };

        // 3. Apply target resolution & desktop position strictly on the virtual output.
        let desired_pos = match extend_right_of {
            Some(pos) => Some(pos),
            None if !target_vdd.attached => Some((0, 0)),
            None => None,
        };
        stage_virtual_devmode(
            &target_vdd.device_name,
            width,
            height,
            refresh_hz,
            desired_pos,
        )?;

        // 4. Re-enumerate active outputs (polling briefly for DXGI attachment).
        let dxgi_deadline = Instant::now() + Duration::from_millis(600);
        loop {
            let active = self.list_active_outputs()?;
            if let Some(found) = active
                .iter()
                .find(|o| {
                    o.device_name.eq_ignore_ascii_case(&target_vdd.device_name) || o.is_virtual
                })
                .cloned()
            {
                return Ok(found);
            }
            if Instant::now() >= dxgi_deadline {
                return Err(PlatformError::Other(
                    "虚拟屏幕已配置但尚未挂载到活跃桌面输出".into(),
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn restore_display_modes(
        &mut self,
        record: &DisplayRecoveryRecord,
    ) -> Result<(), PlatformError> {
        let mut staged_any = false;
        let current_gdi = enumerate_gdi_adapters();

        // 1. Detach any virtual display that was NOT attached before the session began.
        for g in current_gdi.iter().filter(|g| g.attached && g.is_virtual) {
            let existed_originally = record
                .displays
                .iter()
                .any(|s| s.device_name.eq_ignore_ascii_case(&g.device_name));
            if !existed_originally {
                let wide = to_wide_nul(&g.device_name);
                let mut dm = DEVMODEW {
                    dmSize: size_of::<DEVMODEW>() as u16,
                    dmFields: DM_PELSWIDTH | DM_PELSHEIGHT | DM_POSITION,
                    dmPelsWidth: 0,
                    dmPelsHeight: 0,
                    ..Default::default()
                };
                dm.Anonymous1.Anonymous2.dmPosition = POINTL { x: 0, y: 0 };
                let rc = unsafe {
                    ChangeDisplaySettingsExW(
                        PCWSTR(wide.as_ptr()),
                        Some(&dm),
                        None,
                        CDS_UPDATEREGISTRY | CDS_NORESET,
                        None,
                    )
                };
                if rc == DISP_CHANGE_SUCCESSFUL {
                    staged_any = true;
                }
            }
        }

        // 2. Restore original modes ONLY for displays whose current mode actually drifted.
        for saved in &record.displays {
            let unchanged = read_current_devmode(&saved.device_name).is_some_and(|cur| {
                let pos = unsafe { cur.Anonymous1.Anonymous2.dmPosition };
                cur.dmPelsWidth == saved.width
                    && cur.dmPelsHeight == saved.height
                    && cur.dmDisplayFrequency == saved.refresh_hz
                    && pos.x == saved.pos_x
                    && pos.y == saved.pos_y
            });
            if unchanged {
                continue;
            }
            let wide = to_wide_nul(&saved.device_name);
            let mut dm = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                dmBitsPerPel: saved.bits_per_pel,
                dmPelsWidth: saved.width,
                dmPelsHeight: saved.height,
                dmDisplayFrequency: saved.refresh_hz,
                dmFields: DM_BITSPERPEL
                    | DM_PELSWIDTH
                    | DM_PELSHEIGHT
                    | DM_DISPLAYFREQUENCY
                    | DM_POSITION,
                ..Default::default()
            };
            dm.Anonymous1.Anonymous2.dmPosition = POINTL {
                x: saved.pos_x,
                y: saved.pos_y,
            };
            let mut flags = CDS_UPDATEREGISTRY | CDS_NORESET;
            if saved.is_primary {
                flags |= CDS_SET_PRIMARY;
            }
            let rc = unsafe {
                ChangeDisplaySettingsExW(PCWSTR(wide.as_ptr()), Some(&dm), None, flags, None)
            };
            if rc == DISP_CHANGE_SUCCESSFUL {
                staged_any = true;
            }
        }

        if staged_any {
            let commit_rc =
                unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_RESET, None) };
            if commit_rc != DISP_CHANGE_SUCCESSFUL {
                return Err(PlatformError::Other(format!(
                    "恢复原始显示器配置失败（代码 {}）",
                    commit_rc.0
                )));
            }
        }
        Ok(())
    }
}

pub fn display_recovery_path(data_dir: &Path) -> PathBuf {
    data_dir.join(DISPLAY_RECOVERY_FILENAME)
}

fn write_display_recovery_file(
    data_dir: &Path,
    record: &DisplayRecoveryRecord,
) -> Result<(), PlatformError> {
    std::fs::create_dir_all(data_dir)
        .map_err(|e| PlatformError::Other(format!("create display recovery dir: {e}")))?;
    let payload = serde_json::to_vec_pretty(record)
        .map_err(|e| PlatformError::Other(format!("serialize display recovery: {e}")))?;
    let final_path = display_recovery_path(data_dir);
    let tmp_path = data_dir.join("display_recovery.json.tmp");

    let write_tmp = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp_path)?;
        f.write_all(&payload)?;
        f.sync_all()?;
        Ok(())
    })();

    match write_tmp {
        Ok(()) => {
            if std::fs::rename(&tmp_path, &final_path).is_err() {
                let _ = std::fs::remove_file(&tmp_path);
                std::fs::write(&final_path, &payload)
                    .map_err(|e| PlatformError::Other(format!("write display recovery: {e}")))?;
            }
        }
        Err(_) => {
            std::fs::write(&final_path, &payload)
                .map_err(|e| PlatformError::Other(format!("write display recovery: {e}")))?;
        }
    }
    Ok(())
}

pub fn read_display_recovery_file(data_dir: &Path) -> Option<DisplayRecoveryRecord> {
    let raw = std::fs::read_to_string(display_recovery_path(data_dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

fn remove_display_recovery_file(data_dir: &Path) {
    let _ = std::fs::remove_file(display_recovery_path(data_dir));
    let _ = std::fs::remove_file(data_dir.join("display_recovery.json.tmp"));
}

/// Resulting protocol state emitted after a virtual display transition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VirtualDisplayOutcomeState {
    pub mode: VirtualDisplayMode,
    pub driver_ready: bool,
    pub active_display_id: u8,
    pub width: u16,
    pub height: u16,
    pub message: String,
}

/// Outcome of [`VirtualDisplayController::apply_mode`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VirtualDisplayOutcome {
    pub state: VirtualDisplayOutcomeState,
    /// When `true`, the controlled session MUST refresh `DisplayList`, rebuild
    /// `run_sender` at `(state.active_display_id, state.width, state.height)`,
    /// and send `ControlMessage::DisplaySwitched` so the controller rebuilds
    /// `run_receiver` synchronously (`[media/sender-rebuild-seq-reset]`).
    pub should_switch_capture: bool,
}

impl VirtualDisplayOutcome {
    fn of(
        mode: VirtualDisplayMode,
        driver_ready: bool,
        active_display_id: u8,
        dims: (u16, u16),
        message: impl Into<String>,
        should_switch_capture: bool,
    ) -> Self {
        Self {
            state: VirtualDisplayOutcomeState {
                mode,
                driver_ready,
                active_display_id,
                width: dims.0,
                height: dims.1,
                message: message.into(),
            },
            should_switch_capture,
        }
    }
}

struct ControllerInner {
    backend: Box<dyn VirtualDisplayBackend>,
    mode: VirtualDisplayMode,
    recovery_record: Option<DisplayRecoveryRecord>,
    modified: bool,
    headless_fallback_active: bool,
    active_display_id: u8,
    active_dims: (u16, u16),
}

/// RAII controller managing adaptive virtual display resolution (`MatchClient`),
/// wireless second display (`ExtendSecond`), headless `1920x1080@60` fallback,
/// and `display_recovery.json` persistence + restoration.
pub struct VirtualDisplayController {
    data_dir: PathBuf,
    inner: Mutex<ControllerInner>,
}

impl VirtualDisplayController {
    /// Creates a production controller backed by [`Win32VddBackend`].
    pub fn new(data_dir: PathBuf, initial_display_id: u8, initial_dims: (u16, u16)) -> Self {
        Self::with_backend(
            data_dir,
            Box::new(Win32VddBackend::new()),
            initial_display_id,
            initial_dims,
        )
    }

    /// Creates a controller with an injected [`VirtualDisplayBackend`] (used by
    /// all unit and integration tests via [`FakeVddBackend`]).
    pub fn with_backend(
        data_dir: PathBuf,
        backend: Box<dyn VirtualDisplayBackend>,
        initial_display_id: u8,
        initial_dims: (u16, u16),
    ) -> Self {
        Self {
            data_dir,
            inner: Mutex::new(ControllerInner {
                backend,
                mode: VirtualDisplayMode::Off,
                recovery_record: None,
                modified: false,
                headless_fallback_active: false,
                active_display_id: initial_display_id,
                active_dims: initial_dims,
            }),
        }
    }

    /// Creates a session-scoped RAII guard whose `restore_now` / `Drop` restores
    /// original display settings immediately before slow background task joins.
    pub fn session_guard(self: &Arc<Self>) -> SessionVirtualDisplayGuard {
        SessionVirtualDisplayGuard {
            ctrl: Arc::clone(self),
        }
    }

    pub fn detect_driver(&self) -> VddDriverInfo {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.backend.detect_driver()
    }

    /// Builds the initial `VirtualDisplayState` snapshot announced to peers that
    /// support `FEATURE_VIRTUAL_DISPLAY` upon session establishment.
    pub fn initial_state(&self, display_id: u8, dims: (u16, u16)) -> VirtualDisplayOutcomeState {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.active_display_id = display_id;
        guard.active_dims = dims;
        let driver = guard.backend.detect_driver();
        VirtualDisplayOutcomeState {
            mode: guard.mode,
            driver_ready: driver.installed,
            active_display_id: display_id,
            width: dims.0,
            height: dims.1,
            message: String::new(),
        }
    }

    /// Checks whether the controlled host has `0` active physical outputs and,
    /// when VDD is installed, mounts a `1920x1080@60` fallback virtual display
    /// (persisting `display_recovery.json` first).
    pub fn ensure_headless_fallback(&self) -> Result<Option<BackendDisplayOutput>, PlatformError> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let outputs = guard.backend.list_active_outputs()?;
        if let Some(first) = outputs.first() {
            guard.active_display_id = first.display_id;
            guard.active_dims = (first.width, first.height);
            return Ok(None);
        }
        let driver = guard.backend.detect_driver();
        if !driver.installed {
            return Ok(None);
        }
        let record = DisplayRecoveryRecord {
            vdd_mounted_by_session: true,
            backend: driver.backend,
            displays: Vec::new(),
        };
        write_display_recovery_file(&self.data_dir, &record)?;
        match guard.backend.ensure_virtual_output(
            HEADLESS_DEFAULT_WIDTH,
            HEADLESS_DEFAULT_HEIGHT,
            HEADLESS_DEFAULT_REFRESH_HZ,
            None,
        ) {
            Ok(vout) => {
                guard.recovery_record = Some(record);
                guard.modified = true;
                guard.headless_fallback_active = true;
                guard.active_display_id = vout.display_id;
                guard.active_dims = (vout.width, vout.height);
                Ok(Some(vout))
            }
            Err(err) => {
                remove_display_recovery_file(&self.data_dir);
                Err(err)
            }
        }
    }

    /// Applies a `SetVirtualDisplay` request (`Off`, `MatchClient`, `ExtendSecond`).
    pub fn apply_mode(
        &self,
        requested_mode: VirtualDisplayMode,
        req_width: u16,
        req_height: u16,
        req_refresh_hz: u16,
        current_display_id: u8,
        current_dims: (u16, u16),
    ) -> VirtualDisplayOutcome {
        let (width, height) = sanitize_virtual_resolution(req_width, req_height);
        let refresh_hz = sanitize_virtual_refresh_hz(req_refresh_hz);
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let driver = guard.backend.detect_driver();

        match requested_mode {
            VirtualDisplayMode::Off => {
                if !guard.modified {
                    guard.mode = VirtualDisplayMode::Off;
                    guard.active_display_id = current_display_id;
                    guard.active_dims = current_dims;
                    return VirtualDisplayOutcome::of(
                        VirtualDisplayMode::Off,
                        driver.installed,
                        current_display_id,
                        current_dims,
                        String::new(),
                        false,
                    );
                }

                if guard.headless_fallback_active
                    && let Ok(vout) = guard.backend.ensure_virtual_output(
                        HEADLESS_DEFAULT_WIDTH,
                        HEADLESS_DEFAULT_HEIGHT,
                        HEADLESS_DEFAULT_REFRESH_HZ,
                        None,
                    )
                {
                    let dims = (vout.width, vout.height);
                    let changed = vout.display_id != current_display_id || dims != current_dims;
                    guard.mode = VirtualDisplayMode::Off;
                    guard.active_display_id = vout.display_id;
                    guard.active_dims = dims;
                    return VirtualDisplayOutcome::of(
                        VirtualDisplayMode::Off,
                        driver.installed,
                        vout.display_id,
                        dims,
                        "无物理显示器主机已恢复 1920×1080 保底虚拟屏",
                        changed,
                    );
                }

                let saved_primary = guard
                    .recovery_record
                    .as_ref()
                    .and_then(|r| {
                        r.displays
                            .iter()
                            .find(|d| d.is_primary)
                            .or_else(|| r.displays.first())
                    })
                    .map(|d| (d.width as u16, d.height as u16));

                self.restore_locked(&mut guard);

                let (restored_id, restored_dims) = guard
                    .backend
                    .list_active_outputs()
                    .ok()
                    .and_then(|list| {
                        list.iter()
                            .find(|o| o.is_primary && !o.is_virtual)
                            .or_else(|| list.first())
                            .map(|o| (o.display_id, (o.width, o.height)))
                    })
                    .unwrap_or_else(|| (0, saved_primary.unwrap_or(current_dims)));

                let changed = restored_id != current_display_id || restored_dims != current_dims;
                guard.mode = VirtualDisplayMode::Off;
                guard.active_display_id = restored_id;
                guard.active_dims = restored_dims;
                VirtualDisplayOutcome::of(
                    VirtualDisplayMode::Off,
                    driver.installed,
                    restored_id,
                    restored_dims,
                    "已退出虚拟显示器，恢复被控端原生分辨率输出",
                    changed,
                )
            }
            VirtualDisplayMode::MatchClient | VirtualDisplayMode::ExtendSecond => {
                let is_extend = requested_mode == VirtualDisplayMode::ExtendSecond;
                if !driver.installed {
                    guard.mode = VirtualDisplayMode::Off;
                    let msg = if is_extend {
                        EXTEND_NO_VDD_MSG
                    } else {
                        MATCH_NO_VDD_MSG
                    };
                    return VirtualDisplayOutcome::of(
                        VirtualDisplayMode::Off,
                        false,
                        current_display_id,
                        current_dims,
                        msg,
                        false,
                    );
                }

                let freshly_persisted =
                    match self.ensure_recovery_persisted_locked(&mut guard, &driver.backend) {
                        Ok(fresh) => fresh,
                        Err(err) => {
                            return VirtualDisplayOutcome::of(
                                guard.mode,
                                true,
                                current_display_id,
                                current_dims,
                                format!("写入显示器恢复快照失败（{err}），已保持当前屏幕输出"),
                                false,
                            );
                        }
                    };

                let extend_pos = is_extend.then(|| {
                    let right_edge = guard
                        .backend
                        .list_active_outputs()
                        .ok()
                        .and_then(|list| {
                            list.iter()
                                .filter(|o| !o.is_virtual)
                                .map(|o| o.pos_x.saturating_add(i32::from(o.width)))
                                .max()
                        })
                        .unwrap_or(i32::from(current_dims.0.max(HEADLESS_DEFAULT_WIDTH)));
                    (right_edge, 0)
                });

                match guard
                    .backend
                    .ensure_virtual_output(width, height, refresh_hz, extend_pos)
                {
                    Ok(vout) => {
                        let dims = (vout.width, vout.height);
                        let changed = vout.display_id != current_display_id
                            || dims != current_dims
                            || guard.mode != requested_mode;
                        guard.modified = true;
                        guard.mode = requested_mode;
                        guard.active_display_id = vout.display_id;
                        guard.active_dims = dims;
                        let msg = if is_extend {
                            format!(
                                "已开启无线扩展副屏（显示屏 {} · {}×{}）",
                                u16::from(vout.display_id) + 1,
                                vout.width,
                                vout.height
                            )
                        } else {
                            format!(
                                "已自适应匹配分辨率 {}×{} @ {}Hz",
                                vout.width, vout.height, vout.refresh_hz
                            )
                        };
                        VirtualDisplayOutcome::of(
                            requested_mode,
                            true,
                            vout.display_id,
                            dims,
                            msg,
                            changed,
                        )
                    }
                    Err(err) => {
                        if freshly_persisted && !guard.modified {
                            guard.recovery_record = None;
                            remove_display_recovery_file(&self.data_dir);
                        }
                        VirtualDisplayOutcome::of(
                            guard.mode,
                            false,
                            current_display_id,
                            current_dims,
                            format!("虚拟显示器激活失败（{err}），已保持当前屏幕输出"),
                            false,
                        )
                    }
                }
            }
        }
    }

    fn ensure_recovery_persisted_locked(
        &self,
        guard: &mut ControllerInner,
        backend_name: &str,
    ) -> Result<bool, PlatformError> {
        if guard.recovery_record.is_some() {
            return Ok(false);
        }
        let original = guard.backend.capture_original_modes()?;
        let had_virtual = original.iter().any(|d| d.is_virtual);
        let record = DisplayRecoveryRecord {
            vdd_mounted_by_session: !had_virtual,
            backend: backend_name.to_owned(),
            displays: original,
        };
        write_display_recovery_file(&self.data_dir, &record)?;
        guard.recovery_record = Some(record);
        Ok(true)
    }

    fn restore_locked(&self, guard: &mut ControllerInner) {
        let had_work = guard.modified || guard.recovery_record.is_some();
        guard.modified = false;
        guard.headless_fallback_active = false;
        guard.mode = VirtualDisplayMode::Off;
        if let Some(record) = guard.recovery_record.take()
            && let Err(err) = guard.backend.restore_display_modes(&record)
        {
            tracing::warn!(error = %err, "恢复被控端原始显示器配置失败");
        }
        if had_work {
            remove_display_recovery_file(&self.data_dir);
        }
    }

    /// Idempotently restores original display modes and removes `display_recovery.json`.
    pub fn restore_and_clear(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        self.restore_locked(&mut guard);
    }
}

impl Drop for VirtualDisplayController {
    fn drop(&mut self) {
        self.restore_and_clear();
    }
}

/// Session-scoped RAII guard ensuring display topology and resolution restore
/// immediately upon session teardown (before awaiting slow pipeline `join`s).
pub struct SessionVirtualDisplayGuard {
    ctrl: Arc<VirtualDisplayController>,
}

impl SessionVirtualDisplayGuard {
    pub fn restore_now(&self) {
        self.ctrl.restore_and_clear();
    }
}

impl Drop for SessionVirtualDisplayGuard {
    fn drop(&mut self) {
        self.ctrl.restore_and_clear();
    }
}

/// Checks `<data_dir>/display_recovery.json` on startup (`yq_ffi_init` and
/// `service_host` startup) and self-heals display modes if a previous session
/// exited abnormally while a virtual display mode was active.
pub fn recover_stale_display(data_dir: &Path) -> bool {
    recover_stale_display_with(data_dir, || Box::new(Win32VddBackend::new()))
}

/// Testable core of [`recover_stale_display`] accepting an injectable
/// [`VirtualDisplayBackend`] factory so unit tests never touch real monitors.
pub fn recover_stale_display_with<F>(data_dir: &Path, open_backend: F) -> bool
where
    F: FnOnce() -> Box<dyn VirtualDisplayBackend>,
{
    let path = display_recovery_path(data_dir);
    if !path.exists() {
        return false;
    }
    match read_display_recovery_file(data_dir) {
        Some(record) => {
            let mut backend = open_backend();
            match backend.restore_display_modes(&record) {
                Ok(()) => {
                    tracing::info!(
                        displays = record.displays.len(),
                        "检测到残留 display_recovery.json，已自愈恢复原始显示器配置"
                    );
                }
                Err(err) => {
                    tracing::warn!(error = %err, "执行 display_recovery.json 显示器自愈失败");
                }
            }
        }
        None => {
            tracing::warn!("检测到损坏的 display_recovery.json，已自动清理");
        }
    }
    remove_display_recovery_file(data_dir);
    true
}

// ===========================================================================
// Deterministic in-memory FakeVddBackend for unit & integration tests
// ===========================================================================

pub type FakeEnsureCall = (u16, u16, u16, Option<(i32, i32)>);

/// Observable state of [`FakeVddBackend`] for test assertions.
#[derive(Clone, Debug)]
pub struct FakeVddState {
    pub driver_installed: bool,
    pub backend_name: String,
    pub outputs: Vec<BackendDisplayOutput>,
    pub recovery_existed_before_mutation: bool,
    pub ensure_calls: Vec<FakeEnsureCall>,
    pub restore_calls: usize,
    pub physical_mutated: bool,
}

/// Pure in-memory [`VirtualDisplayBackend`] guaranteeing zero Win32 monitor
/// calls during `cargo test`.
pub struct FakeVddBackend {
    state: Arc<Mutex<FakeVddState>>,
    recovery_path: Option<PathBuf>,
}

impl FakeVddBackend {
    /// Constructs a fake host with one `1920x1080@60` physical primary display.
    pub fn with_single_physical(
        driver_installed: bool,
        recovery_path: Option<PathBuf>,
    ) -> (Self, Arc<Mutex<FakeVddState>>) {
        let physical = BackendDisplayOutput {
            display_id: 0,
            device_name: r"\\.\DISPLAY1".to_owned(),
            friendly_name: "Physical Primary".to_owned(),
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            pos_x: 0,
            pos_y: 0,
            is_primary: true,
            is_virtual: false,
        };
        Self::with_outputs(driver_installed, vec![physical], recovery_path)
    }

    /// Constructs a fake headless host (`0` physical outputs attached).
    pub fn headless(
        driver_installed: bool,
        recovery_path: Option<PathBuf>,
    ) -> (Self, Arc<Mutex<FakeVddState>>) {
        Self::with_outputs(driver_installed, Vec::new(), recovery_path)
    }

    pub fn with_outputs(
        driver_installed: bool,
        outputs: Vec<BackendDisplayOutput>,
        recovery_path: Option<PathBuf>,
    ) -> (Self, Arc<Mutex<FakeVddState>>) {
        let state = Arc::new(Mutex::new(FakeVddState {
            driver_installed,
            backend_name: if driver_installed {
                "MttVDD".to_owned()
            } else {
                String::new()
            },
            outputs,
            recovery_existed_before_mutation: false,
            ensure_calls: Vec::new(),
            restore_calls: 0,
            physical_mutated: false,
        }));
        (
            Self {
                state: Arc::clone(&state),
                recovery_path,
            },
            state,
        )
    }
}

impl VirtualDisplayBackend for FakeVddBackend {
    fn detect_driver(&self) -> VddDriverInfo {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.driver_installed {
            VddDriverInfo::ready(guard.backend_name.clone())
        } else {
            VddDriverInfo::not_installed()
        }
    }

    fn list_active_outputs(&mut self) -> Result<Vec<BackendDisplayOutput>, PlatformError> {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(guard.outputs.clone())
    }

    fn capture_original_modes(&mut self) -> Result<Vec<SavedDisplayMode>, PlatformError> {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(guard
            .outputs
            .iter()
            .map(|o| SavedDisplayMode {
                device_name: o.device_name.clone(),
                width: u32::from(o.width),
                height: u32::from(o.height),
                bits_per_pel: 32,
                refresh_hz: u32::from(o.refresh_hz),
                pos_x: o.pos_x,
                pos_y: o.pos_y,
                is_primary: o.is_primary,
                is_virtual: o.is_virtual,
            })
            .collect())
    }

    fn ensure_virtual_output(
        &mut self,
        width: u16,
        height: u16,
        refresh_hz: u16,
        extend_right_of: Option<(i32, i32)>,
    ) -> Result<BackendDisplayOutput, PlatformError> {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !guard.driver_installed {
            return Err(PlatformError::Unsupported("FakeVddBackend: no VDD".into()));
        }
        if let Some(path) = &self.recovery_path
            && path.exists()
            && let Ok(raw) = std::fs::read_to_string(path)
            && serde_json::from_str::<DisplayRecoveryRecord>(&raw).is_ok()
        {
            guard.recovery_existed_before_mutation = true;
        }
        guard
            .ensure_calls
            .push((width, height, refresh_hz, extend_right_of));

        let (pos_x, pos_y) = extend_right_of.unwrap_or((0, 0));
        if let Some(existing) = guard.outputs.iter_mut().find(|o| o.is_virtual) {
            existing.width = width;
            existing.height = height;
            existing.refresh_hz = refresh_hz;
            existing.pos_x = pos_x;
            existing.pos_y = pos_y;
            return Ok(existing.clone());
        }
        let next_id = u8::try_from(guard.outputs.len()).unwrap_or(1);
        let is_primary = guard.outputs.is_empty();
        let vout = BackendDisplayOutput {
            display_id: next_id,
            device_name: format!(r"\\.\DISPLAY{}", u16::from(next_id) + 1),
            friendly_name: "MttVDD Virtual Display".to_owned(),
            width,
            height,
            refresh_hz,
            pos_x,
            pos_y,
            is_primary,
            is_virtual: true,
        };
        guard.outputs.push(vout.clone());
        Ok(vout)
    }

    fn restore_display_modes(
        &mut self,
        record: &DisplayRecoveryRecord,
    ) -> Result<(), PlatformError> {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.restore_calls += 1;
        guard.outputs = record
            .displays
            .iter()
            .enumerate()
            .map(|(idx, s)| BackendDisplayOutput {
                display_id: idx as u8,
                device_name: s.device_name.clone(),
                friendly_name: if s.is_virtual {
                    "MttVDD Virtual Display".to_owned()
                } else {
                    "Physical Primary".to_owned()
                },
                width: s.width as u16,
                height: s.height as u16,
                refresh_hz: s.refresh_hz as u16,
                pos_x: s.pos_x,
                pos_y: s.pos_y,
                is_primary: s.is_primary,
                is_virtual: s.is_virtual,
            })
            .collect();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolution_sanitization_even_aligns_clamps_and_normalizes_refresh_hz() {
        for ((w, h), want) in [
            ((0, 0), (640, 480)),
            ((320, 200), (640, 480)),
            ((641, 481), (640, 480)),
            ((1919, 1079), (1918, 1078)),
            ((1920, 1080), (1920, 1080)),
            ((2561, 1601), (2560, 1600)),
            ((4096, 3000), (3840, 2160)),
            ((u16::MAX, u16::MAX), (3840, 2160)),
        ] {
            assert_eq!(sanitize_virtual_resolution(w, h), want);
        }
        for (hz, want) in [
            (0, 60),
            (30, 60),
            (60, 60),
            (75, 60),
            (90, 120),
            (120, 120),
            (131, 120),
            (132, 144),
            (144, 144),
            (240, 144),
        ] {
            assert_eq!(sanitize_virtual_refresh_hz(hz), want);
        }
    }

    #[test]
    fn vdd_signature_classifier_and_missing_inf_helper_behave_safely() {
        assert_eq!(classify_vdd_signature("ROOT\\MttVDD\\0000"), Some("MttVDD"));
        assert_eq!(
            classify_vdd_signature("Virtual Display Driver (HDR)"),
            Some("VirtualDisplay")
        );
        assert_eq!(
            classify_vdd_signature("IddSampleDriver Device"),
            Some("IddSampleDriver")
        );
        assert_eq!(
            classify_vdd_signature("Amyuni USB Mobile Monitor (usbmmidd)"),
            Some("usbmmidd")
        );
        assert_eq!(
            classify_vdd_signature("Parsec Virtual Display Adapter"),
            Some("Parsec VDA")
        );
        assert_eq!(classify_vdd_signature("NVIDIA GeForce RTX 4070"), None);
        assert_eq!(
            classify_vdd_signature("Microsoft Basic Display Adapter"),
            None
        );

        let dir = tempfile::tempdir().unwrap();
        assert_eq!(find_bundled_vdd_inf(dir.path()), None);
        let err = install_bundled_vdd_driver(dir.path()).unwrap_err();
        assert_eq!(err, MISSING_BUNDLED_VDD_MSG);

        // Verify `.inf` discovery picks bundled file when present (without running UAC).
        let vdd_dir = dir.path().join("drivers").join("vdd");
        std::fs::create_dir_all(&vdd_dir).unwrap();
        let inf = vdd_dir.join("MttVDD.inf");
        std::fs::write(&inf, "; dummy inf").unwrap();
        assert_eq!(find_bundled_vdd_inf(dir.path()), Some(inf));
    }

    #[test]
    fn without_vdd_match_and_extend_gracefully_fallback_without_touching_physical_display() {
        let dir = tempfile::tempdir().unwrap();
        let rec_path = display_recovery_path(dir.path());
        let (fake, state) = FakeVddBackend::with_single_physical(false, Some(rec_path.clone()));
        let ctrl = VirtualDisplayController::with_backend(
            dir.path().to_path_buf(),
            Box::new(fake),
            0,
            (1920, 1080),
        );

        let init = ctrl.initial_state(0, (1920, 1080));
        assert_eq!(init.mode, VirtualDisplayMode::Off);
        assert!(!init.driver_ready);

        // MatchClient without VDD: keeps physical screen untouched, no recovery file written.
        let match_out = ctrl.apply_mode(
            VirtualDisplayMode::MatchClient,
            2560,
            1600,
            120,
            0,
            (1920, 1080),
        );
        assert!(!match_out.should_switch_capture);
        assert_eq!(match_out.state.mode, VirtualDisplayMode::Off);
        assert!(!match_out.state.driver_ready);
        assert_eq!(match_out.state.active_display_id, 0);
        assert_eq!(match_out.state.width, 1920);
        assert_eq!(match_out.state.height, 1080);
        assert_eq!(match_out.state.message, MATCH_NO_VDD_MSG);
        assert!(!rec_path.exists());

        // ExtendSecond without VDD: exact contract fallback message, zero display mutation.
        let ext_out = ctrl.apply_mode(
            VirtualDisplayMode::ExtendSecond,
            2560,
            1440,
            60,
            0,
            (1920, 1080),
        );
        assert!(!ext_out.should_switch_capture);
        assert_eq!(ext_out.state.mode, VirtualDisplayMode::Off);
        assert!(!ext_out.state.driver_ready);
        assert_eq!(ext_out.state.message, EXTEND_NO_VDD_MSG);
        assert!(!rec_path.exists());

        let st = state.lock().unwrap();
        assert!(st.ensure_calls.is_empty());
        assert!(!st.physical_mutated);
        assert_eq!(st.outputs.len(), 1);
        assert_eq!(st.outputs[0].width, 1920);
        assert_eq!(st.outputs[0].height, 1080);
    }

    #[test]
    fn match_extend_off_state_machine_persists_atomic_recovery_first_and_restores_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let rec_path = display_recovery_path(dir.path());
        let (fake, state) = FakeVddBackend::with_single_physical(true, Some(rec_path.clone()));
        let ctrl = VirtualDisplayController::with_backend(
            dir.path().to_path_buf(),
            Box::new(fake),
            0,
            (1920, 1080),
        );

        let init = ctrl.initial_state(0, (1920, 1080));
        assert!(init.driver_ready);

        // 1. MatchClient with odd dimensions (2389x1491 @ 119Hz -> sanitized 2388x1490 @ 120Hz).
        let m1 = ctrl.apply_mode(
            VirtualDisplayMode::MatchClient,
            2389,
            1491,
            119,
            0,
            (1920, 1080),
        );
        assert!(m1.should_switch_capture);
        assert_eq!(m1.state.mode, VirtualDisplayMode::MatchClient);
        assert!(m1.state.driver_ready);
        assert_eq!(m1.state.active_display_id, 1);
        assert_eq!(m1.state.width, 2388);
        assert_eq!(m1.state.height, 1490);
        assert!(rec_path.exists());
        assert!(
            state.lock().unwrap().recovery_existed_before_mutation,
            "display_recovery.json must be persisted BEFORE backend mutates displays"
        );
        let on_disk = read_display_recovery_file(dir.path()).unwrap();
        assert_eq!(on_disk.displays.len(), 1);
        assert_eq!(on_disk.displays[0].width, 1920);
        assert_eq!(on_disk.displays[0].height, 1080);

        // 2. ExtendSecond positions virtual secondary screen to the right of primary (x = 1920, y = 0).
        let e1 = ctrl.apply_mode(
            VirtualDisplayMode::ExtendSecond,
            2560,
            1600,
            144,
            m1.state.active_display_id,
            (m1.state.width, m1.state.height),
        );
        assert!(e1.should_switch_capture);
        assert_eq!(e1.state.mode, VirtualDisplayMode::ExtendSecond);
        assert_eq!(e1.state.active_display_id, 1);
        assert_eq!(e1.state.width, 2560);
        assert_eq!(e1.state.height, 1600);
        assert_eq!(
            state.lock().unwrap().ensure_calls.last().copied(),
            Some((2560, 1600, 144, Some((1920, 0))))
        );

        // 3. Switch back to Off: restores original 1920x1080 physical display and deletes recovery file!
        let off = ctrl.apply_mode(
            VirtualDisplayMode::Off,
            1920,
            1080,
            60,
            e1.state.active_display_id,
            (e1.state.width, e1.state.height),
        );
        assert!(off.should_switch_capture);
        assert_eq!(off.state.mode, VirtualDisplayMode::Off);
        assert_eq!(off.state.active_display_id, 0);
        assert_eq!(off.state.width, 1920);
        assert_eq!(off.state.height, 1080);
        assert!(!rec_path.exists());
        assert_eq!(state.lock().unwrap().outputs.len(), 1);
        assert!(!state.lock().unwrap().outputs[0].is_virtual);
    }

    #[test]
    fn headless_fallback_session_guard_drop_and_crash_recovery_self_heal() {
        let dir = tempfile::tempdir().unwrap();
        let rec_path = display_recovery_path(dir.path());

        // Case 1: Headless host (0 physical outputs) + VDD installed -> auto-mounts 1920x1080@60
        // and unmounts + deletes display_recovery.json immediately when SessionVirtualDisplayGuard drops.
        {
            let (fake, state) = FakeVddBackend::headless(true, Some(rec_path.clone()));
            let ctrl = Arc::new(VirtualDisplayController::with_backend(
                dir.path().to_path_buf(),
                Box::new(fake),
                0,
                (1920, 1080),
            ));
            let session_guard = ctrl.session_guard();
            let bg_clone = Arc::clone(&ctrl);

            let mounted = ctrl
                .ensure_headless_fallback()
                .unwrap()
                .expect("headless host with VDD must auto-mount 1920x1080@60");
            assert_eq!(mounted.display_id, 0);
            assert_eq!(
                (mounted.width, mounted.height, mounted.refresh_hz),
                (1920, 1080, 60)
            );
            assert!(rec_path.exists());
            assert!(state.lock().unwrap().recovery_existed_before_mutation);

            // Dropping session_guard restores 0-output topology and deletes display_recovery.json
            // even while bg_clone still lives!
            drop(session_guard);
            assert!(!rec_path.exists());
            assert!(state.lock().unwrap().outputs.is_empty());
            assert_eq!(state.lock().unwrap().restore_calls, 1);

            drop(bg_clone);
            drop(ctrl);
            assert_eq!(state.lock().unwrap().restore_calls, 1);
        }

        // Case 2: Simulated hard crash left stale `display_recovery.json` on disk.
        assert!(!recover_stale_display_with(dir.path(), || {
            panic!("must not open display backend when no recovery file exists")
        }));

        let crashed_record = DisplayRecoveryRecord {
            vdd_mounted_by_session: true,
            backend: "MttVDD".to_owned(),
            displays: vec![SavedDisplayMode {
                device_name: r"\\.\DISPLAY1".to_owned(),
                width: 2560,
                height: 1440,
                bits_per_pel: 32,
                refresh_hz: 144,
                pos_x: 0,
                pos_y: 0,
                is_primary: true,
                is_virtual: false,
            }],
        };
        write_display_recovery_file(dir.path(), &crashed_record).unwrap();
        assert!(rec_path.exists());

        let (fake2, state2) = FakeVddBackend::headless(true, None);
        assert!(recover_stale_display_with(dir.path(), || Box::new(fake2)));
        assert!(!rec_path.exists());
        let st2 = state2.lock().unwrap();
        assert_eq!(st2.restore_calls, 1);
        assert_eq!(st2.outputs.len(), 1);
        assert_eq!((st2.outputs[0].width, st2.outputs[0].height), (2560, 1440));

        // Case 3: Corrupted `display_recovery.json` is cleaned up without panicking.
        std::fs::write(&rec_path, b"{broken json").unwrap();
        assert!(recover_stale_display_with(dir.path(), || {
            panic!("corrupted JSON must not invoke backend")
        }));
        assert!(!rec_path.exists());
    }
}
