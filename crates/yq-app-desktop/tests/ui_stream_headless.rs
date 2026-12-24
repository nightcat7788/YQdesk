use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, Once, OnceLock};

use slint::ComponentHandle as _;
use slint::Model as _;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, PlatformError, WindowAdapter};
use yq_app_desktop::controller::center_items;
use yq_app_desktop::stream_input::{Capture, InputSink, SharedCapture, attach, normalize};
use yq_app_desktop::stream_panel::{TOOLBAR_DWELL, attach_panel};
// 标题条高度只有一个真值：Rust 的常量（Theme 的 token 由下面的测试钉住）。
use yq_app_desktop::ui::{CenterItem, STREAM_STRIP_HEIGHT_LOGICAL as STRIP_H, StreamWindow};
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

/// Slint 1.19 把一次按下扣住 100 ms（Flickable/TouchArea 的
/// `DelayForwarding`），扣住期间的移动也排进延迟队列；无头环境没有事件
/// 循环，只有 `update_timers_and_animations` 能把队列放行（真实的事件循
/// 环在每轮顶上做同一件事）。事件一步一放行，断言看到的才是这一步。
fn flush(ui: &StreamWindow) {
    let _ = ui;
    slint::platform::update_timers_and_animations();
}

fn move_to(ui: &StreamWindow, position: slint::LogicalPosition) {
    send(ui, slint::platform::WindowEvent::PointerMoved { position });
    flush(ui);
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
    if pressed {
        // Slint 把按下扣住 100 ms（拖拽识别，Flickable::FORWARD_DELAY），
        // 扣住期间的移动也一并扣住，松开时才一起放行。真实循环里定时器在
        // 按住期间就到点放行（人手一按就是上百毫秒），按住期间的移动当场
        // 就投递；这里等过这个窗口再放行，否则扣住的移动会在菜单收起之后
        // 才重放，落到画面上——那是时序假象，不是产品行为。
        std::thread::sleep(std::time::Duration::from_millis(110));
    }
    // 松开触发 clicked，而 clicked 要等扣住的按下放行之后才算数。
    flush(ui);
}

fn wheel(ui: &StreamWindow, position: slint::LogicalPosition) {
    send(
        ui,
        slint::platform::WindowEvent::PointerScrolled {
            position,
            delta_x: 0.0,
            delta_y: 60.0,
        },
    );
    flush(ui);
}

// —— 控制中心的几何（control_center.slint 的常量，测试按它点行）——
// 菜单面板顶 54、主列宽 240、右缘 12、行高 44；子列宽 280、与主列间距 8。
const MENU_Y: f32 = 54.0;
const ROW_H: f32 = 44.0;
const PANEL_W: f32 = 240.0;
const SUB_W: f32 = 280.0;
const WINDOW_W: f32 = 1920.0;

fn panel_x(width: f32) -> f32 {
    width - PANEL_W - 12.0
}

fn sub_x(width: f32) -> f32 {
    panel_x(width) - SUB_W - 8.0
}

/// 主列第 `index` 行的中心。
fn row_centre(index: usize) -> slint::LogicalPosition {
    point(
        panel_x(WINDOW_W) + PANEL_W / 2.0,
        MENU_Y + 4.0 + index as f32 * ROW_H + ROW_H / 2.0,
    )
}

/// 子列里第 `leaf` 叶的中心（子列顶边 = 第 `row` 行的顶边）。
fn leaf_centre(row: usize, leaf: usize) -> slint::LogicalPosition {
    point(
        sub_x(WINDOW_W) + SUB_W / 2.0,
        MENU_Y + 4.0 + row as f32 * ROW_H + 4.0 + leaf as f32 * ROW_H + ROW_H / 2.0,
    )
}

/// 把 Rust 这边的列表装进窗口（控制中心是数据驱动的：接线在产品里做，
/// 测试直接喂同一份构造函数的产物）。
fn set_items(ui: &StreamWindow) {
    let items: Vec<CenterItem> = center_items(ui);
    ui.set_center_items(slint::ModelRc::from(std::rc::Rc::new(
        slint::VecModel::from(items),
    )));
}

