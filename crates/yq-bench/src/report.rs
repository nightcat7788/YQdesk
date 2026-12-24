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
    /// Scenario-specific payload only the child reports carry (the click
    /// scenario's click records); plan A's reports have no such field, and
    /// readers of them treat it as `None`. The final reports skip the field
    /// entirely when there is nothing to carry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<Value>,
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
/// 150 ms first-frame median, 40 ms click-to-glass median (calibrated
/// under `Immediate` presents — since fix F4 the click number carries the
/// vertical-blank wait, see [`BenchThresholds::click_p50_ms`]).
/// [`BenchThresholds::synth_4k`] carries the synthetic 4K source's gate
/// (plan C Task 9).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BenchThresholds {
    pub glass_to_glass_p50_ms: f64,
    /// The glass-to-glass 99th percentile. Above it, frames the receiver's
    /// own 60 ms deadline would have invalidated are being counted as
    /// seen. The default sits well above the 1080p runs' measured p99.
    pub glass_to_glass_p99_ms: f64,
    pub min_fps: f64,
    pub first_frame_p50_ms: f64,
    /// The click-to-glass median gate (M9's number). Since fix F4 the
    /// click scenario's controller window presents paced (`AutoVsync`/
    /// FIFO) — an unpaced window on the captured desktop feeds the
    /// compositor past the refresh rate and voids the run (the
    /// `compositor: UNPACED` note) — and a paced `render_done_ns` waits
    /// for the vertical blank, so `click_to_glass_ms` includes that wait
    /// (~15 ms p50 on the reference machine, provenance
    /// `vendor/i-slint-renderer-femtovg/YQDESK-PATCH.md`). The 40 ms gate
    /// was set before that, on numbers measured under `Immediate`:
    /// measurements from before and after the pacing are not comparable,
    /// and the gate must be re-derived at the next measurement.
    pub click_p50_ms: f64,
}

impl Default for BenchThresholds {
    fn default() -> Self {
        Self {
            glass_to_glass_p50_ms: 20.0,
            glass_to_glass_p99_ms: 45.0,
            min_fps: 58.0,
            first_frame_p50_ms: 150.0,
            click_p50_ms: 40.0,
        }
    }
}

