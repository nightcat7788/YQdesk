//! Real input for the controlled machine: [`InputKind`] events become
//! `SendInput` calls, and a controller window can drop that same input
//! before it reaches winit.
//!
//! Every event this module injects carries [`YQ_INJECT_TAG`] in
//! `dwExtraInfo`, so anything on this machine — a low-level hook, a
//! subclassed window — can tell YQdesk's input from a human's with
//! [`is_injected`]. One [`InputKind`] turns into:
//!
//! - `KeyDown`/`KeyUp`: one scancode event each (`KEYEVENTF_SCANCODE`,
//!   `KEYEVENTF_EXTENDEDKEY` added for extended keys).
//! - `MouseMove`: one absolute move (`MOUSEEVENTF_MOVE |
//!   MOUSEEVENTF_ABSOLUTE`).
//! - `MouseButton`: a single event that moves the cursor to the event's
//!   own position and presses or releases the button, so a click always
//!   lands on the pixel it was sent for.
//! - `Wheel`: the absolute move first, then one vertical event for `dy`
//!   and one horizontal for `dx` (skipped when zero); `mouseData` carries
//!   the raw signed delta, a multiple of the wheel delta (120).
//! - `PointerMode`: injects nothing; the injector remembers the mode, and
//!   while it is on no absolute position reaches `SendInput`.
//! - `MouseRel`: one relative move (`MOUSEEVENTF_MOVE` without
//!   `MOUSEEVENTF_ABSOLUTE`) while the mode is on; dropped when it is off.
//! - `Text`: a down/up pair of `KEYEVENTF_UNICODE` events per UTF-16
//!   unit; surrogate pairs come through unchanged, an empty string sends
//!   nothing.
//! - `ReleaseAll`: what `InputInjector::release_all` does.
//!
//! The planners are pure data: they only read the record of what is held,
//! and `SendInput` is the only call that talks to the system. A key or
//! button is forgotten as held only once its releasing event was actually
//! inserted; a press that was not inserted is never remembered. The same
//! holds for a `Text` pair's Unicode key-down: a send that stopped between
//! the down and the up leaves the unit recorded as pending, for the next
//! [`InputInjector::release_all`] to lift — and the next `Text` event
//! lifts it before its own pairs, so the slot never forgets a unit it is
//! about to replace. [`InputInjector::release_all`] reports a partial send
//! as an error and
//! keeps every release that did not go through in the record, so the next
//! `release_all` plans exactly what the machine is still holding and the
//! caller's retry can actually recover.
//!
//! `release_all` plans one lift per key and button it remembers as down,
//! then sweeps the eight modifier keys (left/right ctrl, shift and alt,
//! both windows keys) whether or not it remembers them: lifting a key
//! that is not down has no side effect, and an injector rebuilt
//! mid-session starts with an empty record, so the sweep is what
//! guarantees the session never leaves a key stuck down.
//!
//! Known limitation (UIPI): while the foreground window belongs to an
//! elevated process (a UAC prompt, an administrator program), `SendInput`
//! is not allowed to inject and `inject` fails with
//! [`PlatformError::Other`]. Reaching those windows would take a system
//! service (design 3.1); callers just count the failures.
//!
//! Absolute coordinates are wire-normalized: 0..65535 over the captured
//! picture. An injector built with a display rectangle
//! ([`SendInputInjector::with_display`]) maps them in two pure steps —
//! [`map_absolute`] onto the chosen display's physical rectangle, then
//! [`normalize_desktop`] over the whole virtual desktop — and flags the
//! move `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`. Scaling never
//! takes part: virtual-desktop coordinates are physical pixels, so mixed
//! DPI is right by construction (the process is PER_MONITOR_AWARE_V2,
//! `dpi.rs` sets it at startup). An injector built without a rectangle
//! behaves exactly as before: `MOUSEEVENTF_ABSOLUTE` alone, over the
//! primary monitor. The rectangle lives in a [`DisplayMap`] the switch
//! path shares with the injector, so a display switch moves the mapping
//! without replacing the injector.
//!
//! [`InjectedInputFilter`] is the controller side of the tag. On a
//! same-machine session the controlled machine is this one, and an
//! injected click on the stream window would be captured, sent back and
//! injected again a few milliseconds later — a click storm. winit and
//! Slint events do not expose `dwExtraInfo`, so the drop happens in the
//! window procedure: the filter subclasses the window (subclass id
//! 0x5951_0002) and, for the thirty-six [`INPUT_MESSAGES`], returns 0
//! without calling the window's own procedure whenever
//! `GetMessageExtraInfo` carries the tag. That is all of them: the eight
//! keyboard messages; the fifteen client mouse messages, including the
//! double-click forms (`WM_LBUTTONDBLCLK` and friends — a `CS_DBLCLKS`
//! window turns two quick tagged clicks into one tagged double click,
//! which winit would hand the app as a double click) and the wheels; and
//! the thirteen non-client mouse messages (`WM_NCLBUTTONDOWN` and
//! friends — a tagged click on the window's frame or title bar would
//! otherwise reach `DefWindowProc` and start a system move/size loop on
//! the controller's own window). Every other message, and every window
//! without the filter, proceeds as before, so other programs on this
//! machine still receive what the controlled side injects. On a
//! two-machine session the filter is inert by construction: the
//! controller's window never sees tagged input. Install it on the
//! window's own thread and drop it there too ([`SendInputInjector`]
//! itself has no thread restriction). The filter only recognizes this
//! crate's tag: input injected by other remote desktop software carries
//! a different `dwExtraInfo` and reaches the window as usual.

use std::mem::size_of;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, MOUSE_EVENT_FLAGS,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN,
    MOUSEEVENTF_XUP, MOUSEINPUT, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageExtraInfo, GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WM_CHAR, WM_DEADCHAR, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP,
    WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN,
    WM_NCLBUTTONUP, WM_NCMBUTTONDBLCLK, WM_NCMBUTTONDOWN, WM_NCMBUTTONUP, WM_NCMOUSEMOVE,
    WM_NCRBUTTONDBLCLK, WM_NCRBUTTONDOWN, WM_NCRBUTTONUP, WM_NCXBUTTONDBLCLK, WM_NCXBUTTONDOWN,
    WM_NCXBUTTONUP, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSCHAR, WM_SYSDEADCHAR,
    WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDBLCLK, WM_XBUTTONDOWN, WM_XBUTTONUP, XBUTTON1, XBUTTON2,
};

use yq_core::platform::InputInjector;
use yq_core::platform::PlatformError;
use yq_core::protocol::{InputKind, MouseButton};

/// Every event YQdesk injects carries this value in `dwExtraInfo`.
pub const YQ_INJECT_TAG: usize = 0x5951_4B31;

/// The subclass id the window filter installs under.
const FILTER_SUBCLASS_ID: usize = 0x5951_0002;

/// Events per `SendInput` call.
const SEND_CHUNK: usize = 32;

/// Minimum interval between routine `OpenInputDesktop` / `SetThreadDesktop`
/// checks on the input path; a `SendInput == 0` failure triggers an immediate
/// sync + single retry regardless of this throttle.
const DESKTOP_SYNC_INTERVAL: Duration = Duration::from_millis(100);

/// The eight modifier keys `release_all` lifts whether or not it remembers
/// them as down: (scan code, extended).
const MODIFIER_SWEEP: [(u16, bool); 8] = [
    (0x1D, false), // left ctrl
    (0x1D, true),  // right ctrl
    (0x2A, false), // left shift
    (0x36, false), // right shift
    (0x38, false), // left alt
    (0x38, true),  // right alt
    (0x5B, true),  // left windows
    (0x5C, true),  // right windows
];

