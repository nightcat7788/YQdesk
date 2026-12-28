//! Crash-safe in-place host window aspect-ratio fitting for mobile portrait
//! ("Snug") remote control.
//!
//! Instead of moving open apps onto a virtual display, [`WindowFitController`]
//! resizes the foreground desktop window on the physical monitor it is already
//! on to match the controller's aspect ratio (e.g. a portrait phone screen),
//! persisting original window frames into `<data_dir>/window_fit_recovery.json`
//! atomically BEFORE mutating any window so that disconnect, window switching,
//! or an unexpected host crash/reboot always restores the user's desktop.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowRect, IsIconic, IsWindow, IsZoomed, SW_RESTORE, SWP_NOACTIVATE,
    SWP_NOZORDER, SetWindowPos, ShowWindow,
};

/// Recovery ledger file persisted in `<data_dir>`.
pub const WINDOW_FIT_RECOVERY_FILE: &str = "window_fit_recovery.json";

/// Minimum fitted window width/height in physical pixels so host apps stay usable.
pub const MIN_FIT_DIMENSION: i32 = 320;

/// Axis-aligned integer rectangle in virtual desktop screen coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WinRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl WinRect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub const fn width(&self) -> i32 {
        self.right - self.left
    }

    pub const fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

/// Snapshot of a host window's original geometry prior to in-place fitting.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedWindowFrame {
    pub hwnd: isize,
    pub rect: WinRect,
    pub was_maximized: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WindowFitRecoveryLedger {
    version: u32,
    windows: Vec<SavedWindowFrame>,
}

/// Platform abstraction so all unit tests use [`FakeWindowFitBackend`] and
/// NEVER move or resize real desktop windows on developer/CI machines.
pub trait WindowFitBackend: Send + Sync {
    /// Returns `(hwnd, current_rect, was_maximized, monitor_work_area)` for the
    /// active foreground desktop window, or `None` if unavailable/minimized.
    fn foreground_window(&self) -> Option<(isize, WinRect, bool, WinRect)>;

    /// Applies `rect` to `hwnd` (restoring from maximized state first if needed).
    fn set_window_rect(&self, hwnd: isize, rect: WinRect, restore_first: bool) -> bool;

    /// Returns `true` if `hwnd` still refers to a live OS window.
    fn is_window_alive(&self, hwnd: isize) -> bool;
}

/// Production Win32 backend backed by `GetForegroundWindow` / `SetWindowPos`.
pub struct Win32WindowFitBackend;

