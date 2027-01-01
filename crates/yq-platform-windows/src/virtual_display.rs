//! Windows virtual display driver (VDD) read-only detection, bundled `.inf`
//! UAC installation helper, trait-abstracted `DEVMODEW` virtual
//! display controller, headless `1920x1080@60` fallback, and atomic
//! `<data_dir>/display_recovery.json` crash self-healing.
//!
//! Safety invariants:
//! - Unit tests NEVER invoke `ChangeDisplaySettingsExW`. Mutations go through
//!   [`VirtualDisplayBackend`], and every test injects [`FakeVddBackend`].
//! - When no VDD driver is installed on the controlled machine, `MatchClient`
//!   and `ExtendSecond` NEVER forcibly alter the user's physical display mode;
//!   they return a graceful fallback message keeping the native physical screen.
//! - Before any display resolution or virtual monitor topology change, the
//!   pre-session `DEVMODEW` snapshot is persisted atomically via
//!   `.tmp` + `sync_all` + `rename` to `<data_dir>/display_recovery.json`, and
//!   removed only after every original device and the session-owned virtual
//!   output have been checked. Failed restores remain available for retry.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::mem::size_of;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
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
    ChangeDisplaySettingsExW, DEVMODE_DISPLAY_ORIENTATION, DEVMODEW, DISP_CHANGE_SUCCESSFUL,
    DISPLAY_DEVICEW, DM_BITSPERPEL, DM_DISPLAYFREQUENCY, DM_DISPLAYORIENTATION, DM_PELSHEIGHT,
    DM_PELSWIDTH, DM_POSITION, ENUM_CURRENT_SETTINGS, EnumDisplayDevicesW, EnumDisplaySettingsW,
    GetMonitorInfoW, MONITORINFOEXW,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_MULTI_SZ, REG_SZ, REG_VALUE_TYPE, RegCloseKey,
    RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::{EDD_GET_DEVICE_INTERFACE_NAME, SW_HIDE};
use windows::core::{Interface, PCWSTR, PWSTR, w};

use yq_core::platform::PlatformError;
use yq_core::protocol::VirtualDisplayMode;

use crate::gpu::pick_render_gpu;

