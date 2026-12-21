use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, Once, OnceLock};

use slint::ComponentHandle as _;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use yq_app_desktop::stream_input::{Capture, InputSink, SharedCapture, attach};
use yq_app_desktop::stream_panel::{TOOLBAR_DWELL, attach_panel};
use yq_app_desktop::ui::StreamWindow;
use yq_core::panel::{Effect, PanelState};
use yq_core::protocol::{InputEvent, InputKind, MouseButton};

struct Headless;

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

/// Slint's platform and its windows belong to one thread. Every test hands
/// its body to that thread and gets the result back: a failed assertion
/// fails its own test with its message, and nothing waits if the thread is
/// gone.
fn on_ui_thread(body: impl FnOnce() + Send + 'static) {
    static JOBS: OnceLock<mpsc::Sender<Box<dyn FnOnce() + Send>>> = OnceLock::new();
    static START: Once = Once::new();
    START.call_once(|| {
        let (sender, jobs) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
        JOBS.set(sender).unwrap();
        std::thread::spawn(move || {
            slint::platform::set_platform(Box::new(Headless)).unwrap();
            for job in jobs {
                job();
            }
        });
    });
    let (done, finished) = mpsc::channel::<Result<(), String>>();
    JOBS.get()
        .unwrap()
        .send(Box::new(move || {
            let outcome = catch_unwind(AssertUnwindSafe(body)).map_err(|payload| {
                if let Some(text) = payload.downcast_ref::<&str>() {
                    (*text).to_string()
                } else if let Some(text) = payload.downcast_ref::<String>() {
                    text.clone()
                } else {
                    "the UI thread panicked".to_string()
                }
            });
            let _ = done.send(outcome);
        }))
        .unwrap();
    if let Err(message) = finished.recv().unwrap() {
        panic!("{message}");
    }
}

/// Keeps every event the capture sends.
#[derive(Default)]
struct Recorder(Mutex<Vec<InputEvent>>);

impl InputSink for Recorder {
    fn send(&self, event: InputEvent) {
        self.0.lock().unwrap().push(event);
    }
}

impl Recorder {
    fn kinds(&self) -> Vec<InputKind> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|event| event.kind.clone())
            .collect()
    }
}

/// A shown 1920x1080 window wired to a capture that records. The capture
/// comes along: the toolbar's text goes to it.
fn capturing() -> (StreamWindow, Arc<Recorder>, SharedCapture) {
    let recorder = Arc::new(Recorder::default());
    let ui = window();
    let capture = Rc::new(RefCell::new(Capture::new(recorder.clone())));
    attach(&ui, Rc::clone(&capture));
    (ui, recorder, capture)
}

/// A shown window. The headless platform's scale factor is 1, so logical
/// pixels are physical ones.
fn window() -> StreamWindow {
    let ui = StreamWindow::new().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(1920, 1080));
    ui.show().unwrap();
    assert_eq!(ui.window().scale_factor(), 1.0);
    ui
}

fn point(x: f32, y: f32) -> slint::LogicalPosition {
    slint::LogicalPosition { x, y }
}

fn send(ui: &StreamWindow, event: slint::platform::WindowEvent) {
    ui.window().dispatch_event(event);
}

fn move_to(ui: &StreamWindow, position: slint::LogicalPosition) {
    send(ui, slint::platform::WindowEvent::PointerMoved { position });
}

/// A press or release at `position`. Slint hands a press to the element
/// under the pointer as of the last move, so a test moves there first.
fn button(
    ui: &StreamWindow,
    position: slint::LogicalPosition,
    button: slint::language::PointerEventButton,
    pressed: bool,
) {
    move_to(ui, position);
    send(
        ui,
        if pressed {
            slint::platform::WindowEvent::PointerPressed { position, button }
        } else {
            slint::platform::WindowEvent::PointerReleased { position, button }
        },
    );
}