/// The messages that hand a window its user input, all 36 of them: the
/// eight keyboard messages; the fifteen client mouse messages (moves,
/// button presses and releases, their double-click forms, the wheels);
/// and the thirteen non-client mouse messages. The window filter drops a
/// tagged event on every one of these.
pub const INPUT_MESSAGES: [u32; 36] = [
    WM_KEYDOWN,
    WM_KEYUP,
    WM_SYSKEYDOWN,
    WM_SYSKEYUP,
    WM_CHAR,
    WM_SYSCHAR,
    WM_DEADCHAR,
    WM_SYSDEADCHAR,
    WM_MOUSEMOVE,
    WM_LBUTTONDOWN,
    WM_LBUTTONUP,
    WM_RBUTTONDOWN,
    WM_RBUTTONUP,
    WM_MBUTTONDOWN,
    WM_MBUTTONUP,
    WM_XBUTTONDOWN,
    WM_XBUTTONUP,
    WM_MOUSEWHEEL,
    WM_MOUSEHWHEEL,
    WM_LBUTTONDBLCLK,
    WM_RBUTTONDBLCLK,
    WM_MBUTTONDBLCLK,
    WM_XBUTTONDBLCLK,
    WM_NCMOUSEMOVE,
    WM_NCLBUTTONDOWN,
    WM_NCLBUTTONUP,
    WM_NCRBUTTONDOWN,
    WM_NCRBUTTONUP,
    WM_NCMBUTTONDOWN,
    WM_NCMBUTTONUP,
    WM_NCXBUTTONDOWN,
    WM_NCXBUTTONUP,
    WM_NCLBUTTONDBLCLK,
    WM_NCRBUTTONDBLCLK,
    WM_NCMBUTTONDBLCLK,
    WM_NCXBUTTONDBLCLK,
];

pub fn is_injected(extra_info: usize) -> bool {
    extra_info == YQ_INJECT_TAG
}

pub fn is_input_message(msg: u32) -> bool {
    INPUT_MESSAGES.contains(&msg)
}

/// One display's rectangle in the virtual desktop's physical pixels:
/// `x`/`y` is the top-left corner, `width`/`height` the current mode's
/// size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// The system's virtual-desktop bounds — the rectangle that
/// `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` coordinates are
/// normalized over, as `GetSystemMetrics` reports it (`SM_XVIRTUALSCREEN`,
/// `SM_YVIRTUALSCREEN`, `SM_CXVIRTUALSCREEN`, `SM_CYVIRTUALSCREEN`), in
/// physical pixels (the process is PER_MONITOR_AWARE_V2 from startup; see
/// the `dpi` module).
///
/// This, not the union of the enumerated displays, is the desktop the
/// mapping must be fed: `enumerate_displays` walks one capture adapter's
/// outputs, and on a machine where any monitor is driven by another adapter
/// — an iGPU+dGPU laptop, monitors split across two cards, an
/// indirect-display driver — that union is smaller than the real desktop.
/// Normalizing over it compresses the coordinates into a sub-rectangle and
/// Windows re-stretches them over the whole desktop, so every click beyond
/// the union lands proportionally short of where it was aimed (Task 10's
/// review SF-1, ruling R-2C-9: the metrics win wherever they differ from
/// the enumeration's union). `None` when the metrics read no desktop —
/// the caller keeps the enumeration's union as the fallback.
pub fn virtual_desktop_bounds() -> Option<DisplayRect> {
    // SAFETY: metric queries take no pointers and cannot fail unsafely;
    // the four reads are independent user32 calls.
    let (x, y, width, height) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    if width <= 0 || height <= 0 {
        return None;
    }
    Some(DisplayRect {
        x,
        y,
        width,
        height,
    })
}

/// Step one of the mapping, pure and headless-testable: the wire's
/// picture-normalized (0..65535)² onto the chosen display's rectangle, in
/// virtual-desktop pixel coordinates. 0 is the rectangle's top-left corner
/// and 65535 its bottom-right pixel, inclusive — never past the
/// rectangle. Scaling never takes part (virtual-desktop coordinates are
/// physical pixels, so mixed DPI is right by construction); a rectangle
/// with no extent has no pixel to land on, so the result clamps to
/// `(x, y)`.
pub fn map_absolute(nx: u16, ny: u16, display: DisplayRect) -> (i32, i32) {
    if display.width <= 0 || display.height <= 0 {
        return (display.x, display.y);
    }
    let vx = map_axis(u32::from(nx), display.width, display.x);
    let vy = map_axis(u32::from(ny), display.height, display.y);
    (vx, vy)
}

/// One axis of [`map_absolute`]: `n` of 0..65535 onto
/// `origin..origin + span - 1`, rounded to the nearest pixel. The corner
/// values are exact: 0 keeps the origin, 65535 lands on the last pixel.
///
/// Rounding convention: the added half (32 768) rounds a half up, so one
/// residue class in 65 535 — `n × (span − 1) ≡ 32 767 (mod 65 535)` — lands
/// one pixel above where round-to-nearest would put it. Sub-pixel by
/// definition, and [`normalize_axis`] uses the same convention on the way
/// back, so the round trip holds (Task 10's review N-1 records the
/// convention; the exact-nearest form, if ever needed, doubles first:
/// `((n × (span − 1) × 2 + 65 535) / (2 × 65 535))`).
fn map_axis(n: u32, span: i32, origin: i32) -> i32 {
    debug_assert!(span > 0);
    let span = u64::from(span as u32);
    origin + ((u64::from(n) * (span - 1) + 32_768) / 65_535) as i32
}

/// Step two of the mapping, pure: virtual-desktop pixels onto the
/// desktop-normalized (u16, u16) that `MOUSEEVENTF_VIRTUALDESK`'s
/// coordinates mean. The inverse of [`map_absolute`] over the desktop's
/// own rectangle. Pixels outside the desktop clamp into 0..65535; a
/// desktop with no extent returns (0, 0).
pub fn normalize_desktop(vx: i32, vy: i32, desktop: DisplayRect) -> (u16, u16) {
    if desktop.width <= 0 || desktop.height <= 0 {
        return (0, 0);
    }
    let nx = normalize_axis(i64::from(vx), desktop.width, desktop.x);
    let ny = normalize_axis(i64::from(vy), desktop.height, desktop.y);
    (nx, ny)
}

/// One axis of [`normalize_desktop`]: the pixel `p = v - origin`, clamped
/// into `0..span - 1`, scaled to 0..65535, rounded to the nearest value.
/// A one-pixel (or degenerate) axis has only its pixel 0, so it reads 0.
fn normalize_axis(v: i64, span: i32, origin: i32) -> u16 {
    debug_assert!(span > 0);
    let span = i64::from(span);
    if span <= 1 {
        return 0;
    }
    let p = (v - i64::from(origin)).clamp(0, span - 1);
    ((p * 65_535 + (span - 1) / 2) / (span - 1)) as u16
}

/// What the injector remembers as held down.
#[derive(Default, Clone)]
struct Pressed {
    /// Keys held, in press order: (scan code, extended).
    keys: Vec<(u16, bool)>,
    /// One bit per `MouseButton` value.
    buttons: u8,
    /// The controller asked for relative pointer mode.
    relative: bool,
    /// The Unicode unit whose key-down was inserted but whose key-up was
    /// not: the pending half of a cut-off `Text` pair, lifted by
    /// [`release_all_plan`]. A complete pair leaves this empty.
    unicode_down: Option<u16>,
}

/// What inserting one planned event does to the held record. The plan is
/// pure data; only [`held_after`] turns these steps into record changes.
#[derive(Clone, Copy)]
enum Applied {
    /// The event does not touch the record (moves, wheel, the sweep).
    None,
    /// The event presses this key.
    Hold((u16, bool)),
    /// The event releases this key.
    Lift((u16, bool)),
    /// The event presses or releases this mouse button.
    Button { button: MouseButton, down: bool },
    /// The event is a Unicode key-down: its unit is recorded as pending
    /// until its key-up was inserted.
    UnicodeDown(u16),
    /// The event is the pending unit's Unicode key-up.
    UnicodeUp,
}

fn key_event(scan: u16, extended: bool, up: bool) -> INPUT {
    let mut flags = KEYEVENTF_SCANCODE;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: YQ_INJECT_TAG,
            },
        },
    }
}

fn unicode_event(unit: u16, up: bool) -> INPUT {
    let flags = if up {
        KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
    } else {
        KEYEVENTF_UNICODE
    };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: unit,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: YQ_INJECT_TAG,
            },
        },
    }
}

fn mouse_event(x: u16, y: u16, flags: MOUSE_EVENT_FLAGS, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: i32::from(x),
                dy: i32::from(y),
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: YQ_INJECT_TAG,
            },
        },
    }
}

