use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use slint::ComponentHandle as _;

use yq_core::panel::{Action, Effect, PanelState, apply};

use crate::stream_input::SharedCapture;
use crate::ui::StreamWindow;

pub type SharedPanel = Rc<RefCell<PanelState>>;
pub type EffectSink = Rc<RefCell<dyn FnMut(Effect)>>;

/// How long the pointer rests on the top edge before the strip appears (in
/// fullscreen; windowed the strip is permanent). A pointer on its way
/// somewhere else passes the edge in a few milliseconds; without this pause
/// every trip to the remote screen's top would raise the strip into the
/// pointer's path.
pub const TOOLBAR_DWELL: Duration = Duration::from_millis(400);

/// 控制中心的列表跟着会话状态走：任何状态变化后从窗口属性重排一次（这
/// 里是面板状态的唯一出口，菜单的勾不会说谎）。列表本体在
/// `controller.rs` 的 `center_items`。名字留 pub(crate)：相对模式的开关
/// 不走面板（stream_input.rs 的接线），也从这里重排。
pub(crate) fn refresh_center(ui: &StreamWindow) {
    ui.set_file_transfer_enabled(crate::file_transfer::center_leaf_available());
    ui.set_center_items(slint::ModelRc::from(std::rc::Rc::new(
        slint::VecModel::from(crate::controller::center_items(ui)),
    )));
}

/// Copies the panel state into the window's properties, then rebuilds the
/// control center's list from them.
pub fn show(ui: &StreamWindow, state: &PanelState) {
    let was_fullscreen = ui.get_fullscreen();
    ui.set_stats_shown(state.stats_shown);
    ui.set_about_shown(state.about_shown);
    ui.set_clipboard_on(state.clipboard_on);
    // 全屏的窗口属性也从状态出口走：全屏叶的文案（全屏/退出全屏）与列表
    // 重排都跟这一个真值；进入全屏自动取消固定并收起 HUD，退出全屏恢复固定。
    ui.set_fullscreen(state.fullscreen);
    if !was_fullscreen && state.fullscreen {
        ui.set_hud_pinned(false);
        ui.set_toolbar_shown(false);
        ui.set_active_popover(Default::default());
    } else if was_fullscreen && !state.fullscreen {
        ui.set_hud_pinned(true);
        ui.set_hud_collapsed(false);
    }
    refresh_center(ui);
}

/// Wires the control center, the panels and the two dialogs to the panel
/// state. Two effects need nothing but the window and are applied here:
/// `fullscreen` (a window property) and the text entry's text, which goes to
/// `text_out` through the capture (it numbers and splits it) — `None` when
/// there is no capture (a read-only session, where the entry does nothing
/// anyway). The other effects go to `effects`. Runs on the UI thread, once
/// the window exists.
pub fn attach_panel(
    ui: &StreamWindow,
    panel: SharedPanel,
    fullscreen: Rc<dyn Fn(bool)>,
    text_out: Option<SharedCapture>,
    effects: EffectSink,
) {
    attach_panel_with_control(ui, panel, None, fullscreen, text_out, effects);
}

