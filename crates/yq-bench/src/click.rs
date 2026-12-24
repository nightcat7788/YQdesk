//! The `click` scenario (design 2.2's M9): the controller presses the
//! mouse, and the press shows up on the controller's screen. On one machine
//! over loopback: the controlled child shows a topmost "click pad" window
//! and injects the clicks with `SendInput`, the controller child sends one
//! click every so often through its input stream (never a real mouse, never
//! Slint's event dispatch), the pad repaints the moment it receives the
//! button-down and stamps when its repaint is done, and the controller
//! reads each frame's `capture_ns`: the first frame captured at or after
//! the pad's repaint stamp is the first one that shows the click, and its
//! present time minus the send time is `click_to_glass_ms`.
//!
//! Since fix F4 this scenario's controller window presents paced
//! (`AutoVsync`/FIFO — the stream and first-frame scenarios' window keeps
//! `Immediate`): an unpaced window on the captured desktop feeds the
//! compositor past the refresh rate and voids the run, and pacing puts the
//! wait for the vertical blank into `render_done_ns`, so into
//! `click_to_glass_ms`. The 40 ms M9 gate was set before that (see
//! `report::BenchThresholds`).
//!
//! Why timestamps and not a pixel read-back: timestamps. The pad stamps
//! after its synchronous repaint (`UpdateWindow` returned), and a frame's
//! `capture_ns` is the compositor's present time for that frame, so a frame
//! captured at or after the stamp carries the repainted pad. The two
//! children are separate processes whose `monotonic_ns()` clocks each
//! anchor at their own first read; the session's clock-sync offset joins
//! them (`measure`). Reading pixels would hook the present path and slow
//! down what is being measured; the results document states this reading.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLMHF_INJECTED, MSLLHOOKSTRUCT,
    SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL,
};
use yq_core::stats::{Samples, StageStat};

use yq_core::protocol::{InputEvent, InputKind, MouseButton};

use crate::report::{NETWORK_LABEL, Report, write_json};
use crate::stream::{
    CHILD_GRACE, ChildGuard, Detail, Source, WorkDirGuard, child_notes, controlled_command,
    controller_command, create_parent_dirs, ensure_stage_measured, ensure_success, keep_stages,
    load_note, parse_report_json, resolve_bench_exe,
};
use crate::{ControlledArgs, ControllerArgs};

/// How long the stream runs before the first click is sent.
pub const WARM_UP_NS: u64 = 700_000_000;
/// How long the mouse button is held.
pub const HOLD_NS: u64 = 8_000_000;
/// How long each click is observed before the next one is sent.
pub const SETTLE_NS: u64 = 200_000_000;
/// The pause after one click settled before the next is sent.
pub const PAUSE_NS: u64 = 100_000_000;

/// The start of the note every click report carries:
/// `click: <landed> of <total> landed on the pad`.
pub const CLICK_NOTE: &str = "click: ";

/// One click as the controller child saw it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClickRecord {
    /// 1-based: the order the clicks were sent in.
    pub index: u32,
    pub sent_ns: u64,
    /// `(capture_ns, render_done_ns)` of every frame captured after the
    /// click was sent — the hold included — in capture order.
    pub frames: Vec<(u64, Option<u64>)>,
}

/// What one click measured, in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClickSample {
    /// The controller sent the click → the pad had repainted itself.
    pub to_pad_ms: Option<f64>,
    /// The controller sent the click → a frame that shows the pad's repaint
    /// had rendered in the controller's window.
    pub to_glass_ms: Option<f64>,
    /// The pad repainted → that frame rendered.
    pub pad_to_glass_ms: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    WarmUp,
    Idle,
    Held,
    Settling,
    Done,
}

/// Sends one click after another and keeps the frames captured after each.
/// The controller child's measurement loop advances it; `now` is
/// `monotonic_ns()`, so tests drive it on their own clock.
pub struct Clicker<'a> {
    target: (u16, u16),
    remaining: u32,
    seq: u32,
    next_step_ns: u64,
    phase: Phase,
    current: ClickRecord,
    records: Vec<ClickRecord>,
    send: Box<dyn FnMut(InputEvent) + 'a>,
}

fn button((x, y): (u16, u16), down: bool) -> InputKind {
    InputKind::MouseButton {
        button: MouseButton::Left,
        down,
        x,
        y,
    }
}

impl<'a> Clicker<'a> {
    /// `count` clicks at `target` (the wire's 0..65535 axes), the first one
    /// [`WARM_UP_NS`] after `started_ns`. `send` is the session's input
    /// sender.
    pub fn new(
        count: u32,
        target: (u16, u16),
        started_ns: u64,
        send: impl FnMut(InputEvent) + 'a,
    ) -> Self {
        Self {
            target,
            remaining: count,
            seq: 0,
            next_step_ns: started_ns + WARM_UP_NS,
            phase: Phase::WarmUp,
            current: ClickRecord {
                index: 0,
                sent_ns: 0,
                frames: Vec::new(),
            },
            records: Vec::new(),
            send: Box::new(send),
        }
    }

    /// Feeds the frames drained since the last call — `(seq, capture_ns,
    /// render_done_ns)` — and moves the machine on to `now`.
    pub fn advance(&mut self, now: u64, frames: impl IntoIterator<Item = (u64, u64, Option<u64>)>) {
        // 从按下那一刻起就收帧（hold 也在内）：点击后 pad 重画之前捕获的帧
        // 本来就不该算（帧匹配器会跳过它们），但按下到 pad 重画之间捕获的
        // 帧必须留着——最早能带着这次点击的帧完全可能落在 hold 里；从
        // Settling 才开始收帧会把这条边界推迟整整一个 hold + 一拍。
        if matches!(self.phase, Phase::Held | Phase::Settling) {
            self.current.frames.extend(
                frames
                    .into_iter()
                    .map(|(_seq, capture_ns, render_done_ns)| (capture_ns, render_done_ns)),
            );
        }
        if self.phase == Phase::WarmUp {
            if now < self.next_step_ns {
                return;
            }
            self.phase = Phase::Idle;
        }
        match self.phase {
            Phase::Done | Phase::WarmUp => {}
            Phase::Idle => {
                if self.remaining == 0 {
                    self.phase = Phase::Done;
                } else if now >= self.next_step_ns {
                    self.seq += 1;
                    (self.send)(InputEvent {
                        seq: self.seq,
                        t_ns: now,
                        kind: button(self.target, true),
                    });
                    self.current = ClickRecord {
                        index: self.records.len() as u32 + 1,
                        sent_ns: now,
                        frames: Vec::new(),
                    };
                    self.phase = Phase::Held;
                    self.next_step_ns = now + HOLD_NS;
                }
            }
            Phase::Held => {
                if now >= self.next_step_ns {
                    self.seq += 1;
                    (self.send)(InputEvent {
                        seq: self.seq,
                        t_ns: now,
                        kind: button(self.target, false),
                    });
                    self.phase = Phase::Settling;
                    self.next_step_ns = now + SETTLE_NS;
                }
            }
            Phase::Settling => {
                if now >= self.next_step_ns {
                    self.records.push(std::mem::take(&mut self.current));
                    self.remaining -= 1;
                    self.phase = Phase::Idle;
                    self.next_step_ns = now + PAUSE_NS;
                }
            }
        }
    }

