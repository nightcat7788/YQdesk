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
//!   and one horizontal for `dx` (skipped when zero) — notch multiples as
//!   signed `WHEEL_NOTCH` counts in `mouseData`.
//! - `Text`: a down/up pair of `KEYEVENTF_UNICODE` events per UTF-16
//!   unit; surrogate pairs come through unchanged, an empty string sends
//!   nothing.
//! - `ReleaseAll`: what `InputInjector::release_all` does.
//!
//! `release_all` first lifts every key and mouse button it remembers as
//! down, then sweeps the eight modifier keys (left/right ctrl, shift and
//! alt, both windows keys) whether or not it remembers them: lifting a
//! key that is not down has no side effect, and an injector rebuilt
//! mid-session starts with an empty record, so the sweep is what
//! guarantees the session never leaves a key stuck down.
//!
//! Known limitation (UIPI): while the foreground window belongs to an
//! elevated process (a UAC prompt, an administrator program), `SendInput`
//! is not allowed to inject and `inject` fails with
//! [`PlatformError::Other`]. Reaching those windows would take a system
//! service (design 3.1); callers just count the failures.
//!
//! Absolute coordinates map to the primary monitor only
//! (`MOUSEEVENTF_ABSOLUTE` without `MOUSEEVENTF_VIRTUALDESK`): where
//! events land when the controlled side captures a non-primary display is
//! not guaranteed. Multi-display input is the design's step-2 work
//! (section 8), not done here.
//!
//! [`InjectedInputFilter`] is the controller side of the tag. On a
//! same-machine session the controlled machine is this one, and an
//! injected click on the stream window would be captured, sent back and
//! injected again a few milliseconds later — a click storm. winit and
//! Slint events do not expose `dwExtraInfo`, so the drop happens in the
//! window procedure: the filter subclasses the window (subclass id
//! 0x5951_0002) and, for the nineteen [`INPUT_MESSAGES`], returns 0
//! without calling the window's own procedure whenever
//! `GetMessageExtraInfo` carries the tag; every other message, and every
//! window without the filter, proceeds as before, so other programs on
//! this machine still receive what the controlled side injects. Install
//! it on the window's own thread and drop it there too
//! ([`SendInputInjector`] itself has no thread restriction). The filter
//! only recognizes this crate's tag: input injected by other remote
//! desktop software carries a different `dwExtraInfo` and reaches the
//! window as usual.

use std::mem::size_of;

use windows::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, MOUSE_EVENT_FLAGS,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
    SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageExtraInfo, WM_CHAR, WM_DEADCHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SYSCHAR, WM_SYSDEADCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN,
    WM_XBUTTONUP, XBUTTON1, XBUTTON2,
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

/// The messages that hand a window its user input: eight keyboard, eleven
/// mouse.
pub const INPUT_MESSAGES: [u32; 19] = [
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
];

pub fn is_injected(extra_info: usize) -> bool {
    extra_info == YQ_INJECT_TAG
}

pub fn is_input_message(msg: u32) -> bool {
    INPUT_MESSAGES.contains(&msg)
}