#[test]
fn pointer_and_wheel_events_become_input_events() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        // 全画面（STRIP_H = 0）：采集面占满 1920x1080。
        let centre = point(960.0, 540.0);
        let (x, y) = (
            normalize(960.0, 1920.0),
            normalize(540.0 - STRIP_H, 1080.0 - STRIP_H),
        );
        move_to(&ui, centre);
        button(&ui, centre, slint::language::PointerEventButton::Left, true);
        button(
            &ui,
            centre,
            slint::language::PointerEventButton::Left,
            false,
        );
        wheel(&ui, centre);
        assert_eq!(
            recorder.kinds(),
            [
                // The moves each button event is preceded by repeat the last
                // position; the capture drops those.
                InputKind::MouseMove { x, y },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: true,
                    x,
                    y,
                },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: false,
                    x,
                    y,
                },
                InputKind::Wheel {
                    dx: 0,
                    dy: 120,
                    x,
                    y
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

/// 顶边触发条只在全屏里有意义（窗口化时标题条常驻、画面不顶到窗口顶），
/// 这一组顶边行为的测试都在全屏下跑：条藏起来，画面占满窗口。
#[test]
fn the_strip_comes_up_after_a_rest_on_the_top_edge_and_leaves_with_the_pointer() {
    on_ui_thread(|| {
        let (ui, recorder, capture) = capturing();
        let seen = Arc::new(Seen::default());
        with_panel(&ui, PanelState::default(), Some(capture), &seen);
        ui.set_fullscreen(true);
        ui.set_hud_pinned(false);
        assert!(!ui.get_toolbar_shown());
        move_to(&ui, point(960.0, 1.0));
        // At the edge the picture still gets its events: the remote cursor
        // follows all the way to the top.
        assert_eq!(recorder.kinds(), [InputKind::MouseMove { x: 32768, y: 61 }]);
        assert!(
            !ui.get_toolbar_shown(),
            "the strip came up before the pointer had rested"
        );
        wait_for_timers(TOOLBAR_DWELL);
        assert!(
            ui.get_toolbar_shown(),
            "resting on the top edge did not show the strip"
        );
        // Over the centered HUD capsule itself (y=10..46) the picture gets no events, so it stays.
        move_to(&ui, point(960.0, 26.0));
        assert!(
            ui.get_toolbar_shown(),
            "the strip hid while the pointer was on it"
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
fn a_passing_touch_of_the_top_edge_does_not_raise_the_strip() {
    on_ui_thread(|| {
        let (ui, _recorder, capture) = capturing();
        let seen = Arc::new(Seen::default());
        with_panel(&ui, PanelState::default(), Some(capture), &seen);
        ui.set_fullscreen(true);
        ui.set_hud_pinned(false);
        move_to(&ui, point(960.0, 1.0));
        move_to(&ui, point(960.0, 60.0));
        wait_for_timers(TOOLBAR_DWELL);
        assert!(
            !ui.get_toolbar_shown(),
            "the strip came up after the pointer had left the edge"
        );
    });
}

/// The dwell's timer callback stays silent while a modal covers the
/// window, and raises the strip again once it is gone.
#[test]
fn the_dwell_does_not_raise_the_strip_while_a_modal_is_open() {
    on_ui_thread(|| {
        let (ui, _recorder, _capture) = capturing();
        let seen = Arc::new(Seen::default());
        with_panel(&ui, PanelState::default(), None, &seen);
        ui.set_fullscreen(true);
        ui.set_hud_pinned(false);
        // Resting on the top edge when the About panel opens: the callback
        // finds the modal and stays silent.
        move_to(&ui, point(960.0, 1.0));
        ui.set_about_shown(true);
        wait_for_timers(TOOLBAR_DWELL);
        assert!(
            !ui.get_toolbar_shown(),
            "the strip rose under the About panel"
        );
        // Gone again: leaving the edge and resting there once more raises it.
        ui.set_about_shown(false);
        move_to(&ui, point(960.0, 540.0));
        move_to(&ui, point(960.0, 1.0));
        wait_for_timers(TOOLBAR_DWELL);
        assert!(
            ui.get_toolbar_shown(),
            "the strip never rose once the About panel was gone"
        );
        // The pin alert is the other modal: the same silence.
        move_to(&ui, point(960.0, 540.0));
        move_to(&ui, point(960.0, 1.0));
        ui.set_pin_alert_text("被控端的身份变了".into());
        wait_for_timers(TOOLBAR_DWELL);
        assert!(
            !ui.get_toolbar_shown(),
            "the strip rose under the pin alert"
        );
        // Close-confirm modal also blocks top-edge HUD raise.
        ui.set_pin_alert_text(String::new().into());
        move_to(&ui, point(960.0, 540.0));
        move_to(&ui, point(960.0, 1.0));
        ui.set_close_confirm_shown(true);
        wait_for_timers(TOOLBAR_DWELL);
        assert!(
            !ui.get_toolbar_shown(),
            "the HUD rose under the close-confirm modal"
        );
    });
}

#[test]
fn clicks_on_the_top_edge_reach_the_capture_too() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        ui.set_fullscreen(true);
        ui.set_hud_pinned(false);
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
        move_to(&ui, point(10.0, 100.0));
        assert_eq!(
            recorder.kinds(),
            [InputKind::MouseMove {
                x: normalize(10.0, 1920.0),
                y: normalize(100.0 - STRIP_H, 1080.0 - STRIP_H),
            }]
        );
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

/// 发送文字的浮条（旧工具栏的文字框搬进了浮条）：send-text 叶子把它叫出
/// 来，输入框拿到焦点、回车把文字交给采集并把浮条收起来。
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
        // 控制中心的 send-text 叶子把浮条叫出来（产品路径走 center-action，
        // 这里直接置位同一属性）。
        ui.set_text_shown(true);
        assert!(ui.get_text_shown());
        // 浮条贴着窗口底边居中（宽 360、高 36、底边距 24）：点进输入框。
        // 移到浮条上的事件到不了采集面（浮条接住了），所以事件只有聚焦
        // 告诉采集的那一条。
        let entry = point(960.0, 1080.0 - 24.0 - 18.0);
        button(&ui, entry, slint::language::PointerEventButton::Left, true);
        button(&ui, entry, slint::language::PointerEventButton::Left, false);
        assert!(ui.get_typing(), "the text entry never got the focus");
        // Taking the focus tells the capture, which lifts what the controlled
        // side was holding.
        assert_eq!(recorder.kinds(), [InputKind::ReleaseAll]);
        for text in ["你", "好"] {
            key(&ui, true, text);
            key(&ui, false, text);
        }
        key(&ui, true, slint::platform::Key::Return);
        key(&ui, false, slint::platform::Key::Return);
        // Enter hands the text to the entry, which gives it to the
        // capture although the entry still has the focus at that moment,
        // and then gives up the focus and hides the bar. The keys typed
        // before it stayed local, and the move onto the bar never reached
        // the picture.
        assert_eq!(
            recorder.kinds(),
            [InputKind::ReleaseAll, InputKind::Text("你好".into()),]
        );
        assert!(!ui.get_typing());
        assert!(!ui.get_text_shown(), "sending did not hide the text bar");
        assert!(
            !seen
                .effects
                .lock()
                .unwrap()
                .iter()
                .any(|effect| matches!(effect, Effect::SendText(_))),
            "the text went to the effect sink instead of the capture"
        );
    });
}

/// 打开发送文字浮条时自动聚焦输入框（移鼠标经过画面不会瞬间消失），
/// 点击画布或失焦后收起浮条。
#[test]
fn the_text_bar_auto_focuses_and_hides_when_dismissed() {
    on_ui_thread(|| {
        let (ui, recorder, capture) = capturing();
        let seen = Arc::new(Seen::default());
        with_panel(&ui, PanelState::default(), Some(capture), &seen);
        // 真实交互入口：从控制中心 / 更多菜单触发 send-text。
        ui.invoke_center_action("more".into(), "send-text".into());
        flush(&ui);
        assert!(ui.get_text_shown(), "send-text 动作没有打开 text-bar");
        assert!(
            ui.get_typing(),
            "打开 text-shown 必须自动聚焦 text-input（防止移鼠标经过画面即消失）"
        );
        // 自动聚焦状态下把鼠标移过画面：浮条保持打开，不被误收起。
        move_to(&ui, point(960.0, 540.0));
        assert!(
            ui.get_text_shown(),
            "自动聚焦的发送文字浮条在鼠标移过画面时不应消失"
        );
        // 点击画面空白处：收起浮条并清除聚焦。
        button(
            &ui,
            point(960.0, 540.0),
            slint::language::PointerEventButton::Left,
            true,
        );
        button(
            &ui,
            point(960.0, 540.0),
            slint::language::PointerEventButton::Left,
            false,
        );
        flush(&ui);
        assert!(!ui.get_text_shown(), "点击画布后发送文字浮条应收起");
        assert!(!ui.get_typing(), "收起发送文字浮条后应退出 typing 态");
        assert!(
            recorder
                .kinds()
                .iter()
                .any(|k| matches!(k, InputKind::ReleaseAll)),
            "打开 text-shown 自动聚焦时应先发 ReleaseAll 抬起远端按键"
        );
    });
}

/// 回归（#12 / #15）：任一弹出层打开时 `is_overlay_active` 为真（挂起远端按键），
/// `Esc` 优先按层级在本地关闭浮层；只读会话禁用相对鼠标与发送文字；
/// `Capture::send_combo` 同步清理 `keys_down` 并记录回声抑制。
#[test]
fn popover_key_gating_escape_dismiss_readonly_leaves_and_combo_echo() {
    on_ui_thread(|| {
        let (ui, recorder, capture) = capturing();
        let seen = Arc::new(Seen::default());
        with_panel(&ui, PanelState::default(), Some(Rc::clone(&capture)), &seen);

        assert!(!yq_app_desktop::stream_input::is_overlay_active(&ui));
        ui.set_active_popover("more".into());
        assert!(yq_app_desktop::stream_input::is_overlay_active(&ui));
        assert!(yq_app_desktop::stream_input::dismiss_top_overlay_on_escape(
            &ui
        ));
        assert_eq!(ui.get_active_popover().as_str(), "");
        assert!(!yq_app_desktop::stream_input::is_overlay_active(&ui));

        ui.set_center_shown(true);
        assert!(yq_app_desktop::stream_input::is_overlay_active(&ui));
        assert!(yq_app_desktop::stream_input::dismiss_top_overlay_on_escape(
            &ui
        ));
        assert!(!ui.get_center_shown());

        ui.set_close_confirm_shown(true);
        assert!(yq_app_desktop::stream_input::is_overlay_active(&ui));
        assert!(yq_app_desktop::stream_input::dismiss_top_overlay_on_escape(
            &ui
        ));
        assert!(!ui.get_close_confirm_shown());

        ui.set_pin_alert_text("身份告警".into());
        assert!(yq_app_desktop::stream_input::is_overlay_active(&ui));
        ui.set_pin_alert_text(Default::default());

        // 只读会话禁用相对鼠标模式与发送文字叶。
        ui.set_read_only(true);
        let items = center_items(&ui);
        let more = &items[4].children;
        for idx in 0..more.row_count() {
            let leaf = more.row_data(idx).unwrap();
            if leaf.id.as_str() == "relative-mouse" || leaf.id.as_str() == "send-text" {
                assert!(!leaf.enabled, "只读会话必须禁用 {} 叶子", leaf.id);
            }
        }

        // send_combo 清理 keys_down 并记录 echo key_up。
        recorder.0.lock().unwrap().clear();
        let mut cap = capture.borrow_mut();
        cap.key(0x1D, true, 1_000_000_000);
        cap.send_combo(&[(0x1D, false), (0x2A, false)], 1_010_000_000);
        let sent_after_combo = recorder.kinds().len();
        // 5ms 内的同键 KeyUp 应被回声守卫吞掉，不会重复发出。
        cap.key(0x1D, false, 1_015_000_000);
        assert_eq!(
            recorder.kinds().len(),
            sent_after_combo,
            "send_combo 后的同键回声 KeyUp 必须被 echo guard 拦截"
        );
        // 之前按着的 0x1D 已被 send_combo 从 keys_down 移除：再次 KeyDown 不会被误当自动重复吞掉。
        cap.key(0x1D, true, 1_050_000_000);
        assert_eq!(
            recorder.kinds().len(),
            sent_after_combo + 1,
            "send_combo 释放的键必须从 keys_down 移除"
        );
    });
}

#[test]
fn the_strip_leaves_with_the_pointer_in_a_read_only_session_too() {
    on_ui_thread(|| {
        let (ui, recorder, capture) = capturing();
        let seen = Arc::new(Seen::default());
        with_panel(&ui, PanelState::default(), Some(capture), &seen);
        ui.set_fullscreen(true);
        ui.set_hud_pinned(false);
        ui.set_input_enabled(false);
        // The raise was never gated on the capture: the strip still calls
        // `top-edge(true)`, and after the dwell the strip is up.
        move_to(&ui, point(960.0, 1.0));
        wait_for_timers(TOOLBAR_DWELL);
        assert!(
            ui.get_toolbar_shown(),
            "the strip never rose in a read-only session"
        );
        // The fold is not the capture's business either: back on the picture
        // it must go, although nothing here is forwarded.
        move_to(&ui, point(960.0, 540.0));
        assert!(
            !ui.get_toolbar_shown(),
            "the strip stayed over the picture in a read-only session"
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
        // is only the reference.（窗口化：采集面是条下面的 1920x1040。）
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

/// 悬浮深色胶囊 HUD 只占顶部居中区域（不遮挡远端顶角），居中胶囊接住点击与滚轮；
/// 取消固定并隐藏后同一居中位置落回远端画面，顶边唤起后重新接住事件。
#[test]
fn the_strip_is_drawn_windowed_and_hidden_until_a_top_edge_rest_in_fullscreen() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        // 窗口化默认固定：顶部居中胶囊 (960, 26) 接住点击与滚轮，不漏到远端。
        button(
            &ui,
            point(960.0, 26.0),
            slint::language::PointerEventButton::Left,
            true,
        );
        button(
            &ui,
            point(960.0, 26.0),
            slint::language::PointerEventButton::Left,
            false,
        );
        wheel(&ui, point(960.0, 26.0));
        assert!(
            recorder.kinds().is_empty(),
            "a click or wheel on the centered HUD went through to the remote canvas"
        );
        // 远端左上角 (40, 20) 不被整行顶条遮挡：点击直接落到远端画布！
        button(
            &ui,
            point(40.0, 20.0),
            slint::language::PointerEventButton::Left,
            true,
        );
        button(
            &ui,
            point(40.0, 20.0),
            slint::language::PointerEventButton::Left,
            false,
        );
        let (x, y) = (normalize(40.0, 1920.0), normalize(20.0, 1080.0));
        assert_eq!(
            recorder.kinds(),
            [
                InputKind::MouseMove { x, y },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: true,
                    x,
                    y
                },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: false,
                    x,
                    y
                },
            ]
        );
        // 全屏且 HUD 收起（未固定、toolbar_shown=false）：居中位置 (960, 26) 落回远端画布。
        ui.set_fullscreen(true);
        ui.set_hud_pinned(false);
        ui.set_toolbar_shown(false);
        move_to(&ui, point(500.0, 540.0));
        recorder.0.lock().unwrap().clear();
        std::thread::sleep(std::time::Duration::from_millis(30));
        let (fx, fy) = (normalize(960.0, 1920.0), normalize(26.0, 1080.0));
        button(
            &ui,
            point(960.0, 26.0),
            slint::language::PointerEventButton::Left,
            true,
        );
        button(
            &ui,
            point(960.0, 26.0),
            slint::language::PointerEventButton::Left,
            false,
        );
        assert_eq!(
            recorder.kinds(),
            [
                InputKind::MouseMove { x: fx, y: fy },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: true,
                    x: fx,
                    y: fy
                },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: false,
                    x: fx,
                    y: fy
                },
            ]
        );
        // 全屏顶边唤起后（toolbar_shown=true）：居中胶囊再次挡住事件。
        ui.set_toolbar_shown(true);
        button(
            &ui,
            point(960.0, 26.0),
            slint::language::PointerEventButton::Left,
            true,
        );
        button(
            &ui,
            point(960.0, 26.0),
            slint::language::PointerEventButton::Left,
            false,
        );
        wheel(&ui, point(960.0, 26.0));
        assert_eq!(
            recorder.kinds(),
            [
                InputKind::MouseMove { x: fx, y: fy },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: true,
                    x: fx,
                    y: fy
                },
                InputKind::MouseButton {
                    button: MouseButton::Left,
                    down: false,
                    x: fx,
                    y: fy
                },
            ],
            "the fullscreen HUD let events through"
        );
    });
}