#[test]
fn pointer_and_wheel_events_become_input_events() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        let centre = point(960.0, 540.0);
        move_to(&ui, centre);
        button(&ui, centre, slint::language::PointerEventButton::Left, true);
        button(
            &ui,
            centre,
            slint::language::PointerEventButton::Left,
            false,
        );
        send(
            &ui,
            slint::platform::WindowEvent::PointerScrolled {
                position: centre,
                delta_x: 0.0,
                delta_y: 60.0,
            },
        );
        assert_eq!(
            recorder.kinds(),
            [
                // The moves each button event is preceded by repeat the last
                // position; the capture drops those.
                InputKind::MouseMove { x: 32768, y: 32768 },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: true,
                    x: 32768,
                    y: 32768,
                },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: false,
                    x: 32768,
                    y: 32768,
                },
                InputKind::Wheel {
                    dx: 0,
                    dy: 120,
                    x: 32768,
                    y: 32768
                },
            ]
        );
    });
}

#[test]
fn a_disabled_capture_sends_nothing() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        ui.set_input_enabled(false);
        let spot = point(100.0, 100.0);
        move_to(&ui, spot);
        button(&ui, spot, slint::language::PointerEventButton::Left, true);
        send(
            &ui,
            slint::platform::WindowEvent::PointerScrolled {
                position: spot,
                delta_x: 0.0,
                delta_y: 60.0,
            },
        );
        assert!(recorder.kinds().is_empty());
    });
}

/// Lets a timer come due and runs it (there is no event loop here).
fn wait_for_timers(wait: std::time::Duration) {
    std::thread::sleep(wait + std::time::Duration::from_millis(50));
    slint::platform::update_timers_and_animations();
}

/// A key event. `text` is the character typed, or one of
/// `slint::platform::Key` for the special keys.
fn key(ui: &StreamWindow, pressed: bool, text: impl Into<slint::SharedString>) {
    send(
        ui,
        if pressed {
            slint::platform::WindowEvent::KeyPressed { text: text.into() }
        } else {
            slint::platform::WindowEvent::KeyReleased { text: text.into() }
        },
    );
}

/// What the panel glue handed out.
#[derive(Default)]
struct Seen {
    fullscreen: Mutex<Vec<bool>>,
    effects: Mutex<Vec<Effect>>,
}

/// `text_out` is the capture the text entry's text goes to (`None`: read-only).
fn with_panel(
    ui: &StreamWindow,
    state: PanelState,
    text_out: Option<SharedCapture>,
    seen: &Arc<Seen>,
) {
    attach_panel(
        ui,
        Rc::new(RefCell::new(state)),
        {
            let seen = Arc::clone(seen);
            Rc::new(move |on: bool| seen.fullscreen.lock().unwrap().push(on))
        },
        text_out,
        {
            let seen = Arc::clone(seen);
            Rc::new(RefCell::new(move |effect: Effect| {
                seen.effects.lock().unwrap().push(effect)
            }))
        },
    );
}

#[test]
fn the_toolbar_comes_up_after_a_rest_on_the_top_edge_and_leaves_with_the_pointer() {
    on_ui_thread(|| {
        let (ui, recorder, capture) = capturing();
        let seen = Arc::new(Seen::default());
        with_panel(&ui, PanelState::default(), Some(capture), &seen);
        assert!(!ui.get_toolbar_shown());
        move_to(&ui, point(960.0, 1.0));
        // At the edge the picture still gets its events: the remote cursor
        // follows all the way to the top.
        assert_eq!(recorder.kinds(), [InputKind::MouseMove { x: 32768, y: 61 }]);
        assert!(
            !ui.get_toolbar_shown(),
            "the toolbar came up before the pointer had rested"
        );
        wait_for_timers(TOOLBAR_DWELL);
        assert!(
            ui.get_toolbar_shown(),
            "resting on the top edge did not show the toolbar"
        );
        // Over the toolbar itself the picture gets no events, so it stays.
        move_to(&ui, point(960.0, 14.0));
        assert!(
            ui.get_toolbar_shown(),
            "the toolbar hid while the pointer was on it"
        );
        move_to(&ui, point(960.0, 540.0));
        assert!(
            !ui.get_toolbar_shown(),
            "moving back over the picture did not hide it"
        );
        assert_eq!(
            recorder.kinds()[1..],
            [InputKind::MouseMove { x: 32768, y: 32768 }]
        );
    });
}