impl BenchThresholds {
    /// The synthetic 4K source's gate, on the design's numbers: the
    /// 35 ms glass-to-glass median is section 8's step-1 exit condition
    /// ("4K60 画面延迟 ≤ 35ms（合成源）", against the M6 target of
    /// 30 ms); the p99 and fps values are initial values with their
    /// provenance - p99 at 60 ms, the receiver's frame deadline (a frame
    /// not complete within 60 ms of its header is invalidated, so a
    /// glass-to-glass beyond it marks frames the pipeline itself drops;
    /// the design's own latency budget tops out at 45 ms), and 55 fps,
    /// below plan A's measured 60.1-60.2 and phase 0's 4K synth chain at
    /// 59.9 fps, with margin for the ~12 ms 4K encode on this iGPU inside
    /// the 16.7 ms frame budget. Task 13's first measured 4K distribution
    /// tightens these and the results document records them.
    pub fn synth_4k() -> Self {
        Self {
            glass_to_glass_p50_ms: 35.0,
            glass_to_glass_p99_ms: 60.0,
            min_fps: 55.0,
            first_frame_p50_ms: 150.0,
            click_p50_ms: 40.0,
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
/// which says so in another note and fails on that one
/// ([`window_exclusion_skipped`]), and a report written before the cloak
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

/// The miss for a run started with `--no-window-exclusion`. That flag exists
/// for looking at the picture; such a run is never a measurement, so this
/// fails it on its note alone, whatever its stages say and whether or not
/// the loop ran fast enough to show in the compositor's count (which it
/// does not on a display that refreshes faster than the loop).
fn window_exclusion_skipped(report: &Report) -> Option<String> {
    let note = report
        .notes
        .iter()
        .find(|note| note.starts_with(crate::controller::EXCLUSION_SKIPPED_NOTE))?;
    Some(format!(
        "this run was started with --no-window-exclusion and is for looking only, never a \
         measurement ({note})"
    ))
}

/// Checks a stream report against `t`: the glass-to-glass median must not
/// exceed `glass_to_glass_p50_ms`, the glass-to-glass 99th percentile must
/// not exceed `glass_to_glass_p99_ms`, and the frame rate implied by the
/// `frame_interval_ms` median (1000 / median) must reach `min_fps`.
/// Every missed threshold yields one explanatory line; a missing stage
/// counts as a miss too, and so does a run the report says was measured
/// without the display held on, with nothing pacing the compositor,
/// without the controller's window cloaked, or started with
/// `--no-window-exclusion`.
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

    match report
        .stages
        .iter()
        .find(|s| s.name == "glass_to_glass_ms")
        .and_then(|s| s.p99)
    {
        Some(p99) if p99 <= t.glass_to_glass_p99_ms => {}
        Some(p99) => misses.push(format!(
            "glass_to_glass_ms p99 {p99:.1} ms exceeds the {:.1} ms threshold",
            t.glass_to_glass_p99_ms
        )),
        None => misses.push(format!(
            "stage glass_to_glass_ms p99 missing: cannot compare against the {:.1} ms threshold",
            t.glass_to_glass_p99_ms
        )),
    }

    match stage_p50(report, "frame_interval_ms")
        .filter(|&ms| ms > 0.0)
        .map(|ms| 1000.0 / ms)
    {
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
    misses.extend(window_exclusion_skipped(report));

    if misses.is_empty() {
        Ok(())
    } else {
        Err(misses)
    }
}

/// Checks a first-frame report against `t`: the `first_frame_ms` median
/// must not exceed `first_frame_p50_ms`; a missing stage counts as a miss,
/// and so does a run the report says was measured without the display held
/// on, with nothing pacing the compositor, without the controller's window
/// cloaked, or started with `--no-window-exclusion`.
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
    misses.extend(window_exclusion_skipped(report));

    if misses.is_empty() {
        Ok(())
    } else {
        Err(misses)
    }
}

/// The miss for a click run whose report says one of the watch's low-level
/// hooks saw a person's input while the clicker ran (the note begins with
/// [`crate::click::USER_INPUT_NOTE`]): someone used the machine during the
/// measurement — the plan voids such a run, however good its numbers.
fn user_input_returned(report: &Report) -> Option<String> {
    let note = report
        .notes
        .iter()
        .find(|note| note.starts_with(crate::click::USER_INPUT_NOTE))?;
    Some(format!("the user returned during the click run ({note})"))
}

/// The input path's split cannot be longer than this median (in
/// milliseconds) either: nothing between the send and the pad's repaint —
/// the wire, `SendInput`, the pad's pump, its synchronous repaint — takes
/// that long (see `impossible_click_split`).
const CLICK_TO_PAD_MAX_MS: f64 = 200.0;

/// The miss for a click run whose input-path split is impossible: a
/// `click_to_pad_ms` median below 0 (the pad answered before the click was
/// sent) or above [`CLICK_TO_PAD_MAX_MS`] means the split subtracted stamps
/// from clocks the session never joined — the first desktop run measured a
/// constant −744 ms median, which was exactly that, the two children's
/// clock-origin gap. The run is a miss however good the glass time looks; a
/// missing stage is not judged here (a run with no input path at all
/// already fails the landed check or the glass stage check above).
fn impossible_click_split(report: &Report) -> Option<String> {
    let p50 = stage_p50(report, "click_to_pad_ms")?;
    if (0.0..=CLICK_TO_PAD_MAX_MS).contains(&p50) {
        return None;
    }
    Some(format!(
        "click_to_pad_ms p50 {p50:.1} ms is impossible: a click cannot be answered before \
         it was sent, nor seconds after it — the split subtracted clocks the session never \
         joined"
    ))
}

/// Checks a click report against `t`: the `click_to_glass_ms` median must
/// not exceed `click_p50_ms` (a missing stage counts as a miss), and the
/// report must say that every click it sent landed on the pad — one click
/// the pad never stamped is a miss, however good the median. The
/// `click_to_pad_ms` median must be physically possible too — below 0 or
/// above [`CLICK_TO_PAD_MAX_MS`] is a miss (`impossible_click_split`).
/// The report must also carry the click note at all (`landed_from_notes`
/// finds nothing otherwise). Like the other checks it is voided by the
/// display, compositor, cloak, `--no-window-exclusion`, and user-input notes.
pub fn check_click(report: &Report, t: &BenchThresholds) -> Result<(), Vec<String>> {
    let mut misses = Vec::new();

    match stage_p50(report, "click_to_glass_ms") {
        Some(p50) if p50 <= t.click_p50_ms => {}
        Some(p50) => misses.push(format!(
            "click_to_glass_ms p50 {p50:.1} ms exceeds the {:.1} ms threshold",
            t.click_p50_ms
        )),
        None => misses.push(format!(
            "stage click_to_glass_ms missing: cannot compare against the {:.1} ms threshold",
            t.click_p50_ms
        )),
    }

    match crate::click::landed_from_notes(&report.notes) {
        Some((landed, total)) if landed == total => {}
        Some((landed, total)) => misses.push(format!(
            "{landed} of {total} clicks landed on the pad: a click the pad never \
             stamped is a miss"
        )),
        None => misses.push(
            "the report carries no click note: it cannot say every click landed on the pad"
                .to_string(),
        ),
    }

    misses.extend(impossible_click_split(report));
    misses.extend(display_not_held(report));
    misses.extend(compositor_unpaced(report));
    misses.extend(window_not_cloaked(report));
    misses.extend(window_exclusion_skipped(report));
    misses.extend(user_input_returned(report));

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

#[cfg(test)]
mod tests {
    use yq_core::stats::{Samples, StageStat};

    use super::*;

    /// `Report` 不派生 `Clone`（`StageStat` 不是 `Clone`，别为测试给它们加
    /// 不该有的派生）：这个测试自己重建每一份报告。
    fn click_report(stages: Vec<StageStat>, notes: Vec<String>) -> Report {
        Report {
            title: "click".into(),
            env: serde_json::Value::Null,
            network_label: NETWORK_LABEL.to_string(),
            stages,
            notes,
            extra: None,
        }
    }

    #[test]
    fn a_click_report_passes_only_with_a_good_median_and_no_missed_click() {
        let mut samples = Samples::new();
        for ms in [22.0, 24.0, 26.0, 28.0, 30.0, 90.0] {
            samples.push(ms);
        }
        let stages = || vec![StageStat::new("click_to_glass_ms", "ms", &samples)];
        let thresholds = BenchThresholds::default();
        let report = click_report(stages(), vec![crate::click::click_note(100, 100)]);
        assert!(check_click(&report, &thresholds).is_ok());
        // One click the pad never saw is a miss, however good the median.
        let missed = click_report(stages(), vec![crate::click::click_note(99, 100)]);
        let misses = check_click(&missed, &thresholds).unwrap_err();
        assert_eq!(misses.len(), 1, "{misses:?}");
        // No note at all: the report cannot say every click landed.
        let silent = click_report(stages(), vec![]);
        assert!(check_click(&silent, &thresholds).is_err());
        // A slow median, and a report with no stage.
        let mut values = Samples::new();
        values.push(55.0);
        let slow = click_report(
            vec![StageStat::new("click_to_glass_ms", "ms", &values)],
            vec![crate::click::click_note(100, 100)],
        );
        assert!(check_click(&slow, &thresholds).is_err());
        let empty = click_report(vec![], vec![crate::click::click_note(100, 100)]);
        assert!(check_click(&empty, &thresholds).is_err());
    }

    /// The click check also fails a run whose report says the watch saw a
    /// person's input while the clicker ran (fix B1, re-ruled): such a run
    /// is void, however good its numbers.
    #[test]
    fn a_click_run_the_report_says_saw_user_input_fails_the_check() {
        let mut samples = Samples::new();
        for ms in [22.0, 24.0, 26.0, 28.0, 30.0, 90.0] {
            samples.push(ms);
        }
        let stages = vec![StageStat::new("click_to_glass_ms", "ms", &samples)];
        let note = crate::click::user_input_returned_note();
        let report = click_report(stages, vec![crate::click::click_note(100, 100), note]);
        let misses = check_click(&report, &BenchThresholds::default()).unwrap_err();
        assert_eq!(misses.len(), 1, "{misses:?}");
        assert!(misses[0].contains("user returned"), "{misses:?}");
    }

    #[test]
    fn first_frame_and_click_checks_reject_window_exclusion_skipped() {
        let skipped = format!(
            "{} (--no-window-exclusion); not cloaked either",
            crate::controller::EXCLUSION_SKIPPED_NOTE
        );

        let mut ff_samples = Samples::new();
        ff_samples.push(60.0);
        let ff_report = click_report(
            vec![StageStat::new("first_frame_ms", "ms", &ff_samples)],
            vec![skipped.clone()],
        );
        let ff_misses = check_first_frame(&ff_report, &BenchThresholds::default()).unwrap_err();
        assert_eq!(ff_misses.len(), 1, "{ff_misses:?}");
        assert!(
            ff_misses[0].contains("--no-window-exclusion"),
            "{ff_misses:?}"
        );

        let mut click_samples = Samples::new();
        click_samples.push(25.0);
        let click_rep = click_report(
            vec![StageStat::new("click_to_glass_ms", "ms", &click_samples)],
            vec![crate::click::click_note(100, 100), skipped],
        );
        let click_misses = check_click(&click_rep, &BenchThresholds::default()).unwrap_err();
        assert_eq!(click_misses.len(), 1, "{click_misses:?}");
        assert!(
            click_misses[0].contains("--no-window-exclusion"),
            "{click_misses:?}"
        );
    }
}