/// 画面区域 = 窗口 − 标题条：窗口化时画面底行（窗口最后一行）的归一化坐
/// 标按 1040 算，不是按窗口高算——画面保得住自己的尺寸。
#[test]
fn the_picture_area_is_the_window_minus_the_strip() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        move_to(&ui, point(960.0, 1079.0));
        assert_eq!(
            recorder.kinds(),
            [InputKind::MouseMove {
                x: normalize(960.0, 1920.0),
                y: normalize(1079.0 - STRIP_H, 1080.0 - STRIP_H),
            }],
            "the capture area did not shrink by the strip's height"
        );
    });
}

/// 悬浮 HUD 弹出面板（更多 / 快捷键）：打开后点外面收起，不漏点击或滚轮给远端画布。
#[test]
fn the_center_opens_on_the_pill_and_closes_on_an_outside_click() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        set_items(&ui);
        assert_eq!(ui.get_active_popover().as_str(), "");
        ui.set_active_popover("more".into());
        flush(&ui);
        // 点在弹出面板外面：收起，且不漏按下/滚轮到远端画布。
        button(
            &ui,
            point(300.0, 500.0),
            slint::language::PointerEventButton::Left,
            true,
        );
        button(
            &ui,
            point(300.0, 500.0),
            slint::language::PointerEventButton::Left,
            false,
        );
        assert_eq!(
            ui.get_active_popover().as_str(),
            "",
            "an outside click did not close the HUD popover"
        );
        assert_eq!(
            recorder.kinds(),
            [InputKind::MouseMove {
                x: normalize(300.0, 1920.0),
                y: normalize(500.0 - STRIP_H, 1080.0 - STRIP_H),
            }],
            "弹出菜单开着时漏了按下或滚轮（只允许收起后那一条合成悬停移动）"
        );
    });
}

