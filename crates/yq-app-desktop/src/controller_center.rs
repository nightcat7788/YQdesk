//! Controller control-center menus, row states, signal tier, and formatting helpers.

use super::*;

/// 声音行的三个叶 id → 动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SoundLeaf {
    SoundOn,
    MuteRemote,
    RestoreSound,
}

/// 控制中心的一个条目被点之后要做的事。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CenterAction {
    Panel(Action),
    ToggleRelative,
    TextBar,
    FileTransfer,
    ToggleTrusted,
    Disconnect,
    Sound(SoundLeaf),
    Display(u8),
}

pub(crate) fn center_action(row: &str, leaf: &str) -> Option<CenterAction> {
    match (row, leaf) {
        ("window", "fullscreen") | ("fullscreen", "") => {
            Some(CenterAction::Panel(Action::ToggleFullscreen))
        }
        ("more", "clipboard-sync") => Some(CenterAction::Panel(Action::ToggleClipboard)),
        ("more", "stats-panel") => Some(CenterAction::Panel(Action::ToggleStats)),
        ("more", "relative-mouse") => Some(CenterAction::ToggleRelative),
        ("more", "send-text") => Some(CenterAction::TextBar),
        ("more", "file-transfer") => Some(CenterAction::FileTransfer),
        ("more", "about") => Some(CenterAction::Panel(Action::ShowAbout)),
        ("security", "security-trusted") => Some(CenterAction::ToggleTrusted),
        ("exit", "") => Some(CenterAction::Disconnect),
        ("sound", "sound-on") => Some(CenterAction::Sound(SoundLeaf::SoundOn)),
        ("sound", "mute-remote") => Some(CenterAction::Sound(SoundLeaf::MuteRemote)),
        ("sound", "restore-sound") => Some(CenterAction::Sound(SoundLeaf::RestoreSound)),
        ("display", leaf) => leaf
            .strip_prefix("display-")
            .and_then(|id| id.parse::<u8>().ok())
            .map(CenterAction::Display),
        _ => None,
    }
}

/// 声音行的输入状态（纯数据）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SoundRowState {
    pub sound_on: bool,
    pub speaker_muted: bool,
    pub restore_on_end: bool,
    pub peer_audio: bool,
    pub control: bool,
}

impl SoundRowState {
    pub fn off() -> Self {
        Self {
            sound_on: false,
            speaker_muted: false,
            restore_on_end: true,
            peer_audio: false,
            control: false,
        }
    }
}

pub fn sound_row(state: SoundRowState) -> CenterItem {
    let no_shortcut = slint::SharedString::new();
    CenterItem {
        id: "sound".into(),
        icon: "sound".into(),
        label: "声音".into(),
        enabled: state.peer_audio,
        danger: false,
        shortcut: no_shortcut.clone(),
        children: slint::ModelRc::from(std::rc::Rc::new(slint::VecModel::from(vec![
            CenterLeaf {
                id: "sound-on".into(),
                label: "开启声音".into(),
                enabled: true,
                checked: state.sound_on,
                shortcut: no_shortcut.clone(),
                note: no_shortcut.clone(),
            },
            CenterLeaf {
                id: "mute-remote".into(),
                label: "被控端静音远行".into(),
                enabled: state.control,
                checked: state.speaker_muted,
                shortcut: no_shortcut.clone(),
                note: if state.speaker_muted {
                    "被控端已静音。关闭后恢复被控端声音设置。".into()
                } else {
                    no_shortcut.clone()
                },
            },
            CenterLeaf {
                id: "restore-sound".into(),
                label: "远程结束后恢复被控端声音设置".into(),
                enabled: true,
                checked: state.restore_on_end,
                shortcut: no_shortcut.clone(),
                note: no_shortcut,
            },
        ]))),
    }
}

pub(crate) struct SoundWatches {
    pub(super) sound_on: watch::Receiver<bool>,
    pub(super) speaker_muted: watch::Receiver<bool>,
    pub(super) restore_on_end: watch::Receiver<bool>,
    pub(super) peer_audio: bool,
    pub(super) control: bool,
}

pub(super) static SOUND_W: OnceLock<SoundWatches> = OnceLock::new();

