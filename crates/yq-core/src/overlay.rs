//! Pure state machine and layout geometry for the controlled-side top overlay
//! bar. Platform crates (such as `yq-platform-windows::overlay`) drive this
//! module on a timer and map [`OverlayView`] / [`Rect`] onto native windows.
//!
//! Anti-scam invariants:
//! - Every controlled session opens in [`OverlayMode::Intro`] for at least
//!   [`INTRO_MS`] (3 s), even when `show_setting` is `false`.
//! - Hiding via [`try_hide`] is refused while remote input occurred within the
//!   last [`REMOTE_INPUT_GUARD_MS`] (1.5 s) or when no system tray is available
//!   to restore the bar.

use serde::{Deserialize, Serialize};

/// Mandatory full-bar display duration on session start (ms).
pub const INTRO_MS: u64 = 3_000;
/// Cursor hover dwell time over the mini capsule before expanding (ms).
pub const HOVER_MS: u64 = 600;
/// Cursor leave grace period before collapsing back to the mini capsule (ms).
pub const LEAVE_MS: u64 = 1_000;
/// Guard window after remote input during which hiding is blocked (ms).
pub const REMOTE_INPUT_GUARD_MS: u64 = 1_500;

/// Mini capsule width in physical/logical pixels.
pub const MINI_W: i32 = 96;
/// Mini capsule height in physical/logical pixels.
pub const MINI_H: i32 = 22;
/// Minimum full bar width.
pub const FULL_MIN_W: i32 = 240;
/// Maximum full bar width.
pub const FULL_MAX_W: i32 = 760;
/// Full bar height.
pub const FULL_H: i32 = 42;
/// Default top/bottom edge gap.
pub const TOP_GAP: i32 = 4;
/// Edge-snapping threshold when dragging the overlay bar.
pub const SNAP_PX: i32 = 40;
/// Default inset from the right edge of the work area.
pub const RIGHT_MARGIN: i32 = 160;
/// Opacity of the collapsed mini capsule.
pub const MINI_OPACITY: f32 = 0.75;

/// Current lifecycle mode of the controlled-side overlay bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayMode {
    /// Mandatory initial full bar shown when a remote session starts.
    Intro,
    /// Expanded interactive bar showing peer name, timer, Hide and Disconnect.
    Full,
    /// Compact semi-transparent click-through timer capsule.
    Mini,
    /// Hidden (restorable from the system tray or when settings change).
    Hidden,
}

/// Direction the bar anchors to when expanding from [`OverlayMode::Mini`] to
/// [`OverlayMode::Full`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayAlign {
    /// Left edge fixed; expands rightward.
    Left,
    /// Horizontal center fixed; expands symmetrically.
    Center,
    /// Right edge fixed; expands leftward (action buttons placed on the left).
    Right,
}

/// Horizontal edge-snap state of a saved or active [`OverlayAnchor`].
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlaySide {
    Left,
    Center,
    Right,
}

/// Screen-space rectangle (`x`/`y` top-left, `width`/`height` size).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    /// Right edge (`x + width`), saturating on overflow.
    pub const fn right(self) -> i32 {
        self.x.saturating_add(self.width)
    }

    /// Bottom edge (`y + height`), saturating on overflow.
    pub const fn bottom(self) -> i32 {
        self.y.saturating_add(self.height)
    }

    /// True when `(px, py)` lies inside `[x, right) × [y, bottom)`.
    pub const fn contains_point(self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }
}

/// Anchor point of the overlay bar within a monitor work area.
///
/// `cx` tracks the horizontal center of the mini capsule so expanding to a
/// wider full bar keeps the mini capsule's position inside the full bar and
/// prevents cursor jitter.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayAnchor {
    pub cx: i32,
    pub y: i32,
    pub side: OverlaySide,
}

/// Persisted overlay anchor paired with the monitor work area it belonged to.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedOverlayPos {
    pub cx: i32,
    pub y: i32,
    pub side: OverlaySide,
    pub display: Rect,
}

