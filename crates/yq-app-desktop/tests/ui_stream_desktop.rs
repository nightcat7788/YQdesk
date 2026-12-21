use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use slint::ComponentHandle as _;
use yq_app_desktop::stream_input::{Capture, InputSink, attach, filter_installed};
use yq_app_desktop::ui::StreamWindow;
use yq_core::protocol::InputEvent;

/// The capture needs a sink; this test does not look at what it sends.
struct Sink;

impl InputSink for Sink {
    fn send(&self, _event: InputEvent) {}
}

#[test]
#[ignore = "需要桌面会话和显卡（会弹出真实窗口）"]
fn the_glue_attaches_to_a_real_window_and_the_filter_goes_on_it() {
    let ui = StreamWindow::new().unwrap();
    ui.show().unwrap();
    attach(&ui, Rc::new(RefCell::new(Capture::new(Arc::new(Sink)))));
    // winit's window exists after the event loop has turned once; the glue
    // retries on a timer. Keep the loop turning for up to 6 s.
    let deadline = Instant::now() + Duration::from_secs(6);
    while !filter_installed() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        slint::platform::update_timers_and_animations();
    }
    assert!(
        filter_installed(),
        "the injected-input filter was not installed on the window"
    );
    let _ = ui.hide();
}