/// Recovery file persisted inside `<data_dir>` before modifying any display
/// topology or virtual display resolution.
pub const DISPLAY_RECOVERY_FILENAME: &str = "display_recovery.json";
/// Pause automatic retries at this limit. Never discard an unverified layout.
pub const DISPLAY_RECOVERY_MAX_ATTEMPTS: u32 = 5;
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
    /// An adapter name alone is not evidence of a usable output.
    #[serde(default)]
    pub ready: bool,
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
            ready: true,
            backend,
            status_message,
        }
    }

    fn inactive(backend: &str) -> Self {
        Self {
            supported: true,
            installed: true,
            ready: false,
            backend: backend.to_owned(),
            status_message: if backend == "MttVDD" {
                "MttVDD 已安装，但没有独立的虚拟输出。若 Windows 正在复制主屏，请按 Win+P 选择「扩展」或「仅电脑屏幕」，然后重新检测。".into()
            } else {
                format!(
                    "检测到 {backend} 驱动，但没有可用的虚拟屏。请启用虚拟屏后重新检测，或安装可用的 MttVDD 驱动。"
                )
            },
        }
    }

    pub fn not_installed() -> Self {
        Self {
            supported: true,
            installed: false,
            ready: false,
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
        || lower == "virtual display driver"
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
    let adapters = enumerate_gdi_adapters();
    probe_virtual_adapters(&adapters).unwrap_or_else(|| {
        probe_vdd_via_pnp_root_registry()
            .map_or_else(VddDriverInfo::not_installed, VddDriverInfo::inactive)
    })
}

fn probe_virtual_adapters(adapters: &[GdiAdapterInfo]) -> Option<VddDriverInfo> {
    match usable_virtual_adapter(adapters) {
        Ok(Some(target)) => target.vdd_backend.map(VddDriverInfo::ready),
        Ok(None) if adapters.iter().any(|a| a.vdd_backend == Some("MttVDD")) => {
            Some(VddDriverInfo::inactive("MttVDD"))
        }
        Ok(None) => adapters
            .iter()
            .find_map(|a| a.vdd_backend)
            .map(VddDriverInfo::inactive),
        Err(_) => {
            let mut info = VddDriverInfo::inactive("VirtualDisplay");
            info.status_message =
                "无法唯一识别目标虚拟屏，请只启用一个可识别的虚拟屏后重新检测。".into();
            Some(info)
        }
    }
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

/// Install a driver from the application bundle.
pub fn install_bundled_vdd_driver(exe_dir: &Path) -> Result<String, String> {
    let Some(inf_path) = find_bundled_vdd_inf(exe_dir) else {
        return Err(MISSING_BUNDLED_VDD_MSG.to_owned());
    };
    install_vdd_inf(&inf_path)
}

/// Bind the pinned MttVDD package to a root device. Other drivers retain
/// the standard Windows package installation flow.
pub fn install_vdd_inf(inf_path: &Path) -> Result<String, String> {
    let meta = std::fs::symlink_metadata(inf_path)
        .map_err(|e| format!("无法读取驱动清单文件元数据：{e}"))?;
    if !meta.is_file() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err("驱动清单文件无效或为重解析点，已拒绝安装".to_owned());
    }
    let inf = std::path::absolute(inf_path).map_err(|e| e.to_string())?;
    let quoted = quote_win_arg(&inf.to_string_lossy());
    let mtt = inf
        .file_name()
        .is_some_and(|s| s.eq_ignore_ascii_case("MttVDD.inf"));
    let (program, params) = if mtt {
        crate::mtt_device::preflight(&inf)?;
        let helper = std::env::current_exe()
            .map_err(|e| e.to_string())?
            .with_file_name("yq-cli.exe");
        if !helper.is_file() {
            return Err("未找到同目录下的 yq-cli.exe，请使用完整的 Windows 安装包。".into());
        }
        (helper, format!("install-mtt-vdd {quoted}"))
    } else {
        (
            system32_pnputil_path(),
            format!("/add-driver {quoted} /install"),
        )
    };
    let file_wide = to_wide_nul(&program.to_string_lossy());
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
    let mut code = u32::MAX;
    let outcome = if wait_rc == WAIT_OBJECT_0 {
        match unsafe { GetExitCodeProcess(sei.hProcess, &mut code) } {
            Ok(()) if mtt => mtt_install_outcome(code as i32),
            Ok(()) if code == 0 || code == 259 => Ok("虚拟显示器驱动安装命令已完成".to_owned()),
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
    if mtt && code == 0 && outcome.is_ok() {
        // Device installation can finish before the first monitor arrives.
        let deadline = Instant::now() + Duration::from_secs(4);
        while !detect_vdd_driver().ready && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    outcome
}

fn mtt_install_outcome(code: i32) -> Result<String, String> {
    use crate::mtt_device::*;
    match code {
        0 => Ok("MttVDD 安装命令已完成".into()),
        REBOOT => Ok("MttVDD 已安装，请重启系统后重新检测".into()),
        INVALID_PACKAGE => Err("驱动文件校验失败，请重新下载 MttVDD".into()),
        ENUM_FAILED => Err("无法枚举本机显示设备，已停止安装".into()),
        REGISTER_FAILED => Err("无法创建 MttVDD 设备，请检查管理员权限与设备管理器".into()),
        BIND_FAILED => Err("MttVDD 驱动绑定失败，请查看 Windows 的 setupapi.dev.log".into()),
        ROLLBACK_FAILED => Err("驱动绑定和自动回滚失败，请在设备管理器中检查 MttVDD".into()),
        _ => Err(format!("MttVDD 安装失败（退出码 {code}）")),
    }
}

/// Pre-modification GDI `DEVMODEW` record persisted in `display_recovery.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedDisplayMode {
    pub device_name: String,
    /// PnP monitor interface, independent of the reusable GDI display number.
    #[serde(default)]
    pub monitor_path: Option<String>,
    #[serde(default)]
    pub orientation: Option<u32>,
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
    /// Version zero was name-only and never proves virtual screen ownership.
    #[serde(default)]
    pub version: u8,
    /// Actual output read back after activation, never inferred by set difference.
    #[serde(default)]
    pub session_output: Option<SavedDisplayMode>,
    pub vdd_mounted_by_session: bool,
    pub backend: String,
    pub displays: Vec<SavedDisplayMode>,
    #[serde(default)]
    pub failed_attempts: u32,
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

/// Hardware abstraction over Win32 `EnumDisplayDevicesW` and
/// `ChangeDisplaySettingsExW` so unit tests run deterministically on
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
    /// Only change the mode of an already attached, verified output. Never
    /// create a screen, attach an adapter or reposition an existing display.
    fn resize_existing(
        &mut self,
        _expected: &SavedDisplayMode,
        _dims: (u16, u16),
        _refresh_hz: u16,
    ) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("驱动不支持虚拟屏跟随".into()))
    }
    fn restore_display_modes(
        &mut self,
        record: &DisplayRecoveryRecord,
    ) -> Result<(), PlatformError>;
}

/// Production Windows virtual display backend using Win32 GDI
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
    usable: bool,
    monitor_path: Option<String>,
}