impl SavedOverlayPos {
    /// Pairs an [`OverlayAnchor`] with its monitor's `display` work area.
    pub const fn from_anchor(anchor: OverlayAnchor, display: Rect) -> Self {
        Self {
            cx: anchor.cx,
            y: anchor.y,
            side: anchor.side,
            display,
        }
    }
}

/// Pure state machine snapshot for the controlled-side overlay bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayState {
    pub mode: OverlayMode,
    pub mode_since_ms: u64,
    pub hover_since_ms: Option<u64>,
    pub leave_since_ms: Option<u64>,
    pub show_setting: bool,
    pub waiting_ready: bool,
    pub user_hidden: bool,
}

/// Rendered presentation attributes derived from [`OverlayState`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OverlayView {
    pub visible: bool,
    pub expanded: bool,
    pub opacity: f32,
    pub click_through: bool,
}

/// Result of attempting to hide the overlay bar via [`try_hide`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HideOutcome {
    Hidden,
    BlockedIntro,
    BlockedRemoteActive,
    BlockedNoTray,
}

/// Returns `true` when remote input happened within [`REMOTE_INPUT_GUARD_MS`].
pub fn is_remote_input_active(now_ms: u64, last_remote_input_ms: Option<u64>) -> bool {
    last_remote_input_ms
        .is_some_and(|last_input| now_ms.saturating_sub(last_input) < REMOTE_INPUT_GUARD_MS)
}

/// Builds the initial state for a newly started controlled session.
///
/// Always enters [`OverlayMode::Intro`] regardless of `show_setting`. When
/// `wait_ready` is `true`, the 3-second intro countdown waits for [`on_ready`].
pub fn initial_state(now_ms: u64, show_setting: bool, wait_ready: bool) -> OverlayState {
    OverlayState {
        mode: OverlayMode::Intro,
        mode_since_ms: now_ms,
        hover_since_ms: None,
        leave_since_ms: None,
        show_setting,
        waiting_ready: wait_ready,
        user_hidden: false,
    }
}

/// Signals that the native overlay window is visible and ready, starting the
/// intro countdown from `now_ms`.
pub fn on_ready(st: OverlayState, now_ms: u64) -> OverlayState {
    if !st.waiting_ready {
        return st;
    }
    OverlayState {
        waiting_ready: false,
        mode_since_ms: now_ms,
        ..st
    }
}

/// Resets the bar into [`OverlayMode::Intro`] for a newly connected session,
/// enforcing the mandatory 3-second anti-scam notice even if previously hidden.
pub fn on_new_session(st: OverlayState, now_ms: u64) -> OverlayState {
    OverlayState {
        mode: OverlayMode::Intro,
        mode_since_ms: now_ms,
        hover_since_ms: None,
        leave_since_ms: None,
        ..st
    }
}

/// Attempts to hide the overlay bar.
///
/// Refuses with [`HideOutcome::BlockedRemoteActive`] when remote input occurred
/// within [`REMOTE_INPUT_GUARD_MS`], or [`HideOutcome::BlockedNoTray`] when no
/// system tray is available to bring the bar back.
pub fn try_hide(
    st: OverlayState,
    now_ms: u64,
    last_remote_input_ms: Option<u64>,
    tray_available: bool,
) -> (OverlayState, HideOutcome) {
    if st.mode == OverlayMode::Intro {
        return (st, HideOutcome::BlockedIntro);
    }
    if is_remote_input_active(now_ms, last_remote_input_ms) {
        return (st, HideOutcome::BlockedRemoteActive);
    }
    if !tray_available {
        return (st, HideOutcome::BlockedNoTray);
    }
    let next = OverlayState {
        mode: OverlayMode::Hidden,
        mode_since_ms: now_ms,
        hover_since_ms: None,
        leave_since_ms: None,
        user_hidden: true,
        ..st
    };
    (next, HideOutcome::Hidden)
}

/// Explicitly brings the overlay bar into view in [`OverlayMode::Full`] (for
/// example when the user selects "显示提示条" from the system tray).
pub fn show(st: OverlayState, now_ms: u64) -> OverlayState {
    OverlayState {
        mode: OverlayMode::Full,
        mode_since_ms: now_ms,
        hover_since_ms: None,
        leave_since_ms: None,
        user_hidden: false,
        ..st
    }
}

