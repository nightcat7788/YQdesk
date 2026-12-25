//! Win32 hardware cursor shape and cursor-lock monitor (`GetCursorInfo` +
//! `GetClipCursor` + virtual desktop metrics).
//!
//! Caches the 13 standard Win32 shared `HCURSOR` handles once on creation and
//! polls the active cursor state at ~30 Hz (`CURSOR_POLL_INTERVAL = 33ms`),
//! emitting updates strictly on `(shape, locked)` transitions (or when the
//! initial cursor upon connection is non-default).

use std::mem::size_of;
use std::time::Duration;

use windows::Win32::Foundation::RECT;
use windows::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, GetClipCursor, GetCursorInfo, GetSystemMetrics, IDC_APPSTARTING,
    IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_HELP, IDC_IBEAM, IDC_NO, IDC_SIZEALL, IDC_SIZENESW,
    IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IDC_WAIT, LoadCursorW, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};
use windows::core::PCWSTR;
use yq_core::protocol::CursorShape;

/// Recommended polling interval (~30 Hz) for controlled-side cursor state monitoring.
pub const CURSOR_POLL_INTERVAL: Duration = Duration::from_millis(33);

/// Minimum pixel inset required on width or height before a hidden cursor's
/// `GetClipCursor` rectangle is treated as confined/locked relative to the
/// full virtual desktop.
pub const CLIP_LOCK_MARGIN_PX: i32 = 16;

/// Snapshot of the controlled machine's cursor shape and lock state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SampledCursorState {
    pub shape: CursorShape,
    pub locked: bool,
}

/// Axis-aligned desktop/clip rectangle in physical virtual-screen coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScreenBounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl ScreenBounds {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub const fn from_rect(rect: RECT) -> Self {
        Self {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        }
    }

    pub const fn width(self) -> i32 {
        self.right.saturating_sub(self.left)
    }

    pub const fn height(self) -> i32 {
        self.bottom.saturating_sub(self.top)
    }
}

/// Maps a raw `CURSORINFO` `(flags, hCursor)` pair against the 13 cached
/// standard Win32 `HCURSOR` handles.
///
/// - When `flags == 0` (or `CURSOR_SHOWING` is absent / handle is null),
///   returns [`CursorShape::Hidden`].
/// - Otherwise matches `handle` against `standard_handles`, falling back to
///   [`CursorShape::Default`] for custom application cursors.
pub fn classify_cursor_sample(
    flags: u32,
    handle: usize,
    standard_handles: &[(usize, CursorShape); 13],
) -> CursorShape {
    if flags == 0 || (flags & CURSOR_SHOWING.0) == 0 || handle == 0 {
        return CursorShape::Hidden;
    }
    for &(std_handle, shape) in standard_handles {
        if std_handle != 0 && std_handle == handle {
            return shape;
        }
    }
    CursorShape::Default
}

/// Determines whether the remote cursor is confined/locked by an application
/// (such as an FPS game or 3D viewport): true iff `shape == CursorShape::Hidden`
/// and `GetClipCursor` is noticeably smaller than the virtual desktop bounds.
pub fn is_cursor_locked(
    shape: CursorShape,
    clip: ScreenBounds,
    virtual_screen: ScreenBounds,
) -> bool {
    if shape != CursorShape::Hidden {
        return false;
    }
    let vw = virtual_screen.width();
    let vh = virtual_screen.height();
    let cw = clip.width();
    let ch = clip.height();
    if vw <= 0 || vh <= 0 || cw <= 0 || ch <= 0 {
        return false;
    }
    cw.saturating_add(CLIP_LOCK_MARGIN_PX) <= vw || ch.saturating_add(CLIP_LOCK_MARGIN_PX) <= vh
}

/// Tracks the last sent `(CursorShape, locked)` state so the controlled host
/// sends `ControlMessage::CursorState` only when state changes (or when the
/// initial state upon connection is non-default).
#[derive(Clone, Debug, Default)]
pub struct CursorChangeTracker {
    last_emitted: SampledCursorState,
}

impl CursorChangeTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn observe(&mut self, current: SampledCursorState) -> Option<SampledCursorState> {
        if current != self.last_emitted {
            self.last_emitted = current;
            Some(current)
        } else {
            None
        }
    }
}

