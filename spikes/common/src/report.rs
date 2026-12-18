//! JSON report assembly, clock helpers, and the host environment snapshot.
//!
//! The Windows-specific environment probes (registry, memory status, AC
//! line) are `#[cfg(windows)]`-gated so the measurement probes using this
//! crate also build on Linux (e.g. the Task 14 WSL2 host); off-Windows the
//! affected fields report "unknown"/None.

use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

#[cfg(windows)]
use windows::Win32::Foundation::ERROR_SUCCESS;
#[cfg(windows)]
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
#[cfg(windows)]
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW,
};
#[cfg(windows)]
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
#[cfg(windows)]
use windows::core::{PCWSTR, w};

use crate::stats::StageStat;

#[derive(serde::Serialize)]
pub struct Report {
    pub title: String,
    pub env: Value,            // collect_env() 的结果
    pub network_label: String, // 见 Task 12 的 report_is_labelled_loopback
    pub stages: Vec<StageStat>,
    pub notes: Vec<String>,
}

pub fn write_json(path: &Path, report: &Report) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(report)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(path, text)
}

/// Milliseconds elapsed since `origin`, as f64 (sub-ms precision).
pub fn now_ms(origin: Instant) -> f64 {
    origin.elapsed().as_secs_f64() * 1000.0
}

/// Unix epoch milliseconds as f64, for correlating across processes.
pub fn system_time_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

/// Host snapshot with keys `cpu`, `ram_gb`, `os_build`, `on_ac`.
/// OS build comes from the registry (`CurrentBuildNumber` + `UBR`):
/// `RtlGetVersion` only lives in the `Wdk` namespace in `windows` 0.101.
pub fn collect_env() -> Value {
    json!({
        "cpu": cpu_model(),
        "ram_gb": ram_gb(),
        "os_build": os_build(),
        "on_ac": on_ac(),
    })
}

#[cfg(windows)]
fn cpu_model() -> String {
    reg_string(
        w!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0"),
        w!("ProcessorNameString"),
    )
    .unwrap_or_else(|| "unknown".to_string())
}

#[cfg(not(windows))]
fn cpu_model() -> String {
    "unknown".to_string()
}

#[cfg(windows)]
fn ram_gb() -> Option<f64> {
    unsafe {
        let mut mem = MEMORYSTATUSEX::default();
        mem.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        GlobalMemoryStatusEx(&mut mem).ok()?;
        Some(mem.ullTotalPhys as f64 / 1024.0 / 1024.0 / 1024.0)
    }
}

#[cfg(not(windows))]
fn ram_gb() -> Option<f64> {
    None
}

/// True only when `GetSystemPowerStatus` reports AC line online (1);
/// battery (0) and unknown (255) both report `false`. Off-Windows there is
/// no answer, so `on_ac()` yields `None` (JSON `null`) instead.
#[cfg(windows)]
fn on_ac() -> bool {
    unsafe {
        let mut status = SYSTEM_POWER_STATUS::default();
        GetSystemPowerStatus(&mut status).is_ok() && status.ACLineStatus == 1
    }
}

#[cfg(not(windows))]
fn on_ac() -> Option<bool> {
    None
}

#[cfg(windows)]
fn os_build() -> String {
    let key = w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let Some(build) = reg_string(key, w!("CurrentBuildNumber")) else {
        return "unknown".to_string();
    };
    match reg_dword(key, w!("UBR")) {
        Some(ubr) => format!("{build}.{ubr}"),
        None => build,
    }
}

#[cfg(not(windows))]
fn os_build() -> String {
    "unknown".to_string()
}

#[cfg(windows)]
fn reg_string(subkey: PCWSTR, value: PCWSTR) -> Option<String> {
    let mut buf = [0u16; 256];
    let byte_len = reg_query_raw(
        subkey,
        value,
        buf.as_mut_ptr().cast::<u8>(),
        core::mem::size_of::<[u16; 256]>() as u32,
    )?;
    let units = (byte_len as usize / 2).min(buf.len());
    let end = buf[..units].iter().position(|&c| c == 0).unwrap_or(units);
    Some(String::from_utf16_lossy(&buf[..end]))
}

#[cfg(windows)]
fn reg_dword(subkey: PCWSTR, value: PCWSTR) -> Option<u32> {
    let mut out = 0u32;
    let byte_len = reg_query_raw(
        subkey,
        value,
        std::ptr::addr_of_mut!(out).cast::<u8>(),
        core::mem::size_of::<u32>() as u32,
    )?;
    (byte_len == 4).then_some(out)
}

/// Queries one registry value into `data` (capacity `cap` bytes);
/// returns the number of bytes written.
#[cfg(windows)]
fn reg_query_raw(subkey: PCWSTR, value: PCWSTR, data: *mut u8, cap: u32) -> Option<u32> {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey, None, KEY_READ, &mut hkey) != ERROR_SUCCESS {
            return None;
        }
        let mut byte_len = cap;
        let result = RegQueryValueExW(hkey, value, None, None, Some(data), Some(&mut byte_len));
        let _ = RegCloseKey(hkey);
        (result == ERROR_SUCCESS).then_some(byte_len)
    }
}