/// Applies a user toggle of the `overlay_show` preference.
///
/// Never cuts short [`OverlayMode::Intro`] (the mandatory 3-second baseline
/// still finishes first, then transitions to `Hidden` if `show_setting` is
/// `false`).
pub fn apply_setting(st: OverlayState, show_setting: bool) -> OverlayState {
    let mut next = OverlayState {
        show_setting,
        user_hidden: if show_setting { false } else { st.user_hidden },
        ..st
    };
    if !show_setting {
        match st.mode {
            OverlayMode::Mini | OverlayMode::Full => {
                next.mode = OverlayMode::Hidden;
                next.hover_since_ms = None;
                next.leave_since_ms = None;
            }
            OverlayMode::Intro | OverlayMode::Hidden => {}
        }
    } else if st.mode == OverlayMode::Hidden {
        next.mode = OverlayMode::Mini;
        next.hover_since_ms = None;
        next.leave_since_ms = None;
    }
    next
}

/// Advances the overlay state machine at `now_ms` given whether the cursor is
/// currently `inside` the overlay bounds.
pub fn tick(st: OverlayState, now_ms: u64, inside: bool) -> OverlayState {
    match st.mode {
        OverlayMode::Hidden => OverlayState {
            hover_since_ms: None,
            leave_since_ms: None,
            ..st
        },
        OverlayMode::Intro => {
            if st.waiting_ready {
                return st;
            }
            if now_ms.saturating_sub(st.mode_since_ms) < INTRO_MS {
                return st;
            }
            let next_mode = if inside {
                OverlayMode::Full
            } else if !st.show_setting || st.user_hidden {
                OverlayMode::Hidden
            } else {
                OverlayMode::Mini
            };
            OverlayState {
                mode: next_mode,
                mode_since_ms: now_ms,
                hover_since_ms: None,
                leave_since_ms: None,
                ..st
            }
        }
        OverlayMode::Mini => {
            if !inside {
                return OverlayState {
                    hover_since_ms: None,
                    ..st
                };
            }
            let hover_start = st.hover_since_ms.unwrap_or(now_ms);
            if now_ms.saturating_sub(hover_start) >= HOVER_MS {
                OverlayState {
                    mode: OverlayMode::Full,
                    mode_since_ms: now_ms,
                    hover_since_ms: None,
                    leave_since_ms: None,
                    ..st
                }
            } else {
                OverlayState {
                    hover_since_ms: Some(hover_start),
                    ..st
                }
            }
        }
        OverlayMode::Full => {
            if inside {
                return OverlayState {
                    leave_since_ms: None,
                    ..st
                };
            }
            let leave_start = st.leave_since_ms.unwrap_or(now_ms);
            if now_ms.saturating_sub(leave_start) >= LEAVE_MS {
                let next_mode = if !st.show_setting || st.user_hidden {
                    OverlayMode::Hidden
                } else {
                    OverlayMode::Mini
                };
                OverlayState {
                    mode: next_mode,
                    mode_since_ms: now_ms,
                    hover_since_ms: None,
                    leave_since_ms: None,
                    ..st
                }
            } else {
                OverlayState {
                    leave_since_ms: Some(leave_start),
                    ..st
                }
            }
        }
    }
}

/// Projects [`OverlayState`] into window visibility, expansion, opacity, and
/// click-through attributes.
pub fn view(st: OverlayState) -> OverlayView {
    match st.mode {
        OverlayMode::Intro | OverlayMode::Full => OverlayView {
            visible: true,
            expanded: true,
            opacity: 1.0,
            click_through: false,
        },
        OverlayMode::Mini => OverlayView {
            visible: true,
            expanded: false,
            opacity: MINI_OPACITY,
            click_through: true,
        },
        OverlayMode::Hidden => OverlayView {
            visible: false,
            expanded: false,
            opacity: 0.0,
            click_through: true,
        },
    }
}