#[test]
fn a_passing_touch_of_the_top_edge_does_not_raise_the_toolbar() {
    on_ui_thread(|| {
        let (ui, _recorder, capture) = capturing();
        let seen = Arc::new(Seen::default());
        with_panel(&ui, PanelState::default(), Some(capture), &seen);
        move_to(&ui, point(960.0, 1.0));
        move_to(&ui, point(960.0, 60.0));
        wait_for_timers(TOOLBAR_DWELL);
        assert!(
            !ui.get_toolbar_shown(),
            "the toolbar came up after the pointer had left the edge"
        );
    });
}

/// The dwell's timer callback stays silent while a modal covers the
/// window, and raises the toolbar again once it is gone.
#[test]
fn the_dwell_does_not_raise_the_toolbar_while_a_modal_is_open() {
    on_ui_thread(|| {
        let (ui, _recorder, _capture) = capturing();
        let seen = Arc::new(Seen::default());
        with_panel(&ui, PanelState::default(), None, &seen);
        // Resting on the top edge when the About panel opens: the callback
        // finds the modal and stays silent.
        move_to(&ui, point(960.0, 1.0));
        ui.set_about_shown(true);
        wait_for_timers(TOOLBAR_DWELL);
        assert!(
            !ui.get_toolbar_shown(),
            "the toolbar rose under the About panel"
        );
        // Gone again: leaving the edge and resting there once more raises it.
        ui.set_about_shown(false);
        move_to(&ui, point(960.0, 540.0));
        move_to(&ui, point(960.0, 1.0));
        wait_for_timers(TOOLBAR_DWELL);
        assert!(
            ui.get_toolbar_shown(),
            "the toolbar never rose once the About panel was gone"
        );
        // The pin alert is the other modal: the same silence.
        move_to(&ui, point(960.0, 540.0));
        move_to(&ui, point(960.0, 1.0));
        ui.set_pin_alert_text("被控端的身份变了".into());
        wait_for_timers(TOOLBAR_DWELL);
        assert!(
            !ui.get_toolbar_shown(),
            "the toolbar rose under the pin alert"
        );
    });
}

#[test]
fn clicks_on_the_top_edge_reach_the_capture_too() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        let edge = point(480.0, 1.0);
        button(&ui, edge, slint::language::PointerEventButton::Left, true);
        button(&ui, edge, slint::language::PointerEventButton::Left, false);
        assert_eq!(
            recorder.kinds(),
            [
                InputKind::MouseMove { x: 16384, y: 61 },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: true,
                    x: 16384,
                    y: 61,
                },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: false,
                    x: 16384,
                    y: 61,
                },
            ]
        );
    });
}

#[test]
fn the_toolbar_switches_act_on_the_panel_and_report_their_effects() {
    on_ui_thread(|| {
        let ui = window();
        let seen = Arc::new(Seen::default());
        with_panel(
            &ui,
            PanelState {
                control: true,
                ..PanelState::default()
            },
            None,
            &seen,
        );
        ui.invoke_toggle_stats();
        assert!(ui.get_stats_shown());
        ui.invoke_toggle_stats();
        assert!(!ui.get_stats_shown());
        ui.invoke_toggle_clipboard();
        assert!(!ui.get_clipboard_on());
        ui.invoke_show_about();
        assert!(ui.get_about_shown());
        ui.invoke_close_about();
        assert!(!ui.get_about_shown());
        ui.invoke_toggle_fullscreen();
        assert_eq!(*seen.fullscreen.lock().unwrap(), [true]);
        assert_eq!(
            *seen.effects.lock().unwrap(),
            [Effect::ClipboardSync(false)]
        );
    });
}