/// 快捷键弹出菜单：发送组合键按序 KeyDown、逆序 KeyUp；只读模式下完全不发送。
#[test]
fn shortcut_popover_sends_keydown_in_order_and_keyup_in_reverse() {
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
        assert_eq!(
            ui.get_shortcut_items().row_count(),
            yq_core::panel::WINDOWS_SHORTCUTS.len()
        );
        ui.invoke_send_shortcut("ctrl-shift-esc".into());
        assert_eq!(
            recorder.kinds(),
            [
                InputKind::KeyDown {
                    scan: 0x1D,
                    extended: false
                },
                InputKind::KeyDown {
                    scan: 0x2A,
                    extended: false
                },
                InputKind::KeyDown {
                    scan: 0x01,
                    extended: false
                },
                InputKind::KeyUp {
                    scan: 0x01,
                    extended: false
                },
                InputKind::KeyUp {
                    scan: 0x2A,
                    extended: false
                },
                InputKind::KeyUp {
                    scan: 0x1D,
                    extended: false
                },
            ]
        );
        recorder.0.lock().unwrap().clear();
        ui.invoke_send_shortcut("win-d".into());
        assert_eq!(
            recorder.kinds(),
            [
                InputKind::KeyDown {
                    scan: 0x5B,
                    extended: true
                },
                InputKind::KeyDown {
                    scan: 0x20,
                    extended: false
                },
                InputKind::KeyUp {
                    scan: 0x20,
                    extended: false
                },
                InputKind::KeyUp {
                    scan: 0x5B,
                    extended: true
                },
            ]
        );
        // 只读模式下禁用发送
        recorder.0.lock().unwrap().clear();
        ui.set_read_only(true);
        ui.invoke_send_shortcut("win".into());
        assert!(
            recorder.kinds().is_empty(),
            "read-only session must not send shortcut combos"
        );
    });
}