// Use the same choice for the handshake and the first manual switch. A
// vendor may register many empty slots before another driver's real output.
fn usable_virtual_adapter(
    adapters: &[GdiAdapterInfo],
) -> Result<Option<&GdiAdapterInfo>, PlatformError> {
    let ambiguous = || PlatformError::Unsupported("无法唯一识别目标虚拟屏，保留当前布局".into());
    let mut attached = adapters.iter().filter(|a| a.is_virtual && a.attached);
    if let Some(current) = attached.next() {
        if current.monitor_path.is_none() || attached.next().is_some() {
            return Err(ambiguous());
        }
        return Ok(Some(current));
    }
    let mut usable = adapters.iter().filter(|a| a.is_virtual && a.usable);
    let target = usable.next();
    if usable.next().is_some() {
        return Err(ambiguous());
    }
    Ok(target)
}

fn has_display_mode(device: PCWSTR) -> bool {
    let mut dm = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    unsafe {
        EnumDisplaySettingsW(
            device,
            windows::Win32::Graphics::Gdi::ENUM_DISPLAY_SETTINGS_MODE(0),
            &mut dm,
        )
    }
    .as_bool()
        && dm.dmPelsWidth > 0
        && dm.dmPelsHeight > 0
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
        // A generic "Virtual Display" label can obscure an explicit MttVDD ID.
        let label = classify_vdd_signature(&dev_str);
        let mut vdd_backend = match label {
            None | Some("VirtualDisplay") => classify_vdd_signature(&dev_id).or(label),
            _ => label,
        };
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
        let attached = (dd.StateFlags.0 & DD_ATTACHED_TO_DESKTOP) != 0;
        let monitor_path = if vdd_backend.is_some() {
            monitor_interface_for(&device_name, attached)
        } else {
            None
        };
        let usable = vdd_backend.is_some()
            && if attached {
                monitor_path.is_some()
            } else {
                // In clone mode MttVDD lists modes, but the monitor belongs
                // to the physical GDI source. Never treat that as a target.
                (vdd_backend != Some("MttVDD") || monitor_path.is_some())
                    && has_display_mode(PCWSTR(dd.DeviceName.as_ptr()))
            };
        out.push(GdiAdapterInfo {
            device_name,
            friendly_name: dev_str,
            attached,
            usable,
            monitor_path,
            is_primary: (dd.StateFlags.0 & DD_PRIMARY_DEVICE) != 0,
            is_virtual: vdd_backend.is_some(),
            vdd_backend,
        });
    }
    out
}

fn monitor_interface(device_name: &str) -> Option<String> {
    monitor_interface_for(device_name, true)
}