/// One positional absolute event. Without a mapping (`None`) this is
/// exactly the pre-multi-display byte: the wire's raw coordinates with
/// `MOUSEEVENTF_ABSOLUTE` alone, which Windows normalizes over the primary
/// monitor. With a mapping the wire's picture-normalized coordinates map
/// onto the chosen display's rectangle ([`map_absolute`]), then onto the
/// desktop-normalized pair `MOUSEEVENTF_VIRTUALDESK` means
/// ([`normalize_desktop`]) — scaling never takes part, so mixed DPI is
/// right by construction.
fn absolute_move(
    x: u16,
    y: u16,
    extra: MOUSE_EVENT_FLAGS,
    data: u32,
    display: Option<(DisplayRect, DisplayRect)>,
) -> INPUT {
    match display {
        None => mouse_event(x, y, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | extra, data),
        Some((rect, desktop)) => {
            let (vx, vy) = map_absolute(x, y, rect);
            let (nx, ny) = normalize_desktop(vx, vy, desktop);
            mouse_event(
                nx,
                ny,
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | extra,
                data,
            )
        }
    }
}

fn button_event(button: MouseButton, down: bool) -> INPUT {
    let (flag, data) = match (button, down) {
        (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
        (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (MouseButton::X1, true) => (MOUSEEVENTF_XDOWN, u32::from(XBUTTON1)),
        (MouseButton::X1, false) => (MOUSEEVENTF_XUP, u32::from(XBUTTON1)),
        (MouseButton::X2, true) => (MOUSEEVENTF_XDOWN, u32::from(XBUTTON2)),
        (MouseButton::X2, false) => (MOUSEEVENTF_XUP, u32::from(XBUTTON2)),
    };
    mouse_event(0, 0, flag, data)
}

/// The events one input event turns into, each with the step that says
/// what inserting it does to the held record. Pure: `pressed` is only
/// read; [`held_after`] applies the steps. `display` is the injector's
/// absolute-coordinate mapping (`None` = today's primary-monitor bytes);
/// only the three positional absolute events consult it.
fn plan(
    event: &InputKind,
    pressed: &Pressed,
    display: Option<(DisplayRect, DisplayRect)>,
) -> Vec<(INPUT, Applied)> {
    match event {
        InputKind::KeyDown { scan, extended } => {
            vec![(
                key_event(*scan, *extended, false),
                Applied::Hold((*scan, *extended)),
            )]
        }
        InputKind::KeyUp { scan, extended } => {
            vec![(
                key_event(*scan, *extended, true),
                Applied::Lift((*scan, *extended)),
            )]
        }
        InputKind::MouseMove { x, y } => {
            vec![(
                absolute_move(*x, *y, MOUSE_EVENT_FLAGS(0), 0, display),
                Applied::None,
            )]
        }
        InputKind::MouseButton { button, down, x, y } => {
            let (flag, data) = match (*button, *down) {
                (MouseButton::X1, true) => (MOUSEEVENTF_XDOWN, u32::from(XBUTTON1)),
                (MouseButton::X1, false) => (MOUSEEVENTF_XUP, u32::from(XBUTTON1)),
                (MouseButton::X2, true) => (MOUSEEVENTF_XDOWN, u32::from(XBUTTON2)),
                (MouseButton::X2, false) => (MOUSEEVENTF_XUP, u32::from(XBUTTON2)),
                (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
                (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
                (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
                (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
                (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
                (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            };
            vec![(
                absolute_move(*x, *y, flag, data, display),
                Applied::Button {
                    button: *button,
                    down: *down,
                },
            )]
        }
        InputKind::Wheel { dx, dy, x, y } => {
            let mut out = vec![(
                absolute_move(*x, *y, MOUSE_EVENT_FLAGS(0), 0, display),
                Applied::None,
            )];
            if *dy != 0 {
                out.push((
                    mouse_event(*x, *y, MOUSEEVENTF_WHEEL, i32::from(*dy) as u32),
                    Applied::None,
                ));
            }
            if *dx != 0 {
                out.push((
                    mouse_event(*x, *y, MOUSEEVENTF_HWHEEL, i32::from(*dx) as u32),
                    Applied::None,
                ));
            }
            out
        }
        InputKind::Text(text) => {
            // A `Text` planned while a previous pair's unit is still pending
            // lifts that unit first: its key-down was inserted, its key-up
            // never was, and this plan's own pairs would overwrite the slot
            // and leave it stuck down.
            let mut out = Vec::new();
            if let Some(unit) = pressed.unicode_down {
                out.push((unicode_event(unit, true), Applied::UnicodeUp));
            }
            for seg in crate::input_guard::split_text_for_injection(text) {
                match seg {
                    crate::input_guard::TextSegment::Text(chunk) => {
                        out.extend(chunk.encode_utf16().flat_map(|unit| {
                            [
                                (unicode_event(unit, false), Applied::UnicodeDown(unit)),
                                (unicode_event(unit, true), Applied::UnicodeUp),
                            ]
                        }));
                    }
                    crate::input_guard::TextSegment::Newline => {
                        // Emit a real Enter scancode pair instead of KEYEVENTF_UNICODE('\n')
                        // so chat apps and Win32 editors never swallow multiline breaks.
                        out.push((
                            key_event(crate::input_guard::SCANCODE_ENTER, false, false),
                            Applied::None,
                        ));
                        out.push((
                            key_event(crate::input_guard::SCANCODE_ENTER, false, true),
                            Applied::None,
                        ));
                    }
                }
            }
            out
        }
        // 开关本身不注入任何东西；注入器在 inject 里记下模式。
        InputKind::PointerMode { .. } => Vec::new(),
        // A delta that arrived after relative mode had ended.
        InputKind::MouseRel { .. } => Vec::new(),
        // Gamepad state is dispatched by `WinGamepadInjector` via `GamepadInjector`.
        InputKind::GamepadState { .. } => Vec::new(),
        InputKind::ReleaseAll => release_all_plan(pressed),
    }
}

/// What an event becomes while the pointer is in relative mode; `None`
/// for the events that are the same in both modes. Pure, like [`plan`]:
/// the steps only say what an inserted event changes, and [`held_after`]
/// applies them.
fn plan_relative(event: &InputKind) -> Option<Vec<(INPUT, Applied)>> {
    match event {
        InputKind::MouseRel { dx, dy } => Some(vec![(relative_event(*dx, *dy), Applied::None)]),
        // The remote pointer is wherever the game put it: buttons come
        // without a position, and the button mark is the same as in
        // absolute mode.
        InputKind::MouseButton { button, down, .. } => Some(vec![(
            button_event(*button, *down),
            Applied::Button {
                button: *button,
                down: *down,
            },
        )]),
        InputKind::Wheel { dx, dy, .. } => {
            let mut out = Vec::new();
            if *dy != 0 {
                out.push((
                    mouse_event(0, 0, MOUSEEVENTF_WHEEL, i32::from(*dy) as u32),
                    Applied::None,
                ));
            }
            if *dx != 0 {
                out.push((
                    mouse_event(0, 0, MOUSEEVENTF_HWHEEL, i32::from(*dx) as u32),
                    Applied::None,
                ));
            }
            Some(out)
        }
        InputKind::MouseMove { .. } => Some(Vec::new()),
        _ => None,
    }
}

/// A relative move of `dx`/`dy` pixels: no absolute flag.
fn relative_event(dx: i16, dy: i16) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: i32::from(dx),
                dy: i32::from(dy),
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE,
                time: 0,
                dwExtraInfo: YQ_INJECT_TAG,
            },
        },
    }
}

/// The plan `release_all` sends: one lift per key and button remembered as
/// held, the pending Unicode unit of a cut-off `Text` pair, then the
/// eight-modifier sweep. The sweep events carry no record step — they are
/// planned unconditionally, so a `release_all` whose send failed partway
/// replans exactly what did not go through, plus the sweep. Pure: `pressed`
/// is only read.
fn release_all_plan(pressed: &Pressed) -> Vec<(INPUT, Applied)> {
    let mut out: Vec<(INPUT, Applied)> = pressed
        .keys
        .iter()
        .map(|(scan, extended)| {
            (
                key_event(*scan, *extended, true),
                Applied::Lift((*scan, *extended)),
            )
        })
        .collect();
    if let Some(unit) = pressed.unicode_down {
        out.push((unicode_event(unit, true), Applied::UnicodeUp));
    }
    for button in [
        MouseButton::Left,
        MouseButton::Right,
        MouseButton::Middle,
        MouseButton::X1,
        MouseButton::X2,
    ] {
        let bit = 1u8 << (button as u8);
        if pressed.buttons & bit != 0 {
            out.push((
                button_event(button, false),
                Applied::Button {
                    button,
                    down: false,
                },
            ));
        }
    }
    out.extend(
        MODIFIER_SWEEP
            .iter()
            .map(|(scan, extended)| (key_event(*scan, *extended, true), Applied::None)),
    );
    out
}

/// Given the record before a send, the plan and how many of the plan's
/// events were actually inserted, the record that matches reality:
/// inserted presses are remembered, inserted lifts are forgotten, and
/// every key or button whose releasing event was not inserted stays held,
/// so the next `release_all` plans it again. Pure: no system calls.
fn held_after(pressed: &Pressed, planned: &[(INPUT, Applied)], inserted: usize) -> Pressed {
    let mut held = pressed.clone();
    for (_, step) in planned.iter().take(inserted.min(planned.len())) {
        match *step {
            Applied::None => {}
            Applied::Hold(key) => {
                if !held.keys.contains(&key) {
                    held.keys.push(key);
                }
            }
            Applied::Lift(key) => held.keys.retain(|held_key| *held_key != key),
            Applied::Button { button, down } => {
                let bit = 1u8 << (button as u8);
                if down {
                    held.buttons |= bit;
                } else {
                    held.buttons &= !bit;
                }
            }
            Applied::UnicodeDown(unit) => held.unicode_down = Some(unit),
            Applied::UnicodeUp => held.unicode_down = None,
        }
    }
    held
}

/// Sends the events in chunks of [`SEND_CHUNK`] and reports how many the
/// system inserted. `Err` carries that count with the error, because a
/// blocked send can stop anywhere in the plan (an elevated foreground
/// window blocks `SendInput` wholesale) and the caller must know how far
/// it got before updating the record.
fn send_all(inputs: &[INPUT]) -> Result<usize, (usize, PlatformError)> {
    let mut inserted = 0usize;
    for chunk in inputs.chunks(SEND_CHUNK) {
        // SAFETY: the slice is made of `INPUT` values built above and the
        // size is the type's own.
        let chunk_inserted = unsafe { SendInput(chunk, size_of::<INPUT>() as i32) };
        let chunk_inserted = usize::try_from(chunk_inserted).unwrap_or(usize::MAX);
        if chunk_inserted != chunk.len() {
            return Err((
                inserted.saturating_add(chunk_inserted),
                PlatformError::Other(format!(
                    "SendInput 只插入了 {chunk_inserted}/{} 个事件",
                    chunk.len()
                )),
            ));
        }
        inserted += chunk_inserted;
    }
    Ok(inserted)
}

/// The mapping the absolute-coordinate steps need, shared between the
/// injector and the display-switch path: inside is the chosen display's
/// rectangle and the whole virtual desktop's bounding rectangle, both
/// from [`enumerate_displays`](crate::media::enumerate_displays). Empty =
/// the injector works exactly as before, over the primary monitor. A
/// display switch replaces the contents, and the next absolute event uses
/// the new rectangle — the injector itself never changes.
#[derive(Clone, Default)]
pub struct DisplayMap(Arc<Mutex<Option<(DisplayRect, DisplayRect)>>>);

impl DisplayMap {
    /// Replaces the contents on a display switch.
    pub fn set(&self, display: DisplayRect, desktop: DisplayRect) {
        let mut slot = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *slot = Some((display, desktop));
    }

    /// The current mapping, if one was set.
    fn current(&self) -> Option<(DisplayRect, DisplayRect)> {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Turns `InputKind` values into real keyboard and mouse input.
pub struct SendInputInjector {
    pressed: Pressed,
    /// The absolute-coordinate mapping; empty = today's primary-monitor
    /// behavior, byte for byte.
    display: DisplayMap,
    /// Timestamp of the last routine input-desktop sync.
    last_desktop_sync: Option<Instant>,
    /// Deterministic paste barrier waited on before injecting `Ctrl+V`.
    clipboard_barrier: Arc<crate::input_guard::ClipboardCommitBarrier>,
    /// Isolates forgotten host `Caps Lock` while typing on `Winlogon`.
    lock_caps_guard: crate::input_guard::LockScreenCapsGuard,
}

impl Default for SendInputInjector {
    fn default() -> Self {
        Self::new()
    }
}

/// Returns true when `event` presses `V` (`0x2F`) while Ctrl (`0x1D`) is held
/// and Alt (`0x38`) is not held.
fn is_ctrl_v_trigger(pressed: &Pressed, event: &InputKind) -> bool {
    let InputKind::KeyDown {
        scan: crate::input_guard::SCANCODE_V,
        extended: false,
    } = event
    else {
        return false;
    };
    let has_ctrl = pressed
        .keys
        .iter()
        .any(|(scan, _)| *scan == crate::input_guard::SCANCODE_CTRL);
    let has_alt = pressed
        .keys
        .iter()
        .any(|(scan, _)| *scan == crate::input_guard::SCANCODE_ALT);
    has_ctrl && !has_alt
}

/// Returns true when `event` presses Delete (`0x53`) while at least one Ctrl
/// (`0x1D`) and one Alt (`0x38`) key are currently held in `pressed`.
fn is_ctrl_alt_del_trigger(pressed: &Pressed, event: &InputKind) -> bool {
    let InputKind::KeyDown { scan: 0x53, .. } = event else {
        return false;
    };
    let has_ctrl = pressed.keys.iter().any(|(scan, _)| *scan == 0x1D);
    let has_alt = pressed.keys.iter().any(|(scan, _)| *scan == 0x38);
    has_ctrl && has_alt
}

impl SendInputInjector {
    pub fn new() -> Self {
        Self {
            pressed: Pressed::default(),
            display: DisplayMap::default(),
            last_desktop_sync: None,
            clipboard_barrier: crate::input_guard::shared_clipboard_commit_barrier(),
            lock_caps_guard: crate::input_guard::LockScreenCapsGuard::default(),
        }
    }

    /// Builds the injector on a mapping cell the caller keeps: the app's
    /// display-switch path holds the same cell and replaces its contents
    /// on a switch, so the mapping follows the chosen display without
    /// replacing the injector.
    pub fn from_map(display: DisplayMap) -> Self {
        Self {
            pressed: Pressed::default(),
            display,
            last_desktop_sync: None,
            clipboard_barrier: crate::input_guard::shared_clipboard_commit_barrier(),
            lock_caps_guard: crate::input_guard::LockScreenCapsGuard::default(),
        }
    }

    fn sync_desktop_if_due(&mut self, force: bool) {
        let due = force
            || self
                .last_desktop_sync
                .is_none_or(|at| at.elapsed() >= DESKTOP_SYNC_INTERVAL);
        if due {
            let _ = crate::desktop_switch::sync_thread_to_input_desktop();
            self.last_desktop_sync = Some(Instant::now());
        }
    }

    /// Sends a plan and then brings the record in line with what the
    /// system actually inserted. A partial send also updates the record —
    /// what was not inserted stays held — and is still reported as an
    /// error.
    fn apply(&mut self, planned: Vec<(INPUT, Applied)>) -> Result<(), PlatformError> {
        if planned.is_empty() {
            return Ok(());
        }
        self.sync_desktop_if_due(false);
        let events: Vec<INPUT> = planned.iter().map(|(input, _)| *input).collect();
        let inserted = match send_all(&events) {
            Ok(inserted) => inserted,
            Err((0, _)) => {
                // `SendInput` inserted zero events: the input desktop may have
                // just switched to UAC/Winlogon inside the 100 ms throttle
                // window. Force an immediate desktop sync and retry once.
                self.sync_desktop_if_due(true);
                match send_all(&events) {
                    Ok(inserted) => inserted,
                    Err((inserted, error)) => {
                        self.pressed = held_after(&self.pressed, &planned, inserted);
                        return Err(error);
                    }
                }
            }
            Err((inserted, error)) => {
                self.pressed = held_after(&self.pressed, &planned, inserted);
                return Err(error);
            }
        };
        self.pressed = held_after(&self.pressed, &planned, inserted);
        Ok(())
    }
}

impl InputInjector for SendInputInjector {
    fn inject(&mut self, event: &InputKind) -> Result<(), PlatformError> {
        // 开关本身不注入任何东西：注入器先记下模式，再照常规划。
        if let InputKind::PointerMode { relative } = event {
            self.pressed.relative = *relative;
        }
        // `SendInput` cannot synthesize Secure Attention Sequence (`Ctrl+Alt+Del`);
        // invoke `sas.dll!SendSAS(FALSE)` when running in SYSTEM service mode.
        if is_ctrl_alt_del_trigger(&self.pressed, event) {
            let invoked = crate::desktop_switch::try_send_sas();
            tracing::debug!(invoked, "Ctrl+Alt+Del detected; attempted SendSAS(FALSE)");
        }
        // Deterministic clipboard paste barrier: wait briefly for any in-flight
        // incoming clipboard sync to commit to Win32 before injecting `Ctrl+V`.
        if is_ctrl_v_trigger(&self.pressed, event) {
            self.clipboard_barrier.await_ready(
                crate::input_guard::CLIPBOARD_BARRIER_MAX_WAIT,
                crate::input_guard::CLIPBOARD_BARRIER_SETTLE,
            );
        }
        // Refresh observed desktop before checking Winlogon so the first key
        // after unlocking does not observe stale Winlogon and invert Caps Lock.
        self.sync_desktop_if_due(false);
        // Isolate forgotten host Caps Lock on Winlogon lock-screen password boxes.
        let is_winlogon =
            crate::desktop_switch::last_observed_desktop().eq_ignore_ascii_case("Winlogon");
        let prepend_clear_caps = self.lock_caps_guard.should_clear_caps_lock(
            is_winlogon,
            event,
            if is_winlogon {
                crate::input_guard::is_caps_lock_toggled()
            } else {
                false
            },
        );
        // 相对模式下指针不落绝对坐标。
        if self.pressed.relative
            && let Some(planned) = plan_relative(event)
        {
            return self.apply(planned);
        }
        let mut planned = plan(event, &self.pressed, self.display.current());
        if prepend_clear_caps {
            let mut with_caps = Vec::with_capacity(planned.len() + 2);
            with_caps.push((
                key_event(crate::input_guard::SCANCODE_CAPS_LOCK, false, false),
                Applied::None,
            ));
            with_caps.push((
                key_event(crate::input_guard::SCANCODE_CAPS_LOCK, false, true),
                Applied::None,
            ));
            with_caps.extend(planned);
            planned = with_caps;
        }
        self.apply(planned)
    }

    fn release_all(&mut self) -> Result<(), PlatformError> {
        let planned = release_all_plan(&self.pressed);
        self.apply(planned)
    }
}

fn is_tagged(extra_info: LPARAM) -> bool {
    extra_info.0 as usize == YQ_INJECT_TAG
}

unsafe extern "system" fn filter_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid_subclass: usize,
    _ref_data: usize,
) -> LRESULT {
    // SAFETY: two argument-only calls of the APIs this proc exists to join.
    unsafe {
        if is_input_message(msg) && is_tagged(GetMessageExtraInfo()) {
            return LRESULT(0);
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// Keeps a window from receiving input that YQdesk injected.
pub struct InjectedInputFilter {
    hwnd: HWND,
}

impl InjectedInputFilter {
    /// Installs the filter on raw Win32 window handle `hwnd_raw` (`isize`
    /// from `RawWindowHandle::Win32`). Call it on the window's thread.
    pub fn install(hwnd_raw: isize) -> Result<Self, PlatformError> {
        let hwnd = HWND(hwnd_raw as *mut core::ffi::c_void);
        // SAFETY: the caller runs this on the window's thread and passes a
        // live window it owns.
        let installed =
            unsafe { SetWindowSubclass(hwnd, Some(filter_proc), FILTER_SUBCLASS_ID, 0) };
        if !installed.as_bool() {
            // SAFETY: a thread-local read of the last error.
            return Err(PlatformError::Other(format!(
                "SetWindowSubclass 失败（{}）",
                unsafe { GetLastError() }
            )));
        }
        Ok(Self { hwnd })
    }
}

impl Drop for InjectedInputFilter {
    fn drop(&mut self) {
        // SAFETY: dropped on the window's thread while the window lives.
        let removed =
            unsafe { RemoveWindowSubclass(self.hwnd, Some(filter_proc), FILTER_SUBCLASS_ID) };
        if !removed.as_bool() {
            // SAFETY: a thread-local read of the last error.
            let error = unsafe { GetLastError() };
            tracing::warn!(
                "RemoveWindowSubclass failed ({error}): the injected-input filter stays installed \
                 (dropped off the window's thread?)"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyboard(input: &INPUT) -> (u16, u32, usize) {
        assert_eq!(input.r#type, INPUT_KEYBOARD);
        // SAFETY: the test only reads events it knows are keyboard events.
        let ki = unsafe { input.Anonymous.ki };
        (ki.wScan, ki.dwFlags.0, ki.dwExtraInfo)
    }

    fn mouse(input: &INPUT) -> (i32, i32, u32, u32, usize) {
        assert_eq!(input.r#type, INPUT_MOUSE);
        // SAFETY: the test only reads events it knows are mouse events.
        let mi = unsafe { input.Anonymous.mi };
        (mi.dx, mi.dy, mi.dwFlags.0, mi.mouseData, mi.dwExtraInfo)
    }

    /// The events one input event turns into, without their record steps
    /// (the default arm: no display mapping).
    fn plan(event: &InputKind, held: &Pressed) -> Vec<INPUT> {
        super::plan(event, held, None)
            .into_iter()
            .map(|(input, _)| input)
            .collect()
    }

    /// The record as if every event `event` plans for had been inserted.
    fn sent(event: &InputKind, held: &Pressed) -> Pressed {
        let planned = super::plan(event, held, None);
        held_after(held, &planned, planned.len())
    }

    /// The record as if the whole release plan had been inserted.
    fn sent_release_all(held: &Pressed) -> Pressed {
        let planned = release_all_plan(held);
        held_after(held, &planned, planned.len())
    }

    /// The release plan's events, without their record steps.
    fn release_plan(held: &Pressed) -> Vec<INPUT> {
        release_all_plan(held)
            .into_iter()
            .map(|(input, _)| input)
            .collect()
    }

    #[test]
    fn key_events_carry_the_scan_code_the_direction_and_the_tag() {
        let held0 = Pressed::default();
        let down = plan(
            &InputKind::KeyDown {
                scan: 0x1E,
                extended: false,
            },
            &held0,
        );
        let held = sent(
            &InputKind::KeyDown {
                scan: 0x1E,
                extended: false,
            },
            &held0,
        );
        assert!(
            held.keys.contains(&(0x1E, false)),
            "the key was not remembered as down"
        );
        let up = plan(
            &InputKind::KeyUp {
                scan: 0x1E,
                extended: false,
            },
            &held,
        );
        let held = sent(
            &InputKind::KeyUp {
                scan: 0x1E,
                extended: false,
            },
            &held,
        );
        assert!(held.keys.is_empty(), "the key was not forgotten on key up");
        assert_eq!(down.len(), 1);
        assert_eq!(up.len(), 1);
        assert_eq!(keyboard(&down[0]).0, 0x1E);
        assert!(keyboard(&down[0]).1 & KEYEVENTF_SCANCODE.0 != 0);
        assert_eq!(keyboard(&down[0]).1 & KEYEVENTF_KEYUP.0, 0);
        assert!(keyboard(&up[0]).1 & KEYEVENTF_KEYUP.0 != 0);
        assert_eq!(keyboard(&down[0]).2, YQ_INJECT_TAG);
    }

    #[test]
    fn extended_keys_get_the_extended_flag() {
        let held0 = Pressed::default();
        let events = plan(
            &InputKind::KeyDown {
                scan: 0x1D,
                extended: true,
            },
            &held0,
        );
        assert!(keyboard(&events[0]).1 & KEYEVENTF_EXTENDEDKEY.0 != 0);
        let held = sent(
            &InputKind::KeyDown {
                scan: 0x1D,
                extended: true,
            },
            &held0,
        );
        assert_eq!(held.keys, [(0x1D, true)]);
    }

    #[test]
    fn a_click_moves_the_cursor_to_its_own_position_in_one_event() {
        let held0 = Pressed::default();
        let click = InputKind::MouseButton {
            button: MouseButton::Left,
            down: true,
            x: 1000,
            y: 60000,
        };
        let events = plan(&click, &held0);
        assert_eq!(events.len(), 1);
        let (dx, dy, flags, _, tag) = mouse(&events[0]);
        assert_eq!((dx, dy), (1000, 60000));
        assert!(flags & MOUSEEVENTF_MOVE.0 != 0);
        assert!(flags & MOUSEEVENTF_ABSOLUTE.0 != 0);
        assert!(flags & MOUSEEVENTF_LEFTDOWN.0 != 0);
        assert_eq!(tag, YQ_INJECT_TAG);
        let held = sent(&click, &held0);
        assert_eq!(held.buttons, 1);
    }

    #[test]
    fn side_buttons_use_the_x_flags_and_their_number() {
        let held0 = Pressed::default();
        let down_event = InputKind::MouseButton {
            button: MouseButton::X2,
            down: true,
            x: 0,
            y: 0,
        };
        let up_event = InputKind::MouseButton {
            button: MouseButton::X2,
            down: false,
            x: 0,
            y: 0,
        };
        let down = plan(&down_event, &held0);
        let up = plan(&up_event, &held0);
        let held = sent(&down_event, &held0);
        let held = sent(&up_event, &held);
        let (_, _, flags, data, _) = mouse(&down[0]);
        assert!(flags & MOUSEEVENTF_XDOWN.0 != 0);
        assert_eq!(data, u32::from(XBUTTON2));
        assert!(mouse(&up[0]).2 & MOUSEEVENTF_XUP.0 != 0);
        assert_eq!(held.buttons, 0);
    }

    #[test]
    fn wheel_notches_are_signed_120ths_after_a_move() {
        let events = plan(
            &InputKind::Wheel {
                dx: -120,
                dy: -240,
                x: 5,
                y: 7,
            },
            &Pressed::default(),
        );
        assert_eq!(events.len(), 3);
        let (dx, dy, _, _, _) = mouse(&events[0]);
        assert_eq!((dx, dy), (5, 7));
        let (_, _, wheel_flags, wheel_data, _) = mouse(&events[1]);
        assert!(wheel_flags & MOUSEEVENTF_WHEEL.0 != 0);
        assert_eq!(wheel_data, (-240i32) as u32);
        let (_, _, hwheel_flags, hwheel_data, _) = mouse(&events[2]);
        assert!(hwheel_flags & MOUSEEVENTF_HWHEEL.0 != 0);
        assert_eq!(hwheel_data, (-120i32) as u32);
    }

    #[test]
    fn text_becomes_a_down_up_pair_per_utf16_unit() {
        let held0 = Pressed::default();
        let events = plan(&InputKind::Text("中a".into()), &held0);
        assert_eq!(events.len(), 4);
        for pair in events.chunks(2) {
            let down = keyboard(&pair[0]);
            let up = keyboard(&pair[1]);
            assert_eq!(down.0, up.0);
            assert!(down.1 & KEYEVENTF_UNICODE.0 != 0);
            assert_eq!(down.1 & KEYEVENTF_KEYUP.0, 0);
            assert!(up.1 & KEYEVENTF_KEYUP.0 != 0);
        }
        assert_eq!(keyboard(&events[0]).0, '中' as u16);
        // A surrogate pair: two units, four events.
        let events = plan(&InputKind::Text("\u{1D11E}".into()), &held0);
        assert_eq!(events.len(), 4);
        assert_eq!(keyboard(&events[0]).0, 0xD834);
        assert_eq!(keyboard(&events[2]).0, 0xDD1E);
        // Text changes nothing in the held-key record.
        let held = sent(&InputKind::Text("中a".into()), &held0);
        assert!(held.keys.is_empty());
        assert!(plan(&InputKind::Text(String::new()), &held0).is_empty());

        // Multiline text splits CRLF/LF into real Enter scancode pairs (`0x1C`)
        // between Unicode chunks so editors/chat boxes preserve line breaks.
        let ml = plan(&InputKind::Text("你好\r\n世界\n".into()), &held0);
        assert_eq!(ml.len(), 12);
        // "你" (0..2), "好" (2..4), Enter down/up (4..6)
        let (enter_scan, enter_down_flags, _) = keyboard(&ml[4]);
        let (enter_scan_up, enter_up_flags, _) = keyboard(&ml[5]);
        assert_eq!(enter_scan, crate::input_guard::SCANCODE_ENTER);
        assert_eq!(enter_scan_up, crate::input_guard::SCANCODE_ENTER);
        assert!(enter_down_flags & KEYEVENTF_SCANCODE.0 != 0);
        assert_eq!(enter_down_flags & KEYEVENTF_UNICODE.0, 0);
        assert!(enter_up_flags & KEYEVENTF_KEYUP.0 != 0);

        // Ctrl+V trigger detection matches LCtrl/RCtrl + V and ignores Ctrl+Alt+V.
        let mut with_ctrl = Pressed::default();
        with_ctrl.keys.push((0x1D, false));
        assert!(is_ctrl_v_trigger(
            &with_ctrl,
            &InputKind::KeyDown {
                scan: 0x2F,
                extended: false
            }
        ));
        with_ctrl.keys.push((0x38, false));
        assert!(!is_ctrl_v_trigger(
            &with_ctrl,
            &InputKind::KeyDown {
                scan: 0x2F,
                extended: false
            }
        ));
    }

    /// A `Text` batch whose send stopped between the down and the up of a
    /// pair leaves that unit recorded, and the next `release_all` lifts
    /// exactly it; a complete pair records nothing.
    #[test]
    fn a_text_batch_cut_mid_pair_leaves_the_unit_pending_and_release_all_lifts_it() {
        let held0 = Pressed::default();
        // 中 is one UTF-16 unit: one down/up pair.
        let planned = super::plan(&InputKind::Text("中".into()), &held0, None);
        assert_eq!(planned.len(), 2);
        // The down was inserted, the up was not: the unit stays recorded,
        // or nothing could ever lift it again.
        let held = held_after(&held0, &planned, 1);
        assert_eq!(held.unicode_down, Some('中' as u16));
        // A complete pair records nothing.
        assert_eq!(held_after(&held0, &planned, 2).unicode_down, None);
        // Cut mid pair again: the release plan lifts exactly the pending
        // unit, with the Unicode key-up flags, before the modifier sweep.
        let held = held_after(&held0, &planned, 1);
        let release = release_all_plan(&held);
        assert_eq!(release.len(), 1 + MODIFIER_SWEEP.len());
        let (scan, flags, _) = keyboard(&release[0].0);
        assert_eq!(scan, '中' as u16);
        assert!(flags & KEYEVENTF_UNICODE.0 != 0);
        assert!(flags & KEYEVENTF_KEYUP.0 != 0);
        // Once the release went through, nothing is pending and only the
        // sweep is left.
        let held = held_after(&held, &release, release.len());
        assert_eq!(held.unicode_down, None);
        assert_eq!(release_all_plan(&held).len(), MODIFIER_SWEEP.len());
        // A release whose send stopped before the lift keeps the unit.
        let held = held_after(&held0, &planned, 1);
        let release = release_all_plan(&held);
        let held = held_after(&held, &release, 0);
        assert_eq!(held.unicode_down, Some('中' as u16));
    }

    /// A `Text` planned while a previous pair's unit is still pending plans
    /// that unit's lift first: its key-down was inserted and its key-up
    /// never was, and the new pairs would otherwise overwrite the slot and
    /// leave it stuck down.
    #[test]
    fn a_text_planned_over_a_pending_unit_lifts_it_first() {
        let held0 = Pressed::default();
        let planned = super::plan(&InputKind::Text("中".into()), &held0, None);
        // The send stopped between the down and the up: 中 stays pending.
        let held = held_after(&held0, &planned, 1);
        // The next Text plans the pending unit's lift before its own pair.
        let next = super::plan(&InputKind::Text("a".into()), &held, None);
        assert_eq!(next.len(), 3);
        let (scan, flags, _) = keyboard(&next[0].0);
        assert_eq!(scan, '中' as u16);
        assert!(flags & KEYEVENTF_UNICODE.0 != 0);
        assert!(flags & KEYEVENTF_KEYUP.0 != 0);
        // Fully inserted: the pending unit was lifted and the complete new
        // pair records nothing.
        let held = held_after(&held, &next, next.len());
        assert_eq!(held.unicode_down, None);
        // The new send stops after the lift and its own down: the slot then
        // holds the new unit alone.
        let held = held_after(&held0, &planned, 1);
        let next = super::plan(&InputKind::Text("a".into()), &held, None);
        let held = held_after(&held, &next, 2);
        assert_eq!(held.unicode_down, Some('a' as u16));
    }

    #[test]
    fn release_all_lifts_what_is_down_and_sweeps_the_modifiers() {
        let mut held = Pressed::default();
        for event in [
            InputKind::KeyDown {
                scan: 0x1E,
                extended: false,
            },
            InputKind::KeyDown {
                scan: 0x2A,
                extended: false,
            },
            InputKind::MouseButton {
                button: MouseButton::Left,
                down: true,
                x: 0,
                y: 0,
            },
            InputKind::MouseButton {
                button: MouseButton::X1,
                down: true,
                x: 0,
                y: 0,
            },
        ] {
            held = sent(&event, &held);
        }
        let events = release_plan(&held);
        let keys: Vec<(u16, bool, bool)> = events
            .iter()
            .filter(|input| input.r#type == INPUT_KEYBOARD)
            .map(|input| {
                let (scan, flags, _) = keyboard(input);
                (
                    scan,
                    flags & KEYEVENTF_EXTENDEDKEY.0 != 0,
                    flags & KEYEVENTF_KEYUP.0 != 0,
                )
            })
            .collect();
        assert!(
            keys.contains(&(0x1E, false, true)),
            "A was not lifted: {keys:?}"
        );
        assert!(keys.contains(&(0x2A, false, true)), "Shift was not lifted");
        assert!(
            keys.iter().all(|(_, _, up)| *up),
            "release_all sent a key down"
        );
        // The two held keys plus the sweep over eight modifiers.
        assert_eq!(keys.len(), 2 + MODIFIER_SWEEP.len());
        let mouse_ups = events
            .iter()
            .filter(|input| input.r#type == INPUT_MOUSE)
            .count();
        assert_eq!(mouse_ups, 2);
        // Once everything went through, nothing is held.
        let held = sent_release_all(&held);
        assert!(held.keys.is_empty());
        assert_eq!(held.buttons, 0);
        // Once more: only the sweep is left.
        assert_eq!(release_plan(&held).len(), MODIFIER_SWEEP.len());
    }

    #[test]
    fn a_release_all_event_lifts_what_the_stream_had_down() {
        let held0 = Pressed::default();
        let held = sent(
            &InputKind::KeyDown {
                scan: 0x1E,
                extended: false,
            },
            &held0,
        );
        let events = plan(&InputKind::ReleaseAll, &held);
        assert_eq!(events.len(), 1 + MODIFIER_SWEEP.len());
        let held = sent(&InputKind::ReleaseAll, &held);
        assert!(held.keys.is_empty());
    }

    #[test]
    fn the_tag_is_recognized_and_the_message_list_is_the_input_set() {
        assert!(is_injected(YQ_INJECT_TAG));
        assert!(!is_injected(0));
        assert!(!is_injected(YQ_INJECT_TAG ^ 1));
        assert_eq!(INPUT_MESSAGES.len(), 36);
        let mut sorted = INPUT_MESSAGES;
        sorted.sort_unstable();
        assert!(
            sorted.windows(2).all(|pair| pair[0] != pair[1]),
            "the message list has a duplicate"
        );
        for msg in [
            WM_KEYDOWN,
            WM_SYSKEYDOWN,
            WM_CHAR,
            WM_MOUSEMOVE,
            WM_MOUSEWHEEL,
            WM_MOUSEHWHEEL,
            WM_XBUTTONUP,
            WM_LBUTTONDBLCLK,
            WM_XBUTTONDBLCLK,
            WM_NCMOUSEMOVE,
            WM_NCLBUTTONDOWN,
            WM_NCXBUTTONUP,
            WM_NCLBUTTONDBLCLK,
        ] {
            assert!(INPUT_MESSAGES.contains(&msg), "{msg} is missing");
        }
        assert!(is_tagged(LPARAM(YQ_INJECT_TAG as isize)));
        assert!(!is_tagged(LPARAM(0)));
    }

    #[test]
    fn a_partial_insert_keeps_the_releases_it_did_not_send() {
        let mut held = Pressed::default();
        for scan in [0x1Eu16, 0x1F, 0x20] {
            held = sent(
                &InputKind::KeyDown {
                    scan,
                    extended: false,
                },
                &held,
            );
        }
        assert_eq!(
            held.keys.len(),
            3,
            "the three presses were not all remembered"
        );
        // Three lifts plus the unconditional modifier sweep.
        let planned = release_all_plan(&held);
        assert_eq!(planned.len(), 3 + MODIFIER_SWEEP.len());
        // The sender reports one event inserted: that key was lifted, the
        // other two are still held.
        let held = held_after(&held, &planned, 1);
        assert_eq!(held.keys, [(0x1F, false), (0x20, false)]);
        // The next release plans exactly what is still held, plus the sweep.
        let again = release_plan(&held);
        assert_eq!(again.len(), 2 + MODIFIER_SWEEP.len());
        let lifted: Vec<u16> = again[..2].iter().map(|input| keyboard(input).0).collect();
        assert_eq!(lifted, [0x1F, 0x20]);
        assert!(
            again[..2]
                .iter()
                .all(|input| keyboard(input).1 & KEYEVENTF_KEYUP.0 != 0)
        );
    }

    #[test]
    fn presses_and_lifts_take_effect_only_once_they_were_inserted() {
        let held0 = Pressed::default();
        // A press the system did not insert is not remembered as held;
        // an inserted one is.
        let planned = super::plan(
            &InputKind::KeyDown {
                scan: 0x1E,
                extended: false,
            },
            &held0,
            None,
        );
        assert!(held_after(&held0, &planned, 0).keys.is_empty());
        let held = held_after(&held0, &planned, 1);
        assert_eq!(held.keys, [(0x1E, false)]);
        // A lift that was not inserted leaves the key held; an inserted
        // one forgets it.
        let planned = super::plan(
            &InputKind::KeyUp {
                scan: 0x1E,
                extended: false,
            },
            &held,
            None,
        );
        assert_eq!(held_after(&held, &planned, 0).keys, [(0x1E, false)]);
        assert!(held_after(&held, &planned, 1).keys.is_empty());
        // Mouse buttons share the one event for the move and the press or
        // release; the record only changes when that event was inserted.
        let down = InputKind::MouseButton {
            button: MouseButton::Left,
            down: true,
            x: 0,
            y: 0,
        };
        let planned = super::plan(&down, &held0, None);
        assert_eq!(held_after(&held0, &planned, 0).buttons, 0);
        assert_eq!(held_after(&held0, &planned, 1).buttons, 1);
        let held = held_after(&held0, &planned, 1);
        let up = InputKind::MouseButton {
            button: MouseButton::Left,
            down: false,
            x: 0,
            y: 0,
        };
        let planned = super::plan(&up, &held, None);
        assert_eq!(held_after(&held, &planned, 0).buttons, 1);
        assert_eq!(held_after(&held, &planned, 1).buttons, 0);
    }

    /// The events one input event turns into while the pointer is in
    /// relative mode, without their record steps.
    fn relative_plan(event: &InputKind) -> Vec<INPUT> {
        plan_relative(event)
            .unwrap()
            .into_iter()
            .map(|(input, _)| input)
            .collect()
    }

    #[test]
    fn relative_mode_moves_by_deltas_and_drops_positions() {
        let held0 = Pressed::default();
        // The switch injects nothing; the injector records the mode itself
        // before planning, so this test plans the relative events directly.
        assert!(plan(&InputKind::PointerMode { relative: true }, &held0).is_empty());
        let events = relative_plan(&InputKind::MouseRel { dx: 7, dy: -3 });
        assert_eq!(
            mouse(&events[0]),
            (7, -3, MOUSEEVENTF_MOVE.0, 0, YQ_INJECT_TAG)
        );
        // A click carries no position, so the remote pointer stays where it
        // is, and the record of held buttons still follows the insertion.
        let click = InputKind::MouseButton {
            button: MouseButton::Left,
            down: true,
            x: 40000,
            y: 40000,
        };
        let events = relative_plan(&click);
        assert_eq!(
            mouse(&events[0]),
            (0, 0, MOUSEEVENTF_LEFTDOWN.0, 0, YQ_INJECT_TAG)
        );
        let planned = plan_relative(&click).unwrap();
        assert_eq!(held_after(&held0, &planned, 1).buttons, 1);
        // Absolute moves are dropped, and so is a late delta once the mode
        // is off.
        assert!(relative_plan(&InputKind::MouseMove { x: 1, y: 1 }).is_empty());
        assert!(plan(&InputKind::PointerMode { relative: false }, &held0).is_empty());
        assert!(plan(&InputKind::MouseRel { dx: 1, dy: 1 }, &held0).is_empty());
    }

    /// The brief's synthetic geometry: the primary 3072×1920 at 150 % on
    /// (0,0), the secondary 1920×1080 at 100 % on (3072,0), the desktop
    /// 4992×1920. Scaling never takes part — virtual-desktop coordinates
    /// are physical pixels, so mixed DPI is right by construction.
    #[test]
    fn mixed_dpi_geometry_maps_onto_the_chosen_rectangle() {
        let secondary = DisplayRect {
            x: 3072,
            y: 0,
            width: 1920,
            height: 1080,
        };
        // The picture's origin is the secondary's top-left corner.
        assert_eq!(map_absolute(0, 0, secondary), (3072, 0));
        // 65535 is the secondary's bottom-right pixel, inclusive — never
        // past the rectangle.
        assert_eq!(map_absolute(65535, 65535, secondary), (4991, 1079));
        // A middle value lands inside the rectangle.
        let (vx, vy) = map_absolute(32767, 16383, secondary);
        assert!(
            (3072..=4991).contains(&vx) && (0..=1079).contains(&vy),
            "({vx}, {vy}) landed outside the secondary's rectangle"
        );
    }

    /// A display left of the primary — a negative origin — maps onto its own
    /// rectangle and round-trips through the desktop normalization. The one
    /// geometry where a sign regression would pass every positive-origin
    /// test green (Task 10's review SF-2; real left-of-primary desktops stay
    /// on the formal-measurement list, but the math is pure and pinned
    /// here).
    #[test]
    fn a_negative_origin_display_maps_and_round_trips() {
        // Primary 3072×1920 at (0,0); secondary 1920×1080 at (-1920, 0).
        let secondary = DisplayRect {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let desktop = DisplayRect {
            x: -1920,
            y: 0,
            width: 4992,
            height: 1920,
        };
        // The picture's origin is the secondary's corner — a negative pixel.
        assert_eq!(map_absolute(0, 0, secondary), (-1920, 0));
        // 65535 is its bottom-right pixel, inclusive: x lands on -1.
        assert_eq!(map_absolute(65535, 65535, secondary), (-1, 1079));
        // The desktop normalization (origin −1920) brings the corner back.
        assert_eq!(normalize_desktop(-1920, 0, desktop), (0, 0));
        let (nx, ny) = normalize_desktop(-1, 1079, desktop);
        assert_eq!(
            map_absolute(nx, ny, desktop),
            (-1, 1079),
            "the negative corner round-trips through the desktop normalization"
        );
    }

    /// The desktop's normalization and [`map_absolute`] are exact inverses:
    /// the secondary's bottom-right corner sits on the desktop's right
    /// edge, so its x normalizes to the top of the range, and feeding the
    /// normalized pair back through `map_absolute` over the desktop
    /// recovers the corner pixel.
    #[test]
    fn normalize_desktop_round_trips_the_display_corner() {
        let desktop = DisplayRect {
            x: 0,
            y: 0,
            width: 4992,
            height: 1920,
        };
        let (nx, ny) = normalize_desktop(4991, 1079, desktop);
        assert!(
            u32::from(nx) * 10 > 9 * 65535,
            "the desktop's right edge must normalize near the top of the range, got {nx}"
        );
        assert!(ny > 0, "the corner's y must stay inside 0..65535, got {ny}");
        assert_eq!(map_absolute(nx, ny, desktop), (4991, 1079));
    }

    /// Degenerate rectangles clamp (`map_absolute` to the rect's origin,
    /// `normalize_desktop` to (0, 0)); desktop pixels outside the desktop
    /// clamp into 0..65535; the rect's own corner never overflows.
    #[test]
    fn coordinates_clamp_inside_the_rect() {
        // A rect with no extent has no pixel to land on: the origin.
        let degenerate = DisplayRect {
            x: 40,
            y: 60,
            width: 0,
            height: 0,
        };
        assert_eq!(map_absolute(65535, 65535, degenerate), (40, 60));
        assert_eq!(map_absolute(0, 0, degenerate), (40, 60));
        let degenerate_w = DisplayRect {
            x: 40,
            y: 60,
            width: -5,
            height: 800,
        };
        assert_eq!(map_absolute(12345, 4321, degenerate_w), (40, 60));
        // The desktop's own corner: 65535 lands on the last pixel,
        // inclusive, never past it.
        let desktop = DisplayRect {
            x: 0,
            y: 0,
            width: 4992,
            height: 1920,
        };
        assert_eq!(map_absolute(65535, 65535, desktop), (4991, 1919));
        // Desktop pixels outside the desktop clamp into 0..65535.
        assert_eq!(normalize_desktop(-5, 4992, desktop), (0, 65535));
        assert_eq!(normalize_desktop(0, 0, desktop), (0, 0));
        // A desktop with no extent normalizes to (0, 0).
        let no_desktop = DisplayRect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        };
        assert_eq!(normalize_desktop(100, 100, no_desktop), (0, 0));
    }

    /// The default arm's existence test: constructing it touches no system
    /// call (a build only records an empty record and an empty mapping),
    /// and its absolute moves are exactly today's bytes — the raw wire
    /// coordinates, no `MOUSEEVENTF_VIRTUALDESK`.
    #[test]
    fn no_display_set_keeps_today_behavior() {
        let injector = SendInputInjector::new();
        assert!(injector.display.current().is_none());
        let events = plan(
            &InputKind::MouseMove { x: 1000, y: 60000 },
            &Pressed::default(),
        );
        assert_eq!(
            mouse(&events[0]),
            (
                1000,
                60000,
                MOUSEEVENTF_MOVE.0 | MOUSEEVENTF_ABSOLUTE.0,
                0,
                YQ_INJECT_TAG
            )
        );
    }

    /// An injector planned with a display rectangle maps the absolute
    /// event through both steps and flags the move
    /// `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` (the Produces
    /// block's rectangle arm, pinned at the pure plan layer — nothing is
    /// sent).
    #[test]
    fn a_display_set_plans_virtualdesk_moves() {
        let secondary = DisplayRect {
            x: 3072,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let desktop = DisplayRect {
            x: 0,
            y: 0,
            width: 4992,
            height: 1920,
        };
        let events = super::plan(
            &InputKind::MouseMove { x: 65535, y: 65535 },
            &Pressed::default(),
            Some((secondary, desktop)),
        );
        // (65535, 65535) → the secondary's bottom-right corner (4991,
        // 1079), then normalized over the desktop.
        assert_eq!(
            mouse(&events[0].0),
            (
                65535,
                36848,
                MOUSEEVENTF_MOVE.0 | MOUSEEVENTF_ABSOLUTE.0 | MOUSEEVENTF_VIRTUALDESK.0,
                0,
                YQ_INJECT_TAG
            )
        );
    }

    #[test]
    fn ctrl_alt_del_trigger_requires_ctrl_alt_and_delete_keydown() {
        let mut held = Pressed::default();
        let del_down = InputKind::KeyDown {
            scan: 0x53,
            extended: true,
        };
        assert!(!is_ctrl_alt_del_trigger(&held, &del_down));

        held.keys.push((0x1D, false)); // Left Ctrl
        assert!(!is_ctrl_alt_del_trigger(&held, &del_down));

        held.keys.push((0x38, false)); // Left Alt
        assert!(is_ctrl_alt_del_trigger(&held, &del_down));

        // KeyUp of Delete must not re-trigger SAS.
        assert!(!is_ctrl_alt_del_trigger(
            &held,
            &InputKind::KeyUp {
                scan: 0x53,
                extended: true,
            }
        ));
    }
}
