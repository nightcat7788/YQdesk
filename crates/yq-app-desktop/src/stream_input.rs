//! The stream window's keyboard and mouse capture: what happens in the
//! window becomes an [`InputEvent`] for the session's [`InputSender`].
//!
//! [`Capture`] is a state machine that depends on neither Slint nor winit:
//! the UI layer ([`attach`]) only translates their events into calls on it,
//! so the unit tests run without a window, and the headless UI tests drive
//! it through Slint's own callbacks on the software renderer. The three
//! things only a real window has — the winit event hook, the input method,
//! the injected-input filter on the HWND — belong to the desktop test.
//!
//! Every method that takes `now` expects the caller's
//! `yq_core::clock::monotonic_ns()`, so tests can supply their own clock.
//!
//! # Coordinates
//!
//! The wire carries 0..65535 normalized positions. Slint reports logical
//! pixels relative to the capture surface; they are divided by the capture
//! surface's logical size and scaled by 65535 ([`normalize`]), independent
//! of the monitor's scale factor.
//!
//! # The input method
//!
//! The stream window's picture has no `TextInput`, so winit creates the
//! window with the input method off and Slint only ever turns it on for a
//! `TextInput`; `attach` calls `set_ime_allowed(true)` itself once winit's
//! window exists, and intercepts `Ime::Commit` in the winit hook as `Text`.
//! While a composition is active (`Ime::Preedit`), keys are not forwarded —
//! otherwise every letter of "nihao" would go to the controlled side as a
//! key press once each. This part's real behaviour is only verifiable on a
//! desktop, so there is a send-text bar (Task 11's toolbar entry, moved to
//! its own floating bar by the shell) as the fallback path that does not
//! rely on the input-method hook.
//!
//! # The text entry's focus
//!
//! Keys come from the winit hook, not through Slint's focus, so a focused
//! send-text entry still sees every key first. [`Capture::typing`] is the
//! gate: while it is on, keys, preedit and input-method commits belong to
//! the entry and stay local. Entering typing sends `ReleaseAll` first — a
//! modifier held from before (say, Ctrl kept pressed while clicking into the
//! entry) would otherwise stay stuck on the controlled side, because the key
//! up that ends the typing is the entry's too. The `.slint` binds the
//! entry's focus into the window's `typing` property.
//!
//! # The echo guard
//!
//! The injected-input filter is the real fix against a click storm when
//! controller and controlled share one machine, but it relies on documented
//! system behaviour only a desktop test can confirm. The echo guard adds a
//! layer that touches no system interface: a transition this controller just
//! sent that comes back within [`ECHO_WINDOW_NS`] (25 ms) — the same
//! button's down or up, the same key's up — is dropped, as is a move
//! repeating the last position. A hand cannot click twice within 25 ms and
//! two machines do not echo, so it only acts on the same machine, and it
//! only limits the damage: with the window filter failing, same-machine
//! control stays broken (the moves run away on their own), it just does not
//! click forever. The unit tests pin every case with an explicit clock.
//!
//! # Relative mode
//!
//! Relative mode ("locked pointer", for games) sends a move as the delta
//! of two neighbouring pointer reports, in window logical pixels, and the
//! glue hides the OS cursor and puts it back at the window's centre
//! whenever it comes within [`RECENTER_MARGIN`] of an edge. It is switched
//! from the control center and from the Ctrl+Alt+Shift+R chord (the winit hook
//! asks [`Capture::toggles_relative`] before forwarding the key, so the
//! key itself stays here), and losing the window's focus ends it. Every
//! change of the mode is told to the controlled side as a `PointerMode`
//! event, so its injector knows when to stop using the positions that
//! clicks carry.
//!
//! # Behaviour rules
//!
//! - `Pointer::Cancel` (Slint's "the element lost the pointer") lifts every
//!   button recorded down, one by one: the controlled side tolerates one up
//!   too many, but a missing one leaves the key held forever.
//! - A held key's auto-repeat is not forwarded (a down for a key already
//!   recorded down is dropped): the controlled side repeats a held key by
//!   itself; forwarding would double its repeat rate.
//! - One `Text` event carries at most 1024 bytes, split on character
//!   boundaries; NUL characters are dropped.
//! - `typing(true)` sends `ReleaseAll` and forgets the held keys and
//!   buttons; afterwards `key`, `composition` and `commit_text` do nothing.
//!   `typing(false)` only clears the composition state.
//! - `send_text` is not subject to that gate: the send-text bar hands the
//!   text over on `accepted` while the entry still has the focus (the
//!   `.slint` calls `send-text` first and clears the focus after), and this
//!   is text the user explicitly sent. `commit_text` is the input method's
//!   path and sits behind the gate — while the entry has the focus, the
//!   input method's text stays local.
//! - `focus_lost` sends `ReleaseAll` and clears the held keys, buttons, the
//!   input-method state, `typing`, the wheel remainder and the echo records.
//! - While the About panel is open, keys are suspended: the first key or
//!   input-method event the winit hook sees while it is shown lifts what is
//!   held on the controlled side (`about_opened`) and nothing key-like goes
//!   out until it closes (`about_closed`); the first event after that is
//!   handled normally. The hook only reads the window's `about-shown`; the
//!   modal's own pointer events never reach the capture anyway.
//! - In relative mode clicks and wheel events go out exactly as in absolute
//!   mode, position included: the controlled side does not use that
//!   position while the mode is on.
//! - A real change of relative mode — the switch, and the focus loss while
//!   it was on — sends the controlled side a `PointerMode` event; its
//!   injector drops absolute positions only while the mode is on.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use slint::ComponentHandle as _;
use slint::winit_030::winit::event::{ElementState, Ime, WindowEvent as WinitWindowEvent};
use slint::winit_030::winit::platform::scancode::PhysicalKeyExtScancode as _;
use slint::winit_030::{EventResult, WinitWindowAccessor as _};
use yq_core::protocol::{InputEvent, InputKind, MouseButton};
use yq_core::transport::controller::InputSender;
use yq_platform_windows::input::InjectedInputFilter;

use crate::ui::StreamWindow;

/// How long after this controller sent a button or key-up transition an
/// identical incoming transition is taken for its own echo and dropped.
pub const ECHO_WINDOW_NS: u64 = 25_000_000;

/// In relative mode the OS cursor is put back at the centre of the
/// window once the pointer comes this close (logical pixels) to an edge.
pub const RECENTER_MARGIN: f32 = 48.0;

/// The scan code of the key that toggles relative mode with Ctrl, Alt and
/// Shift held.
pub const RELATIVE_KEY: u16 = 0x13;

/// Logical pixels Slint reports per wheel notch on Windows (`LineDelta * 60`).
const SLINT_NOTCH_PX: f32 = 60.0;

/// Wire units per wheel notch (`WHEEL_DELTA`).
const WIRE_NOTCH: f32 = 120.0;

/// The most UTF-8 bytes one `Text` event carries, so the frame stays far
/// below `INPUT_MAX_LEN` (4096).
const TEXT_CHUNK_BYTES: usize = 1024;

const ALL_BUTTONS: [MouseButton; 5] = [
    MouseButton::Left,
    MouseButton::Right,
    MouseButton::Middle,
    MouseButton::X1,
    MouseButton::X2,
];

/// What the glue reports for a pointer event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pointer {
    Move,
    Down,
    Up,
    /// Slint's `Cancel`: the element lost the pointer while a button may
    /// still be down.
    Cancel,
}

/// The button a pointer event names, as the UI reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
    Other,
}