/// 折叠 `^` 收起为居中极简 `⌄` 标签并可点开恢复；取消固定后回画布自动隐藏。
#[test]
fn hud_collapse_and_unpin_behave_as_specified() {
    on_ui_thread(|| {
        let (ui, _recorder, capture) = capturing();
        let seen = Arc::new(Seen::default());
        with_panel(&ui, PanelState::default(), Some(capture), &seen);
        // 1. 手动收起 -> 点居中极简 `⌄` 标签 (960, 14) 展开
        ui.set_hud_collapsed(true);
        flush(&ui);
        button(
            &ui,
            point(960.0, 14.0),
            slint::language::PointerEventButton::Left,
            true,
        );
        button(
            &ui,
            point(960.0, 14.0),
            slint::language::PointerEventButton::Left,
            false,
        );
        assert!(!ui.get_hud_collapsed(), "点击 ⌄ 唤起标签没有展开 HUD");
        assert!(ui.get_toolbar_shown(), "展开后 toolbar-shown 应为真");

        // 2. 取消固定 -> 光标回到画布自动隐藏 -> 顶边停留重新唤起
        ui.set_hud_pinned(false);
        ui.set_toolbar_shown(true);
        move_to(&ui, point(960.0, 540.0));
        assert!(
            !ui.get_toolbar_shown(),
            "未固定时指针回到画布没有自动隐藏 HUD"
        );
        move_to(&ui, point(960.0, 1.0));
        wait_for_timers(TOOLBAR_DWELL);
        assert!(
            ui.get_toolbar_shown(),
            "未固定隐藏后顶边停留没有重新唤起 HUD"
        );
    });
}

/// 活跃会话点右上角 [✕] 弹出深色确认框；未连接直接关闭；确认框挡住画布点击。
#[test]
fn close_button_prompts_confirmation_only_when_connected() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        let closed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        {
            let closed = Arc::clone(&closed);
            ui.on_close_window(move || {
                closed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            });
        }
        // 右上角窗控胶囊的 [✕] 按钮中心：右缘 10、内边距 4、按钮宽 28 → x = 1920 - 10 - 4 - 14 = 1892, y = 28
        let close_btn = point(1892.0, 28.0);
        // 1. 未连接：直接调用 close-window，不弹窗
        ui.set_connected(false);
        button(
            &ui,
            close_btn,
            slint::language::PointerEventButton::Left,
            true,
        );
        button(
            &ui,
            close_btn,
            slint::language::PointerEventButton::Left,
            false,
        );
        assert_eq!(closed.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(!ui.get_close_confirm_shown());

        // 2. 已连接：弹出关窗确认框，不直接关闭
        ui.set_connected(true);
        button(
            &ui,
            close_btn,
            slint::language::PointerEventButton::Left,
            true,
        );
        button(
            &ui,
            close_btn,
            slint::language::PointerEventButton::Left,
            false,
        );
        assert_eq!(
            closed.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "活跃会话点 ✕ 不应直接关闭"
        );
        assert!(
            ui.get_close_confirm_shown(),
            "活跃会话点 ✕ 应弹出关窗确认弹窗"
        );
        flush(&ui);

        // 弹窗期间画布点击被拦截
        button(
            &ui,
            point(200.0, 200.0),
            slint::language::PointerEventButton::Left,
            true,
        );
        assert!(
            recorder.kinds().is_empty(),
            "关窗确认弹窗打开期间点击泄漏到了远端画布"
        );
    });
}

