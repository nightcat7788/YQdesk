use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, Once, OnceLock};

use slint::ComponentHandle as _;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use yq_app_desktop::stream_input::{Capture, InputSink, SharedCapture, attach};
use yq_app_desktop::ui::StreamWindow;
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