    /// True once every click was sent and settled.
    #[cfg(test)]
    pub fn is_done(&self) -> bool {
        self.phase == Phase::Done
    }

    /// The clicks sent so far, in order.
    pub fn records(&self) -> &[ClickRecord] {
        &self.records
    }
}

/// Joins the controller's clicks with the pad's paint stamps. Returns one
/// sample per click and how many clicks did not land on the pad.
///
/// The pad stamps the moment its repaint is done, and a frame's
/// `capture_ns` is the compositor's present time, so the first frame
/// captured at or after the stamp is the first one that shows the repaint.
///
/// Two processes, two clocks: each child's `monotonic_ns()` anchors at its
/// own first read, so the pad's stamp cannot be subtracted from the send
/// time directly. `clock_offset_ns` is the session's estimate,
/// **controlled − controller** (`yq_core::clock`), the same number
/// `ClockSync::glass_to_glass_ns` adds to `render_done − capture`: a
/// controlled-axis instant `t` reads `t − clock_offset_ns` on the
/// controller's axis. The pad's stamp and `capture_ns` are both
/// controlled-axis (the frame match stays on that axis); `sent_ns` and
/// `render_done_ns` are controller-axis.
pub fn measure(
    records: &[ClickRecord],
    painted_ns: &[u64],
    clock_offset_ns: i64,
) -> (Vec<ClickSample>, u32) {
    let offset = i128::from(clock_offset_ns);
    let mut cursor = 0usize;
    let mut matched = 0usize;
    let samples = records
        .iter()
        .enumerate()
        .map(|(i, record)| {
            let none = ClickSample {
                to_pad_ms: None,
                to_glass_ms: None,
                pad_to_glass_ms: None,
            };
            let start = i128::from(record.sent_ns);
            let next_sent = records.get(i + 1).map(|r| i128::from(r.sent_ns));
            // Skip any stray pad timestamps that landed before this click was sent.
            while cursor < painted_ns.len() && (i128::from(painted_ns[cursor]) - offset) < start {
                cursor += 1;
            }
            let Some(&painted) = painted_ns.get(cursor) else {
                return none;
            };
            // The pad's stamp onto the controller's axis (see above).
            let painted_controller_ns = i128::from(painted) - offset;
            if next_sent.is_some_and(|end| painted_controller_ns >= end) {
                return none;
            }
            cursor += 1;
            matched += 1;
            let shown = record
                .frames
                .iter()
                .find(|(capture_ns, render_done_ns)| {
                    *capture_ns >= painted && render_done_ns.is_some()
                })
                .and_then(|(_, render_done_ns)| *render_done_ns);
            ClickSample {
                to_pad_ms: Some((painted_controller_ns - start) as f64 / 1e6),
                to_glass_ms: shown.map(|render| (render as f64 - record.sent_ns as f64) / 1e6),
                pad_to_glass_ms: shown
                    .map(|render| (i128::from(render) - painted_controller_ns) as f64 / 1e6),
            }
        })
        .collect();
    let unmatched_clicks = records.len().saturating_sub(matched);
    let unmatched_stamps = painted_ns.len().saturating_sub(matched);
    let missed = (unmatched_clicks + unmatched_stamps) as u32;
    (samples, missed)
}

/// The stages a click report carries besides the stream ones.
pub fn click_stages(samples: &[ClickSample]) -> Vec<StageStat> {
    let stage = |name: &str, pick: fn(&ClickSample) -> Option<f64>| {
        let mut values = Samples::new();
        for sample in samples {
            if let Some(value) = pick(sample) {
                values.push(value);
            }
        }
        StageStat::new(name, "ms", &values)
    };
    vec![
        stage("click_to_glass_ms", |s| s.to_glass_ms),
        stage("click_to_pad_ms", |s| s.to_pad_ms),
        stage("pad_to_glass_ms", |s| s.pad_to_glass_ms),
    ]
}

/// The wire coordinates — the 0..65535 axes of the primary screen — of a
/// screen rectangle's centre.
pub fn click_target(
    (x, y, w, h): (i32, i32, i32, i32),
    (screen_w, screen_h): (i32, i32),
) -> (u16, u16) {
    let axis = |pixel: i32, size: i32| {
        (f64::from(pixel) / f64::from(size - 1) * 65535.0)
            .round()
            .clamp(0.0, 65535.0) as u16
    };
    (axis(x + w / 2, screen_w), axis(y + h / 2, screen_h))
}