/// 有子项的行带 ›、点它展开子列（一次只开一个），子列的叶把行 id 和叶 id
/// 都交给 center-action；子列没收起来时，叶的位置上只是接住层。
#[test]
fn a_row_with_children_expands_and_center_action_carries_row_and_leaf_ids() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        set_items(&ui);
        let actions: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        {
            let actions = Arc::clone(&actions);
            ui.on_center_action(move |row: slint::SharedString, leaf: slint::SharedString| {
                actions
                    .lock()
                    .unwrap()
                    .push((row.to_string(), leaf.to_string()));
            });
        }
        ui.set_center_shown(true);
        // 条件元素的重建要过一遍事件处理（真实循环每轮都做）。
        flush(&ui);
        // 子列该在的位置上现在是接住层：点它只会收菜单，不发动作。（收起
        // 之后 Slint 补的合成悬停移动落到画面上，见最后的断言。）
        button(
            &ui,
            leaf_centre(1, 0),
            slint::language::PointerEventButton::Left,
            true,
        );
        button(
            &ui,
            leaf_centre(1, 0),
            slint::language::PointerEventButton::Left,
            false,
        );
        assert!(
            !ui.get_center_shown(),
            "the backdrop did not close the menu"
        );
        assert!(actions.lock().unwrap().is_empty());

        // 重开、点「窗口」行（index 1）展开子列。
        ui.set_center_shown(true);
        flush(&ui);
        button(
            &ui,
            row_centre(1),
            slint::language::PointerEventButton::Left,
            true,
        );
        button(
            &ui,
            row_centre(1),
            slint::language::PointerEventButton::Left,
            false,
        );
        assert_eq!(
            ui.get_center_open_id().as_str(),
            "window",
            "clicking the window row did not expand its column"
        );
        // 子列第 0 叶（全屏）：center-action 收到行与叶的 id。
        button(
            &ui,
            leaf_centre(1, 0),
            slint::language::PointerEventButton::Left,
            true,
        );
        button(
            &ui,
            leaf_centre(1, 0),
            slint::language::PointerEventButton::Left,
            false,
        );
        assert_eq!(
            *actions.lock().unwrap(),
            vec![("window".to_string(), "fullscreen".to_string())],
        );
        // 悬到没有子项的行（全屏行；声音行与安全行都插进来后更多在 4、
        // 全屏在 5）上把子列收了：一次只开一个。
        move_to(&ui, row_centre(5));
        slint::platform::update_timers_and_animations();
        assert_eq!(ui.get_center_open_id().as_str(), "");
        // 无子项的行直接发 (行 id, "")。
        button(
            &ui,
            row_centre(5),
            slint::language::PointerEventButton::Left,
            true,
        );
        button(
            &ui,
            row_centre(5),
            slint::language::PointerEventButton::Left,
            false,
        );
        assert_eq!(
            *actions.lock().unwrap(),
            vec![
                ("window".to_string(), "fullscreen".to_string()),
                ("fullscreen".to_string(), String::new()),
            ],
        );
        assert!(
            recorder.kinds()
                == [InputKind::MouseMove {
                    x: normalize(1520.0, 1920.0),
                    y: normalize(128.0 - STRIP_H, 1080.0 - STRIP_H),
                }],
            "菜单开着时漏了按下或滚轮（只允许收起后那一条合成悬停移动）: {:?}",
            recorder.kinds()
        );
    });
}

/// 菜开着的时候，落在面板、子列和接住层上的移动、按下与滚轮都到不了采集
/// 面——这是正确性要求，不只是体验。
#[test]
fn pointer_and_wheel_over_the_open_menu_do_not_reach_the_capture() {
    on_ui_thread(|| {
        let (ui, recorder, _capture) = capturing();
        set_items(&ui);
        ui.set_center_shown(true);
        ui.set_center_open_id("more".into());
        // 条件元素的重建要过一遍事件处理（真实循环每轮都做）。
        flush(&ui);
        // 主列上（更多行；声音行与安全行都插进来后在 index 4）：移动、按
        // 下、滚轮。
        let on_panel = row_centre(4);
        move_to(&ui, on_panel);
        button(
            &ui,
            on_panel,
            slint::language::PointerEventButton::Left,
            true,
        );
        button(
            &ui,
            on_panel,
            slint::language::PointerEventButton::Left,
            false,
        );
        wheel(&ui, on_panel);
        assert!(ui.get_center_shown());
        // 接住层上（画面区域）：滚轮就地吃掉，按下收菜单但不落到画面。
        let on_backdrop = point(300.0, 500.0);
        move_to(&ui, on_backdrop);
        wheel(&ui, on_backdrop);
        assert!(
            ui.get_center_shown(),
            "a wheel over the backdrop closed the menu"
        );
        button(
            &ui,
            on_backdrop,
            slint::language::PointerEventButton::Left,
            true,
        );
        button(
            &ui,
            on_backdrop,
            slint::language::PointerEventButton::Left,
            false,
        );
        assert!(!ui.get_center_shown());
        // 松开抓取的按下后 Slint 补的那条合成悬停移动（收起后落到画面上）
        // 是唯一允许到达采集面的事件；按下面板/子列/接住层的移动、按下、
        // 滚轮一条都不许漏。
        assert_eq!(
            recorder.kinds(),
            [InputKind::MouseMove {
                x: normalize(300.0, 1920.0),
                y: normalize(500.0 - STRIP_H, 1080.0 - STRIP_H),
            }],
            "an event over the open menu reached the capture: {:?}",
            recorder.kinds()
        );
    });
}