/// What the injector remembers as held down.
#[derive(Default)]
struct Pressed {
    /// Keys held, in press order: (scan code, extended).
    keys: Vec<(u16, bool)>,
    /// One bit per `MouseButton` value.
    buttons: u8,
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

/// The events one input event turns into, and what it changes in `pressed`.
fn plan(event: &InputKind, pressed: &mut Pressed) -> Vec<INPUT> {
    match event {
        InputKind::KeyDown { scan, extended } => {
            let key = (*scan, *extended);
            if !pressed.keys.contains(&key) {
                pressed.keys.push(key);
            }
            vec![key_event(*scan, *extended, false)]
        }
        InputKind::KeyUp { scan, extended } => {
            pressed.keys.retain(|key| *key != (*scan, *extended));
            vec![key_event(*scan, *extended, true)]
        }
        InputKind::MouseMove { x, y } => {
            vec![mouse_event(
                *x,
                *y,
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
                0,
            )]
        }
        InputKind::MouseButton { button, down, x, y } => {
            let bit = 1u8 << (*button as u8);
            if *down {
                pressed.buttons |= bit;
            } else {
                pressed.buttons &= !bit;
            }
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
            vec![mouse_event(
                *x,
                *y,
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | flag,
                data,
            )]
        }
        InputKind::Wheel { dx, dy, x, y } => {
            let mut out = vec![mouse_event(
                *x,
                *y,
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE,
                0,
            )];
            if *dy != 0 {
                out.push(mouse_event(
                    *x,
                    *y,
                    MOUSEEVENTF_WHEEL,
                    i32::from(*dy) as u32,
                ));
            }
            if *dx != 0 {
                out.push(mouse_event(
                    *x,
                    *y,
                    MOUSEEVENTF_HWHEEL,
                    i32::from(*dx) as u32,
                ));
            }
            out
        }
        InputKind::Text(text) => text
            .encode_utf16()
            .flat_map(|unit| [unicode_event(unit, false), unicode_event(unit, true)])
            .collect(),
        InputKind::ReleaseAll => release_all_plan(pressed),
    }
}

/// Lifts every key and button remembered as down, then sweeps the eight
/// modifier keys, and forgets everything.
fn release_all_plan(pressed: &mut Pressed) -> Vec<INPUT> {
    let mut out: Vec<INPUT> = pressed
        .keys
        .drain(..)
        .map(|(scan, extended)| key_event(scan, extended, true))
        .collect();
    for button in [
        MouseButton::Left,
        MouseButton::Right,
        MouseButton::Middle,
        MouseButton::X1,
        MouseButton::X2,
    ] {
        let bit = 1u8 << (button as u8);
        if pressed.buttons & bit != 0 {
            out.push(button_event(button, false));
        }
    }
    pressed.buttons = 0;
    out.extend(
        MODIFIER_SWEEP
            .iter()
            .map(|(scan, extended)| key_event(*scan, *extended, true)),
    );
    out
}

fn send_all(inputs: &[INPUT]) -> Result<(), PlatformError> {
    for chunk in inputs.chunks(SEND_CHUNK) {
        // SAFETY: the slice is made of `INPUT` values built above and the
        // size is the type's own.
        let inserted = unsafe { SendInput(chunk, size_of::<INPUT>() as i32) };
        if usize::try_from(inserted).unwrap_or(usize::MAX) != chunk.len() {
            return Err(PlatformError::Other(format!(
                "SendInput 只插入了 {inserted}/{} 个事件",
                chunk.len()
            )));
        }
    }
    Ok(())
}

/// Turns `InputKind` values into real keyboard and mouse input.
pub struct SendInputInjector {
    pressed: Pressed,
}

impl Default for SendInputInjector {
    fn default() -> Self {
        Self::new()
    }
}

impl SendInputInjector {
    pub fn new() -> Self {
        Self {
            pressed: Pressed::default(),
        }
    }
}

impl InputInjector for SendInputInjector {
    fn inject(&mut self, event: &InputKind) -> Result<(), PlatformError> {
        let inputs = plan(event, &mut self.pressed);
        send_all(&inputs)
    }

    fn release_all(&mut self) -> Result<(), PlatformError> {
        let inputs = release_all_plan(&mut self.pressed);
        send_all(&inputs)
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
    /// Installs the filter on `hwnd`. Call it on the window's thread.
    pub fn install(hwnd: HWND) -> Result<Self, PlatformError> {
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
        let _ = unsafe { RemoveWindowSubclass(self.hwnd, Some(filter_proc), FILTER_SUBCLASS_ID) };
    }
}

/// The stream window's `HWND`, once winit has created the window.
pub fn stream_hwnd(window: &slint::Window) -> Option<HWND> {
    use slint::winit_030::WinitWindowAccessor;
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    window
        .with_winit_window(|winit_window: &slint::winit_030::winit::window::Window| {
            let handle = winit_window.window_handle().ok()?;
            match handle.as_raw() {
                RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut core::ffi::c_void)),
                _ => None,
            }
        })
        .flatten()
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

    fn plan(event: &InputKind, pressed: &mut Pressed) -> Vec<INPUT> {
        super::plan(event, pressed)
    }

    #[test]
    fn key_events_carry_the_scan_code_the_direction_and_the_tag() {
        let mut pressed = Pressed::default();
        let down = plan(
            &InputKind::KeyDown {
                scan: 0x1E,
                extended: false,
            },
            &mut pressed,
        );
        assert!(
            pressed.keys.contains(&(0x1E, false)),
            "the key was not remembered as down"
        );
        let up = plan(
            &InputKind::KeyUp {
                scan: 0x1E,
                extended: false,
            },
            &mut pressed,
        );
        assert!(
            pressed.keys.is_empty(),
            "the key was not forgotten on key up"
        );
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
        let mut pressed = Pressed::default();
        let events = plan(
            &InputKind::KeyDown {
                scan: 0x1D,
                extended: true,
            },
            &mut pressed,
        );
        assert!(keyboard(&events[0]).1 & KEYEVENTF_EXTENDEDKEY.0 != 0);
        assert_eq!(pressed.keys, [(0x1D, true)]);
    }