/// The controller child's clicks as the JSON its report's `extra` carries,
/// with the session's clock offset (controlled − controller, ns;
/// `yq_core::clock`) beside them — the number the parent converts the pad's
/// stamps with (see `measure`, `clock_offset_from_extra`). `None`
/// serializes as `null` (no pong established an estimate), which the
/// parent's parse refuses.
pub fn clicks_to_json(records: &[ClickRecord], clock_offset_ns: Option<i64>) -> serde_json::Value {
    serde_json::json!({
        "click": {
            "clock_offset_ns": clock_offset_ns,
            "clicks": records.iter().map(|record| serde_json::json!({
                "index": record.index,
                "sent_ns": record.sent_ns,
                "frames": record.frames.iter()
                    .map(|(capture_ns, render_done_ns)| serde_json::json!([capture_ns, render_done_ns]))
                    .collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        }
    })
}

/// The clicks out of that JSON.
pub fn records_from_extra(extra: &serde_json::Value) -> Result<Vec<ClickRecord>, String> {
    let field = |value: &serde_json::Value, what: &str| {
        value
            .as_u64()
            .map(|number| number as u32)
            .ok_or_else(|| format!("a click record has no {what}"))
    };
    let clicks = extra
        .pointer("/click/clicks")
        .and_then(|value| value.as_array())
        .ok_or("the controller's report carries no click records")?;
    clicks
        .iter()
        .map(|click| {
            let frames = click["frames"]
                .as_array()
                .ok_or("a click record has no frames")?
                .iter()
                .map(|frame| {
                    let capture_ns = frame[0].as_u64().ok_or("a frame has no capture time")?;
                    Ok((capture_ns, frame[1].as_u64()))
                })
                .collect::<Result<Vec<_>, String>>()?;
            Ok(ClickRecord {
                index: field(&click["index"], "index")?,
                sent_ns: click["sent_ns"]
                    .as_u64()
                    .ok_or("a click record has no send time")?,
                frames,
            })
        })
        .collect()
}

/// `click: <landed> of <total> landed on the pad`.
pub fn click_note(landed: u32, total: u32) -> String {
    format!("{CLICK_NOTE}{landed} of {total} landed on the pad")
}

/// `(landed, total)` from the click note; `None` when the report has none.
pub fn landed_from_notes(notes: &[String]) -> Option<(u32, u32)> {
    let note = notes.iter().find(|note| note.starts_with(CLICK_NOTE))?;
    let mut words = note[CLICK_NOTE.len()..].split_whitespace();
    let landed = words.next()?.parse().ok()?;
    let total = words.nth(1)?.parse().ok()?;
    Some((landed, total))
}

/// The session's clock offset (controlled − controller, in nanoseconds)
/// out of the controller child's report `extra` (the typed
/// `click.clock_offset_ns` field `clicks_to_json` writes beside the click
/// records). Loud on both failure modes: a report without the field (and
/// one where no pong established an estimate — `null`) is a `no clock
/// offset` error, a value that is not a number its own error — the split
/// must never quietly fall back to the offset-less wrong subtraction (see
/// `measure`).
pub fn clock_offset_from_extra(extra: &serde_json::Value) -> Result<i64, String> {
    let value = extra.pointer("/click/clock_offset_ns").ok_or(
        "the controller's report carries no clock offset in its extra \
         (extra.click.clock_offset_ns)",
    )?;
    value.as_i64().ok_or_else(|| {
        "the controller's clock offset is not a number (extra.click.clock_offset_ns)".to_string()
    })
}

/// The start of the note a click report carries when the watch saw a
/// person's input while the clicker ran; the report's `--check` fails a run
/// on it (see `crate::report`), like the display's
/// [`crate::display::NOT_HELD_NOTE`].
pub(crate) const USER_INPUT_NOTE: &str = "user input: returned";

/// The full note line (pure): what the watch saw and when.
pub(crate) fn user_input_returned_note() -> String {
    format!(
        "{USER_INPUT_NOTE}: a person's input — a mouse or keyboard event the \
         low-level hooks did not mark injected — reached the machine while the \
         clicker ran; the numbers do not count"
    )
}

/// The prefix of the report's line that says whether the user-input watch
/// was armed (the style of the `display:` and `controller window:` lines).
pub(crate) const USER_INPUT_WATCH_NOTE: &str = "user input watch: ";

/// The report's watch line (pure): a click run is always armed (the
/// scenario refuses to click without both hooks); the other runs send no
/// clicks and arm nothing.
pub(crate) fn user_input_watch_note(armed: bool) -> String {
    if armed {
        format!(
            "{USER_INPUT_WATCH_NOTE}armed: low-level mouse and keyboard hooks watched \
             for a person's input while the clicker ran (injected events are ignored)"
        )
    } else {
        format!("{USER_INPUT_WATCH_NOTE}not armed (this run sent no clicks)")
    }
}

/// The stop flag the hook procedures set on the first event that is not
/// marked injected, and the clicker's loop checks. This process runs one
/// session, and the watch resets the flag when it arms.
static USER_INPUT_STOP: AtomicBool = AtomicBool::new(false);

/// Whether the watch has seen a person's input.
pub(crate) fn user_input_stop_requested() -> bool {
    USER_INPUT_STOP.load(Ordering::Relaxed)
}

/// The watch's pure decision for the mouse hook: an event whose
/// low-level-hook flags carry `LLMHF_INJECTED` (= 1) was injected
/// (`SendInput`, `keybd_event`/`mouse_event` — the bench's own clicks are
/// among them, as is any other program's) and is not a person; an event
/// without that flag is.
pub(crate) fn is_user_mouse_input(flags: u32) -> bool {
    flags & LLMHF_INJECTED == 0
}

/// The same decision for the keyboard hook, with the keyboard struct's own
/// injected mark: `KBDLLHOOKSTRUCT.flags` speaks `LLKHF_*`, where the
/// injected mark is `LLKHF_INJECTED` (= 16) — NOT the mouse's `LLMHF_INJECTED`
/// (= 1); the two marks differ, and bit 1 of the keyboard flags is
/// `LLKHF_EXTENDED`. Judging a keyboard event on the mouse's bit would
/// classify a person's every extended key (arrows, Delete, Home/End,
/// Insert, the numpad, the Win key) as an injection.
pub(crate) fn is_user_keyboard_input(flags: u32) -> bool {
    flags & LLKHF_INJECTED.0 == 0
}

/// The user-input watch for the click scenario: two low-level hooks
/// (`WH_MOUSE_LL` and `WH_KEYBOARD_LL`, `SetWindowsHookExW`) held for the
/// duration of the clicking and removed when the run ends. A hook event
/// whose flags are marked injected is an injection — the bench's own or
/// another program's — and is ignored; the first event without that mark
/// is a person, and its procedure sets the stop flag the clicker's loop
/// checks. The procedures observe only: they always call `CallNextHookEx`,
/// and they never swallow an event, log, allocate or block — the system
/// delivers them on the installing thread's message loop.
///
/// The hooks are installed on this process's own message-pumping thread,
/// the bench window's UI thread (see `crate::controller::spawn_ui_thread`):
/// low-level hooks must sit on a thread that pumps messages, and that is
/// the one this process already has. The pad's window and its pump live in
/// the controlled child — a different process, whose flag could never
/// reach this process's clicker — so the pad's thread is not the installing
/// one. Arming and disarming travel to the UI thread through
/// `slint::invoke_from_event_loop`, and the caller waits bounded for the
/// outcome.
///
/// Fail closed: the watch is armed only when BOTH hooks installed — if the
/// second install fails, the first comes off again and the error names the
/// hook that failed. A run never starts its clicker without both hooks.
pub(crate) struct UserInputWatch {
    /// The two hook handles as raw values: the hooks are installed and
    /// removed on the same thread, and the values only travel between the
    /// `invoke_from_event_loop` closures as plain integers.
    mouse: usize,
    keyboard: usize,
}

/// How long arming may take: the UI thread answers within an event-loop
/// turn, and the bound only turns a wedged loop into a reported failure.
const ARM_BOUND: Duration = Duration::from_secs(5);
/// How long the removal may take (the same reasoning, at the run's end).
const DISARM_BOUND: Duration = Duration::from_secs(5);

/// The mouse hook's procedure: a person's event sets the stop flag, and
/// every event passes on.
unsafe extern "system" fn mouse_hook_proc(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if ncode >= 0 {
        // SAFETY: for `WH_MOUSE_LL` the system passes `lparam` as a pointer
        // to the event's own `MSLLHOOKSTRUCT`; only its flags are read.
        let event = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        if is_user_mouse_input(event.flags) {
            USER_INPUT_STOP.store(true, Ordering::Relaxed);
        }
    }
    // SAFETY: the chain call forwards the arguments the system gave this
    // one; the hook observes and never swallows.
    unsafe { CallNextHookEx(Some(HHOOK::default()), ncode, wparam, lparam) }
}

/// The keyboard hook's procedure, with the same discipline as the mouse's.
unsafe extern "system" fn keyboard_hook_proc(
    ncode: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if ncode >= 0 {
        // SAFETY: for `WH_KEYBOARD_LL` the system passes `lparam` as a
        // pointer to the event's own `KBDLLHOOKSTRUCT`; only its flags are
        // read.
        let event = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        if is_user_keyboard_input(event.flags.0) {
            USER_INPUT_STOP.store(true, Ordering::Relaxed);
        }
    }
    // SAFETY: as in `mouse_hook_proc`.
    unsafe { CallNextHookEx(Some(HHOOK::default()), ncode, wparam, lparam) }
}

/// Installs both hooks on the calling thread; both installed, or none.
fn install_hooks() -> Result<UserInputWatch, String> {
    // SAFETY: an argument-only call returning this process's own module
    // handle; the system ignores it for the low-level hooks but the call
    // takes one.
    let hmodule =
        unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW: {e}"))?;
    let hinstance = HINSTANCE(hmodule.0);
    // SAFETY: the hooks are installed on this thread — the UI thread, whose
    // event loop delivers their callbacks for as long as the watch lives —
    // and the procedures only touch the stop flag and always pass the call
    // on.
    let mouse =
        unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), Some(hinstance), 0) }
            .map_err(|error| format!("SetWindowsHookExW(WH_MOUSE_LL): {error}"))?;
    let keyboard =
        unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook_proc), Some(hinstance), 0) }
            .map_err(|error| {
                // SAFETY: the mouse hook came from the install above and is removed
                // nowhere else: the run never keeps half a watch.
                unsafe {
                    let _ = UnhookWindowsHookEx(mouse);
                }
                format!("SetWindowsHookExW(WH_KEYBOARD_LL): {error}")
            })?;
    Ok(UserInputWatch {
        mouse: mouse.0 as usize,
        keyboard: keyboard.0 as usize,
    })
}