/// 同一测试二进制的并行用例共用一个进程：R1 的测试要在界面线程的
/// thread-local 里装/清中心条目，本测试断言「没接线时叶子灰着」——并行
/// 跑会互相看见对方的状态。这把进程内的锁把两者排开（谁持锁谁独占条目）。
static CENTER_ENTRY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Rust 这边的列表：id、次序、禁用与危险位、快捷键，勾选位跟着会话状态
/// 走（列表每次状态变化后重建）。
#[test]
fn center_items_follow_the_session_state() {
    let _entry_slot = CENTER_ENTRY_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    on_ui_thread(|| {
        let ui = window();
        ui.set_fullscreen(false);
        ui.set_clipboard_on(true);
        ui.set_stats_shown(false);
        ui.set_relative(false);
        let ids: Vec<String> = center_items(&ui)
            .into_iter()
            .map(|item| item.id.to_string())
            .collect();
        // 2C 在「窗口」之后加了「声音」行，2A 的 Task 11 在「窗口」与「更多」
        // 之间加了「安全」行（外壳图标的次序：… window … security … more …；
        // 声音排在两者之前）。
        assert_eq!(
            ids,
            [
                "display",
                "window",
                "sound",
                "security",
                "more",
                "fullscreen",
                "exit"
            ]
        );

        let items = center_items(&ui);
        assert!(
            !items[0].enabled,
            "没有会话（对端没宣布特性、清单为空）：显示屏行灰着"
        );
        assert_eq!(items[0].label.as_str(), "显示屏 1");
        assert_eq!(items[0].children.row_count(), 0, "没有会话：没有显示器叶");
        let window_leaf = &items[1].children;
        assert_eq!(window_leaf.row_count(), 1);
        let leaf = window_leaf.row_data(0).unwrap();
        assert_eq!(leaf.label.as_str(), "全屏");
        assert_eq!(leaf.shortcut.as_str(), "Ctrl+Alt+F");
        // 声音行（2C Task 8，在窗口之后、安全之前）：测试进程没有会话——
        // 对端没宣布特性，行灰着、恢复策略的默认勾都在（装配本身归
        // session_audio）。
        assert_eq!(items[2].id.as_str(), "sound");
        assert!(!items[2].enabled, "没有会话就没有对端特性：声音行灰着");
        assert_eq!(items[2].label.as_str(), "声音");
        // 安全行（Task 11）：已信任此设备（勾选态 = 窗口属性）+ 被控端身份
        // （只读，note 是身份注记）。
        let security = &items[3].children;
        assert_eq!(security.row_count(), 2);
        let trusted_leaf = security.row_data(0).unwrap();
        assert_eq!(trusted_leaf.id.as_str(), "security-trusted");
        assert_eq!(trusted_leaf.label.as_str(), "已信任此设备");
        assert!(trusted_leaf.enabled);
        assert!(!trusted_leaf.checked, "名单里没有对端时勾选态是关");
        let identity_leaf = security.row_data(1).unwrap();
        assert_eq!(identity_leaf.id.as_str(), "security-identity");
        assert_eq!(identity_leaf.label.as_str(), "被控端身份");
        assert!(!identity_leaf.enabled, "身份注记是只读叶：禁用（点不到）");
        let more = &items[4].children;
        let checks: Vec<(String, bool)> = (0..more.row_count())
            .map(|index| {
                let leaf = more.row_data(index).unwrap();
                (leaf.id.to_string(), leaf.checked)
            })
            .collect();
        assert_eq!(
            checks,
            [
                ("clipboard-sync".to_string(), true),
                ("stats-panel".to_string(), false),
                ("relative-mouse".to_string(), false),
                ("send-text".to_string(), false),
                ("about".to_string(), false),
                // Task 10 追加的叶子：无会话（无接线）时不可用、不勾选。
                ("file-transfer".to_string(), false),
            ]
        );
        assert_eq!(items[5].shortcut.as_str(), "Ctrl+Alt+F");
        assert!(items[6].danger, "退出远控 is the danger row");
        assert_eq!(items[6].label.as_str(), "退出远控");
        // 文件传输的叶子（Task 10）：没有接线就没有可用位——灰着；接线后
        // 的亮起在产品里（授予 + 对端宣告，file_transfer.rs 的中心条目）。
        let file_leaf = more.row_data(more.row_count() - 1).unwrap();
        assert_eq!(file_leaf.label.as_str(), "文件传输");
        assert!(!file_leaf.enabled, "没接线时文件传输叶子不可用");

        // 状态变，列表跟着变：全屏叶的文案翻转、勾选位翻转、安全行的勾选
        // 态跟着名单窗口属性走。
        ui.set_fullscreen(true);
        ui.set_clipboard_on(false);
        ui.set_stats_shown(true);
        ui.set_relative(true);
        ui.set_security_trusted(true);
        ui.set_security_note("ab12cd34…ef78 · 身份已固定".into());
        let items = center_items(&ui);
        assert_eq!(
            items[1].children.row_data(0).unwrap().label.as_str(),
            "退出全屏"
        );
        assert!(
            items[3].children.row_data(0).unwrap().checked,
            "已信任此设备的勾选态跟着窗口属性"
        );
        assert_eq!(
            items[3].children.row_data(1).unwrap().note.as_str(),
            "ab12cd34…ef78 · 身份已固定",
            "身份注记的 note 原样从窗口属性来"
        );
        let checks: Vec<bool> = (0..items[4].children.row_count())
            .map(|index| items[4].children.row_data(index).unwrap().checked)
            .collect();
        assert_eq!(checks, [false, true, true, false, false, false]);
    });
}