fn sound_state() -> SoundRowState {
    match SOUND_W.get() {
        Some(watches) => SoundRowState {
            sound_on: *watches.sound_on.borrow(),
            speaker_muted: *watches.speaker_muted.borrow(),
            restore_on_end: *watches.restore_on_end.borrow(),
            peer_audio: watches.peer_audio,
            control: watches.control,
        },
        None => SoundRowState::off(),
    }
}

pub(super) static SOUND_ACTIONS: OnceLock<tokio::sync::mpsc::UnboundedSender<SoundLeaf>> =
    OnceLock::new();

pub(crate) fn dispatch_sound_action(leaf: SoundLeaf) {
    match SOUND_ACTIONS.get() {
        Some(actions) => {
            if actions.send(leaf).is_err() {
                tracing::warn!("声音动作没有接收方（会话已结束）");
            }
        }
        None => tracing::warn!("声音动作没有接线（还没有会话）"),
    }
}

/// 显示屏行的输入状态（纯数据）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayRowState {
    pub displays: Vec<DisplayEntry>,
    pub current: u8,
    pub peer_multi_display: bool,
}

impl DisplayRowState {
    pub fn off() -> Self {
        Self {
            displays: Vec::new(),
            current: 0,
            peer_multi_display: false,
        }
    }
}

pub(crate) fn display_row(state: DisplayRowState) -> CenterItem {
    let no_shortcut = slint::SharedString::new();
    let current = state.current;
    let row_label = format!("显示屏 {}", u16::from(current) + 1);
    let leaves: Vec<CenterLeaf> = state
        .displays
        .iter()
        .map(|display| {
            let id = display.info.display_id;
            CenterLeaf {
                id: format!("display-{id}").into(),
                label: if display.name.is_empty() {
                    format!("显示屏 {}", u16::from(id) + 1).into()
                } else {
                    display.name.clone().into()
                },
                enabled: true,
                checked: id == current,
                shortcut: no_shortcut.clone(),
                note: no_shortcut.clone(),
            }
        })
        .collect();
    CenterItem {
        id: "display".into(),
        icon: "display".into(),
        label: row_label.into(),
        enabled: state.peer_multi_display && state.displays.len() > 1,
        danger: false,
        shortcut: no_shortcut,
        children: slint::ModelRc::from(std::rc::Rc::new(slint::VecModel::from(leaves))),
    }
}

pub(crate) struct DisplayWatches {
    pub(super) row: watch::Receiver<DisplayRowState>,
}

pub(super) static DISPLAY_W: OnceLock<DisplayWatches> = OnceLock::new();

fn display_state() -> DisplayRowState {
    match DISPLAY_W.get() {
        Some(watches) => watches.row.borrow().clone(),
        None => DisplayRowState::off(),
    }
}

pub(super) static DISPLAY_ACTIONS: OnceLock<tokio::sync::mpsc::UnboundedSender<u8>> =
    OnceLock::new();

pub(crate) fn dispatch_display_action(display_id: u8) {
    match DISPLAY_ACTIONS.get() {
        Some(actions) => {
            if actions.send(display_id).is_err() {
                tracing::warn!("切换动作没有接收方（会话已结束）");
            }
        }
        None => tracing::warn!("切换动作没有接线（还没有会话）"),
    }
}