impl UserInputWatch {
    /// Removes both hooks; runs on the thread that installed them. The
    /// returned lines name the hooks that would not come off (empty means
    /// both did).
    fn unhook(self) -> Vec<String> {
        let mut failures = Vec::new();
        for (what, handle) in [
            ("WH_MOUSE_LL", self.mouse),
            ("WH_KEYBOARD_LL", self.keyboard),
        ] {
            let hook = HHOOK(handle as *mut core::ffi::c_void);
            // SAFETY: the handle came from `install_hooks` and has not been
            // removed before.
            if let Err(error) = unsafe { UnhookWindowsHookEx(hook) } {
                failures.push(format!("UnhookWindowsHookEx({what}): {error}"));
            }
        }
        failures
    }
}

/// Arms the watch: resets the stop flag, then installs both hooks on the
/// UI thread and waits bounded for the outcome. Fail closed: the error
/// names the hook that failed, and the caller must not start the clicker.
pub(crate) fn arm_user_input_watch() -> Result<UserInputWatch, String> {
    USER_INPUT_STOP.store(false, Ordering::Relaxed);
    let outcome: Arc<Mutex<Option<Result<UserInputWatch, String>>>> = Arc::new(Mutex::new(None));
    let cell = Arc::clone(&outcome);
    slint::invoke_from_event_loop(move || {
        *cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(install_hooks());
    })
    .map_err(|error| format!("the UI thread refused the watch-arm call: {error}"))?;
    let deadline = Instant::now() + ARM_BOUND;
    loop {
        let taken = outcome.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(result) = taken {
            return result;
        }
        if Instant::now() >= deadline {
            // The install may still land after this bound: its hooks then
            // end when the installing thread exits, and this process is on
            // its way out already.
            return Err(format!(
                "the UI thread did not arm the user-input watch within {ARM_BOUND:?}"
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Removes the watch's hooks on the UI thread and warns about the ones
/// that would not come off — a failed removal is a warn, never a run
/// failure. Bounded: the UI thread is idle in its event loop here and
/// answers within a turn.
pub(crate) fn disarm_user_input_watch(watch: UserInputWatch) {
    let failures: Arc<Mutex<Option<Vec<String>>>> = Arc::new(Mutex::new(None));
    let cell = Arc::clone(&failures);
    if let Err(error) = slint::invoke_from_event_loop(move || {
        *cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(watch.unhook());
    }) {
        tracing::warn!(
            "the user-input watch could not be removed: {error}; the hooks end with the \
             thread that installed them"
        );
        return;
    }
    let deadline = Instant::now() + DISARM_BOUND;
    let failures = loop {
        let taken = failures.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(failures) = taken {
            break failures;
        }
        if Instant::now() >= deadline {
            break vec![
                "the UI thread did not report the removal in time; the hooks end with the \
                 thread that installed them"
                    .to_string(),
            ];
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    for failure in failures {
        tracing::warn!("the user-input watch was not fully removed: {failure}");
    }
}

/// Everything one `click` run needs; `skip_quiet_window` exists only for
/// tests (the CLI never sets it — a report from a skipped quiet wait cannot
/// count as evidence).
#[derive(Debug, Clone)]
pub struct ClickOpts {
    pub clicks: u32,
    pub out: PathBuf,
    pub check: bool,
    pub skip_quiet_window: bool,
}

/// The click run films the desktop at the stream scenario's reference size
/// and bitrate, for this many seconds.
const CLICK_WIDTH: u16 = 1920;
const CLICK_HEIGHT: u16 = 1080;
const CLICK_BITRATE_KBPS: u32 = 8000;
const CLICK_SECONDS: u64 = 45;

/// The click pad's size on the screen (centred, see `run_click`).
const PAD_WIDTH: i32 = 400;
const PAD_HEIGHT: i32 = 300;

/// Runs one `click` measurement: waits for the quiet window unless
/// skipped, spawns the two child roles — the controlled one with the click
/// pad over the desktop, the controller one sending `opts.clicks` clicks
/// through its input stream — waits for both under a hard cap, joins the
/// controller's clicks with the pad's stamps and writes the final report to
/// `opts.out`. No printing (the caller owns the table).
///
/// This scenario really moves the mouse cursor and clicks: it is only ever
/// run on an unlocked desktop with nobody at the machine (the plan's
/// measurement step, Task 18, runs it — never a test).
pub fn run_click(opts: ClickOpts) -> Result<Report, String> {
    // 先开每显示器 DPI 感知再取屏幕度量：父进程没感知时拿到的是虚化坐标，和子进程窗口的物理像素不是同一套，缩放屏上点击板矩形和注入目标对不上，点击全落空。
    yq_platform_windows::dpi::enable_per_monitor_v2()
        .map_err(|e| format!("enabling per-monitor-v2 DPI: {e}"))?;
    // 显示器亮着的整个场景才算数（见 `display` 模块）：等安静窗口之前就唤醒
    // 并保持，运行结束时放开——与 `run_stream` 同一套。
    let (_display, display_note) = crate::display::DisplayOn::keep_on();
    let load = load_note(opts.skip_quiet_window);
    let bench_exe = resolve_bench_exe()?;
    let work = WorkDirGuard::create()?;
    let ticket = work.path().join("ticket.txt");
    let child_report = work.path().join("controller-report.json");
    let click_log = work.path().join("click-log.json");
    create_parent_dirs(&opts.out)?;

    // 点击板 400x300 放在主屏正中；点击落在它的中心（线的 0..65535 坐标）。
    let screen = primary_screen_size()?;
    let rect = (
        (screen.0 - PAD_WIDTH) / 2,
        (screen.1 - PAD_HEIGHT) / 2,
        PAD_WIDTH,
        PAD_HEIGHT,
    );
    let target = click_target(rect, screen);
    let click_rect = format!("{},{},{},{}", rect.0, rect.1, rect.2, rect.3);
    let click_target_text = format!("{},{}", target.0, target.1);

    let wait_cap = Duration::from_secs(CLICK_SECONDS + 60);
    let mut children = ChildGuard::default();

    children.spawn(
        controlled_command(
            &bench_exe,
            &ControlledArgs {
                ticket_file: ticket.clone(),
                seconds: CLICK_SECONDS,
                width: CLICK_WIDTH,
                height: CLICK_HEIGHT,
                bitrate_kbps: Some(CLICK_BITRATE_KBPS),
                source: Source::Desktop,
                detail: Detail::Rich,
                fps_cap: 0,
                runs: 1,
                click_pad: true,
                click_rect: Some(click_rect),
                click_log: Some(click_log.clone()),
            },
        )?
        .env("YQ_BENCH_LOAD_NOTE", &load)
        .env("YQ_BENCH_DISPLAY_NOTE", &display_note)
        .env("YQ_BENCH_SOURCE", Source::Desktop.as_label()),
    )?;
    std::thread::sleep(CHILD_GRACE);
    children.spawn(
        controller_command(
            &bench_exe,
            &ControllerArgs {
                ticket_file: ticket.clone(),
                seconds: CLICK_SECONDS,
                report: child_report.clone(),
                no_window_exclusion: false,
                click: Some(opts.clicks),
                click_target: Some(click_target_text),
            },
        )?
        .env("YQ_BENCH_LOAD_NOTE", &load)
        .env("YQ_BENCH_DISPLAY_NOTE", &display_note)
        .env("YQ_BENCH_SOURCE", Source::Desktop.as_label()),
    )?;

    // 上限 秒数 + 60 秒；超时或失败时 guard 的 Drop 会杀掉并收割两个孩子。
    // wait_taken 依次取走并等待：wait_last 永远盯着最后一个孩子（主控端），
    // 第二次调用会把主控端等两遍，被控端的退出状态就没人读了。
    let status = children.wait_taken(wait_cap, "the controller child")?;
    ensure_success(status, "the controller child")?;
    let status = children.wait_taken(wait_cap, "the controlled child")?;
    ensure_success(status, "the controlled child")?;

    let text = std::fs::read_to_string(&child_report)
        .map_err(|e| format!("reading {}: {e}", child_report.display()))?;
    let child = parse_report_json(&text)?;
    // Nothing rendered means no measurement happened (review A1), and the
    // pad must have stamped at least one landing for the same reason.
    ensure_stage_measured(&child, "glass_to_glass_ms")?;
    let painted = read_painted_ns(&click_log)?;

    let records = records_from_extra(&child["extra"])?;
    // 点击板的戳在被控子进程的钟上，三个数字里有两个要跨进程相减：取会话
    // 的时钟偏移（controlled − controller，见 measure）把两条时间线接起来。
    // 偏移是子报告 extra 里带类型的数字（clicks_to_json 写在点击记录旁边），
    // 缺了或不是数字都按运行失败处理——绝不悄悄回到没有偏移的错误拆分上。
    // 没有 pong 就没有偏移——那样的报告连 glass_to_glass 都没有，上面已经
    // 拦下了；这里的错误只是把缺失说清楚。
    let clock_offset = clock_offset_from_extra(&child["extra"])?;
    let (samples, missed) = measure(&records, &painted, clock_offset);
    let landed = u32::try_from(records.len())
        .unwrap_or(u32::MAX)
        .saturating_sub(missed);
    let mut stages = click_stages(&samples);
    stages.extend(keep_stages(
        &child,
        &["glass_to_glass_ms", "frame_interval_ms"],
    )?);
    let mut notes = child_notes(&child)?;
    notes.push(click_note(landed, opts.clicks));

    let report = Report {
        title: format!("click {CLICK_WIDTH}x{CLICK_HEIGHT} desktop loopback {CLICK_SECONDS} s",),
        env: child.get("env").cloned().unwrap_or(Value::Null),
        network_label: NETWORK_LABEL.to_string(),
        stages,
        notes,
        extra: None,
    };

    write_json(&opts.out, &report).map_err(|e| format!("writing {}: {e}", opts.out.display()))?;
    Ok(report)
}

/// The primary screen's size in pixels (`GetSystemMetrics`); the click pad
/// is placed inside it and the clicks' wire coordinates are scaled to it.
#[cfg(windows)]
fn primary_screen_size() -> Result<(i32, i32), String> {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

    let (width, height) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    if width <= 0 || height <= 0 {
        return Err(format!(
            "GetSystemMetrics reported a {width}x{height} primary screen"
        ));
    }
    Ok((width, height))
}

#[cfg(not(windows))]
fn primary_screen_size() -> Result<(i32, i32), String> {
    Err("the click scenario measures a Windows desktop".to_string())
}

/// The pad's landing stamps out of its JSON log (one object, key
/// `painted_ns`, the stamps in landing order).
fn read_painted_ns(path: &std::path::Path) -> Result<Vec<u64>, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let value: Value =
        serde_json::from_str(&text).map_err(|e| format!("parsing {}: {e}", path.display()))?;
    let stamps = value
        .get("painted_ns")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{} carries no painted_ns", path.display()))?;
    stamps
        .iter()
        .map(|stamp| {
            stamp.as_u64().ok_or_else(|| {
                format!(
                    "a painted_ns entry in {} is not a timestamp",
                    path.display()
                )
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use windows::Win32::UI::WindowsAndMessaging::{
        LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_LOWER_IL_INJECTED, LLMHF_LOWER_IL_INJECTED,
    };

    const MS: u64 = 1_000_000;

    struct Rig {
        sent: Arc<Mutex<Vec<InputEvent>>>,
        clicker: Clicker<'static>,
        now: u64,
    }

    fn rig(count: u32) -> Rig {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&sent);
        Rig {
            sent,
            clicker: Clicker::new(count, (32768, 32768), 0, move |event| {
                sink.lock().unwrap().push(event)
            }),
            now: 0,
        }
    }

    impl Rig {
        fn tick(&mut self, ms: u64) {
            self.now += ms * MS;
            self.clicker.advance(self.now, []);
        }

        fn downs(&self) -> usize {
            self.sent
                .lock()
                .unwrap()
                .iter()
                .filter(|event| matches!(event.kind, InputKind::MouseButton { down: true, .. }))
                .count()
        }

        fn sent(&self) -> Vec<InputEvent> {
            self.sent.lock().unwrap().clone()
        }
    }

    fn record(index: u32, sent_ns: u64, frames: Vec<(u64, Option<u64>)>) -> ClickRecord {
        ClickRecord {
            index,
            sent_ns,
            frames,
        }
    }

    #[test]
    fn clicks_wait_for_the_warm_up_are_held_briefly_and_pause_between() {
        let mut r = rig(3);
        r.tick(WARM_UP_NS / MS - 1);
        assert!(r.sent().is_empty(), "a click was sent during the warm-up");
        r.tick(1);
        assert_eq!(r.downs(), 1);
        let first = r.sent()[0].clone();
        assert_eq!((first.seq, first.t_ns), (1, WARM_UP_NS));
        assert!(matches!(
            first.kind,
            InputKind::MouseButton {
                button: MouseButton::Left,
                down: true,
                x: 32768,
                y: 32768
            }
        ));
        r.tick(HOLD_NS / MS - 1);
        assert_eq!(
            r.sent().len(),
            1,
            "the button was released before its hold time"
        );
        r.tick(1);
        assert_eq!(r.sent().len(), 2);
        r.tick(SETTLE_NS / MS - 1);
        assert!(r.clicker.records().is_empty());
        r.tick(1);
        assert_eq!(r.clicker.records().len(), 1);
        r.tick(PAUSE_NS / MS - 1);
        assert_eq!(
            r.downs(),
            1,
            "the next click came before the pause was over"
        );
        r.tick(1);
        assert_eq!(r.downs(), 2);
    }

    /// Fix F2: frames are collected from the button-down on — the first
    /// frame at or after the pad's stamp may be captured while the button is
    /// still held, and dropping the hold's frames put that boundary up to a
    /// hold + tick late. The frame fed during the hold must be kept.
    #[test]
    fn frames_captured_from_the_button_down_are_kept_with_that_click() {
        let mut r = rig(1);
        r.tick(WARM_UP_NS / MS);
        let sent_ns = WARM_UP_NS;
        // While the button is held the settle window has not opened yet.
        r.clicker
            .advance(r.now, [(1, sent_ns + 1, Some(sent_ns + 2))]);
        r.tick(HOLD_NS / MS);
        r.clicker.advance(
            r.now,
            [
                (2, sent_ns + 3, Some(sent_ns + 9)),
                (3, sent_ns + 20, None),
                (4, sent_ns + 35, Some(sent_ns + 40)),
            ],
        );
        r.tick(SETTLE_NS / MS);
        let records = r.clicker.records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].index, 1);
        assert_eq!(records[0].sent_ns, sent_ns);
        assert_eq!(
            records[0].frames,
            [
                (sent_ns + 1, Some(sent_ns + 2)),
                (sent_ns + 3, Some(sent_ns + 9)),
                (sent_ns + 20, None),
                (sent_ns + 35, Some(sent_ns + 40)),
            ]
        );
    }

    #[test]
    fn the_clicker_stops_after_its_count() {
        let mut r = rig(2);
        for _ in 0..200 {
            r.tick(10);
        }
        assert!(r.clicker.is_done());
        assert_eq!(r.sent().len(), 4, "two presses and two releases");
        let seqs: Vec<u32> = r.sent().iter().map(|event| event.seq).collect();
        assert_eq!(seqs, [1, 2, 3, 4]);
        assert_eq!(r.clicker.records().len(), 2);
        assert_eq!(r.clicker.records()[1].index, 2);
    }

    #[test]
    fn a_click_no_frame_confirms_is_recorded_and_the_run_goes_on() {
        let mut r = rig(2);
        r.tick(WARM_UP_NS / MS);
        r.tick(HOLD_NS / MS);
        r.tick(SETTLE_NS / MS);
        assert_eq!(r.clicker.records().len(), 1);
        assert!(r.clicker.records()[0].frames.is_empty());
        r.tick(PAUSE_NS / MS + 1);
        assert_eq!(r.downs(), 2, "the run stopped after an unconfirmed click");
    }

    #[test]
    fn a_landed_click_measures_the_input_path_and_click_to_glass() {
        let sent = 10_000_000_000;
        let painted = sent + 3 * MS;
        let clicks = [record(
            1,
            sent,
            vec![
                (sent + MS, Some(sent + 2 * MS)),
                (painted, Some(sent + 20 * MS)),
            ],
        )];
        // Both timelines on one axis (offset 0): the single-clock case.
        let (samples, missed) = measure(&clicks, &[painted], 0);
        assert_eq!(missed, 0);
        assert_eq!(samples[0].to_pad_ms, Some(3.0));
        assert_eq!(samples[0].to_glass_ms, Some(20.0));
        assert_eq!(samples[0].pad_to_glass_ms, Some(17.0));
    }

    /// Fix F1, on two timelines: the click's records are stamped on the
    /// controller child's clock, the pad's stamp and the frames' capture on
    /// the controlled child's clock, whose origin sat 750 ms later — the
    /// session's offset (controlled − controller, `yq_core::clock`) is
    /// therefore −750 ms. The first desktop run subtracted the raw stamps
    /// and measured a constant −744 ms "latency". The splits must come out
    /// small and positive and must still add up to `click_to_glass_ms`.
    #[test]
    fn two_childrens_clocks_join_through_the_session_offset() {
        let offset_ns: i64 = -750 * (MS as i64);
        // Controller axis: sent at 10 s, the pad repainted 3 ms later, the
        // first frame that shows the repaint rendered 20 ms after the send.
        let sent = 10_000_000_000;
        // Controlled axis: the same instants read 750 ms less.
        let painted = sent + 3 * MS - 750 * MS;
        let clicks = [record(1, sent, vec![(painted + MS, Some(sent + 20 * MS))])];
        let (samples, missed) = measure(&clicks, &[painted], offset_ns);
        assert_eq!(missed, 0);
        assert_eq!(
            samples[0].to_pad_ms,
            Some(3.0),
            "the input path, joined through the offset"
        );
        assert_eq!(samples[0].to_glass_ms, Some(20.0), "one process, unchanged");
        assert_eq!(samples[0].pad_to_glass_ms, Some(17.0));
        let sum = samples[0].to_pad_ms.unwrap() + samples[0].pad_to_glass_ms.unwrap();
        assert!(
            (sum - samples[0].to_glass_ms.unwrap()).abs() < 1e-9,
            "the two splits tile click_to_glass_ms"
        );
    }

    #[test]
    fn frames_captured_before_the_pad_repainted_do_not_count() {
        // Two frames were captured and rendered after the click was sent but
        // before the pad had repainted: they do not show the click.
        let clicks = [record(
            1,
            0,
            vec![
                (2 * MS, Some(4 * MS)),
                (4 * MS, Some(9 * MS)),
                (5 * MS, Some(12 * MS)),
                (6 * MS, Some(13 * MS)),
            ],
        )];
        let (samples, _) = measure(&clicks, &[5 * MS], 0);
        assert_eq!(samples[0].to_glass_ms, Some(12.0));
        assert_eq!(samples[0].pad_to_glass_ms, Some(7.0));
    }

    #[test]
    fn a_frame_that_never_rendered_is_skipped() {
        let clicks = [record(1, 0, vec![(5 * MS, None), (6 * MS, Some(14 * MS))])];
        let (samples, _) = measure(&clicks, &[5 * MS], 0);
        assert_eq!(samples[0].to_glass_ms, Some(14.0));
        // Nothing after the repaint rendered: the click has no glass time.
        let clicks = [record(1, 0, vec![(5 * MS, None)])];
        let (samples, _) = measure(&clicks, &[5 * MS], 0);
        assert_eq!(samples[0].to_glass_ms, None);
        assert_eq!(samples[0].to_pad_ms, Some(5.0));
    }

    #[test]
    fn clicks_that_did_not_land_on_the_pad_are_counted_as_missed() {
        let (samples, missed) = measure(
            &[record(1, 0, vec![]), record(2, 300 * MS, vec![])],
            &[10],
            0,
        );
        assert_eq!(missed, 1);
        assert!(samples[0].to_pad_ms.is_some());
        assert_eq!(samples[1].to_pad_ms, None);
        // More pad stamps than clicks (a stray click reached the pad) counts
        // as a miss too: then something other than the bench clicked.
        let (_, missed) = measure(&[record(1, 0, vec![])], &[10, 20], 0);
        assert_eq!(missed, 1);
    }

    #[test]
    fn a_missed_click_does_not_shift_subsequent_samples() {
        let offset_ns: i64 = -500 * (MS as i64);
        let t1 = 1_000 * MS;
        let t2 = 1_300 * MS;
        let t3 = 1_600 * MS;
        // Click 1 missed completely; clicks 2 and 3 landed 4 ms and 5 ms after
        // they were sent (timestamps converted to the controlled clock).
        let painted2 = (t2 as i64 + 4 * MS as i64 + offset_ns) as u64;
        let painted3 = (t3 as i64 + 5 * MS as i64 + offset_ns) as u64;
        let clicks = [
            record(1, t1, vec![]),
            record(2, t2, vec![(painted2 + MS, Some(t2 + 18 * MS))]),
            record(3, t3, vec![(painted3 + MS, Some(t3 + 21 * MS))]),
        ];
        let (samples, missed) = measure(&clicks, &[painted2, painted3], offset_ns);
        assert_eq!(missed, 1);
        assert_eq!(samples[0].to_pad_ms, None);
        assert_eq!(samples[0].to_glass_ms, None);
        assert_eq!(samples[1].to_pad_ms, Some(4.0));
        assert_eq!(samples[1].to_glass_ms, Some(18.0));
        assert_eq!(samples[1].pad_to_glass_ms, Some(14.0));
        assert_eq!(samples[2].to_pad_ms, Some(5.0));
        assert_eq!(samples[2].to_glass_ms, Some(21.0));
        assert_eq!(samples[2].pad_to_glass_ms, Some(16.0));
    }

    #[test]
    fn the_clicks_travel_through_the_child_report_unchanged() {
        let clicks = [
            record(1, 50, vec![(60, Some(75)), (80, None)]),
            record(2, 100, vec![]),
        ];
        let extra = clicks_to_json(&clicks, Some(-744_433_000));
        assert_eq!(records_from_extra(&extra).unwrap(), clicks);
        // The offset rides beside the records as a typed number (review of
        // fix F1): the parent's parse round-trips it, and a report without
        // the field or with a non-number there fails loudly — never a
        // silent return to the offset-less wrong split.
        assert_eq!(clock_offset_from_extra(&extra), Ok(-744_433_000));
        assert_eq!(
            clock_offset_from_extra(&clicks_to_json(&clicks, None)),
            Err("the controller's clock offset is not a number \
                 (extra.click.clock_offset_ns)"
                .to_string()),
            "no pong serializes as null, which parses as nothing usable"
        );
        assert_eq!(
            clock_offset_from_extra(&serde_json::json!({})),
            Err(
                "the controller's report carries no clock offset in its extra \
                 (extra.click.clock_offset_ns)"
                    .to_string()
            ),
        );
        assert!(records_from_extra(&serde_json::json!({})).is_err());
        let broken = serde_json::json!({"click": {"clicks": [{"index": 1}]}});
        assert!(records_from_extra(&broken).is_err());
    }

    #[test]
    fn the_click_target_is_the_centre_of_the_pad_on_the_wire_axes() {
        // A 400x300 pad centred on a 1920x1080 screen: its centre is pixel
        // (960, 540), and the wire axes map 0..65535 onto 0..1919 and 0..1079
        // (the injector's `MOUSEEVENTF_ABSOLUTE`).
        let rect = (760, 390, 400, 300);
        assert_eq!(click_target(rect, (1920, 1080)), (32785, 32798));
        assert_eq!(click_target((0, 0, 2, 2), (1920, 1080)), (34, 61));
        assert_eq!(
            click_target((1918, 1078, 2, 2), (1920, 1080)),
            (65535, 65535)
        );
    }

    /// The mouse hook's decision: the hook marks injected events, and the
    /// bench's own clicks are injected too — a person is an event without
    /// the injected flag. The note keeps its prefix and says what happened.
    #[test]
    fn the_watch_ignores_injected_events_and_sees_a_person() {
        assert!(is_user_mouse_input(0));
        assert!(!is_user_mouse_input(LLMHF_INJECTED));
        // The lower-integrity injection mark rides beside the plain one.
        assert!(!is_user_mouse_input(
            LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED
        ));
        let note = user_input_returned_note();
        assert!(note.starts_with(USER_INPUT_NOTE), "{note}");
        assert!(
            note.contains("person"),
            "the note says what was seen: {note}"
        );
        assert!(
            note.contains("while the clicker ran"),
            "the note says when: {note}"
        );
    }

    /// The keyboard side of the watch's decision: the keyboard struct's
    /// flags speak `LLKHF_*`, where bit 1 is `LLKHF_EXTENDED` and the
    /// injected mark sits at 16 — a person's extended key (arrows, Delete,
    /// the numpad, the Win key) must not be classified as an injection.
    #[test]
    fn the_keyboard_watch_lets_an_extended_key_through() {
        // The struct's flags reach the decision as their raw value (the
        // hook proc reads `KBDLLHOOKSTRUCT.flags.0`).
        assert!(is_user_keyboard_input(LLKHF_EXTENDED.0));
        assert!(!is_user_keyboard_input(LLKHF_INJECTED.0));
        assert!(!is_user_keyboard_input(
            (LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED).0
        ));
        assert!(is_user_keyboard_input(0));
    }

    #[test]
    fn the_stages_and_the_note_carry_what_the_check_needs() {
        let samples = [
            ClickSample {
                to_pad_ms: Some(3.0),
                to_glass_ms: Some(20.0),
                pad_to_glass_ms: Some(17.0),
            },
            ClickSample {
                to_pad_ms: Some(4.0),
                to_glass_ms: None,
                pad_to_glass_ms: None,
            },
        ];
        let stages = click_stages(&samples);
        assert_eq!(
            stages
                .iter()
                .map(|stage| stage.name.as_str())
                .collect::<Vec<_>>(),
            ["click_to_glass_ms", "click_to_pad_ms", "pad_to_glass_ms"]
        );
        assert_eq!(stages[0].count, 1);
        assert_eq!(stages[0].p50, Some(20.0));
        assert_eq!(stages[1].count, 2);
        assert_eq!(landed_from_notes(&[click_note(99, 100)]), Some((99, 100)));
        assert_eq!(landed_from_notes(&["display: NOT held".to_string()]), None);
    }
}