/// 标题条的高度有两处真值：Theme 的 token（.slint，画条用）和 ui.rs 的
/// 常量（set_physical_size 给窗口加高用）。改了任何一处而忘了另一处，画
/// 面就保不住自己的尺寸，而几何测试全都还在用常量、照样绿——所以这里
/// 读回编译后的 token 钉住两者相等。
#[test]
fn the_strip_height_constant_is_the_theme_token() {
    on_ui_thread(|| {
        let ui = window();
        let token = ui.global::<yq_app_desktop::ui::Theme>();
        assert_eq!(
            token.get_stream_strip_height(),
            STRIP_H,
            "标题条高度的两处真值分叉了：Theme.stream-strip-height 与 \
             ui.rs 的 STREAM_STRIP_HEIGHT_LOGICAL 要一起改"
        );
    });
}

// ===== Task 10 复审修复轮：设备页的自动打开在界面线程上装配（R1）=====

use yq_app_desktop::file_transfer::{
    center_leaf_available, install_center_entry, open_from_center, teardown_center_entry,
};
use yq_app_desktop::ui::StreamWindowHandle;
use yq_core::protocol::{FEATURE_FILE_TRANSFER, permission};
use yq_core::transport::controlled::ControlledSession;
use yq_core::transport::controller::ControllerSession;

/// 设备页的 `--files` 自动打开（Task 10 复审 R1）：`CENTER_ENTRY` 是界面
/// 线程的 thread-local——装条目与调 `open_from_center` 必须落在同一条界
/// 面线程上，工作线程上的调用读到的是这条线程自己的空槽，什么都不会发
/// 生（评审抓到的死口：设备页连上了，文件窗口永远不出现）。
///
/// 钉法：真回环对（CONTROL + 双向宣告特性位），接收目录用
/// `YQDESK_DOWNLOAD_DIR` 指到临时目录里一个还不存在的子目录——装配过了
/// 两道闸的第一件事就是把它建出来，这是「装配发生了」的最快可观察证据。
/// 非界面线程的调用不建它（空槽）；界面线程的调用建它（走到装配）。
/// 窗口构建那一臂（with_component 的跨线程形态）要产品的事件循环才跑得
/// 动，无头环境到不了 show()——与本文件其余几何测试同一披露。
#[test]
fn the_device_page_auto_open_attaches_on_the_ui_thread() {
    let _entry_slot = CENTER_ENTRY_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let scratch = tempfile::tempdir().expect("tempdir");
    let download = scratch.path().join("downloads");
    // SAFETY: set_var 在 2024 edition 里是 unsafe（进程全局状态）。本进程
    // 里没有别的读者：ui_stream_headless 的其余测试不读环境变量，装配的
    // receive_dir 是唯一一个。
    unsafe {
        std::env::set_var("YQDESK_DOWNLOAD_DIR", &download);
    }

    // 真回环对：CONTROL 授予 + 双向手工宣告特性位（有界轮询等两端记到账，
    // file_transfer_logic 同款形状）。
    // 被控端这一侧握到测试结束（会话活着），名字带下划线：后面不再读它。
    let (_controlled, controller) = rt.block_on(async {
        let (controlled, controller) =
            yq_core::testutil::connected_pair_with_permission(permission::CONTROL).await;
        ControllerSession::send_control(
            &controller,
            yq_core::protocol::ControlMessage::Features {
                flags: FEATURE_FILE_TRANSFER,
            },
        )
        .await
        .expect("主控端宣告超时");
        ControlledSession::send_control(
            &controlled,
            yq_core::protocol::ControlMessage::Features {
                flags: FEATURE_FILE_TRANSFER,
            },
        )
        .await
        .expect("被控端宣告超时");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let both = controlled.peer_features().has(FEATURE_FILE_TRANSFER)
                && controller.peer_features().has(FEATURE_FILE_TRANSFER);
            if both {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "特性宣告没有在两端记到账"
            );
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        (controlled, controller)
    });

    // 条目装在界面线程上；可用位只在界面线程可见（R1 的机制本身）。
    let peer = controller.peer_features();
    {
        let controller = std::sync::Arc::clone(&controller);
        let rt_handle = rt.handle().clone();
        let (installed_tx, installed_rx) = mpsc::channel::<()>();
        on_ui_thread(move || {
            let stream_window = StreamWindowHandle::new().expect("串流窗口组件");
            install_center_entry(controller, peer, rt_handle, stream_window);
            assert!(
                center_leaf_available(),
                "装好条目后叶子在界面线程上该是亮的"
            );
            let _ = installed_tx.send(());
        });
        installed_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("条目没有在限时内装好");
    }

    // 非界面线程的调用读到空槽：什么都不发生（1 s 内接收目录不该出现）。
    open_from_center();
    std::thread::sleep(std::time::Duration::from_secs(1));
    assert!(
        !download.exists(),
        "工作线程上的调用不该走到装配（读的是这条线程的空槽）"
    );

    // 界面线程上的调用（fixed controller.rs 的同一落点：装条目的闭包里）
    // 走到装配——两道闸过了，接收目录的子目录建了出来。
    on_ui_thread(|| {
        open_from_center();
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !download.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "界面线程上的自动打开没有走到装配（接收目录的子目录没有建出来）"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // 收尾：条目清掉（装配在那次无头跑不动的窗口构建上会以 Err 收场，
    // 泵还没起；把条目放掉，界面线程留给别的测试）。
    on_ui_thread(|| {
        teardown_center_entry();
    });
}