fn load_system_cursor_raw(id: PCWSTR) -> usize {
    // SAFETY: `LoadCursorW(None, id)` loads a process-lifetime shared system
    // cursor resource; shared cursors must not be passed to `DestroyCursor`.
    unsafe { LoadCursorW(None, id) }
        .map(|h| h.0 as usize)
        .unwrap_or(0)
}

/// Win32 cursor shape and lock-state sampler with cached system `HCURSOR` handles
/// and built-in change deduplication.
pub struct WinCursorMonitor {
    standard_handles: [(usize, CursorShape); 13],
    tracker: CursorChangeTracker,
}

impl Default for WinCursorMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl WinCursorMonitor {
    /// Initializes the monitor and caches all 13 standard Win32 `HCURSOR` handles.
    pub fn new() -> Self {
        let standard_handles = [
            (load_system_cursor_raw(IDC_ARROW), CursorShape::Default),
            (load_system_cursor_raw(IDC_IBEAM), CursorShape::Text),
            (load_system_cursor_raw(IDC_HAND), CursorShape::Pointer),
            (load_system_cursor_raw(IDC_WAIT), CursorShape::Wait),
            (
                load_system_cursor_raw(IDC_APPSTARTING),
                CursorShape::Progress,
            ),
            (load_system_cursor_raw(IDC_CROSS), CursorShape::Crosshair),
            (
                load_system_cursor_raw(IDC_SIZENWSE),
                CursorShape::ResizeNwSe,
            ),
            (
                load_system_cursor_raw(IDC_SIZENESW),
                CursorShape::ResizeNeSw,
            ),
            (load_system_cursor_raw(IDC_SIZEWE), CursorShape::ResizeEw),
            (load_system_cursor_raw(IDC_SIZENS), CursorShape::ResizeNs),
            (load_system_cursor_raw(IDC_SIZEALL), CursorShape::Move),
            (load_system_cursor_raw(IDC_NO), CursorShape::NotAllowed),
            (load_system_cursor_raw(IDC_HELP), CursorShape::Help),
        ];
        Self {
            standard_handles,
            tracker: CursorChangeTracker::new(),
        }
    }

    /// Samples the current Win32 cursor shape and clip-lock state.
    /// Returns `None` if the input desktop cannot be queried (e.g. UAC/Winlogon lock).
    pub fn sample_current(&self) -> Option<SampledCursorState> {
        let mut ci = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: `ci.cbSize` is initialized to `sizeof(CURSORINFO)`.
        unsafe { GetCursorInfo(&mut ci).ok()? };
        let shape =
            classify_cursor_sample(ci.flags.0, ci.hCursor.0 as usize, &self.standard_handles);

        let mut clip_rect = RECT::default();
        // SAFETY: `GetClipCursor` writes into stack `RECT`; `GetSystemMetrics`
        // queries virtual-screen coordinates without side effects.
        let locked = unsafe {
            if GetClipCursor(&mut clip_rect).is_ok() {
                let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
                let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
                let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
                let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
                let virtual_bounds =
                    ScreenBounds::new(vx, vy, vx.saturating_add(vw), vy.saturating_add(vh));
                is_cursor_locked(shape, ScreenBounds::from_rect(clip_rect), virtual_bounds)
            } else {
                false
            }
        };

        Some(SampledCursorState { shape, locked })
    }

