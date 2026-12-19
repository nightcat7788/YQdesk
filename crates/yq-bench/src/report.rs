//! JSON report assembly and the host environment snapshot, ported from
//! `spikes/common/src/report.rs` (read-only porting source), with
//! `StageStat` taken from `yq_core::stats`. The Windows-specific
//! environment probes (registry, memory status, AC line) stay
//! `#[cfg(windows)]`-gated so the report also builds off-Windows; on
//! non-Windows the affected fields report "unknown"/`None`.
//!
//! On top of the port this module carries the pass/fail thresholds:
//! `BenchThresholds`, `check_stream` and `check_first_frame` decide
//! whether a measurement run passed, producing one explanatory line per
//! missed threshold.

use std::path::Path;

use serde_json::{Value, json};
use yq_core::stats::StageStat;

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

/// Controller-side reports carry this label when the loopback transport is
/// under test; later tasks reuse it to tell transports apart in the JSON.
pub const NETWORK_LABEL: &str = "loopback";

#[derive(serde::Serialize)]
pub struct Report {
    pub title: String,
    pub env: Value,            // collect_env() 的结果
    pub network_label: String, // 见 NETWORK_LABEL
    pub stages: Vec<StageStat>,
    pub notes: Vec<String>,
}

pub fn write_json(path: &Path, report: &Report) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(report)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(path, text)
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

/// Pass/fail thresholds for a measurement run. `Default` carries the
/// values this plan agreed on: 20 ms glass-to-glass median, 58 fps floor,
/// 150 ms first-frame median.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BenchThresholds {
    pub glass_to_glass_p50_ms: f64,
    pub min_fps: f64,
    pub first_frame_p50_ms: f64,
}

impl Default for BenchThresholds {
    fn default() -> Self {
        Self {
            glass_to_glass_p50_ms: 20.0,
            min_fps: 58.0,
            first_frame_p50_ms: 150.0,
        }
    }
}

/// The miss for a run whose display the bench could not keep on, when the
/// report says so. With the display off the desktop does not follow its
/// refresh, so such a run's stages describe a screen that may have been
/// dark: they never pass, however good they look. Only a refused hold
/// counts (the note begins with [`crate::display::NOT_HELD_NOTE`]); a run
/// whose turn-on call was lost but whose hold was granted is judged on its
/// stages, so a pass here does not say the display was lit throughout.
fn display_not_held(report: &Report) -> Option<String> {
    let note = report
        .notes
        .iter()
        .find(|note| note.starts_with(crate::display::NOT_HELD_NOTE))?;
    Some(format!("the display was not held on for this run ({note})"))
}

/// The miss for a run in which nothing paced the compositor, when the
/// report says so (the note begins with
/// [`crate::controller::UNPACED_NOTE`]). More compositions in one second
/// than the display refreshes means a dark display — the power setting can
/// still report it on — or a window on the captured desktop that presents
/// without the vertical blank and feeds the capture (on this bench, for
/// example, the controller's own window under `Immediate` when it is not
/// cloaked). Either way the stages are not a two-machine session's number,
/// and never pass, however good they look. A count inside the refresh is no
/// proof of a lit display and is not judged here.
fn compositor_unpaced(report: &Report) -> Option<String> {
    let note = report
        .notes
        .iter()
        .find(|note| note.starts_with(crate::controller::UNPACED_NOTE))?;
    Some(format!("the compositor ran unpaced in this run ({note})"))
}

/// The miss for a run whose controller window the bench could not cloak,
/// when the report says so. Like the two misses above it is a denylist: it
/// looks for a note beginning with
/// [`crate::capture_exclude::NOT_CLOAKED_NOTE`] and passes a report that
/// carries none — including a run started with `--no-window-exclusion`,
/// which says so in another note, and a report written before the cloak
/// existed. Such runs stay subject to [`display_not_held`],
/// [`compositor_unpaced`] and the stage thresholds. Why the note is a
/// miss: that window's presents reach the compositor, so on a same-machine
/// run it can feed the capture with its own output, and
/// [`compositor_unpaced`] sees that only when the loop outruns the
/// display.
fn window_not_cloaked(report: &Report) -> Option<String> {
    let note = report
        .notes
        .iter()
        .find(|note| note.starts_with(crate::capture_exclude::NOT_CLOAKED_NOTE))?;
    Some(format!(
        "the controller's window was not cloaked in this run ({note})"
    ))
}

/// Checks a stream report against `t`: the glass-to-glass median must not
/// exceed `glass_to_glass_p50_ms`, and the frame rate implied by the
/// `frame_interval_ms` median (1000 / median) must reach `min_fps`.
/// Every missed threshold yields one explanatory line; a missing stage
/// counts as a miss too, and so does a run the report says was measured
/// without the display held on, with nothing pacing the compositor, or
/// without the controller's window cloaked.
pub fn check_stream(report: &Report, t: &BenchThresholds) -> Result<(), Vec<String>> {
    let mut misses = Vec::new();

    match stage_p50(report, "glass_to_glass_ms") {
        Some(p50) if p50 <= t.glass_to_glass_p50_ms => {}
        Some(p50) => misses.push(format!(
            "glass_to_glass_ms p50 {p50:.1} ms exceeds the {:.1} ms threshold",
            t.glass_to_glass_p50_ms
        )),
        None => misses.push(format!(
            "stage glass_to_glass_ms missing: cannot compare against the {:.1} ms threshold",
            t.glass_to_glass_p50_ms
        )),
    }

    match stage_p50(report, "frame_interval_ms").map(|ms| 1000.0 / ms) {
        Some(fps) if fps >= t.min_fps => {}
        Some(fps) => misses.push(format!(
            "fps {fps:.1} (from the frame_interval_ms median) is below the {:.1} fps minimum",
            t.min_fps
        )),
        None => misses.push(format!(
            "stage frame_interval_ms missing: cannot compute fps against the {:.1} fps minimum",
            t.min_fps
        )),
    }
    misses.extend(display_not_held(report));
    misses.extend(compositor_unpaced(report));
    misses.extend(window_not_cloaked(report));

    if misses.is_empty() {
        Ok(())
    } else {
        Err(misses)
    }
}

/// Checks a first-frame report against `t`: the `first_frame_ms` median
/// must not exceed `first_frame_p50_ms`; a missing stage counts as a miss,
/// and so does a run the report says was measured without the display held
/// on, with nothing pacing the compositor, or without the controller's
/// window cloaked.
pub fn check_first_frame(report: &Report, t: &BenchThresholds) -> Result<(), Vec<String>> {
    let mut misses = Vec::new();
    match stage_p50(report, "first_frame_ms") {
        Some(p50) if p50 <= t.first_frame_p50_ms => {}
        Some(p50) => misses.push(format!(
            "first_frame_ms p50 {p50:.1} ms exceeds the {:.1} ms threshold",
            t.first_frame_p50_ms
        )),
        None => misses.push(format!(
            "stage first_frame_ms missing: cannot compare against the {:.1} ms threshold",
            t.first_frame_p50_ms
        )),
    }
    misses.extend(display_not_held(report));
    misses.extend(compositor_unpaced(report));
    misses.extend(window_not_cloaked(report));

    if misses.is_empty() {
        Ok(())
    } else {
        Err(misses)
    }
}

/// Median of the named stage, if the report carries that stage with
/// samples.
fn stage_p50(report: &Report, name: &str) -> Option<f64> {
    report.stages.iter().find(|s| s.name == name)?.p50
}