impl WindowFitBackend for Win32WindowFitBackend {
    fn foreground_window(&self) -> Option<(isize, WinRect, bool, WinRect)> {
        // SAFETY: pure Win32 window queries with caller-owned output structs.
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.0.is_null() || !IsWindow(Some(hwnd)).as_bool() || IsIconic(hwnd).as_bool() {
                return None;
            }
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err() {
                return None;
            }
            let was_max = IsZoomed(hwnd).as_bool();
            let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
                return None;
            }
            Some((
                hwnd.0 as isize,
                WinRect::new(rect.left, rect.top, rect.right, rect.bottom),
                was_max,
                WinRect::new(
                    mi.rcWork.left,
                    mi.rcWork.top,
                    mi.rcWork.right,
                    mi.rcWork.bottom,
                ),
            ))
        }
    }

    fn set_window_rect(&self, hwnd: isize, rect: WinRect, restore_first: bool) -> bool {
        let h = HWND(hwnd as *mut _);
        // SAFETY: `IsWindow` guards validity before `ShowWindow` / `SetWindowPos`.
        unsafe {
            if h.0.is_null() || !IsWindow(Some(h)).as_bool() {
                return false;
            }
            if restore_first && IsZoomed(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            SetWindowPos(
                h,
                None,
                rect.left,
                rect.top,
                rect.width().max(MIN_FIT_DIMENSION),
                rect.height().max(MIN_FIT_DIMENSION),
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .is_ok()
        }
    }

    fn is_window_alive(&self, hwnd: isize) -> bool {
        let h = HWND(hwnd as *mut _);
        // SAFETY: read-only validity query.
        unsafe { !h.0.is_null() && IsWindow(Some(h)).as_bool() }
    }
}

/// Computes an aspect-matched window rectangle centered inside `work_area`
/// matching `target_w / target_h` scaled by `density_pct` (`75..=150`).
pub fn compute_fit_rect(
    work_area: WinRect,
    target_w: u16,
    target_h: u16,
    density_pct: u16,
) -> Option<WinRect> {
    let work_w = work_area.width();
    let work_h = work_area.height();
    if work_w < MIN_FIT_DIMENSION || work_h < MIN_FIT_DIMENSION || target_w == 0 || target_h == 0 {
        return None;
    }

    let ratio = f64::from(target_w) / f64::from(target_h);
    let clamped_density = f64::from(density_pct.clamp(75, 150)) / 100.0;

    // Fit tightly to work_area height (or width if ultra-wide) and scale by density.
    let mut fit_h = (f64::from(work_h) * 0.96).min(f64::from(work_h) / clamped_density.max(0.75));
    let mut fit_w = fit_h * ratio;
    if fit_w > f64::from(work_w) * 0.96 {
        fit_w = f64::from(work_w) * 0.96;
        fit_h = fit_w / ratio;
    }

    let final_w = (fit_w.round() as i32).clamp(MIN_FIT_DIMENSION, work_w);
    let final_h = (fit_h.round() as i32).clamp(MIN_FIT_DIMENSION, work_h);
    let left = work_area.left + (work_w - final_w) / 2;
    let top = work_area.top + (work_h - final_h) / 2;
    Some(WinRect::new(left, top, left + final_w, top + final_h))
}

/// Atomically writes `ledger` to `<data_dir>/window_fit_recovery.json` via
/// `.tmp + sync_all + rename` so host crashes never leave a half-written file.
fn write_recovery_ledger(path: &Path, saved: &BTreeMap<isize, SavedWindowFrame>) {
    if saved.is_empty() {
        let _ = fs::remove_file(path);
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let ledger = WindowFitRecoveryLedger {
        version: 1,
        windows: saved.values().cloned().collect(),
    };
    let Ok(bytes) = serde_json::to_vec_pretty(&ledger) else {
        return;
    };
    let tmp = path.with_extension("json.tmp");
    if let Ok(mut f) = File::create(&tmp)
        && f.write_all(&bytes).is_ok()
        && f.sync_all().is_ok()
    {
        drop(f);
        let _ = fs::rename(&tmp, path);
    }
}

/// Restores any windows left modified by a previous crashed session and removes
/// the stale recovery file.
pub fn recover_stale_window_fit_with(data_dir: &Path, backend: &dyn WindowFitBackend) -> usize {
    let path = data_dir.join(WINDOW_FIT_RECOVERY_FILE);
    let Ok(raw) = fs::read(&path) else {
        return 0;
    };
    let mut restored = 0usize;
    if let Ok(ledger) = serde_json::from_slice::<WindowFitRecoveryLedger>(&raw) {
        for frame in ledger.windows {
            if backend.is_window_alive(frame.hwnd)
                && backend.set_window_rect(frame.hwnd, frame.rect, frame.was_maximized)
            {
                restored += 1;
            }
        }
    }
    let _ = fs::remove_file(&path);
    restored
}

/// Production crash-recovery hook invoked at host/service startup.
pub fn recover_stale_window_fit(data_dir: &Path) -> usize {
    recover_stale_window_fit_with(data_dir, &Win32WindowFitBackend)
}

/// Stateful per-session Snug window fitter with RAII `Drop` restore.
pub struct WindowFitController<B: WindowFitBackend = Win32WindowFitBackend> {
    ledger_path: PathBuf,
    backend: B,
    saved: BTreeMap<isize, SavedWindowFrame>,
}

impl WindowFitController<Win32WindowFitBackend> {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self::with_backend(data_dir, Win32WindowFitBackend)
    }
}

impl<B: WindowFitBackend> WindowFitController<B> {
    pub fn with_backend(data_dir: impl Into<PathBuf>, backend: B) -> Self {
        Self {
            ledger_path: data_dir.into().join(WINDOW_FIT_RECOVERY_FILE),
            backend,
            saved: BTreeMap::new(),
        }
    }

    /// Fits the current foreground window in-place to match `target_w x target_h`
    /// at `density_pct`, recording its original rect to disk BEFORE moving it.
    pub fn fit_foreground(
        &mut self,
        target_w: u16,
        target_h: u16,
        density_pct: u16,
    ) -> Option<WinRect> {
        let (hwnd, orig_rect, was_maximized, work_area) = self.backend.foreground_window()?;
        let fit_rect = compute_fit_rect(work_area, target_w, target_h, density_pct)?;

        // Persist original geometry before the very first mutation of this HWND.
        if let std::collections::btree_map::Entry::Vacant(entry) = self.saved.entry(hwnd) {
            entry.insert(SavedWindowFrame {
                hwnd,
                rect: orig_rect,
                was_maximized,
            });
            write_recovery_ledger(&self.ledger_path, &self.saved);
        }

        if self.backend.set_window_rect(hwnd, fit_rect, was_maximized) {
            Some(fit_rect)
        } else {
            None
        }
    }

    /// Restores all fitted windows to their original frames and clears the ledger.
    pub fn restore_all(&mut self) -> usize {
        let mut count = 0usize;
        let frames: Vec<SavedWindowFrame> = self.saved.values().cloned().collect();
        self.saved.clear();
        for frame in frames {
            if self.backend.is_window_alive(frame.hwnd)
                && self
                    .backend
                    .set_window_rect(frame.hwnd, frame.rect, frame.was_maximized)
            {
                count += 1;
            }
        }
        let _ = fs::remove_file(&self.ledger_path);
        count
    }
}

impl<B: WindowFitBackend> Drop for WindowFitController<B> {
    fn drop(&mut self) {
        if !self.saved.is_empty() {
            let _ = self.restore_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Clone, Default)]
    struct FakeBackend {
        work: Arc<Mutex<WinRect>>,
        fg_hwnd: Arc<Mutex<isize>>,
        rects: Arc<Mutex<BTreeMap<isize, WinRect>>>,
    }

    impl FakeBackend {
        fn new(hwnd: isize, orig: WinRect, work: WinRect) -> Self {
            let mut map = BTreeMap::new();
            map.insert(hwnd, orig);
            Self {
                work: Arc::new(Mutex::new(work)),
                fg_hwnd: Arc::new(Mutex::new(hwnd)),
                rects: Arc::new(Mutex::new(map)),
            }
        }

        fn rect_of(&self, hwnd: isize) -> Option<WinRect> {
            self.rects.lock().unwrap().get(&hwnd).copied()
        }
    }

    impl WindowFitBackend for FakeBackend {
        fn foreground_window(&self) -> Option<(isize, WinRect, bool, WinRect)> {
            let hwnd = *self.fg_hwnd.lock().unwrap();
            let rect = *self.rects.lock().unwrap().get(&hwnd)?;
            let work = *self.work.lock().unwrap();
            Some((hwnd, rect, false, work))
        }

        fn set_window_rect(&self, hwnd: isize, rect: WinRect, _restore_first: bool) -> bool {
            self.rects.lock().unwrap().insert(hwnd, rect);
            true
        }

        fn is_window_alive(&self, hwnd: isize) -> bool {
            self.rects.lock().unwrap().contains_key(&hwnd)
        }
    }

    #[test]
    fn compute_fit_rect_matches_phone_portrait_ratio_within_work_area() {
        let work = WinRect::new(0, 0, 1920, 1040);
        let fitted = compute_fit_rect(work, 390, 844, 100).expect("fit rect");
        assert!(fitted.left >= work.left && fitted.right <= work.right);
        assert!(fitted.top >= work.top && fitted.bottom <= work.bottom);
        let ratio = f64::from(fitted.width()) / f64::from(fitted.height());
        let expected = 390.0 / 844.0;
        assert!((ratio - expected).abs() < 0.03, "ratio={ratio}");
    }

    #[test]
    fn fit_persists_recovery_ledger_and_restores_on_drop_and_crash_recovery() {
        let tmp = tempfile::tempdir().unwrap();
        let orig = WinRect::new(100, 80, 1500, 920);
        let work = WinRect::new(0, 0, 1920, 1040);
        let backend = FakeBackend::new(42, orig, work);

        // 1. Fit & RAII Drop restore.
        {
            let mut ctrl = WindowFitController::with_backend(tmp.path(), backend.clone());
            let fitted = ctrl.fit_foreground(390, 844, 100).expect("fitted");
            assert_eq!(backend.rect_of(42), Some(fitted));
            assert!(tmp.path().join(WINDOW_FIT_RECOVERY_FILE).exists());
        }
        assert_eq!(backend.rect_of(42), Some(orig));
        assert!(!tmp.path().join(WINDOW_FIT_RECOVERY_FILE).exists());

        // 2. Simulated crash (forget controller without Drop) -> startup recovery restores!
        let mut crashed = WindowFitController::with_backend(tmp.path(), backend.clone());
        let fitted2 = crashed.fit_foreground(412, 915, 100).expect("fitted2");
        assert_eq!(backend.rect_of(42), Some(fitted2));
        std::mem::forget(crashed);
        assert!(tmp.path().join(WINDOW_FIT_RECOVERY_FILE).exists());

        let recovered = recover_stale_window_fit_with(tmp.path(), &backend);
        assert_eq!(recovered, 1);
        assert_eq!(backend.rect_of(42), Some(orig));
        assert!(!tmp.path().join(WINDOW_FIT_RECOVERY_FILE).exists());
    }
}