/// Default docking anchor: top edge plus [`TOP_GAP`], inset [`RIGHT_MARGIN`]
/// from the right edge of `work_area`.
pub fn default_anchor(work_area: Rect) -> OverlayAnchor {
    let min_cx = work_area.x.saturating_add(MINI_W / 2);
    let max_cx = work_area.right().saturating_sub(MINI_W / 2).max(min_cx);
    let ideal_cx = work_area
        .right()
        .saturating_sub(RIGHT_MARGIN)
        .saturating_sub(MINI_W / 2);
    OverlayAnchor {
        cx: ideal_cx.clamp(min_cx, max_cx),
        y: work_area.y.saturating_add(TOP_GAP),
        side: OverlaySide::Center,
    }
}

/// Determines which edge stays anchored when expanding from mini to full.
///
/// When docked on the right edge or resting in the right third of `work_area`,
/// returns [`OverlayAlign::Right`] so the bar expands leftward and keeps
/// destructive controls away from the hovered mini capsule.
pub fn expand_align(anchor: OverlayAnchor, work_area: Rect) -> OverlayAlign {
    match anchor.side {
        OverlaySide::Left => OverlayAlign::Left,
        OverlaySide::Right => OverlayAlign::Right,
        OverlaySide::Center => {
            if work_area.width <= 0 {
                return OverlayAlign::Center;
            }
            let rel_x = anchor.cx.saturating_sub(work_area.x);
            let left_third = work_area.width / 3;
            let right_third = (work_area.width.saturating_mul(2)) / 3;
            if rel_x >= right_third {
                OverlayAlign::Right
            } else if rel_x <= left_third {
                OverlayAlign::Left
            } else {
                OverlayAlign::Center
            }
        }
    }
}

/// Computes the clamped window rectangle of size `width × height` for `anchor`
/// inside `work_area`.
pub fn bounds_for(anchor: OverlayAnchor, work_area: Rect, width: i32, height: i32) -> Rect {
    let width = if work_area.width > 0 {
        width.max(0).min(work_area.width)
    } else {
        width.max(0)
    };
    let height = if work_area.height > 0 {
        height.max(0).min(work_area.height)
    } else {
        height.max(0)
    };
    let raw_x = match expand_align(anchor, work_area) {
        OverlayAlign::Left => anchor.cx.saturating_sub(MINI_W / 2),
        OverlayAlign::Right => anchor.cx.saturating_add(MINI_W / 2).saturating_sub(width),
        OverlayAlign::Center => anchor.cx.saturating_sub(width / 2),
    };
    let max_x = work_area.right().saturating_sub(width).max(work_area.x);
    let max_y = work_area.bottom().saturating_sub(height).max(work_area.y);
    Rect {
        x: raw_x.clamp(work_area.x, max_x),
        y: anchor.y.clamp(work_area.y, max_y),
        width,
        height,
    }
}

/// Derives an [`OverlayAnchor`] from dragged window `bounds`, applying
/// [`SNAP_PX`] edge snapping and preserving zero-drift round-tripping across
/// mini/full transitions.
pub fn anchor_from_bounds(bounds: Rect, work_area: Rect, expanded: bool) -> OverlayAnchor {
    let width = bounds.width.max(0);
    let height = bounds.height.max(0);
    let max_x = work_area.right().saturating_sub(width).max(work_area.x);
    let clamped_x = bounds.x.clamp(work_area.x, max_x);
    let clamped_right = clamped_x.saturating_add(width);

    let dist_left = clamped_x.saturating_sub(work_area.x);
    let dist_right = work_area.right().saturating_sub(clamped_right).max(0);

    let (side, raw_cx) = if dist_left <= SNAP_PX && dist_left <= dist_right {
        (OverlaySide::Left, work_area.x.saturating_add(MINI_W / 2))
    } else if dist_right <= SNAP_PX {
        (
            OverlaySide::Right,
            work_area.right().saturating_sub(MINI_W / 2),
        )
    } else {
        let center_x = clamped_x.saturating_add(width / 2);
        let cx = if expanded && work_area.width > 0 {
            let rel_center = center_x.saturating_sub(work_area.x);
            let left_third = work_area.width / 3;
            let right_third = (work_area.width.saturating_mul(2)) / 3;
            if rel_center >= right_third {
                clamped_right.saturating_sub(MINI_W / 2)
            } else if rel_center <= left_third {
                clamped_x.saturating_add(MINI_W / 2)
            } else {
                center_x
            }
        } else {
            center_x
        };
        (OverlaySide::Center, cx)
    };

    let min_cx = work_area.x.saturating_add(MINI_W / 2);
    let max_cx = work_area.right().saturating_sub(MINI_W / 2).max(min_cx);
    let cx = raw_cx.clamp(min_cx, max_cx);

    let max_y = work_area.bottom().saturating_sub(height).max(work_area.y);
    let clamped_y = bounds.y.clamp(work_area.y, max_y);
    let dist_top = clamped_y.saturating_sub(work_area.y);
    let dist_bottom = work_area
        .bottom()
        .saturating_sub(clamped_y.saturating_add(height))
        .max(0);

    let y = if dist_top <= SNAP_PX && dist_top <= dist_bottom {
        work_area.y.saturating_add(TOP_GAP).min(max_y)
    } else if dist_bottom <= SNAP_PX {
        work_area
            .bottom()
            .saturating_sub(height)
            .saturating_sub(TOP_GAP)
            .max(work_area.y)
    } else {
        clamped_y
    };

    OverlayAnchor { cx, y, side }
}