/// Where the capture's events go. `InputSender` (Task 4) implements it.
pub trait InputSink: Send + Sync {
    fn send(&self, event: InputEvent);
}

impl InputSink for InputSender {
    fn send(&self, event: InputEvent) {
        // Sending fails only once the session is gone, and the UI handing
        // over its last events afterwards is normal: log and move on.
        if let Err(error) = self.send(event) {
            tracing::debug!(error = %error, "input event dropped: the session is gone");
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptureStats {
    pub sent: u64,
    /// Events dropped because they were this controller's own echo.
    pub dropped_echo: u64,
    /// Key downs dropped because the key was already down (auto-repeat).
    pub suppressed_repeats: u64,
}

/// A window-relative pixel as the wire's 0..65535 axis.
pub fn normalize(pixel: f32, size: f32) -> u16 {
    if size <= 0.0 || !size.is_finite() {
        return 0;
    }
    (pixel / size * 65535.0).round().clamp(0.0, 65535.0) as u16
}

/// Where a pointer event happened: the point in window-relative logical
/// pixels, and how large the capture area is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerAt {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl PointerAt {
    /// The point as the wire's 0..65535 axes.
    fn normalized(&self) -> (u16, u16) {
        (
            normalize(self.x, self.width),
            normalize(self.y, self.height),
        )
    }
}

/// winit's 16-bit scancode: the scan code in the low byte, a prefix byte
/// (0xE0 for extended keys) in the high one.
pub fn split_scancode(scan: u32) -> (u16, bool) {
    ((scan & 0xFF) as u16, scan & 0xFF00 != 0)
}

fn wire_button(button: UiButton) -> Option<MouseButton> {
    match button {
        UiButton::Left => Some(MouseButton::Left),
        UiButton::Right => Some(MouseButton::Right),
        UiButton::Middle => Some(MouseButton::Middle),
        UiButton::Back => Some(MouseButton::X1),
        UiButton::Forward => Some(MouseButton::X2),
        UiButton::Other => None,
    }
}

/// Turns wheel deltas into whole wire units and keeps the fraction.
#[derive(Default, PartialEq, Debug)]
pub struct WheelAccumulator {
    x: f32,
    y: f32,
}

impl WheelAccumulator {
    /// Adds a delta in logical pixels; returns the whole units to send, if
    /// any.
    pub fn push(&mut self, delta_x: f32, delta_y: f32) -> Option<(i16, i16)> {
        if !delta_x.is_finite() || !delta_y.is_finite() {
            return None;
        }
        let scale = WIRE_NOTCH / SLINT_NOTCH_PX;
        self.x += delta_x * scale;
        self.y += delta_y * scale;
        let (whole_x, whole_y) = (self.x.trunc(), self.y.trunc());
        if whole_x == 0.0 && whole_y == 0.0 {
            return None;
        }
        self.x -= whole_x;
        self.y -= whole_y;
        Some((unit(whole_x), unit(whole_y)))
    }
}

fn unit(value: f32) -> i16 {
    value.clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
}

/// Splits text into `Text` events of at most `TEXT_CHUNK_BYTES` bytes, on
/// character boundaries.
fn split_text(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for ch in text.chars() {
        if ch == '\0' {
            continue;
        }
        if current.len() + ch.len_utf8() > TEXT_CHUNK_BYTES && !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
        current.push(ch);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

#[derive(Default)]
struct EchoGuard {
    /// When each button's last Down and Up were sent: `[button][0 = down, 1 = up]`.
    buttons: [[Option<u64>; 2]; 5],
    /// When each key's last Up was sent.
    keys_up: HashMap<(u16, bool), u64>,
    /// The last move position sent.
    last_move: Option<(u16, u16)>,
}

impl EchoGuard {
    fn button_ok(&self, button: MouseButton, down: bool, now: u64) -> bool {
        fresh(self.buttons[button as usize][usize::from(!down)], now)
    }

    fn note_button(&mut self, button: MouseButton, down: bool, now: u64) {
        self.buttons[button as usize][usize::from(!down)] = Some(now);
    }

    fn key_up_ok(&self, key: (u16, bool), now: u64) -> bool {
        fresh(self.keys_up.get(&key).copied(), now)
    }

    fn note_key_up(&mut self, key: (u16, bool), now: u64) {
        self.keys_up.insert(key, now);
    }

    fn move_ok(&self, x: u16, y: u16) -> bool {
        self.last_move != Some((x, y))
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Whether an incoming transition is later than the last one sent by more
/// than the echo window.
fn fresh(last: Option<u64>, now: u64) -> bool {
    match last {
        Some(last) => now.saturating_sub(last) >= ECHO_WINDOW_NS,
        None => true,
    }
}

/// The reference of relative mode: where the pointer was, and the
/// fractions of a pixel not sent yet.
#[derive(Clone, Copy)]
struct RelRef {
    x: f32,
    y: f32,
    rest_x: f32,
    rest_y: f32,
}

/// The capture's state machine. Every method takes the current
/// `monotonic_ns()` so tests can supply their own clock.
pub struct Capture {
    seq: u32,
    sink: Arc<dyn InputSink>,
    keys_down: Vec<(u16, bool)>,
    buttons_down: u8,
    composing: bool,
    /// The send-text bar's entry has the focus: keys and input-method text
    /// belong to it, not to the controlled side.
    typing: bool,
    /// The About panel is open over the session: keys are suspended until
    /// it closes. The winit hook drives the two transitions (reading the
    /// window's `about-shown` property); [`Capture::about_opened`] and
    /// [`Capture::about_closed`].
    about: bool,
    wheel: WheelAccumulator,
    echo: EchoGuard,
    stats: CaptureStats,
    /// Relative mode ("locked pointer", for games): moves are sent as deltas.
    relative: bool,
    /// Where the pointer was at the last move of relative mode, and the
    /// fractions of a pixel not sent yet. `None` until a move is seen.
    rel: Option<RelRef>,
    /// Asks for the OS cursor to be put back at the centre of the window.
    recenter: Option<Rc<dyn Fn()>>,
}

impl Capture {
    pub fn new(sink: Arc<dyn InputSink>) -> Self {
        Self {
            seq: 0,
            sink,
            keys_down: Vec::new(),
            buttons_down: 0,
            composing: false,
            typing: false,
            about: false,
            wheel: WheelAccumulator::default(),
            echo: EchoGuard::default(),
            stats: CaptureStats::default(),
            relative: false,
            rel: None,
            recenter: None,
        }
    }

    pub fn stats(&self) -> CaptureStats {
        self.stats
    }

    /// A pointer event at window-relative logical pixel `(px, py)` in a
    /// capture area of `width` x `height` logical pixels.
    pub fn pointer(&mut self, kind: Pointer, button: UiButton, at: PointerAt, now: u64) {
        if self.relative {
            self.pointer_relative(kind, button, at, now);
            return;
        }
        let (x, y) = at.normalized();
        match kind {
            Pointer::Move => {
                self.point_move(x, y, now);
                return;
            }
            Pointer::Cancel => {
                // The element lost the pointer; the physical button may
                // still be down. Lift everything rather than leave a button
                // held on the controlled side.
                let down = self.buttons_down;
                self.buttons_down = 0;
                for (button, bit) in ALL_BUTTONS.into_iter().zip(0..) {
                    if down & (1 << bit) != 0 {
                        self.emit(
                            InputKind::MouseButton {
                                button,
                                down: false,
                                x,
                                y,
                            },
                            now,
                        );
                    }
                }
                return;
            }
            Pointer::Down | Pointer::Up => {}
        }
        let Some(button) = wire_button(button) else {
            // A press of a button the UI does not name still tells where.
            self.point_move(x, y, now);
            return;
        };
        let down = kind == Pointer::Down;
        if !self.echo.button_ok(button, down, now) {
            self.stats.dropped_echo += 1;
            return;
        }
        self.echo.note_button(button, down, now);
        let bit = 1u8 << (button as u8);
        if down {
            self.buttons_down |= bit;
        } else {
            self.buttons_down &= !bit;
        }
        self.emit(InputKind::MouseButton { button, down, x, y }, now);
    }

    fn point_move(&mut self, x: u16, y: u16, now: u64) {
        if self.echo.move_ok(x, y) {
            self.echo.last_move = Some((x, y));
            self.emit(InputKind::MouseMove { x, y }, now);
        } else {
            self.stats.dropped_echo += 1;
        }
    }

    /// Switches between absolute mapping and relative mode. The first
    /// move in relative mode only sets the reference. A real change is
    /// told to the controlled side with a `PointerMode` event: its
    /// injector drops the positions clicks carry only while the mode is
    /// on, so it has to hear about it.
    pub fn relative(&mut self, on: bool, now: u64) {
        if on != self.relative {
            self.relative = on;
            self.emit(InputKind::PointerMode { relative: on }, now);
        }
        self.rel = None;
    }

    pub fn is_relative(&self) -> bool {
        self.relative
    }

    /// What to do when the pointer runs out of window: the glue puts the
    /// OS cursor back at the centre of the window.
    pub fn set_recenter(&mut self, request: Rc<dyn Fn()>) {
        self.recenter = Some(request);
    }

    fn pointer_relative(&mut self, kind: Pointer, button: UiButton, at: PointerAt, now: u64) {
        if let Pointer::Move = kind {
            self.move_relative(at, now);
            return;
        }
        // Buttons are handled exactly as in absolute mode. The controlled
        // side drops the position while in relative mode.
        self.relative = false;
        self.pointer(kind, button, at, now);
        self.relative = true;
    }

    fn move_relative(&mut self, at: PointerAt, now: u64) {
        let Some(last) = self.rel else {
            self.rel = Some(RelRef {
                x: at.x,
                y: at.y,
                rest_x: 0.0,
                rest_y: 0.0,
            });
            return;
        };
        let (fx, fy) = (at.x - last.x + last.rest_x, at.y - last.y + last.rest_y);
        let (dx, dy) = (fx.round(), fy.round());
        self.rel = Some(RelRef {
            x: at.x,
            y: at.y,
            rest_x: fx - dx,
            rest_y: fy - dy,
        });
        if dx != 0.0 || dy != 0.0 {
            self.emit(
                InputKind::MouseRel {
                    dx: dx as i16,
                    dy: dy as i16,
                },
                now,
            );
        }
        let near_edge = at.x < RECENTER_MARGIN
            || at.y < RECENTER_MARGIN
            || at.x > at.width - RECENTER_MARGIN
            || at.y > at.height - RECENTER_MARGIN;
        // A window narrower than two margins would recenter on every move.
        let room = at.width > 2.0 * RECENTER_MARGIN && at.height > 2.0 * RECENTER_MARGIN;
        if near_edge && room {
            // The next move is the cursor arriving at the centre, or a real
            // one that overtook it: either way it is only a new reference.
            self.rel = None;
            let request = self.recenter.clone();
            if let Some(request) = request {
                request();
            }
        }
    }

    /// Whether a press of `scan` is the chord that toggles relative mode
    /// (Ctrl, Alt and Shift held). Ask before forwarding the key, so the key
    /// itself can stay here.
    pub fn toggles_relative(&self, scan: u32) -> bool {
        let (code, extended) = split_scancode(scan);
        code == RELATIVE_KEY
            && !extended
            && self.held(&[0x1D])
            && self.held(&[0x38])
            && self.held(&[0x2A, 0x36])
    }

    fn held(&self, codes: &[u16]) -> bool {
        self.keys_down.iter().any(|(code, _)| codes.contains(code))
    }

    /// A wheel event of `(delta_x, delta_y)` logical pixels at `(px, py)`.
    pub fn scroll(&mut self, delta: (f32, f32), at: PointerAt, now: u64) {
        // A wheel delta that is not finite is ignored before it reaches the
        // accumulator.
        if !delta.0.is_finite() || !delta.1.is_finite() {
            return;
        }
        let Some((dx, dy)) = self.wheel.push(delta.0, delta.1) else {
            return;
        };
        let (x, y) = at.normalized();
        self.emit(InputKind::Wheel { dx, dy, x, y }, now);
    }

    /// The About panel is open and the winit hook saw the first key or
    /// input-method event while it is: whatever is held on the controlled
    /// side is lifted there (a `ReleaseAll`) and keys are suspended until
    /// [`Capture::about_closed`]. Idempotent: further events while it stays
    /// open change nothing. Deliberately not routed through
    /// [`Capture::focus_lost`], which would end relative mode and clear the
    /// typing state — neither of which the About panel touches.
    pub fn about_opened(&mut self, now: u64) {
        if self.about {
            return;
        }
        self.about = true;
        self.keys_down.clear();
        self.buttons_down = 0;
        self.emit(InputKind::ReleaseAll, now);
    }

    /// The About panel has closed again (the hook saw the first key or
    /// input-method event after it): keys are handled normally from this
    /// event on, so this very event goes through.
    pub fn about_closed(&mut self) {
        self.about = false;
    }

    /// A key event with winit's 16-bit scancode.
    pub fn key(&mut self, scan: u32, down: bool, now: u64) {
        if self.typing || self.composing || self.about {
            return;
        }
        let (code, extended) = split_scancode(scan);
        let key = (code, extended);
        if down {
            if self.keys_down.contains(&key) {
                // Auto-repeat: the controlled side repeats a held key by
                // itself. (An echo of our own key down lands here too.)
                self.stats.suppressed_repeats += 1;
                return;
            }
            self.keys_down.push(key);
            self.emit(
                InputKind::KeyDown {
                    scan: code,
                    extended,
                },
                now,
            );
        } else {
            if !self.echo.key_up_ok(key, now) {
                self.stats.dropped_echo += 1;
                return;
            }
            self.keys_down.retain(|other| *other != key);
            self.echo.note_key_up(key, now);
            self.emit(
                InputKind::KeyUp {
                    scan: code,
                    extended,
                },
                now,
            );
        }
    }

    /// Whether an input method is composing (its keys go to the composition,
    /// not to the controlled side).
    pub fn composition(&mut self, active: bool) {
        if self.about {
            return;
        }
        if !self.typing {
            self.composing = active;
        }
    }

    /// Text an input method committed.
    pub fn commit_text(&mut self, text: &str, now: u64) {
        if self.typing || self.about {
            return;
        }
        self.composing = false;
        self.push_text(text, now);
    }

    /// Text the user typed into the send-text bar's entry and sent. This is
    /// a deliberate send: it goes out even though the entry still has the
    /// focus (the bar hands the text over on `accepted` and clears the
    /// focus right after). Keys and input-method text stay local as before.
    pub fn send_text(&mut self, text: &str, now: u64) {
        let was_typing = self.typing;
        self.typing = false;
        self.commit_text(text, now);
        self.typing = was_typing;
    }

    /// Sends a synthetic OS shortcut combo to the controlled side: every
    /// `(scan, extended)` key is pressed in order (`KeyDown`) and then released
    /// in reverse order (`KeyUp`). Removes released keys from `keys_down` and
    /// records `note_key_up` on `echo` so same-machine echoes are suppressed.
    pub fn send_combo(&mut self, keys: &[(u16, bool)], now: u64) {
        for &(scan, extended) in keys {
            self.emit(InputKind::KeyDown { scan, extended }, now);
        }
        for &(scan, extended) in keys.iter().rev() {
            let key = (scan, extended);
            self.keys_down.retain(|other| *other != key);
            self.echo.note_key_up(key, now);
            self.emit(InputKind::KeyUp { scan, extended }, now);
        }
    }

    fn push_text(&mut self, text: &str, now: u64) {
        for chunk in split_text(text) {
            self.emit(InputKind::Text(chunk), now);
        }
    }

    /// The window lost focus: lift everything on the controlled side and
    /// forget what was down.
    pub fn focus_lost(&mut self, now: u64) {
        self.keys_down.clear();
        self.buttons_down = 0;
        self.composing = false;
        self.typing = false;
        // The cursor comes back with the focus: relative mode ends here.
        // The controlled side hears the PointerMode first; the release-all
        // this method ends with lifts what was down.
        self.relative(false, now);
        self.wheel = WheelAccumulator::default();
        self.echo.clear();
        self.emit(InputKind::ReleaseAll, now);
    }

    /// The send-text bar's entry gained or lost the focus. Whatever was held
    /// on the controlled side is lifted when typing starts: a modifier held
    /// from before would stay stuck there, since every key up that ends the
    /// typing is the text entry's.
    pub fn typing(&mut self, on: bool, now: u64) {
        if on == self.typing {
            return;
        }
        self.typing = on;
        if on {
            self.keys_down.clear();
            self.buttons_down = 0;
            self.emit(InputKind::ReleaseAll, now);
        } else {
            self.composing = false;
        }
    }

    fn emit(&mut self, kind: InputKind, now: u64) {
        self.seq = self.seq.wrapping_add(1);
        self.sink.send(InputEvent {
            seq: self.seq,
            t_ns: now,
            kind,
        });
        self.stats.sent += 1;
    }
}

/// The capture, shared by the callbacks that all run on the UI thread.
pub type SharedCapture = Rc<RefCell<Capture>>;

/// How often and how long the filter installation waits for winit's window.
const FILTER_TRY_EVERY: Duration = Duration::from_millis(50);
const FILTER_TRIES: u32 = 100;

// Lives as long as the UI thread: dropping the filter removes the subclass.
thread_local! {
    static FILTER: RefCell<Option<InjectedInputFilter>> = const { RefCell::new(None) };
}

// 拖放处理器（裁决 R-2B-5：一个串流窗口只有一个 winit 事件钩子，文件拖
// 放从这里搭输入钩子的车）。文件会话装配时装上、收尾时摘掉；没有文件
// 会话时是空，钩子里的 DroppedFile 就无事可做。
thread_local! {
    static DROP_TARGET: RefCell<Option<tokio::sync::mpsc::UnboundedSender<PathBuf>>> =
        const { RefCell::new(None) };
}

/// 装上拖放处理器（文件会话装配时在界面线程调用）。
pub fn install_drop_target(sender: tokio::sync::mpsc::UnboundedSender<PathBuf>) {
    DROP_TARGET.with(|slot| *slot.borrow_mut() = Some(sender));
}

/// 摘掉拖放处理器（文件会话收尾时在界面线程调用）。
pub fn remove_drop_target() {
    DROP_TARGET.with(|slot| *slot.borrow_mut() = None);
}

/// Whether the injected-input filter is on the stream window. Only the
/// desktop test asks.
#[doc(hidden)]
pub fn filter_installed() -> bool {
    FILTER.with(|slot| slot.borrow().is_some())
}

fn pointer_kind(kind: slint::language::PointerEventKind) -> Pointer {
    use slint::language::PointerEventKind as K;
    match kind {
        K::Move => Pointer::Move,
        K::Down => Pointer::Down,
        K::Up => Pointer::Up,
        K::Cancel => Pointer::Cancel,
        // The enum is `#[non_exhaustive]`: a kind this build does not know
        // is treated as the harmless one.
        _ => Pointer::Move,
    }
}

fn ui_button(button: slint::language::PointerEventButton) -> UiButton {
    use slint::language::PointerEventButton as B;
    match button {
        B::Left => UiButton::Left,
        B::Right => UiButton::Right,
        B::Middle => UiButton::Middle,
        B::Back => UiButton::Back,
        B::Forward => UiButton::Forward,
        B::Other => UiButton::Other,
        _ => UiButton::Other,
    }
}

/// Whether any local popover or modal overlay is currently covering the stream
/// window, suspending remote keyboard/IME forwarding.
pub fn is_overlay_active(ui: &StreamWindow) -> bool {
    !ui.get_active_popover().is_empty()
        || ui.get_center_shown()
        || !ui.get_pin_alert_text().is_empty()
        || ui.get_about_shown()
        || ui.get_close_confirm_shown()
}

/// Closes the topmost dismissible local overlay when `Esc` is pressed locally.
/// Returns `true` if a local overlay or text bar was dismissed.
pub fn dismiss_top_overlay_on_escape(ui: &StreamWindow) -> bool {
    if ui.get_close_confirm_shown() {
        ui.set_close_confirm_shown(false);
        return true;
    }
    if ui.get_about_shown() {
        ui.invoke_close_about();
        return true;
    }
    if !ui.get_active_popover().is_empty() {
        ui.set_active_popover(Default::default());
        return true;
    }
    if ui.get_center_shown() {
        ui.set_center_shown(false);
        ui.set_center_open_id(Default::default());
        return true;
    }
    if ui.get_text_shown() {
        ui.set_text_shown(false);
        return true;
    }
    false
}

/// Wires the stream window to a capture: Slint's pointer and wheel
/// callbacks, winit's key, IME and focus events, and the injected-input
/// filter. Runs on the UI thread, once the window exists.
pub fn attach(ui: &StreamWindow, capture: SharedCapture) {
    {
        let capture = Rc::clone(&capture);
        ui.on_pointer_seen(move |x, y, width, height, kind, button| {
            capture.borrow_mut().pointer(
                pointer_kind(kind),
                ui_button(button),
                PointerAt {
                    x,
                    y,
                    width,
                    height,
                },
                yq_core::clock::monotonic_ns(),
            );
        });
    }
    {
        let capture = Rc::clone(&capture);
        ui.on_scroll_seen(move |x, y, width, height, delta_x, delta_y| {
            capture.borrow_mut().scroll(
                (delta_x, delta_y),
                PointerAt {
                    x,
                    y,
                    width,
                    height,
                },
                yq_core::clock::monotonic_ns(),
            );
        });
    }
    let window = ui.window();
    {
        let (capture, weak) = (Rc::clone(&capture), ui.as_weak());
        let swallow_esc_up = std::cell::Cell::new(false);
        // The hook is one slot per window: this is the only registration.
        window.on_winit_window_event(move |_window, event: &WinitWindowEvent| {
            // Any local popover or modal suspends remote keyboard/IME events:
            // keys stay local and `Esc` dismisses the topmost local overlay.
            let ui_now = weak.upgrade();
            let modal_shown = ui_now.as_ref().is_some_and(is_overlay_active);
            let mut cap = capture.borrow_mut();
            let now = yq_core::clock::monotonic_ns();
            match event {
                WinitWindowEvent::KeyboardInput {
                    event,
                    is_synthetic,
                    ..
                } => {
                    // winit 合成的按下/抬起（窗口得到或失去焦点时）不转发：失焦由下面的事件统一处理。
                    if !*is_synthetic && let Some(scan) = event.physical_key.to_scancode() {
                        let pressed = event.state == ElementState::Pressed;
                        let is_esc = split_scancode(scan) == (0x01, false);
                        if is_esc && !pressed && swallow_esc_up.replace(false) {
                            return EventResult::Propagate;
                        }
                        if modal_shown {
                            cap.about_opened(now);
                        } else {
                            cap.about_closed();
                        }
                        if is_esc && pressed {
                            drop(cap);
                            if let Some(ui) = ui_now.as_ref()
                                && dismiss_top_overlay_on_escape(ui)
                            {
                                swallow_esc_up.set(true);
                                return EventResult::Propagate;
                            }
                            if modal_shown {
                                swallow_esc_up.set(true);
                                return EventResult::Propagate;
                            }
                            capture.borrow_mut().key(scan, pressed, now);
                            return EventResult::Propagate;
                        }
                        // Ctrl+Alt+Shift+R 开关相对鼠标模式：R 自己不发出去。
                        if !modal_shown && pressed && cap.toggles_relative(scan) {
                            drop(cap);
                            if let Some(ui) = ui_now.as_ref()
                                && ui.get_input_enabled()
                            {
                                ui.set_relative(!ui.get_relative());
                            }
                        } else {
                            cap.key(scan, pressed, now);
                        }
                    }
                }
                WinitWindowEvent::Ime(Ime::Preedit(text, _)) => {
                    if modal_shown {
                        cap.about_opened(now);
                    } else {
                        cap.about_closed();
                    }
                    cap.composition(!text.is_empty())
                }
                WinitWindowEvent::Ime(Ime::Commit(text)) => {
                    if modal_shown {
                        cap.about_opened(now);
                    } else {
                        cap.about_closed();
                    }
                    cap.commit_text(text, now)
                }
                WinitWindowEvent::Focused(false) => {
                    cap.focus_lost(now);
                    // 光标得在别的程序里露面：相对模式随焦点一起结束。
                    drop(cap);
                    if let Some(ui) = weak.upgrade()
                        && ui.get_relative()
                    {
                        ui.set_relative(false);
                    }
                }
                WinitWindowEvent::DroppedFile(path) => {
                    // 文件拖放（R-2B-5 的共享一臂）：路径交给文件会话装的
                    // 处理器，在运行时线程里过滤（目录与不存在项给拒绝提
                    // 示）、逐个 offer。没有文件会话就是空槽，无事可做。
                    // 返回值不变：钩子照旧 Propagate。
                    DROP_TARGET.with(|slot| {
                        if let Some(sender) = slot.borrow().as_ref() {
                            let _ = sender.send(path.clone());
                        }
                    });
                }
                _ => {}
            }
            EventResult::Propagate
        });
    }
    {
        let capture = Rc::clone(&capture);
        ui.on_typing_changed(move |typing| {
            capture
                .borrow_mut()
                .typing(typing, yq_core::clock::monotonic_ns());
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_toggle_relative(move || {
            // A read-only session never locks the pointer.
            if let Some(ui) = weak.upgrade()
                && ui.get_input_enabled()
            {
                ui.set_relative(!ui.get_relative());
                // 菜单开着时勾选位要马上跟上：属性变了就重排控制中心的列表
                // （列表从窗口属性读真值）。
                crate::stream_panel::refresh_center(&ui);
            }
        });
    }
    {
        let (capture, weak) = (Rc::clone(&capture), ui.as_weak());
        ui.on_relative_changed(move |on| {
            capture
                .borrow_mut()
                .relative(on, yq_core::clock::monotonic_ns());
            // The cursor is hidden while it is locked, and starts from the centre.
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let _ = ui.window().with_winit_window(
                |winit_window: &slint::winit_030::winit::window::Window| {
                    winit_window.set_cursor_visible(!on);
                    if on {
                        recenter(winit_window);
                    }
                },
            );
            // 相对模式的开关不止控制中心一条路（Ctrl+Alt+Shift+R、窗口失
            // 焦都会结束它）：菜单开着时勾选位在这里兜底跟上。
            crate::stream_panel::refresh_center(&ui);
        });
    }
    {
        let (capture, weak) = (Rc::clone(&capture), ui.as_weak());
        capture.borrow_mut().set_recenter(Rc::new(move || {
            if let Some(ui) = weak.upgrade() {
                let _ = ui.window().with_winit_window(
                    |winit_window: &slint::winit_030::winit::window::Window| recenter(winit_window),
                );
            }
        }));
    }
    install_filter_when_ready(ui.as_weak());
}

/// Puts the OS cursor at the centre of the window: what relative mode
/// does instead of letting the pointer leave the window.
fn recenter(winit_window: &slint::winit_030::winit::window::Window) {
    use slint::winit_030::winit::dpi::PhysicalPosition;
    let size = winit_window.inner_size();
    let centre = PhysicalPosition {
        x: f64::from(size.width) / 2.0,
        y: f64::from(size.height) / 2.0,
    };
    let _ = winit_window.set_cursor_position(centre);
}

///
/// winit's window exists only once the event loop has turned: try every
/// 50 ms, up to [`FILTER_TRIES`] times (5 s).
fn install_filter_when_ready(weak: slint::Weak<StreamWindow>) {
    fn try_once(weak: slint::Weak<StreamWindow>, attempts_left: u32) {
        slint::Timer::single_shot(FILTER_TRY_EVERY, move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let window = ui.window();
            if finish_on_winit_window(window) {
                return;
            }
            if attempts_left > 1 {
                try_once(weak, attempts_left - 1);
            } else {
                tracing::warn!(
                    tries = FILTER_TRIES,
                    "the input method and the injected-input filter were not set up: no native window yet"
                );
            }
        });
    }
    try_once(weak, FILTER_TRIES);
}

/// True once there is no point trying again (installed, or failed for good).
/// Runs the two things that need winit's window: the input method (a window
/// without a `TextInput` is created with it off, and Slint never turns it on)
/// and the injected-input filter.
fn finish_on_winit_window(window: &slint::Window) -> bool {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    window
        .with_winit_window(|winit_window: &slint::winit_030::winit::window::Window| {
            winit_window.set_ime_allowed(true);
            let Ok(handle) = winit_window.window_handle() else {
                return false;
            };
            let RawWindowHandle::Win32(h) = handle.as_raw() else {
                return true;
            };
            match InjectedInputFilter::install(h.hwnd.get()) {
                Ok(filter) => {
                    FILTER.with(|slot| *slot.borrow_mut() = Some(filter));
                    true
                }
                Err(error) => {
                    tracing::warn!(error = %error, "the injected-input filter could not be installed");
                    true
                }
            }
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Keeps every event the capture sends.
    #[derive(Default)]
    struct Recorder {
        events: Mutex<Vec<InputEvent>>,
    }

    impl InputSink for Recorder {
        fn send(&self, event: InputEvent) {
            self.events.lock().unwrap().push(event);
        }
    }

    /// A point in a 1920x1080 window.
    fn at(x: f32, y: f32) -> PointerAt {
        PointerAt {
            x,
            y,
            width: 1920.0,
            height: 1080.0,
        }
    }

    struct Rig {
        capture: Capture,
        recorder: Arc<Recorder>,
        now: u64,
    }

    fn rig() -> Rig {
        let recorder = Arc::new(Recorder::default());
        Rig {
            capture: Capture::new(recorder.clone()),
            recorder,
            now: 1_000_000_000,
        }
    }

    impl Rig {
        fn tick(&mut self, ms: u64) {
            self.now += ms * 1_000_000;
        }
        fn pointer(&mut self, kind: Pointer, button: UiButton, px: f32, py: f32) {
            self.capture.pointer(kind, button, at(px, py), self.now);
        }
        fn key(&mut self, scan: u32, down: bool) {
            self.capture.key(scan, down, self.now);
        }
        fn typing(&mut self, on: bool) {
            self.capture.typing(on, self.now);
        }
        fn kinds(&self) -> Vec<InputKind> {
            self.recorder
                .events
                .lock()
                .unwrap()
                .iter()
                .map(|event| event.kind.clone())
                .collect()
        }
    }

    #[test]
    fn pointer_events_are_normalized_to_the_remote_display() {
        let mut r = rig();
        r.pointer(Pointer::Move, UiButton::Other, 960.0, 540.0);
        r.pointer(Pointer::Move, UiButton::Other, 0.0, 0.0);
        r.pointer(Pointer::Move, UiButton::Other, 5000.0, -20.0);
        r.pointer(Pointer::Down, UiButton::Left, 480.0, 270.0);
        r.pointer(Pointer::Up, UiButton::Left, 480.0, 270.0);
        assert_eq!(
            r.kinds(),
            [
                InputKind::MouseMove { x: 32768, y: 32768 },
                InputKind::MouseMove { x: 0, y: 0 },
                InputKind::MouseMove { x: 65535, y: 0 },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: true,
                    x: 16384,
                    y: 16384
                },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: false,
                    x: 16384,
                    y: 16384
                },
            ]
        );
        assert_eq!(normalize(10.0, 0.0), 0);
        assert_eq!(normalize(f32::NAN, 10.0), 0);
    }

    #[test]
    fn side_buttons_map_to_x1_and_x2() {
        let mut r = rig();
        r.pointer(Pointer::Down, UiButton::Back, 1.0, 1.0);
        r.tick(50);
        r.pointer(Pointer::Up, UiButton::Back, 1.0, 1.0);
        r.tick(50);
        r.pointer(Pointer::Down, UiButton::Forward, 1.0, 1.0);
        r.tick(50);
        r.pointer(Pointer::Up, UiButton::Forward, 1.0, 1.0);
        let buttons: Vec<(MouseButton, bool)> = r
            .kinds()
            .into_iter()
            .map(|kind| match kind {
                InputKind::MouseButton { button, down, .. } => (button, down),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            buttons,
            [
                (MouseButton::X1, true),
                (MouseButton::X1, false),
                (MouseButton::X2, true),
                (MouseButton::X2, false)
            ]
        );
    }

    #[test]
    fn a_cancel_lifts_the_buttons_that_were_down() {
        let mut r = rig();
        r.pointer(Pointer::Down, UiButton::Left, 5.0, 5.0);
        r.tick(50);
        r.pointer(Pointer::Down, UiButton::Right, 5.0, 5.0);
        r.pointer(Pointer::Cancel, UiButton::Other, 5.0, 5.0);
        let lifted: Vec<bool> = r
            .kinds()
            .iter()
            .map(|kind| match kind {
                InputKind::MouseButton { down, .. } => *down,
                _ => panic!(),
            })
            .collect();
        assert_eq!(lifted, [true, true, false, false]);
        // Nothing is remembered as down: another Cancel sends nothing.
        r.recorder.events.lock().unwrap().clear();
        r.pointer(Pointer::Cancel, UiButton::Other, 5.0, 5.0);
        assert!(r.kinds().is_empty());
    }

    #[test]
    fn wheel_notches_become_120ths_and_fractions_are_kept() {
        let mut wheel = WheelAccumulator::default();
        assert_eq!(wheel.push(0.0, 60.0), Some((0, 120)));
        assert_eq!(wheel.push(0.0, -60.0), Some((0, -120)));
        assert_eq!(wheel.push(-60.0, 60.0), Some((-120, 120)));
        // A precision wheel's small steps add up instead of being lost:
        // a quarter pixel is half a wire unit.
        let mut wheel = WheelAccumulator::default();
        assert_eq!(wheel.push(0.0, 0.25), None);
        assert_eq!(wheel.push(0.0, 0.25), Some((0, 1)));
        assert_eq!(wheel.push(0.0, 0.25), None);
        assert_eq!(wheel.push(f32::NAN, 0.0), None);
        let mut wheel = WheelAccumulator::default();
        assert_eq!(wheel.push(3.0, -3.0), Some((6, -6)));
        assert_eq!(wheel.push(1.0e9, 0.0), Some((i16::MAX, 0)));
    }

    #[test]
    fn scroll_events_carry_the_pointer_position() {
        let mut r = rig();
        r.capture.scroll((0.0, 60.0), at(960.0, 0.0), r.now);
        r.capture.scroll((0.0, 0.0), at(960.0, 0.0), r.now);
        assert_eq!(
            r.kinds(),
            [InputKind::Wheel {
                dx: 0,
                dy: 120,
                x: 32768,
                y: 0
            }]
        );
    }

    #[test]
    fn a_wheel_delta_that_is_not_finite_is_ignored() {
        let mut r = rig();
        r.capture.scroll((f32::NAN, 60.0), at(960.0, 0.0), r.now);
        r.capture
            .scroll((0.0, f32::INFINITY), at(960.0, 0.0), r.now);
        r.capture
            .scroll((f32::NEG_INFINITY, 0.0), at(960.0, 0.0), r.now);
        assert!(r.kinds().is_empty(), "{:?}", r.kinds());
        // Nothing was kept: the next real delta comes out whole.
        r.capture.scroll((0.0, 60.0), at(960.0, 0.0), r.now);
        assert_eq!(
            r.kinds(),
            [InputKind::Wheel {
                dx: 0,
                dy: 120,
                x: 32768,
                y: 0
            }]
        );
    }

    #[test]
    fn scan_codes_split_into_code_and_extended_flag() {
        assert_eq!(split_scancode(0x001E), (0x1E, false));
        assert_eq!(split_scancode(0x1E), (0x1E, false));
        assert_eq!(split_scancode(0xE01D), (0x1D, true));
        assert_eq!(split_scancode(0xE05B), (0x5B, true));
        let mut r = rig();
        r.key(0xE01D, true);
        r.key(0x001E, true);
        assert_eq!(
            r.kinds(),
            [
                InputKind::KeyDown {
                    scan: 0x1D,
                    extended: true
                },
                InputKind::KeyDown {
                    scan: 0x1E,
                    extended: false
                },
            ]
        );
    }

    #[test]
    fn a_held_key_is_sent_once_and_repeats_are_left_to_the_remote_side() {
        let mut r = rig();
        r.key(0x1E, true);
        for _ in 0..5 {
            r.tick(35);
            r.key(0x1E, true);
        }
        r.key(0x1E, false);
        assert_eq!(r.kinds().len(), 2, "{:?}", r.kinds());
        assert_eq!(r.capture.stats().suppressed_repeats, 5);
        // Released and pressed again: a new key down.
        r.tick(200);
        r.key(0x1E, true);
        assert_eq!(r.kinds().len(), 3);
    }

    #[test]
    fn focus_loss_sends_release_all_and_forgets_what_was_down() {
        let mut r = rig();
        r.key(0x2A, true);
        r.key(0x1E, true);
        r.pointer(Pointer::Down, UiButton::Left, 5.0, 5.0);
        r.capture.focus_lost(r.now);
        assert_eq!(r.kinds().last(), Some(&InputKind::ReleaseAll));
        // Nothing is remembered: the same key down is a new press, and a
        // stray key up is still forwarded (lifting a key that is not down
        // is harmless).
        r.tick(1);
        r.key(0x1E, true);
        assert_eq!(
            r.kinds().last(),
            Some(&InputKind::KeyDown {
                scan: 0x1E,
                extended: false
            })
        );
        // The stale positions of before the focus loss no longer swallow moves.
        r.pointer(Pointer::Move, UiButton::Other, 5.0, 5.0);
        assert_eq!(r.capture.stats().dropped_echo, 0);
    }

    #[test]
    fn a_click_echoing_back_within_the_window_is_dropped_and_a_double_click_is_not() {
        let mut r = rig();
        r.pointer(Pointer::Down, UiButton::Left, 100.0, 100.0);
        // Two milliseconds later the same click comes back (same desktop).
        r.tick(2);
        r.pointer(Pointer::Down, UiButton::Left, 100.0, 100.0);
        r.pointer(Pointer::Up, UiButton::Left, 100.0, 100.0);
        r.tick(1);
        r.pointer(Pointer::Up, UiButton::Left, 100.0, 100.0);
        assert_eq!(r.kinds().len(), 2, "{:?}", r.kinds());
        assert_eq!(r.capture.stats().dropped_echo, 2);
        // A real double click: 150 ms after the first press.
        r.tick(150);
        r.pointer(Pointer::Down, UiButton::Left, 100.0, 100.0);
        assert_eq!(r.kinds().len(), 3);
        // The echo is dropped wherever it lands: the window need not be where
        // the remote screen is.
        r.tick(2);
        r.pointer(Pointer::Down, UiButton::Left, 700.0, 300.0);
        assert_eq!(r.kinds().len(), 3);
        // Another button is not affected by the first one's echo window.
        r.pointer(Pointer::Down, UiButton::Right, 700.0, 300.0);
        assert_eq!(r.kinds().len(), 4);
    }

    #[test]
    fn a_move_repeating_the_last_position_is_dropped() {
        let mut r = rig();
        r.pointer(Pointer::Move, UiButton::Other, 10.0, 10.0);
        r.pointer(Pointer::Move, UiButton::Other, 10.0, 10.0);
        r.pointer(Pointer::Move, UiButton::Other, 11.0, 10.0);
        r.pointer(Pointer::Move, UiButton::Other, 10.0, 10.0);
        assert_eq!(r.kinds().len(), 3, "{:?}", r.kinds());
        assert_eq!(r.capture.stats().dropped_echo, 1);
    }

    #[test]
    fn a_key_up_echoing_back_is_dropped() {
        let mut r = rig();
        r.key(0x1E, true);
        r.tick(100);
        r.key(0x1E, false);
        // The controlled side's injected key up, coming back two milliseconds later.
        r.tick(2);
        r.key(0x1E, false);
        r.tick(2);
        r.key(0x1E, false);
        assert_eq!(r.kinds().len(), 2, "{:?}", r.kinds());
        assert_eq!(r.capture.stats().dropped_echo, 2);
        // Pressed and released again later: both go out.
        r.tick(100);
        r.key(0x1E, true);
        r.tick(60);
        r.key(0x1E, false);
        assert_eq!(r.kinds().len(), 4);
    }

    #[test]
    fn keys_wait_while_a_composition_is_active_and_the_commit_is_text() {
        let mut r = rig();
        r.capture.composition(true);
        r.key(0x1E, true);
        r.key(0x1E, false);
        r.capture.commit_text("你好", r.now);
        assert_eq!(
            r.kinds(),
            [InputKind::Text("你好".into())],
            "composition keys must not reach the controlled side twice"
        );
        r.key(0x1E, true);
        r.key(0x1E, false);
        assert_eq!(r.kinds().len(), 3);
        // An empty commit sends nothing; so does a commit of only NULs.
        r.capture.commit_text("\0", r.now);
        assert_eq!(r.kinds().len(), 3);
    }

    #[test]
    fn long_text_is_split_to_fit_the_input_frame() {
        let mut r = rig();
        let text = format!(
            "{}{}{}",
            "a".repeat(2500),
            "中".repeat(300),
            "b".repeat(100)
        );
        r.capture.commit_text(&text, r.now);
        let kinds = r.kinds();
        let joined: String = kinds
            .iter()
            .map(|kind| match kind {
                InputKind::Text(text) => text.clone(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(joined, text);
        assert!(kinds.len() > 1);
        for kind in &kinds {
            let InputKind::Text(text) = kind else {
                panic!()
            };
            assert!(text.len() <= TEXT_CHUNK_BYTES);
        }
        // Two characters too long for one chunk split on the boundary.
        let mut splitter = split_text(&format!("{}中", "a".repeat(1023)));
        assert_eq!(splitter.remove(0), "a".repeat(1023));
        assert_eq!(splitter, ["中".to_string()]);
        assert!(split_text("").is_empty());
    }

    #[test]
    fn keys_and_input_method_text_belong_to_the_text_entry_while_it_has_the_focus() {
        let mut r = rig();
        r.key(0x1D, true); // left Ctrl, held from before
        assert_eq!(
            r.kinds(),
            [InputKind::KeyDown {
                scan: 0x1D,
                extended: false
            }]
        );
        r.typing(true);
        assert_eq!(
            r.kinds()[1..],
            [InputKind::ReleaseAll],
            "the modifier stayed down on the controlled side"
        );
        // Typing "nihao" there: letters, the input method's composition and
        // its commit, Enter, and the Ctrl that is still physically down.
        for scan in [0x17u32, 0x23, 0x24, 0x1E] {
            r.key(scan, true);
            r.key(scan, false);
        }
        r.capture.composition(true);
        r.capture.commit_text("你好", r.now);
        r.key(0x1C, true);
        r.key(0x1C, false);
        r.key(0x1D, false);
        assert_eq!(r.kinds()[1..], [InputKind::ReleaseAll]);
        // The entry lost the focus: keys go to the controlled side again.
        r.typing(false);
        r.key(0x1C, true);
        assert_eq!(
            r.kinds()[2..],
            [InputKind::KeyDown {
                scan: 0x1C,
                extended: false
            }]
        );
        // Saying the same thing twice changes nothing.
        r.typing(false);
        r.key(0x1C, false);
        assert_eq!(r.kinds().len(), 4);
    }

    #[test]
    fn text_from_the_send_text_bar_goes_out_while_the_entry_still_has_the_focus() {
        let mut r = rig();
        r.typing(true);
        // The send-text bar hands the text over on `accepted` and clears the focus
        // right after: at this moment the entry still has it.
        r.capture.send_text("你好", r.now);
        assert_eq!(r.kinds()[1..], [InputKind::Text("你好".into())]);
        // Keys and input-method text stay local until the focus is gone.
        r.key(0x1E, true);
        r.capture.commit_text("输入法", r.now);
        assert_eq!(r.kinds().len(), 2);
        // A long text is split like any other.
        let long = format!("{}中", "a".repeat(1023));
        r.capture.send_text(&long, r.now);
        assert_eq!(
            r.kinds()[2..],
            [
                InputKind::Text("a".repeat(1023)),
                InputKind::Text("中".into())
            ]
        );
    }

    #[test]
    fn losing_the_window_focus_also_ends_typing() {
        let mut r = rig();
        r.typing(true);
        r.capture.focus_lost(r.now); // sends its own release-all
        r.key(0x1E, true);
        assert_eq!(
            r.kinds()[2..],
            [InputKind::KeyDown {
                scan: 0x1E,
                extended: false
            }]
        );
    }

    #[test]
    fn sequence_numbers_are_sequential_and_timestamps_are_the_callers() {
        let mut r = rig();
        r.pointer(Pointer::Down, UiButton::Left, 1.0, 1.0);
        r.tick(5);
        r.key(0x1E, true);
        let events = r.recorder.events.lock().unwrap().clone();
        assert_eq!(events.iter().map(|e| e.seq).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(
            events.iter().map(|e| e.t_ns).collect::<Vec<_>>(),
            [1_000_000_000, 1_005_000_000]
        );
        assert_eq!(r.capture.stats().sent, 2);
    }

    #[test]
    fn relative_mode_sends_deltas_and_recenters_at_the_edge() {
        let recenters = Rc::new(std::cell::Cell::new(0u32));
        let recorder = Arc::new(Recorder::default());
        let mut r = Rig {
            capture: Capture::new(recorder.clone()),
            recorder,
            now: 1_000_000_000,
        };
        let count = Rc::clone(&recenters);
        r.capture
            .set_recenter(Rc::new(move || count.set(count.get() + 1)));
        // Absolute mapping is the default.
        r.pointer(Pointer::Move, UiButton::Other, 500.0, 500.0);
        assert!(matches!(r.kinds()[0], InputKind::MouseMove { .. }));
        r.capture.relative(true, r.now);
        // The controlled side is told about the switch.
        assert_eq!(r.kinds()[1..], [InputKind::PointerMode { relative: true }]);
        // The first move is only the reference.
        r.pointer(Pointer::Move, UiButton::Other, 960.0, 540.0);
        assert_eq!(r.kinds().len(), 2);
        r.pointer(Pointer::Move, UiButton::Other, 970.5, 538.0);
        assert_eq!(r.kinds()[2..], [InputKind::MouseRel { dx: 11, dy: -2 }]);
        // Half of the 10.5 is owed: the next quarter does not make a pixel,
        // the one after is a whole one back.
        r.pointer(Pointer::Move, UiButton::Other, 970.75, 538.0);
        assert_eq!(r.kinds().len(), 3);
        r.pointer(Pointer::Move, UiButton::Other, 970.25, 538.0);
        assert_eq!(r.kinds()[3..], [InputKind::MouseRel { dx: -1, dy: 0 }]);
        // Near the edge the cursor is put back and the next move is only
        // the new reference.
        r.pointer(Pointer::Move, UiButton::Other, 47.0, 538.0);
        assert_eq!(r.kinds()[4..], [InputKind::MouseRel { dx: -923, dy: 0 }]);
        assert_eq!(recenters.get(), 1);
        r.pointer(Pointer::Move, UiButton::Other, 960.0, 540.0);
        assert_eq!(r.kinds().len(), 5);
        r.pointer(Pointer::Move, UiButton::Other, 950.0, 540.0);
        assert_eq!(r.kinds()[5..], [InputKind::MouseRel { dx: -10, dy: 0 }]);
        // Clicks go on as in absolute mode.
        r.pointer(Pointer::Down, UiButton::Left, 950.0, 540.0);
        assert!(matches!(
            r.kinds()[6],
            InputKind::MouseButton { down: true, .. }
        ));
        assert_eq!(recenters.get(), 1);
        // Back to absolute mapping: the controlled side is told too.
        r.capture.relative(false, r.now);
        assert_eq!(r.kinds()[7..], [InputKind::PointerMode { relative: false }]);
        r.tick(50);
        r.pointer(Pointer::Move, UiButton::Other, 900.0, 500.0);
        assert!(matches!(r.kinds()[8], InputKind::MouseMove { .. }));
        // The mode is already off: switching it off again sends nothing.
        r.capture.relative(false, r.now);
        assert_eq!(r.kinds().len(), 9);
    }

    #[test]
    fn relative_mode_never_recenters_in_a_small_window_and_ends_with_the_focus() {
        let recenters = Rc::new(std::cell::Cell::new(0u32));
        let mut r = rig();
        let count = Rc::clone(&recenters);
        r.capture
            .set_recenter(Rc::new(move || count.set(count.get() + 1)));
        r.capture.relative(true, r.now);
        let small = PointerAt {
            x: 1.0,
            y: 1.0,
            width: 80.0,
            height: 60.0,
        };
        r.capture
            .pointer(Pointer::Move, UiButton::Other, small, r.now);
        r.capture.pointer(
            Pointer::Move,
            UiButton::Other,
            PointerAt { x: 2.0, ..small },
            r.now,
        );
        assert_eq!(
            r.kinds(),
            [
                InputKind::PointerMode { relative: true },
                InputKind::MouseRel { dx: 1, dy: 0 },
            ]
        );
        assert_eq!(recenters.get(), 0);
        assert!(r.capture.is_relative());
        r.capture.focus_lost(r.now);
        // Losing the focus takes the controlled side out of the mode too:
        // the PointerMode goes out first, the release-all that focus_lost
        // ends with comes last.
        assert_eq!(
            r.kinds()[2..],
            [
                InputKind::PointerMode { relative: false },
                InputKind::ReleaseAll,
            ]
        );
        assert!(!r.capture.is_relative());
        // The mode is off: the next move is absolute again (after the
        // release-all that losing the focus sends).
        r.pointer(Pointer::Move, UiButton::Other, 960.0, 540.0);
        assert_eq!(
            r.kinds()[4..],
            [InputKind::MouseMove { x: 32768, y: 32768 }]
        );
        assert_eq!(r.kinds().len(), 5);
    }

    #[test]
    fn ctrl_alt_shift_r_is_the_relative_mode_chord() {
        let mut r = rig();
        r.key(0x1D, true);
        r.key(0x38, true);
        assert!(
            !r.capture.toggles_relative(0x13),
            "Ctrl and Alt alone are not the chord"
        );
        r.key(0x2A, true);
        assert!(r.capture.toggles_relative(0x13));
        assert!(!r.capture.toggles_relative(0x1E));
        r.key(0x2A, false);
        assert!(!r.capture.toggles_relative(0x13));
        // The right-hand modifiers count too.
        r.key(0x36, true);
        assert!(r.capture.toggles_relative(0x13));
    }

    #[test]
    fn the_about_modal_releases_what_is_held_and_suspends_keys_until_it_closes() {
        let mut r = rig();
        r.key(0x1E, true); // held when About opens
        r.key(0x1D, true);
        assert_eq!(r.kinds().len(), 2);
        // The winit hook reads about-shown on the first key event it sees:
        // what is held on the controlled side is lifted there, keys are
        // suspended. (Not routed through focus_lost: relative mode and the
        // typing state stay as they are.)
        r.capture.about_opened(r.now);
        assert_eq!(
            r.kinds()[2..],
            [InputKind::ReleaseAll],
            "the key held when About opened was not released"
        );
        // While it is open no key, composition or commit goes out.
        r.key(0x1E, false);
        r.key(0x23, true);
        r.capture.composition(true);
        r.capture.commit_text("你好", r.now);
        assert_eq!(r.kinds().len(), 3, "{:?}", r.kinds());
        // Opening it again while it is open changes nothing.
        r.capture.about_opened(r.now);
        assert_eq!(r.kinds().len(), 3);
        // About closed: the first key after is handled normally.
        r.capture.about_closed();
        r.key(0x1C, true);
        assert_eq!(
            r.kinds()[3..],
            [InputKind::KeyDown {
                scan: 0x1C,
                extended: false
            }]
        );
    }
}