#[test]
fn a_view_only_session_ignores_the_clipboard_switch() {
    on_ui_thread(|| {
        let ui = window();
        let seen = Arc::new(Seen::default());
        with_panel(&ui, PanelState::default(), None, &seen);
        ui.invoke_toggle_clipboard();
        assert!(ui.get_clipboard_on());
        assert!(seen.effects.lock().unwrap().is_empty());
    });
}

/// The controller wires the panel the way a session starts: a controllable
/// session with the switch on (sync is turned on right after wiring), a
/// read-only one with it off.
#[test]
fn the_clipboard_switch_shows_the_truth_from_the_wiring_on() {
    on_ui_thread(|| {
        let ui = window();
        let seen = Arc::new(Seen::default());
        with_panel(
            &ui,
            PanelState {
                control: true,
                clipboard_on: true,
                ..PanelState::default()
            },
            None,
            &seen,
        );
        assert!(
            ui.get_clipboard_on(),
            "the switch read 关 while sync was live"
        );
        // The first toggle turns sync off, visibly.
        ui.invoke_toggle_clipboard();
        assert!(
            !ui.get_clipboard_on(),
            "the first toggle did not turn the switch off"
        );
        assert_eq!(
            *seen.effects.lock().unwrap(),
            [Effect::ClipboardSync(false)]
        );
    });
}

#[test]
fn a_read_only_session_wires_the_clipboard_switch_off() {
    on_ui_thread(|| {
        let ui = window();
        let seen = Arc::new(Seen::default());
        with_panel(
            &ui,
            PanelState {
                control: false,
                clipboard_on: false,
                ..PanelState::default()
            },
            None,
            &seen,
        );
        assert!(
            !ui.get_clipboard_on(),
            "a read-only session's switch must read 关"
        );
    });
}

#[test]
fn the_about_dialog_stops_clicks_on_the_picture() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        let centre = point(960.0, 540.0);
        ui.set_about_shown(true);
        button(&ui, centre, slint::language::PointerEventButton::Left, true);
        button(
            &ui,
            centre,
            slint::language::PointerEventButton::Left,
            false,
        );
        assert!(
            recorder.kinds().is_empty(),
            "a click went through the About dialog"
        );
        ui.set_about_shown(false);
        move_to(&ui, point(10.0, 10.0));
        assert_eq!(recorder.kinds(), [InputKind::MouseMove { x: 341, y: 607 }]);
    });
}

#[test]
fn the_pin_alert_stops_clicks_on_the_picture() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        let centre = point(960.0, 540.0);
        ui.set_pin_alert_text("被控端的身份变了".into());
        button(&ui, centre, slint::language::PointerEventButton::Left, true);
        assert!(
            recorder.kinds().is_empty(),
            "a click went through the pin alert"
        );
    });
}