pub(crate) fn attach_panel_with_control(
    ui: &StreamWindow,
    panel: SharedPanel,
    live_control: Option<Arc<AtomicBool>>,
    fullscreen: Rc<dyn Fn(bool)>,
    text_out: Option<SharedCapture>,
    effects: EffectSink,
) {
    fn act(
        ui: Option<&StreamWindow>,
        panel: &SharedPanel,
        live_control: &Option<Arc<AtomicBool>>,
        fullscreen: &Rc<dyn Fn(bool)>,
        text_out: &Option<SharedCapture>,
        effects: &EffectSink,
        action: Action,
    ) {
        let produced = {
            let mut state = panel.borrow_mut();
            if let Some(flag) = live_control {
                let control = flag.load(Ordering::Acquire);
                state.control = control;
                if !control {
                    state.clipboard_on = false;
                }
            }
            apply(&mut state, action)
        };
        if let Some(ui) = ui {
            show(ui, &panel.borrow());
        }
        for effect in produced {
            match effect {
                // 操作系统那一半（OS 窗口的全屏切换）仍是接线给的闭包；窗口
                // 属性那份 show 已经推过。
                Effect::Fullscreen(on) => fullscreen(on),
                // The entry still has the focus here: the text bar hands the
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
                    // wins: no strip under the About panel or the pin alert
                    // (the next rest on the edge, after it is gone, raises it).
                    if at_edge.get()
                        && let Some(ui) = weak.upgrade()
                        && !ui.get_hud_collapsed()
                        && !ui.get_toolbar_shown()
                        && !ui.get_about_shown()
                        && !ui.get_close_confirm_shown()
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
            let (panel, live_control, effects, fullscreen, text_out, weak) = (
                Rc::clone(&panel),
                live_control.clone(),
                Rc::clone(&effects),
                Rc::clone(&fullscreen),
                text_out.clone(),
                weak.clone(),
            );
            ui.$register(move || {
                act(
                    weak.upgrade().as_ref(),
                    &panel,
                    &live_control,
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
        let (panel, live_control, effects, fullscreen, text_out, weak) = (
            Rc::clone(&panel),
            live_control.clone(),
            Rc::clone(&effects),
            Rc::clone(&fullscreen),
            text_out.clone(),
            weak.clone(),
        );
        ui.on_send_text(move |text| {
            act(
                weak.upgrade().as_ref(),
                &panel,
                &live_control,
                &fullscreen,
                &text_out,
                &effects,
                Action::SendText(text.to_string()),
            )
        });
    }
    // 控制中心的动作：id → 动作的唯一一张表在 controller.rs 的
    // `center_action`，这里只把结果喂给面板状态或对应的接线。叶点完不自动
    // 收菜单：勾选开关常常连着点，收起交给「点在菜单外」。
    {
        let (panel, live_control, effects, fullscreen, text_out, weak) = (
            Rc::clone(&panel),
            live_control.clone(),
            Rc::clone(&effects),
            Rc::clone(&fullscreen),
            text_out.clone(),
            weak.clone(),
        );
        ui.on_center_action(move |row: slint::SharedString, leaf: slint::SharedString| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            match crate::controller::center_action(&row, &leaf) {
                Some(crate::controller::CenterAction::Panel(action)) => act(
                    Some(&ui),
                    &panel,
                    &live_control,
                    &fullscreen,
                    &text_out,
                    &effects,
                    action,
                ),
                // 相对鼠标走 stream_input 的接线（只读会话在那里被拦）。
                Some(crate::controller::CenterAction::ToggleRelative) => {
                    ui.invoke_toggle_relative();
                }
                // 安全行的信任开关（Task 11）：走窗口自己的接线（
                // controller_flow 注册的 toggle-security-trusted），名单的
                // 读写与菜单重排都在那边。
                Some(crate::controller::CenterAction::ToggleTrusted) => {
                    ui.invoke_toggle_security_trusted();
                }
                // 发送文字的浮条：只读会话禁用，可写会话打开后立即聚焦输入框。
                Some(crate::controller::CenterAction::TextBar) => {
                    if !ui.get_read_only() && ui.get_input_enabled() {
                        ui.set_text_shown(true);
                        ui.invoke_focus_text_input();
                    }
                }
                // 文件传输（Task 10）：装配/亮出这条会话的文件窗口；会话
                // 不在或不可用时 file_transfer.rs 自己静默把关。
                Some(crate::controller::CenterAction::FileTransfer) => {
                    crate::file_transfer::open_from_center();
                }
                // 退出远控走窗口的 disconnect 回调（controller.rs 接线）。
                Some(crate::controller::CenterAction::Disconnect) => {
                    ui.invoke_disconnect();
                }
                // 声音行（2C）：动作交给 controller.rs 装好的声音邮箱，tokio
                // 侧的接线在另一头执行（没有会话时那里只记一句）。
                Some(crate::controller::CenterAction::Sound(leaf)) => {
                    crate::controller::dispatch_sound_action(leaf);
                }
                // 显示屏行（2C Task 9）：叶带 display_id，交给切换邮箱——
                // 同一形状的接线。
                Some(crate::controller::CenterAction::Display(display_id)) => {
                    crate::controller::dispatch_display_action(display_id);
                }
                None => {}
            }
        });
    }
    // 快捷键弹出菜单（⌨ ▾）：填充 Windows 常用组合键并经现有 InputSender 发送。
    ui.set_shortcut_items(slint::ModelRc::from(std::rc::Rc::new(
        slint::VecModel::from(crate::controller::shortcut_items()),
    )));
    {
        let (text_out, weak) = (text_out.clone(), weak.clone());
        ui.on_send_shortcut(move |id: slint::SharedString| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            if ui.get_read_only() || !ui.get_input_enabled() {
                return;
            }
            if let (Some(combo), Some(capture)) = (yq_core::panel::shortcut_by_id(&id), &text_out) {
                capture
                    .borrow_mut()
                    .send_combo(combo.keys, yq_core::clock::monotonic_ns());
            }
        });
    }
    // The window's properties start at the .slint defaults, which need not
    // agree with the state it is wired to (a controllable session starts
    // with the clipboard switch on, because sync is turned on right after
    // wiring): push the state once here, so no future caller can leave the
    // button reading the opposite of the truth until its first click.
    show(ui, &panel.borrow());
}