    /// Samples the current cursor state and returns `Some(state)` iff it
    /// differs from the previously emitted state (or is non-default on first poll).
    pub fn poll_change(&mut self) -> Option<SampledCursorState> {
        let current = self.sample_current()?;
        self.tracker.observe(current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_standard_table() -> [(usize, CursorShape); 13] {
        [
            (0x1001, CursorShape::Default),
            (0x1002, CursorShape::Text),
            (0x1003, CursorShape::Pointer),
            (0x1004, CursorShape::Wait),
            (0x1005, CursorShape::Progress),
            (0x1006, CursorShape::Crosshair),
            (0x1007, CursorShape::ResizeNwSe),
            (0x1008, CursorShape::ResizeNeSw),
            (0x1009, CursorShape::ResizeEw),
            (0x100A, CursorShape::ResizeNs),
            (0x100B, CursorShape::Move),
            (0x100C, CursorShape::NotAllowed),
            (0x100D, CursorShape::Help),
        ]
    }

    #[test]
    fn classify_cursor_returns_hidden_when_flags_zero_and_maps_all_13_system_handles() {
        let table = fake_standard_table();
        // flags == 0 -> Hidden even when Win32 leaves previous hCursor populated.
        assert_eq!(
            classify_cursor_sample(0, 0x1003, &table),
            CursorShape::Hidden
        );
        // Suppressed cursor (CURSOR_SUPPRESSED = 2, CURSOR_SHOWING bit 1 absent) -> Hidden.
        assert_eq!(
            classify_cursor_sample(2, 0x1001, &table),
            CursorShape::Hidden
        );
        // Null handle while showing -> Hidden.
        assert_eq!(classify_cursor_sample(1, 0, &table), CursorShape::Hidden);

        // Every cached standard HCURSOR maps to its exact CursorShape.
        for (handle, expected) in table {
            assert_eq!(classify_cursor_sample(1, handle, &table), expected);
        }

        // Unknown custom application HCURSOR falls back to CursorShape::Default.
        assert_eq!(
            classify_cursor_sample(1, 0x9999, &table),
            CursorShape::Default
        );
    }

    #[test]
    fn cursor_lock_requires_hidden_shape_and_clip_noticeably_smaller_than_virtual_desktop() {
        let desktop = ScreenBounds::new(0, 0, 1920, 1080);

        // Hidden cursor without ClipCursor (full virtual desktop) is NOT locked (e.g. typing/video).
        assert!(!is_cursor_locked(CursorShape::Hidden, desktop, desktop));
        // Minor 2px DPI rounding is NOT treated as locked.
        assert!(!is_cursor_locked(
            CursorShape::Hidden,
            ScreenBounds::new(0, 0, 1918, 1078),
            desktop,
        ));

        // Hidden cursor + confined game client rect or center box IS locked.
        assert!(is_cursor_locked(
            CursorShape::Hidden,
            ScreenBounds::new(950, 530, 970, 550),
            desktop,
        ));
        assert!(is_cursor_locked(
            CursorShape::Hidden,
            ScreenBounds::new(160, 90, 1760, 990),
            desktop,
        ));
        // Dual-monitor virtual desktop (-1920..1920 x 0..1080), game clipped to primary monitor.
        let dual_desktop = ScreenBounds::new(-1920, 0, 1920, 1080);
        assert!(is_cursor_locked(CursorShape::Hidden, desktop, dual_desktop));

        // Visible cursor is NEVER marked locked even if clipped.
        assert!(!is_cursor_locked(
            CursorShape::Default,
            ScreenBounds::new(950, 530, 970, 550),
            desktop,
        ));
    }

    #[test]
    fn tracker_suppresses_initial_default_and_emits_only_on_changes() {
        let mut tracker = CursorChangeTracker::new();
        // Initial default state generates zero control traffic.
        assert_eq!(
            tracker.observe(SampledCursorState {
                shape: CursorShape::Default,
                locked: false,
            }),
            None
        );

        // Non-default state emits once, then deduplicates identical polls.
        let pointer = SampledCursorState {
            shape: CursorShape::Pointer,
            locked: false,
        };
        assert_eq!(tracker.observe(pointer), Some(pointer));
        assert_eq!(tracker.observe(pointer), None);

        // Transition to hidden + locked emits once.
        let locked = SampledCursorState {
            shape: CursorShape::Hidden,
            locked: true,
        };
        assert_eq!(tracker.observe(locked), Some(locked));
        assert_eq!(tracker.observe(locked), None);

        // Returning back to Default emits once.
        let back_default = SampledCursorState::default();
        assert_eq!(tracker.observe(back_default), Some(back_default));
        assert_eq!(tracker.observe(back_default), None);

        // Fresh session starting on a non-default cursor emits immediately on first poll.
        let mut fresh = CursorChangeTracker::new();
        assert_eq!(fresh.observe(locked), Some(locked));
    }

    #[test]
    fn win_cursor_monitor_caches_all_13_standard_system_handles() {
        let monitor = WinCursorMonitor::new();
        assert_eq!(monitor.standard_handles.len(), 13);
        for (handle, shape) in monitor.standard_handles {
            assert_ne!(
                handle, 0,
                "LoadCursorW handle for {shape:?} must be non-null"
            );
        }
    }
}
