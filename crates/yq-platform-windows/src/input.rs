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
    GetMessageExtraInfo, WM_CHAR, WM_DEADCHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP,
    WM_NCMBUTTONDBLCLK, WM_NCMBUTTONDOWN, WM_NCMBUTTONUP, WM_NCMOUSEMOVE, WM_NCRBUTTONDBLCLK,
    WM_NCRBUTTONDOWN, WM_NCRBUTTONUP, WM_NCXBUTTONDBLCLK, WM_NCXBUTTONDOWN, WM_NCXBUTTONUP,
    WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSCHAR, WM_SYSDEADCHAR, WM_SYSKEYDOWN,
    WM_SYSKEYUP, WM_XBUTTONDBLCLK, WM_XBUTTONDOWN, WM_XBUTTONUP, XBUTTON1, XBUTTON2,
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
/// read; [`held_after`] applies the steps.
fn plan(event: &InputKind, pressed: &Pressed) -> Vec<(INPUT, Applied)> {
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
                mouse_event(*x, *y, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE, 0),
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
                mouse_event(*x, *y, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | flag, data),
                Applied::Button {
                    button: *button,
                    down: *down,
                },
            )]
        }
        InputKind::Wheel { dx, dy, x, y } => {
            let mut out = vec![(
                mouse_event(*x, *y, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE, 0),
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
            out.extend(text.encode_utf16().flat_map(|unit| {
                [
                    (unicode_event(unit, false), Applied::UnicodeDown(unit)),
                    (unicode_event(unit, true), Applied::UnicodeUp),
                ]
            }));
            out
        }
        // 开关本身不注入任何东西；注入器在 inject 里记下模式。
        InputKind::PointerMode { .. } => Vec::new(),
        // A delta that arrived after relative mode had ended.
        InputKind::MouseRel { .. } => Vec::new(),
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

    /// Sends a plan and then brings the record in line with what the
    /// system actually inserted. A partial send also updates the record —
    /// what was not inserted stays held — and is still reported as an
    /// error.
    fn apply(&mut self, planned: Vec<(INPUT, Applied)>) -> Result<(), PlatformError> {
        let events: Vec<INPUT> = planned.iter().map(|(input, _)| *input).collect();
        let inserted = match send_all(&events) {
            Ok(inserted) => inserted,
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
        // 相对模式下指针不落绝对坐标。
        if self.pressed.relative
            && let Some(planned) = plan_relative(event)
        {
            return self.apply(planned);
        }
        let planned = plan(event, &self.pressed);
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

    /// The events one input event turns into, without their record steps.
    fn plan(event: &InputKind, held: &Pressed) -> Vec<INPUT> {
        super::plan(event, held)
            .into_iter()
            .map(|(input, _)| input)
            .collect()
    }

    /// The record as if every event `event` plans for had been inserted.
    fn sent(event: &InputKind, held: &Pressed) -> Pressed {
        let planned = super::plan(event, held);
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
    }

    /// A `Text` batch whose send stopped between the down and the up of a
    /// pair leaves that unit recorded, and the next `release_all` lifts
    /// exactly it; a complete pair records nothing.
    #[test]
    fn a_text_batch_cut_mid_pair_leaves_the_unit_pending_and_release_all_lifts_it() {
        let held0 = Pressed::default();
        // 中 is one UTF-16 unit: one down/up pair.
        let planned = super::plan(&InputKind::Text("中".into()), &held0);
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
        let planned = super::plan(&InputKind::Text("中".into()), &held0);
        // The send stopped between the down and the up: 中 stays pending.
        let held = held_after(&held0, &planned, 1);
        // The next Text plans the pending unit's lift before its own pair.
        let next = super::plan(&InputKind::Text("a".into()), &held);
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
        let next = super::plan(&InputKind::Text("a".into()), &held);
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
        let planned = super::plan(&down, &held0);
        assert_eq!(held_after(&held0, &planned, 0).buttons, 0);
        assert_eq!(held_after(&held0, &planned, 1).buttons, 1);
        let held = held_after(&held0, &planned, 1);
        let up = InputKind::MouseButton {
            button: MouseButton::Left,
            down: false,
            x: 0,
            y: 0,
        };
        let planned = super::plan(&up, &held);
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
}