pub fn center_items(ui: &StreamWindow) -> Vec<CenterItem> {
    fn leaves(items: Vec<CenterLeaf>) -> slint::ModelRc<CenterLeaf> {
        slint::ModelRc::from(Rc::new(slint::VecModel::from(items)))
    }
    let no_shortcut = slint::SharedString::new();
    let no_note = slint::SharedString::new();
    let fullscreen_leaf = CenterLeaf {
        id: "fullscreen".into(),
        label: (if ui.get_fullscreen() {
            "退出全屏"
        } else {
            "全屏"
        })
        .into(),
        enabled: true,
        checked: false,
        shortcut: "Ctrl+Alt+F".into(),
        note: no_note.clone(),
    };
    vec![
        display_row(display_state()),
        CenterItem {
            id: "window".into(),
            icon: "window".into(),
            label: "窗口".into(),
            enabled: true,
            danger: false,
            shortcut: no_shortcut.clone(),
            children: leaves(vec![fullscreen_leaf]),
        },
        sound_row(sound_state()),
        CenterItem {
            id: "security".into(),
            icon: "security".into(),
            label: "安全".into(),
            enabled: true,
            danger: false,
            shortcut: no_shortcut.clone(),
            children: leaves(vec![
                CenterLeaf {
                    id: "security-trusted".into(),
                    label: "已信任此设备".into(),
                    enabled: true,
                    checked: ui.get_security_trusted(),
                    shortcut: no_shortcut.clone(),
                    note: no_note.clone(),
                },
                CenterLeaf {
                    id: "security-identity".into(),
                    label: "被控端身份".into(),
                    enabled: false,
                    checked: false,
                    shortcut: no_shortcut.clone(),
                    note: ui.get_security_note(),
                },
            ]),
        },
        CenterItem {
            id: "more".into(),
            icon: "more".into(),
            label: "更多".into(),
            enabled: true,
            danger: false,
            shortcut: no_shortcut.clone(),
            children: leaves(vec![
                CenterLeaf {
                    id: "clipboard-sync".into(),
                    label: "剪贴板同步".into(),
                    enabled: true,
                    checked: ui.get_clipboard_on(),
                    shortcut: no_shortcut.clone(),
                    note: no_note.clone(),
                },
                CenterLeaf {
                    id: "stats-panel".into(),
                    label: "统计面板".into(),
                    enabled: true,
                    checked: ui.get_stats_shown(),
                    shortcut: no_shortcut.clone(),
                    note: no_note.clone(),
                },
                CenterLeaf {
                    id: "relative-mouse".into(),
                    label: "相对鼠标模式".into(),
                    enabled: true,
                    checked: ui.get_relative(),
                    shortcut: no_shortcut.clone(),
                    note: no_note.clone(),
                },
                CenterLeaf {
                    id: "send-text".into(),
                    label: "发送文字…".into(),
                    enabled: true,
                    checked: false,
                    shortcut: no_shortcut.clone(),
                    note: no_note.clone(),
                },
                CenterLeaf {
                    id: "about".into(),
                    label: "关于".into(),
                    enabled: true,
                    checked: false,
                    shortcut: no_shortcut.clone(),
                    note: no_note.clone(),
                },
                CenterLeaf {
                    id: "file-transfer".into(),
                    label: "文件传输".into(),
                    enabled: crate::file_transfer::center_leaf_available(),
                    checked: false,
                    shortcut: no_shortcut.clone(),
                    note: crate::file_transfer::center_leaf_note().into(),
                },
            ]),
        },
        CenterItem {
            id: "fullscreen".into(),
            icon: "fullscreen".into(),
            label: "全屏".into(),
            enabled: true,
            danger: false,
            shortcut: "Ctrl+Alt+F".into(),
            children: leaves(Vec::new()),
        },
        CenterItem {
            id: "exit".into(),
            icon: "exit".into(),
            label: "退出远控".into(),
            enabled: true,
            danger: true,
            shortcut: no_shortcut.clone(),
            children: leaves(Vec::new()),
        },
    ]
}

pub(crate) fn signal_for(rtt_ms: Option<f64>, lost_fraction: Option<f32>) -> &'static str {
    match (rtt_ms, lost_fraction) {
        (Some(rtt), Some(lost)) if rtt < 50.0 && lost < 0.01 => "good",
        (Some(rtt), Some(lost)) if rtt < 150.0 && lost < 0.05 => "fair",
        (Some(_), Some(_)) => "poor",
        _ => "",
    }
}

pub(crate) fn format_elapsed(start_ns: u64, now_ns: u64) -> String {
    let secs = now_ns.saturating_sub(start_ns) / 1_000_000_000;
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3600,
        (secs / 60) % 60,
        secs % 60
    )
}

pub(crate) fn security_note(
    pins: Option<&PinStore>,
    label: &str,
    peer: &iroh::EndpointId,
) -> String {
    let pin_state = match pins {
        None => "未启用身份固定",
        Some(store) => match store.check(label, peer) {
            Ok(PinCheck::Known) => "身份已固定",
            Ok(PinCheck::New) => "首连，身份已记录",
            Ok(PinCheck::Changed) => "身份已变更",
            Err(_) => "身份状态未知",
        },
    };
    format!("{} · {pin_state}", crate::controlled::short_id(peer))
}