fn monitor_interface_for(device_name: &str, active_only: bool) -> Option<String> {
    let name = to_wide_nul(device_name);
    let mut interface = None;
    for idx in 0..8 {
        let mut monitor = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        if !unsafe {
            EnumDisplayDevicesW(
                PCWSTR(name.as_ptr()),
                idx,
                &mut monitor,
                EDD_GET_DEVICE_INTERFACE_NAME,
            )
        }
        .as_bool()
        {
            break;
        }
        if active_only && monitor.StateFlags.0 & DD_ATTACHED_TO_DESKTOP == 0 {
            continue;
        }
        let path = wide_to_string(&monitor.DeviceID);
        if interface.is_some() || path.is_empty() {
            return None; // Mirrored or unidentified monitors are ambiguous.
        }
        interface = Some(path);
    }
    interface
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

// MttVDD 26.12.3 exposes modes via GDI. It has no per-output
// setresolution command. A device or a pipe alone cannot prove readiness.
fn prepare_virtual_target(adapters: &[GdiAdapterInfo]) -> Result<&GdiAdapterInfo, PlatformError> {
    usable_virtual_adapter(adapters)?
        .ok_or_else(|| PlatformError::Unsupported("虚拟显示器驱动尚未提供可用的显示模式".into()))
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

    // Prefer a live-only session change so uncommitted/failed virtual modes
    // never leave dirty display registry entries behind across reboots.
    let direct_rc = unsafe {
        ChangeDisplaySettingsExW(PCWSTR(wide.as_ptr()), Some(&dm), None, CDS_TYPE(0), None)
    };
    if direct_rc == DISP_CHANGE_SUCCESSFUL {
        return Ok(());
    }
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
        return Err(PlatformError::Other(format!(
            "ChangeDisplaySettingsExW({device_name} {width}x{height}@{refresh_hz}) failed: live={}, stage={}",
            direct_rc.0, stage_rc.0
        )));
    }
    let commit_rc =
        unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None) };
    if commit_rc != DISP_CHANGE_SUCCESSFUL {
        // Best-effort clear staged registry entry when global commit fails.
        let _ = unsafe {
            ChangeDisplaySettingsExW(
                PCWSTR(wide.as_ptr()),
                None,
                None,
                CDS_UPDATEREGISTRY | CDS_NORESET,
                None,
            )
        };
        return Err(PlatformError::Other(format!(
            "ChangeDisplaySettingsExW(commit) failed: {}",
            commit_rc.0
        )));
    }
    Ok(())
}