#[test]
fn the_text_entry_takes_the_focus_and_its_text_goes_to_the_capture() {
    on_ui_thread(|| {
        let (ui, recorder, capture) = capturing();
        let seen = Arc::new(Seen::default());
        with_panel(
            &ui,
            PanelState {
                control: true,
                ..PanelState::default()
            },
            Some(capture),
            &seen,
        );
        assert!(!ui.get_typing());
        move_to(&ui, point(960.0, 1.0));
        wait_for_timers(TOOLBAR_DWELL);
        assert!(ui.get_toolbar_shown());
        // The entry sits in the toolbar after three buttons, whose widths
        // depend on the fonts: click along the toolbar's row until the entry
        // has the focus. The row is walked from well inside the toolbar: a
        // step outside it would land on the picture and hide the toolbar.
        // The buttons on the way are toggled by those clicks; this test
        // does not look at the panel state, and the scan stops before the
        // two buttons that follow the entry.
        for x in (760..1150).step_by(4) {
            button(
                &ui,
                point(x as f32, 14.0),
                slint::language::PointerEventButton::Left,
                true,
            );
            button(
                &ui,
                point(x as f32, 14.0),
                slint::language::PointerEventButton::Left,
                false,
            );
            if ui.get_typing() {
                break;
            }
        }
        assert!(ui.get_typing(), "the text entry never got the focus");
        // Taking the focus tells the capture, which lifts what the controlled
        // side was holding.
        assert_eq!(
            recorder.kinds(),
            [
                InputKind::MouseMove { x: 32768, y: 61 },
                InputKind::ReleaseAll
            ]
        );
        for text in ["你", "好"] {
            key(&ui, true, text);
            key(&ui, false, text);
        }
        key(&ui, true, slint::platform::Key::Return);
        key(&ui, false, slint::platform::Key::Return);
        // Enter hands the text to the toolbar, which gives it to the
        // capture although the entry still has the focus at that moment,
        // and then gives up the focus. The keys typed before it stayed
        // local.
        assert_eq!(
            recorder.kinds(),
            [
                InputKind::MouseMove { x: 32768, y: 61 },
                InputKind::ReleaseAll,
                InputKind::Text("你好".into()),
            ]
        );
        assert!(!ui.get_typing());
        assert!(
            !seen
                .effects
                .lock()
                .unwrap()
                .iter()
                .any(|effect| matches!(effect, Effect::SendText(_))),
            "the text went to the effect sink instead of the capture"
        );
        // With the focus gone the pointer's next move over the picture
        // hides the toolbar again.
        move_to(&ui, point(960.0, 540.0));
        assert!(!ui.get_toolbar_shown());
    });
}

#[test]
fn the_toolbar_leaves_with_the_pointer_in_a_read_only_session_too() {
    on_ui_thread(|| {
        let (ui, recorder, capture) = capturing();
        let seen = Arc::new(Seen::default());
        with_panel(&ui, PanelState::default(), Some(capture), &seen);
        ui.set_input_enabled(false);
        // The raise was never gated on the capture: the strip still calls
        // `top-edge(true)`, and after the dwell the toolbar is up.
        move_to(&ui, point(960.0, 1.0));
        wait_for_timers(TOOLBAR_DWELL);
        assert!(
            ui.get_toolbar_shown(),
            "the toolbar never rose in a read-only session"
        );
        // The fold is not the capture's business either: back on the picture
        // it must go, although nothing here is forwarded.
        move_to(&ui, point(960.0, 540.0));
        assert!(
            !ui.get_toolbar_shown(),
            "the toolbar stayed over the picture in a read-only session"
        );
        assert!(
            recorder.kinds().is_empty(),
            "a read-only session forwarded a pointer event"
        );
    });
}

#[test]
fn relative_mode_sends_deltas_and_the_switch_respects_a_read_only_session() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        ui.invoke_toggle_relative();
        assert!(ui.get_relative());
        // The controlled side is told about the switch, and the first move
        // is only the reference.
        move_to(&ui, point(960.0, 540.0));
        move_to(&ui, point(970.0, 530.0));
        assert_eq!(
            recorder.kinds(),
            [
                InputKind::PointerMode { relative: true },
                InputKind::MouseRel { dx: 10, dy: -10 },
            ]
        );
        // A read-only session never locks the pointer.
        ui.set_input_enabled(false);
        ui.invoke_toggle_relative();
        assert!(
            ui.get_relative(),
            "the switch worked on a read-only session"
        );
        assert_eq!(
            recorder.kinds(),
            [
                InputKind::PointerMode { relative: true },
                InputKind::MouseRel { dx: 10, dy: -10 },
            ],
            "the read-only toggle changed what was sent"
        );
        ui.set_input_enabled(true);
        ui.invoke_toggle_relative();
        assert!(!ui.get_relative());
        // Slint defers `changed` callbacks to the event loop, and there is
        // no event loop here: run the pending `relative-changed` by hand
        // (a real loop does this at the top of every iteration).
        slint::platform::update_timers_and_animations();
        assert_eq!(
            recorder.kinds()[2..],
            [InputKind::PointerMode { relative: false }]
        );
        move_to(&ui, point(100.0, 100.0));
        assert!(matches!(recorder.kinds()[3], InputKind::MouseMove { .. }));
    });
}