/// Restores a previously saved anchor when its `display` work area is still
/// present in `monitors`; otherwise resets to [`default_anchor`] on
/// `primary_work_area`.
pub fn restore_anchor(
    saved: Option<SavedOverlayPos>,
    monitors: &[Rect],
    primary_work_area: Rect,
) -> OverlayAnchor {
    let Some(pos) = saved else {
        return default_anchor(primary_work_area);
    };
    if !monitors.contains(&pos.display) {
        return default_anchor(primary_work_area);
    }
    let min_cx = pos.display.x.saturating_add(MINI_W / 2);
    let max_cx = pos.display.right().saturating_sub(MINI_W / 2).max(min_cx);
    let max_y = pos
        .display
        .bottom()
        .saturating_sub(FULL_H)
        .max(pos.display.y);
    OverlayAnchor {
        cx: pos.cx.clamp(min_cx, max_cx),
        y: pos.y.clamp(pos.display.y, max_y),
        side: pos.side,
    }
}

/// Formats an elapsed duration in milliseconds as `HH:MM:SS`.
pub fn format_elapsed_hms(elapsed_ms: u64) -> String {
    let total_secs = elapsed_ms / 1_000;
    let hours = total_secs / 3_600;
    let minutes = (total_secs % 3_600) / 60;
    let seconds = total_secs % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIMARY: Rect = Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1040,
    };

    #[test]
    fn intro_waits_for_ready_and_respects_show_setting() {
        // When wait_ready is true, intro never expires before on_ready.
        let st = initial_state(1_000, true, true);
        assert_eq!(st.mode, OverlayMode::Intro);
        assert_eq!(
            view(st),
            OverlayView {
                visible: true,
                expanded: true,
                opacity: 1.0,
                click_through: false,
            }
        );
        let st = tick(st, 10_000, false);
        assert_eq!(st.mode, OverlayMode::Intro);

        // Ready starts the 3s countdown from now_ms (10_000).
        let st = on_ready(st, 10_000);
        let st = tick(st, 12_999, false);
        assert_eq!(st.mode, OverlayMode::Intro);

        // Calling on_ready a second time is a no-op.
        let st = on_ready(st, 12_999);
        let st = tick(st, 13_000, false);
        assert_eq!(st.mode, OverlayMode::Mini);
        assert_eq!(
            view(st),
            OverlayView {
                visible: true,
                expanded: false,
                opacity: MINI_OPACITY,
                click_through: true,
            }
        );

        // With show_setting = false, intro still runs 3s then transitions to Hidden.
        let st = initial_state(0, false, false);
        assert_eq!(tick(st, INTRO_MS - 1, false).mode, OverlayMode::Intro);
        let st = tick(st, INTRO_MS, false);
        assert_eq!(st.mode, OverlayMode::Hidden);
        assert_eq!(
            view(st),
            OverlayView {
                visible: false,
                expanded: false,
                opacity: 0.0,
                click_through: true,
            }
        );
    }

    #[test]
    fn intro_stays_full_when_cursor_is_inside_at_expiry() {
        let st = initial_state(0, true, false);
        let st = tick(st, INTRO_MS, true);
        assert_eq!(st.mode, OverlayMode::Full);
    }

    #[test]
    fn hover_dwell_600ms_expands_and_leave_1000ms_collapses() {
        let st = initial_state(0, true, false);
        let st = tick(st, INTRO_MS, false);
        assert_eq!(st.mode, OverlayMode::Mini);

        // Brief sweep across the mini pill resets hover timer without flashing.
        let st = tick(st, 4_000, true);
        let st = tick(st, 4_500, true);
        assert_eq!(st.mode, OverlayMode::Mini);
        let st = tick(st, 4_550, false);
        assert_eq!(st.hover_since_ms, None);

        // Sustained 600ms hover expands to Full.
        let st = tick(st, 5_000, true);
        let st = tick(st, 5_599, true);
        assert_eq!(st.mode, OverlayMode::Mini);
        let st = tick(st, 5_600, true);
        assert_eq!(st.mode, OverlayMode::Full);

        // Leaving briefly and re-entering cancels collapse.
        let st = tick(st, 6_000, false);
        let st = tick(st, 6_900, false);
        assert_eq!(st.mode, OverlayMode::Full);
        let st = tick(st, 6_950, true);
        assert_eq!(st.leave_since_ms, None);

        // Leaving for full 1000ms collapses back to Mini.
        let st = tick(st, 7_000, false);
        let st = tick(st, 7_999, false);
        assert_eq!(st.mode, OverlayMode::Full);
        let st = tick(st, 8_000, false);
        assert_eq!(st.mode, OverlayMode::Mini);
    }

    #[test]
    fn try_hide_enforces_remote_input_guard_and_tray_requirement() {
        let st = show(initial_state(0, true, false), 1_000);

        // Remote input within 1.5s blocks hide.
        let (same, outcome) = try_hide(st, 2_000, Some(501), true);
        assert_eq!(outcome, HideOutcome::BlockedRemoteActive);
        assert_eq!(same.mode, OverlayMode::Full);

        // Boundary: 1499ms is still blocked, 1500ms is allowed.
        let (_, outcome) = try_hide(st, 2_000, Some(501), false);
        assert_eq!(outcome, HideOutcome::BlockedRemoteActive);

        // No tray blocks hide once remote input guard has elapsed.
        let (same, outcome) = try_hide(st, 2_000, Some(500), false);
        assert_eq!(outcome, HideOutcome::BlockedNoTray);
        assert_eq!(same.mode, OverlayMode::Full);

        // Allowed when tray is available and remote input is absent or >= 1.5s old.
        let (hidden, outcome) = try_hide(st, 2_000, Some(500), true);
        assert_eq!(outcome, HideOutcome::Hidden);
        assert_eq!(hidden.mode, OverlayMode::Hidden);

        // Ticking while hidden keeps it hidden even if cursor is inside.
        assert_eq!(tick(hidden, 5_000, true).mode, OverlayMode::Hidden);

        // Explicit show brings it back as Full; new session resets to Intro.
        let shown = show(hidden, 5_100);
        assert_eq!(shown.mode, OverlayMode::Full);
        let restarted = on_new_session(hidden, 6_000);
        assert_eq!(restarted.mode, OverlayMode::Intro);
    }

    #[test]
    fn apply_setting_preserves_intro_and_toggles_mini_hidden() {
        let intro = initial_state(0, true, false);
        let intro_off = apply_setting(intro, false);
        assert_eq!(intro_off.mode, OverlayMode::Intro);
        assert!(!intro_off.show_setting);
        // Once intro finishes, it hides instead of shrinking to mini.
        assert_eq!(tick(intro_off, INTRO_MS, false).mode, OverlayMode::Hidden);

        // Turning off while in Mini or Full hides immediately.
        let mini = tick(intro, INTRO_MS, false);
        assert_eq!(mini.mode, OverlayMode::Mini);
        let hidden = apply_setting(mini, false);
        assert_eq!(hidden.mode, OverlayMode::Hidden);

        // Turning back on restores Mini.
        let restored = apply_setting(hidden, true);
        assert_eq!(restored.mode, OverlayMode::Mini);
        assert!(restored.show_setting);
    }

    #[test]
    fn default_anchor_expands_leftward_in_right_third() {
        let anchor = default_anchor(PRIMARY);
        assert_eq!(anchor.y, TOP_GAP);
        assert_eq!(expand_align(anchor, PRIMARY), OverlayAlign::Right);

        let mini = bounds_for(anchor, PRIMARY, MINI_W, MINI_H);
        let full = bounds_for(anchor, PRIMARY, 480, FULL_H);

        assert_eq!(mini.right(), PRIMARY.width - RIGHT_MARGIN);
        assert_eq!(full.right(), mini.right());
        assert!(full.x < mini.x);
        assert_eq!(full.width, 480);
    }

    #[test]
    fn edge_snap_40px_and_round_trip_alignment() {
        // Drag near left edge (within 40px) snaps to Left.
        let left_drag = Rect {
            x: 35,
            y: 20,
            width: 480,
            height: FULL_H,
        };
        let left_anchor = anchor_from_bounds(left_drag, PRIMARY, true);
        assert_eq!(left_anchor.side, OverlaySide::Left);
        assert_eq!(left_anchor.y, TOP_GAP);
        assert_eq!(expand_align(left_anchor, PRIMARY), OverlayAlign::Left);
        let snapped_full = bounds_for(left_anchor, PRIMARY, 480, FULL_H);
        assert_eq!(snapped_full.x, 0);
        assert_eq!(snapped_full.y, TOP_GAP);

        // Drag near right edge (within 40px) snaps to Right.
        let right_drag = Rect {
            x: PRIMARY.width - 480 - 25,
            y: 120,
            width: 480,
            height: FULL_H,
        };
        let right_anchor = anchor_from_bounds(right_drag, PRIMARY, true);
        assert_eq!(right_anchor.side, OverlaySide::Right);
        assert_eq!(right_anchor.y, 120);
        assert_eq!(expand_align(right_anchor, PRIMARY), OverlayAlign::Right);
        let snapped_right = bounds_for(right_anchor, PRIMARY, 480, FULL_H);
        assert_eq!(snapped_right.right(), PRIMARY.width);

        // Unsnapped drag in right third round-trips with zero drift.
        let free_right = Rect {
            x: 1_100,
            y: 200,
            width: 480,
            height: FULL_H,
        };
        let free_anchor = anchor_from_bounds(free_right, PRIMARY, true);
        assert_eq!(free_anchor.side, OverlaySide::Center);
        assert_eq!(expand_align(free_anchor, PRIMARY), OverlayAlign::Right);
        assert_eq!(bounds_for(free_anchor, PRIMARY, 480, FULL_H), free_right);

        // Unsnapped drag in middle third expands symmetrically.
        let free_mid = Rect {
            x: 720,
            y: 200,
            width: 480,
            height: FULL_H,
        };
        let mid_anchor = anchor_from_bounds(free_mid, PRIMARY, true);
        assert_eq!(expand_align(mid_anchor, PRIMARY), OverlayAlign::Center);
        assert_eq!(bounds_for(mid_anchor, PRIMARY, 480, FULL_H), free_mid);
    }

    #[test]
    fn restore_anchor_resets_when_display_changes() {
        let secondary = Rect {
            x: 1920,
            y: 0,
            width: 2560,
            height: 1400,
        };
        let saved_anchor = OverlayAnchor {
            cx: 2400,
            y: 80,
            side: OverlaySide::Center,
        };
        let saved = SavedOverlayPos::from_anchor(saved_anchor, secondary);

        // Display still attached -> restored.
        assert_eq!(
            restore_anchor(Some(saved), &[PRIMARY, secondary], PRIMARY),
            saved_anchor
        );

        // Display unplugged or resized -> resets to default_anchor(PRIMARY).
        assert_eq!(
            restore_anchor(Some(saved), &[PRIMARY], PRIMARY),
            default_anchor(PRIMARY)
        );
        assert_eq!(
            restore_anchor(None, &[PRIMARY, secondary], PRIMARY),
            default_anchor(PRIMARY)
        );
    }

    #[test]
    fn format_elapsed_hms_formats_zero_minutes_and_hours() {
        assert_eq!(format_elapsed_hms(0), "00:00:00");
        assert_eq!(format_elapsed_hms(999), "00:00:00");
        assert_eq!(format_elapsed_hms(1_000), "00:00:01");
        assert_eq!(format_elapsed_hms(754_000), "00:12:34");
        assert_eq!(format_elapsed_hms(3_661_000), "01:01:01");
        assert_eq!(format_elapsed_hms(360_000_000), "100:00:00");
    }

    #[test]
    fn try_hide_blocks_during_intro_and_preserves_user_hidden_across_sessions() {
        let intro = initial_state(0, true, false);
        let (same, outcome) = try_hide(intro, 1_000, None, true);
        assert_eq!(outcome, HideOutcome::BlockedIntro);
        assert_eq!(same.mode, OverlayMode::Intro);
        assert!(!same.user_hidden);

        // Once in Full, try_hide succeeds and marks user_hidden.
        let full = show(intro, 3_500);
        let (hidden, outcome) = try_hide(full, 4_000, None, true);
        assert_eq!(outcome, HideOutcome::Hidden);
        assert_eq!(hidden.mode, OverlayMode::Hidden);
        assert!(hidden.user_hidden);

        // New session runs mandatory 3s Intro, then returns to Hidden (not Mini).
        let restarted = on_new_session(hidden, 5_000);
        assert_eq!(restarted.mode, OverlayMode::Intro);
        assert!(restarted.user_hidden);
        let after_intro = tick(restarted, 5_000 + INTRO_MS, false);
        assert_eq!(after_intro.mode, OverlayMode::Hidden);

        // If cursor is inside at Intro expiry, stays Full until cursor leaves for LEAVE_MS,
        // then transitions to Hidden when user_hidden or !show_setting.
        let held_full = tick(restarted, 5_000 + INTRO_MS, true);
        assert_eq!(held_full.mode, OverlayMode::Full);
        let leaving = tick(held_full, 9_000, false);
        assert_eq!(leaving.mode, OverlayMode::Full);
        let collapsed = tick(leaving, 9_000 + LEAVE_MS, false);
        assert_eq!(collapsed.mode, OverlayMode::Hidden);

        // Explicit show() clears user_hidden so leaving returns to Mini.
        let shown = show(collapsed, 11_000);
        assert!(!shown.user_hidden);
        let leaving = tick(shown, 12_000, false);
        assert_eq!(
            tick(leaving, 12_000 + LEAVE_MS, false).mode,
            OverlayMode::Mini
        );

        // apply_setting(..., true) also clears user_hidden.
        let (hidden_again, _) = try_hide(shown, 14_000, None, true);
        assert!(hidden_again.user_hidden);
        let reenabled = apply_setting(hidden_again, true);
        assert!(!reenabled.user_hidden);
        assert_eq!(reenabled.mode, OverlayMode::Mini);
    }

    #[test]
    fn narrow_work_area_and_oversized_bounds_are_clamped_safely() {
        let narrow = Rect {
            x: 100,
            y: 50,
            width: 300,
            height: 200,
        };
        let anchor = default_anchor(narrow);
        let rect = bounds_for(anchor, narrow, 760, 400);
        assert_eq!(rect.width, 300);
        assert_eq!(rect.height, 200);
        assert_eq!(rect.x, 100);
        assert_eq!(rect.y, 50);

        // Oversized or negative dragged bounds never produce inverted snapping or overflow.
        let oversized = Rect {
            x: 100,
            y: 50,
            width: 600,
            height: 300,
        };
        let a = anchor_from_bounds(oversized, narrow, true);
        assert_eq!(a.side, OverlaySide::Left);
        assert!(a.cx >= narrow.x && a.cx <= narrow.right());

        let negative = Rect {
            x: 120,
            y: 60,
            width: -50,
            height: -20,
        };
        let b = anchor_from_bounds(negative, narrow, false);
        assert!(b.cx >= narrow.x && b.cx <= narrow.right());
        assert!(b.y >= narrow.y && b.y <= narrow.bottom());
    }
}