    #[test]
    fn a_click_moves_the_cursor_to_its_own_position_in_one_event() {
        let mut pressed = Pressed::default();
        let events = plan(
            &InputKind::MouseButton {
                button: MouseButton::Left,
                down: true,
                x: 1000,
                y: 60000,
            },
            &mut pressed,
        );
        assert_eq!(events.len(), 1);
        let (dx, dy, flags, _, tag) = mouse(&events[0]);
        assert_eq!((dx, dy), (1000, 60000));
        assert!(flags & MOUSEEVENTF_MOVE.0 != 0);
        assert!(flags & MOUSEEVENTF_ABSOLUTE.0 != 0);
        assert!(flags & MOUSEEVENTF_LEFTDOWN.0 != 0);
        assert_eq!(tag, YQ_INJECT_TAG);
        assert_eq!(pressed.buttons, 1);
    }

    #[test]
    fn side_buttons_use_the_x_flags_and_their_number() {
        let mut pressed = Pressed::default();
        let down = plan(
            &InputKind::MouseButton {
                button: MouseButton::X2,
                down: true,
                x: 0,
                y: 0,
            },
            &mut pressed,
        );
        let up = plan(
            &InputKind::MouseButton {
                button: MouseButton::X2,
                down: false,
                x: 0,
                y: 0,
            },
            &mut pressed,
        );
        let (_, _, flags, data, _) = mouse(&down[0]);
        assert!(flags & MOUSEEVENTF_XDOWN.0 != 0);
        assert_eq!(data, u32::from(XBUTTON2));
        assert!(mouse(&up[0]).2 & MOUSEEVENTF_XUP.0 != 0);
        assert_eq!(pressed.buttons, 0);
    }

    #[test]
    fn wheel_notches_are_signed_120ths_after_a_move() {
        let mut pressed = Pressed::default();
        let events = plan(
            &InputKind::Wheel {
                dx: -120,
                dy: -240,
                x: 5,
                y: 7,
            },
            &mut pressed,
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
        let mut pressed = Pressed::default();
        let events = plan(&InputKind::Text("中a".into()), &mut pressed);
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
        let events = plan(&InputKind::Text("\u{1D11E}".into()), &mut pressed);
        assert_eq!(events.len(), 4);
        assert_eq!(keyboard(&events[0]).0, 0xD834);
        assert_eq!(keyboard(&events[2]).0, 0xDD1E);
        // Text changes nothing in the held-key record.
        assert!(pressed.keys.is_empty());
        assert!(plan(&InputKind::Text(String::new()), &mut pressed).is_empty());
    }

    #[test]
    fn release_all_lifts_what_is_down_and_sweeps_the_modifiers() {
        let mut pressed = Pressed::default();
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
            plan(&event, &mut pressed);
        }
        let events = release_all_plan(&mut pressed);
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
        assert!(pressed.keys.is_empty());
        assert_eq!(pressed.buttons, 0);
        // Once more: only the sweep is left.
        assert_eq!(release_all_plan(&mut pressed).len(), MODIFIER_SWEEP.len());
    }

    #[test]
    fn a_release_all_event_lifts_what_the_stream_had_down() {
        let mut pressed = Pressed::default();
        plan(
            &InputKind::KeyDown {
                scan: 0x1E,
                extended: false,
            },
            &mut pressed,
        );
        let events = plan(&InputKind::ReleaseAll, &mut pressed);
        assert_eq!(events.len(), 1 + MODIFIER_SWEEP.len());
        assert!(pressed.keys.is_empty());
    }

    #[test]
    fn the_tag_is_recognized_and_the_message_list_is_the_input_set() {
        assert!(is_injected(YQ_INJECT_TAG));
        assert!(!is_injected(0));
        assert!(!is_injected(YQ_INJECT_TAG ^ 1));
        assert_eq!(INPUT_MESSAGES.len(), 19);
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
        ] {
            assert!(INPUT_MESSAGES.contains(&msg), "{msg} is missing");
        }
        assert!(is_tagged(LPARAM(YQ_INJECT_TAG as isize)));
        assert!(!is_tagged(LPARAM(0)));
    }
}
