use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use slint::ComponentHandle as _;

use yq_core::panel::{Action, Effect, PanelState, apply};

use crate::stream_input::SharedCapture;
use crate::ui::StreamWindow;

pub type SharedPanel = Rc<RefCell<PanelState>>;
pub type EffectSink = Rc<RefCell<dyn FnMut(Effect)>>;

/// How long the pointer rests on the top edge before the toolbar appears.
/// A pointer on its way somewhere else passes the edge in a few
/// milliseconds; without this pause every trip to the remote screen's top
/// would raise the toolbar into the pointer's path.
pub const TOOLBAR_DWELL: Duration = Duration::from_millis(400);

/// Copies the panel state into the window's properties.
pub fn show(ui: &StreamWindow, state: &PanelState) {
    ui.set_stats_shown(state.stats_shown);
    ui.set_about_shown(state.about_shown);
    ui.set_clipboard_on(state.clipboard_on);
}

/// Wires the toolbar and the two dialogs to the panel state. Two effects
/// need nothing but the window and are applied here: `fullscreen` (a window
/// property) and the text entry's text, which goes to `text_out` through the
/// capture (it numbers and splits it) — `None` when there is no capture (a
/// read-only session, where the entry does nothing anyway). The other
/// effects go to `effects`. Runs on the UI thread, once the window exists.
pub fn attach_panel(
    ui: &StreamWindow,
    panel: SharedPanel,
    fullscreen: Rc<dyn Fn(bool)>,
    text_out: Option<SharedCapture>,
    effects: EffectSink,
) {
    fn act(
        ui: Option<&StreamWindow>,
        panel: &SharedPanel,
        fullscreen: &Rc<dyn Fn(bool)>,
        text_out: &Option<SharedCapture>,
        effects: &EffectSink,
        action: Action,
    ) {
        let produced = {
            let mut state = panel.borrow_mut();
            apply(&mut state, action)
        };
        if let Some(ui) = ui {
            show(ui, &panel.borrow());
        }
        for effect in produced {
            match effect {
                Effect::Fullscreen(on) => fullscreen(on),
                // The entry still has the focus here: the toolbar hands the
                // text over on `accepted` and clears the focus right after.
                // So this is `send_text`, not `commit_text` (which belongs
                // to input methods and stays silent while the entry types).
                Effect::SendText(text) => {
                    if let Some(capture) = text_out {
                        capture
                            .borrow_mut()
                            .send_text(&text, yq_core::clock::monotonic_ns());
                    }
                }
                other => (effects.borrow_mut())(other),
            }
        }
    }

    let weak = ui.as_weak();
    {
        let (at_edge, dwell, weak) = (
            Rc::new(Cell::new(false)),
            Rc::new(slint::Timer::default()),
            weak.clone(),
        );
        ui.on_top_edge(move |now: bool| {
            let was = at_edge.replace(now);
            if !now {
                dwell.stop();
            } else if !was {
                let (at_edge, weak) = (Rc::clone(&at_edge), weak.clone());
                dwell.start(slint::TimerMode::SingleShot, TOOLBAR_DWELL, move || {
                    // Still at the edge, and not up already. A modal on top
                    // wins: no toolbar under the About panel or the pin alert
                    // (the next rest on the edge, after it is gone, raises it).
                    if at_edge.get()
                        && let Some(ui) = weak.upgrade()
                        && !ui.get_toolbar_shown()
                        && !ui.get_about_shown()
                        && ui.get_pin_alert_text().is_empty()
                    {
                        ui.set_toolbar_shown(true);
                    }
                });
            }
        });
    }
    // Every callback holds its own clones and a weak handle to the window:
    // a callback that borrowed the component would keep it alive.
    macro_rules! wire {
        ($register:ident, $action:expr) => {{
            let (panel, effects, fullscreen, text_out, weak) = (
                Rc::clone(&panel),
                Rc::clone(&effects),
                Rc::clone(&fullscreen),
                text_out.clone(),
                weak.clone(),
            );
            ui.$register(move || {
                act(
                    weak.upgrade().as_ref(),
                    &panel,
                    &fullscreen,
                    &text_out,
                    &effects,
                    $action,
                )
            });
        }};
    }
    wire!(on_toggle_fullscreen, Action::ToggleFullscreen);
    wire!(on_toggle_stats, Action::ToggleStats);
    wire!(on_show_about, Action::ShowAbout);
    wire!(on_close_about, Action::CloseAbout);
    wire!(on_toggle_clipboard, Action::ToggleClipboard);
    {
        let (panel, effects, fullscreen, text_out, weak) = (
            Rc::clone(&panel),
            Rc::clone(&effects),
            Rc::clone(&fullscreen),
            text_out.clone(),
            weak.clone(),
        );
        ui.on_send_text(move |text| {
            act(
                weak.upgrade().as_ref(),
                &panel,
                &fullscreen,
                &text_out,
                &effects,
                Action::SendText(text.to_string()),
            )
        });
    }
    // The window's properties start at the .slint defaults, which need not
    // agree with the state it is wired to (a controllable session starts
    // with the clipboard switch on, because sync is turned on right after
    // wiring): push the state once here, so no future caller can leave the
    // button reading the opposite of the truth until its first click.
    show(ui, &panel.borrow());
}