fn gdi_outputs(gdi: Vec<GdiAdapterInfo>) -> Vec<BackendDisplayOutput> {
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
    outputs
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
        Ok(gdi_outputs(gdi))
    }

    fn capture_original_modes(&mut self) -> Result<Vec<SavedDisplayMode>, PlatformError> {
        let mut saved = Vec::new();
        let adapters = enumerate_gdi_adapters();
        if adapters.is_empty() {
            return Err(PlatformError::Other(
                "无法确认显示适配器状态，等待设备可用".into(),
            ));
        }
        for g in adapters.into_iter().filter(|g| g.attached) {
            let dm = read_current_devmode(&g.device_name).ok_or_else(|| {
                PlatformError::Other(format!("无法读取显示器 {}，保留原有布局", g.device_name))
            })?;
            let mode = unsafe { dm.Anonymous1.Anonymous2 };
            saved.push(SavedDisplayMode {
                monitor_path: if g.is_virtual {
                    g.monitor_path
                } else {
                    monitor_interface(&g.device_name)
                },
                orientation: dm
                    .dmFields
                    .contains(DM_DISPLAYORIENTATION)
                    .then_some(mode.dmDisplayOrientation.0),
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
                pos_x: mode.dmPosition.x,
                pos_y: mode.dmPosition.y,
                is_primary: g.is_primary,
                is_virtual: g.is_virtual,
            });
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
        let adapters = enumerate_gdi_adapters();
        let target_vdd = prepare_virtual_target(&adapters)?;
        // The first window can be as non-standard as any later resize.
        let (width, height) = if target_vdd.vdd_backend == Some("MttVDD") {
            let name = to_wide_nul(&target_vdd.device_name);
            follow::supported_size(PCWSTR(name.as_ptr()), (width, height), refresh_hz, 32)
                .unwrap_or((width, height))
        } else {
            (width, height)
        };

        // Apply target resolution & desktop position strictly on the virtual output.
        let desired_pos = match extend_right_of {
            Some(pos) => Some(pos),
            // A newly mounted virtual display must not overlap the physical
            // primary. A shared origin can put Windows in clone mode.
            None if !target_vdd.attached => Some(
                self.capture_original_modes()?
                    .iter()
                    .map(|d| (d.pos_x.saturating_add(d.width as i32), d.pos_y))
                    .max_by_key(|(x, _)| *x)
                    .unwrap_or((0, 0)),
            ),
            None => None,
        };
        stage_virtual_devmode(
            &target_vdd.device_name,
            width,
            height,
            refresh_hz,
            desired_pos,
        )?;

        // Record the mounted GDI identity before waiting for the capture
        // device. Only configure_output_locked can assign a capture ID.
        let gdi_deadline = Instant::now() + Duration::from_millis(600);
        loop {
            let active = gdi_outputs(enumerate_gdi_adapters());
            if let Some(found) = active
                .iter()
                .find(|o| {
                    o.is_virtual && o.device_name.eq_ignore_ascii_case(&target_vdd.device_name)
                })
                .cloned()
            {
                return Ok(found);
            }
            if Instant::now() >= gdi_deadline {
                return Err(PlatformError::Other(
                    "虚拟屏幕已配置但尚未挂载到活跃桌面输出".into(),
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn resize_existing(
        &mut self,
        expected: &SavedDisplayMode,
        dims: (u16, u16),
        refresh_hz: u16,
    ) -> Result<(), PlatformError> {
        follow::resize_win32(self, expected, dims, refresh_hz)
    }

    fn restore_display_modes(
        &mut self,
        record: &DisplayRecoveryRecord,
    ) -> Result<(), PlatformError> {
        let current = self.capture_original_modes()?;
        let changes = record.plan(&current)?;
        for saved in &changes.restore {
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
            if let Some(orientation) = saved.orientation {
                dm.Anonymous1.Anonymous2.dmDisplayOrientation =
                    DEVMODE_DISPLAY_ORIENTATION(orientation);
                dm.dmFields |= DM_DISPLAYORIENTATION;
            }
            stage_restore(saved, &dm, saved.is_primary)?;
        }
        if !changes.restore.is_empty() {
            commit_restore()?;
        }

        // Re-enumerate after the first commit. A missing physical monitor or
        // a reused DISPLAY number must never cause the last output to vanish.
        let current = self.capture_original_modes()?;
        let verified = record.plan(&current)?;
        if !verified.restore.is_empty() {
            return Err(PlatformError::Other(
                "原显示器布局尚未恢复，已保留虚拟屏".into(),
            ));
        }
        if let Some(owned) = verified.detach {
            let dm = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                dmFields: DM_PELSWIDTH | DM_PELSHEIGHT | DM_POSITION,
                ..Default::default()
            };
            let detach_res = stage_restore(owned, &dm, false).and_then(|()| commit_restore());
            if let Err(err) = detach_res {
                if record.displays.is_empty() && current.len() <= 1 {
                    tracing::warn!(
                        error = %err,
                        "headless host cannot detach the sole remaining virtual display; keeping output active"
                    );
                } else {
                    return Err(err);
                }
            }
        }
        Ok(())
    }
}

fn stage_restore(
    display: &SavedDisplayMode,
    dm: &DEVMODEW,
    primary: bool,
) -> Result<(), PlatformError> {
    let name = to_wide_nul(&display.device_name);
    let mut flags = CDS_UPDATEREGISTRY | CDS_NORESET;
    if primary {
        flags |= CDS_SET_PRIMARY;
    }
    let rc =
        unsafe { ChangeDisplaySettingsExW(PCWSTR(name.as_ptr()), Some(dm), None, flags, None) };
    if rc != DISP_CHANGE_SUCCESSFUL {
        return Err(PlatformError::Other(format!(
            "恢复显示器 {} 失败（代码 {}）",
            display.device_name, rc.0
        )));
    }
    Ok(())
}

fn commit_restore() -> Result<(), PlatformError> {
    let rc = unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_RESET, None) };
    if rc != DISP_CHANGE_SUCCESSFUL {
        return Err(PlatformError::Other(format!(
            "提交显示器布局失败（代码 {}）",
            rc.0
        )));
    }
    Ok(())
}

#[path = "virtual_display_follow.rs"]
mod follow;
pub use follow::VirtualResizeFailure;
#[path = "virtual_display_recovery.rs"]
mod recovery;
use recovery::{acquire_lease, restore_verified};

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
    let tmp_path = data_dir.join(format!("display_recovery.{}.tmp", std::process::id()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp_path)
        .map_err(|e| PlatformError::Other(format!("创建临时显示记录失败（{e}）")))?;
    let result = (|| -> std::io::Result<()> {
        file.write_all(&payload)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp_path, &final_path)
    })();
    if let Err(err) = result {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(PlatformError::Other(format!(
            "原子保存显示记录失败（{err}）"
        )));
    }
    Ok(())
}

pub fn read_display_recovery_file(data_dir: &Path) -> Option<DisplayRecoveryRecord> {
    let raw = std::fs::read_to_string(display_recovery_path(data_dir)).ok()?;
    let record: DisplayRecoveryRecord = serde_json::from_str(&raw).ok()?;
    record.validate().ok()?;
    Some(record)
}

fn remove_display_recovery_file(data_dir: &Path) -> Result<(), PlatformError> {
    std::fs::remove_file(display_recovery_path(data_dir))
        .map_err(|e| PlatformError::Other(format!("清除已恢复的显示记录失败（{e}）")))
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
    recovery_lease: Option<File>,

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
                recovery_lease: None,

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
            driver_ready: driver.ready,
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
        if !driver.ready {
            return Ok(None);
        }
        self.ensure_recovery_persisted_locked(&mut guard, &driver.backend)?;
        let vout = self.configure_output_locked(
            &mut guard,
            HEADLESS_DEFAULT_WIDTH,
            HEADLESS_DEFAULT_HEIGHT,
            HEADLESS_DEFAULT_REFRESH_HZ,
            None,
        )?;
        guard.headless_fallback_active = true;
        guard.active_display_id = vout.display_id;
        guard.active_dims = (vout.width, vout.height);
        Ok(Some(vout))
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
                if guard.recovery_record.is_none() {
                    guard.mode = VirtualDisplayMode::Off;
                    guard.active_display_id = current_display_id;
                    guard.active_dims = current_dims;
                    return VirtualDisplayOutcome::of(
                        VirtualDisplayMode::Off,
                        driver.ready,
                        current_display_id,
                        current_dims,
                        String::new(),
                        false,
                    );
                }

                if guard.headless_fallback_active
                    && self
                        .ensure_recovery_persisted_locked(&mut guard, &driver.backend)
                        .is_ok()
                    && let Ok(vout) = self.configure_output_locked(
                        &mut guard,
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
                        driver.ready,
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

                if let Err(err) = self.restore_locked(&mut guard) {
                    return VirtualDisplayOutcome::of(
                        guard.mode,
                        driver.ready,
                        current_display_id,
                        current_dims,
                        format!("显示布局尚未恢复（{err}），已保留记录，可重新尝试退出"),
                        false,
                    );
                }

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
                    driver.ready,
                    restored_id,
                    restored_dims,
                    "已退出虚拟显示器，恢复被控端原生分辨率输出",
                    changed,
                )
            }
            VirtualDisplayMode::MatchClient | VirtualDisplayMode::ExtendSecond => {
                let is_extend = requested_mode == VirtualDisplayMode::ExtendSecond;
                if driver.installed && !driver.ready {
                    return VirtualDisplayOutcome::of(
                        guard.mode,
                        false,
                        current_display_id,
                        current_dims,
                        driver.status_message,
                        false,
                    );
                }
                if !driver.ready {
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

                if let Err(err) = self.ensure_recovery_persisted_locked(&mut guard, &driver.backend)
                {
                    return VirtualDisplayOutcome::of(
                        guard.mode,
                        true,
                        current_display_id,
                        current_dims,
                        format!("显示器恢复快照不可用（{err}），已保持当前屏幕输出"),
                        false,
                    );
                }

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

                match self
                    .configure_output_locked(&mut guard, width, height, refresh_hz, extend_pos)
                {
                    Ok(vout) => {
                        let dims = (vout.width, vout.height);
                        let changed = vout.display_id != current_display_id
                            || dims != current_dims
                            || guard.mode != requested_mode;

                        guard.mode = requested_mode;
                        guard.active_display_id = vout.display_id;
                        guard.active_dims = dims;
                        let msg = if dims != (width, height) {
                            format!(
                                "驱动已匹配临近分辨率 {}×{} @ {}Hz",
                                vout.width, vout.height, vout.refresh_hz
                            )
                        } else if is_extend {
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
                        let can_retry = guard.mode == VirtualDisplayMode::Off
                            && !guard.headless_fallback_active
                            && self.restore_locked(&mut guard).is_ok();
                        let hint = if can_retry {
                            "已确认原布局，可重试"
                        } else {
                            "已保留恢复记录"
                        };
                        VirtualDisplayOutcome::of(
                            guard.mode,
                            driver.ready,
                            current_display_id,
                            current_dims,
                            format!("虚拟显示器激活未确认（{err}），{hint}"),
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
    ) -> Result<(), PlatformError> {
        if let Some(record) = &guard.recovery_record {
            // Do not redirect an active session to a different virtual device.
            let active = guard.backend.capture_original_modes()?;
            if active.iter().filter(|d| d.is_virtual).count() != 1
                || !record
                    .session_output
                    .as_ref()
                    .is_some_and(|output| active.iter().any(|d| output.matches(d)))
            {
                return Err(PlatformError::Other(
                    "虚拟显示器状态已变化，请先恢复显示布局".into(),
                ));
            }
            return Ok(());
        }
        let lease = acquire_lease(&self.data_dir)?;
        if display_recovery_path(&self.data_dir)
            .try_exists()
            .map_err(|e| PlatformError::Other(e.to_string()))?
        {
            return Err(PlatformError::Other(
                "仍有待恢复的显示布局，已保留原始记录".into(),
            ));
        }
        let original = guard.backend.capture_original_modes()?;
        let mut virtuals = original.iter().filter(|d| d.is_virtual);
        let existing = virtuals.next();
        if virtuals.next().is_some() || existing.is_some_and(|d| d.monitor_path.is_none()) {
            return Err(PlatformError::Other(
                "已有虚拟屏归属不明确，保留当前布局".into(),
            ));
        }
        let record = DisplayRecoveryRecord {
            version: 1,
            session_output: None,
            vdd_mounted_by_session: existing.is_none(),
            backend: backend_name.to_owned(),
            displays: original,
            failed_attempts: 0,
        };
        record.validate()?;
        write_display_recovery_file(&self.data_dir, &record)?;
        // A failed backend call may already have changed part of the layout.
        guard.recovery_lease = Some(lease);
        guard.recovery_record = Some(record);
        Ok(())
    }

    fn configure_output_locked(
        &self,
        guard: &mut ControllerInner,
        width: u16,
        height: u16,
        refresh_hz: u16,
        position: Option<(i32, i32)>,
    ) -> Result<BackendDisplayOutput, PlatformError> {
        let record = guard
            .recovery_record
            .as_mut()
            .ok_or_else(|| PlatformError::Other("缺少原显示布局".into()))?;
        let output = guard
            .backend
            .ensure_virtual_output(width, height, refresh_hz, position)?;
        let current = guard.backend.capture_original_modes()?;
        record.note_output(&output, &current)?;
        write_display_recovery_file(&self.data_dir, record)?;
        let owned = record
            .session_output
            .as_ref()
            .ok_or_else(|| PlatformError::Other("无法确认虚拟屏身份".into()))?;
        let deadline = Instant::now() + Duration::from_millis(600);
        loop {
            if let Ok(active) = guard.backend.list_active_outputs()
                && let Some(found) = active.into_iter().find(|d| {
                    d.is_virtual
                        && d.device_name.eq_ignore_ascii_case(&owned.device_name)
                        && (d.width, d.height) == (output.width, output.height)
                })
                && guard
                    .backend
                    .capture_original_modes()?
                    .iter()
                    .any(|m| owned.matches(m))
            {
                return Ok(found);
            }
            if Instant::now() >= deadline {
                return Err(PlatformError::Other("虚拟屏尚未同步至采集设备".into()));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn restore_locked(&self, guard: &mut ControllerInner) -> Result<(), PlatformError> {
        if let Some(record) = &guard.recovery_record {
            restore_verified(guard.backend.as_mut(), record)?;
            remove_display_recovery_file(&self.data_dir)?;
        }
        guard.recovery_record = None;
        guard.recovery_lease = None;

        guard.headless_fallback_active = false;
        guard.mode = VirtualDisplayMode::Off;
        Ok(())
    }

    /// Leave recovery evidence and mode intact if any step remains unverified.
    pub fn restore_and_clear(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(err) = self.restore_locked(&mut guard) {
            tracing::warn!(error = %err, "显示器恢复未完成，保留恢复记录");
        }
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
    recover_display_with(data_dir, None, open_backend)
}

/// Read-only hint for the settings panel. The retry itself always acquires
/// the lease and revalidates the snapshot before opening a display backend.
pub fn display_recovery_in_use(data_dir: &Path) -> bool {
    File::open(data_dir.join(recovery::LEASE_FILE))
        .is_err_and(|err| err.kind() != std::io::ErrorKind::NotFound)
}

/// Retry only the pending layout that the caller inspected, under the
/// same exclusive lease and monitor-identity checks as automatic recovery.
pub fn retry_display_recovery(data_dir: &Path, expected: &DisplayRecoveryRecord) -> bool {
    recover_display_with(
        data_dir,
        Some(expected),
        || Box::new(Win32VddBackend::new()),
    )
}

fn recover_display_with<F>(
    data_dir: &Path,
    expected: Option<&DisplayRecoveryRecord>,
    open_backend: F,
) -> bool
where
    F: FnOnce() -> Box<dyn VirtualDisplayBackend>,
{
    if !display_recovery_path(data_dir).exists() {
        return false;
    }
    let Ok(_lease) = acquire_lease(data_dir) else {
        tracing::warn!("显示器布局正在使用或无法锁定，跳过本次恢复");
        return false;
    };
    let Some(mut record) = read_display_recovery_file(data_dir) else {
        tracing::warn!("显示器恢复记录不可读或无效，已保留原始记录");
        return false;
    };
    if expected.is_some_and(|r| r != &record) {
        tracing::warn!("恢复记录已变化，取消过期的重试请求");
        return false;
    }
    if expected.is_none() && record.failed_attempts >= DISPLAY_RECOVERY_MAX_ATTEMPTS {
        tracing::warn!("已暂停自动恢复显示布局，等待手动重试");
        return false;
    }
    let mut backend = open_backend();
    if let Err(err) = restore_verified(backend.as_mut(), &record) {
        record.failed_attempts = record.failed_attempts.saturating_add(1);
        tracing::warn!(error = %err, attempts = record.failed_attempts, "显示器恢复未通过，已保留恢复记录");
        if let Err(err) = write_display_recovery_file(data_dir, &record) {
            tracing::warn!(error = %err, "无法保存显示器恢复尝试次数");
        }
        return false;
    }
    if let Err(err) = remove_display_recovery_file(data_dir) {
        tracing::warn!(error = %err, "显示器已恢复，但未能清除恢复记录");
        return false;
    }
    tracing::info!(displays = record.displays.len(), "已回读确认原始显示器布局");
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
    #[cfg(test)]
    delay_first_read: bool,
    #[cfg(test)]
    reject_next_mount: bool,
    #[cfg(test)]
    previous_outputs: Option<Vec<BackendDisplayOutput>>,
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
                #[cfg(test)]
                delay_first_read: false,
                #[cfg(test)]
                reject_next_mount: false,
                #[cfg(test)]
                previous_outputs: None,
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
        #[cfg(test)]
        if let Some(stale) = self.previous_outputs.take() {
            return Ok(stale);
        }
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
                monitor_path: Some(format!("fake:{}:{}", o.device_name, o.friendly_name)),
                orientation: Some(0),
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
        #[cfg(test)]
        if std::mem::take(&mut self.reject_next_mount) {
            return Err(PlatformError::Unsupported(
                "unsupported display mode".into(),
            ));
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

    fn resize_existing(
        &mut self,
        expected: &SavedDisplayMode,
        dims: (u16, u16),
        refresh_hz: u16,
    ) -> Result<(), PlatformError> {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        #[cfg(test)]
        if self.delay_first_read {
            self.previous_outputs = Some(guard.outputs.clone());
        }
        let output = guard
            .outputs
            .iter_mut()
            .find(|d| d.is_virtual && d.device_name.eq_ignore_ascii_case(&expected.device_name))
            .ok_or_else(|| PlatformError::Other("虚拟屏已移除".into()))?;
        (output.width, output.height) = dims;
        output.refresh_hz = refresh_hz;
        Ok(())
    }

    fn restore_display_modes(
        &mut self,
        record: &DisplayRecoveryRecord,
    ) -> Result<(), PlatformError> {
        let current = self.capture_original_modes()?;
        let plan = record.plan(&current)?;
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.restore_calls += 1;
        for saved in plan.restore {
            if let Some(output) = guard
                .outputs
                .iter_mut()
                .find(|d| d.device_name == saved.device_name)
            {
                output.width = saved.width as u16;
                output.height = saved.height as u16;
                output.pos_x = saved.pos_x;
                output.pos_y = saved.pos_y;
                output.refresh_hz = saved.refresh_hz as u16;
                output.is_primary = saved.is_primary;
            }
        }
        if let Some(owned) = plan.detach {
            guard
                .outputs
                .retain(|o| !o.device_name.eq_ignore_ascii_case(&owned.device_name));
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "virtual_display_tests.rs"]
mod tests;
