//! 主控端运行逻辑：解析票据 → 连接 → 解码显示，浮层与标题条每 200 ms
//! 刷新（统计、信号格、会话计时）。
//!
//! `--no-pin` 时完全不碰公钥记录（冒烟测试依赖这一点）；连接建立后立刻在
//! 标准输出打印 `CONNECTED`（裁决 R34，冒烟测试靠它确认建链）；
//! `--exit-after-first-frame` 在第一帧确认渲染后打印 `FIRST_FRAME <毫秒>`
//! 并以 0 退出。
//!
//! 权限与只读：`--permission view|control` 申请（默认 control），能不能控制
//! 以被控端授予的（`session.permission()`）为准；不是 CONTROL 就不开输入
//! 通道、不起剪贴板同步，窗口挂"只读"标记、采集面不转发指针
//! （`input-enabled` 为假）。离开（退出远控行、窗口关闭、连接结束、首帧
//! 退出）时先给被控端发一个 `ReleaseAll`，再停接收管线。
//!
//! 公钥告警：被控端出示的公钥与 pin 记录不符时（`ConnectError::IdentityChanged`），
//! [`connect_trusting_new_key`] 把两个公钥显示在窗口的模态告警里等
//! [`yq_core::transport::pin_alert::PIN_ALERT_WAIT`]；"信任并连接"把新公钥
//! 记进 pin 再连一次，"取消"、超时和 `--no-pin` 都原样返回错误。令牌不受
//! 威胁：核心在开口之前就核对公钥。
//!
//! 剪贴板：只在可控制会话里起三件套（本机同步、向被控端发送、从被控端接收）；
//! 开关默认关着、会话建立后才打开——Task 5 的同步在开关打开那一刻取基线，
//! 会话之前就在剪贴板里的内容不会被发出去；离开时三个任务一并 `abort()`。
//!
//! 声音（2C Task 8）：控制中心的声音行由三个 watch 驱动（`sound_row` 纯装
//! 配；行的可用位是对端宣布的 `FEATURE_AUDIO`，静音叶要 CONTROL）。「开启
//! 声音」发 `AudioRequest` 并在 2 s 内等回执起停 `run_audio_receiver`（sound.rs；视
//! 频延迟喂接收快照的 glass-to-glass p50；换显示器重建后跟随新接收端的
//! 快照，评审 SF-2）；「静音远行」「恢复设置」发
//! `SetSpeakerMute`；会话收尾停并 join 接收端。音频的计数不上界面（基准
//! 的事，Task 11）。
//!
//! 显示器（2C Task 9）：控制中心的显示屏行由 `DisplayList`/`DisplaySwitched`
//! 驱动（`display_row` 纯装配；行的可用位是对端宣布的 `FEATURE_MULTI_DISPLAY`
//! 且多于一台）。点叶发 `SelectDisplay`；收到 `DisplaySwitched{d, w, h}` 后
//! 接收管线全重建——停旧（stop + 有界 join）→ 按新尺寸建解码器/
//! [`SlintPresenter`]/`run_receiver` → `set_physical_size(w, h)`。重建的
//! bridge 是窗口建好的那个 [`VideoBridge`]：notifier 只能注册一次，重建走
//! [`BridgeShare`] 委托。
//!
//! 线程与等待纪律与被控端一致（见 [`crate::controlled`]）：界面线程托管共用
//! [`crate::controlled::UiHost`]。接收管线的句柄由所有者直接持有（收尾的
//! `stop()` → 有界 `join()` 就在这里做），统计与首帧用 watch 克隆，见
//! [`drive_receiver`]。

use std::cell::RefCell;
use std::future::Future;
use std::io::Write as _;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use slint::ComponentHandle as _;
use slint::wgpu_30::wgpu;
use tokio::sync::watch;
use yq_core::clock::monotonic_ns;
use yq_core::discovery;
use yq_core::media::recv::{ReceiverConfig, ReceiverHandle, ReceiverSnapshot, run_receiver};
use yq_core::panel::{Action, Effect, PanelNumbers, PanelState, format_panel};
use yq_core::pin::{PinCheck, PinStore};
use yq_core::platform::PlatformError;
use yq_core::protocol::{
    Capabilities, Codec, ControlMessage, DisplayEntry, FEATURE_AUDIO, FEATURE_FILE_TRANSFER,
    FEATURE_MULTI_DISPLAY, InputEvent, InputKind, PeerFeatures, our_features, permission,
};
use yq_core::settings::{SettingsFile, SettingsStore};
use yq_core::ticket::Ticket;
use yq_core::transport::RelayOpt;
use yq_core::transport::controller::ControllerSession;
use yq_core::transport::controller::{
    ConnectError, PasswordInput, connect_controller_addr, connect_controller_report,
    supervise_sessions,
};
use yq_core::transport::endpoint::{EndpointConfig, NodeEndpoint, build_endpoint};
use yq_core::transport::pin_alert::{PinAnswer, connect_trusting_new_key};
use yq_core::transport::{ConnectionInfo, InputSender, PathKind};

use crate::sound::run_sound;
use crate::stream_input::{Capture, InputSink};
use crate::supervise::{CurrentSession, LiveSink, SupervisedFlow};

use yq_platform_windows::clipboard::WinClipboard;
use yq_platform_windows::decoder::MfDecoder;
use yq_platform_windows::gpu::{Gpu, pick_render_gpu};
use yq_platform_windows::media::{
    can_reuse_prebuilt, controller_decoder_on, controller_decoder_prebuilt,
};
use yq_platform_windows::present::{SlintPresenter, VideoBridge};
use yq_platform_windows::slint_ui::{UiGlobals, UiHandle, VideoView, request_redraw_now};

use crate::controlled::{UiHost, with_ui_teardown};
use crate::settings_ui::DirectoryHandle;
use crate::ui::{CenterItem, CenterLeaf, StreamWindow, StreamWindowHandle};
use crate::{AppError, ControllerOpts};

/// 声音行的三个叶 id → 动作（stream_panel.rs 的 center-action 分发转交，
/// [`dispatch_sound_action`] 递给 tokio 侧的接线）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SoundLeaf {
    /// 「开启声音」：`AudioRequest{on}` 的切换。
    SoundOn,
    /// 「被控端静音远行」：`SetSpeakerMute` 的切换（要 CONTROL 权限）。
    MuteRemote,
    /// 「远程结束后恢复被控端声音设置」：静音的收尾策略切换。
    RestoreSound,
}

/// 控制中心的一个条目被点之后要做的事。面板状态走 [`Action`]；相对鼠标、
/// 发送文字的浮条、退出远控、声音行和显示屏行不走面板，各自有接线
/// （stream_panel.rs 只认这个枚举， id 的翻译只发生在 [`center_action`]）。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CenterAction {
    Panel(Action),
    ToggleRelative,
    TextBar,
    /// 「更多 › 文件传输」（Task 10）：装配/亮出这条会话的文件窗口。
    FileTransfer,
    /// 安全行的信任开关（Task 11）：切换对端在可信名单里的在否。
    ToggleTrusted,
    Disconnect,
    Sound(SoundLeaf),
    /// 显示屏行的一个叶：要切到哪一台（display_id）。
    Display(u8),
}

/// id → 动作的唯一一张表（brief 定的：2B/2C 往这里加行，别处不散着写）。
/// 行 id 与叶 id 由 `.slint` 的控制中心按 [`center_items`] 建的列表交回来。
pub(crate) fn center_action(row: &str, leaf: &str) -> Option<CenterAction> {
    match (row, leaf) {
        // 「窗口 › 全屏」的叶和「全屏」的顶级行是同一个动作（Ctrl+Alt+F）。
        ("window", "fullscreen") | ("fullscreen", "") => {
            Some(CenterAction::Panel(Action::ToggleFullscreen))
        }
        ("more", "clipboard-sync") => Some(CenterAction::Panel(Action::ToggleClipboard)),
        ("more", "stats-panel") => Some(CenterAction::Panel(Action::ToggleStats)),
        ("more", "relative-mouse") => Some(CenterAction::ToggleRelative),
        ("more", "send-text") => Some(CenterAction::TextBar),
        // 文件传输（设计 7.10 工具栏入口的落点，外壳 3a 的读法）：装配在
        // file_transfer.rs（可用位与重复点击它自己把关）。
        ("more", "file-transfer") => Some(CenterAction::FileTransfer),
        ("more", "about") => Some(CenterAction::Panel(Action::ShowAbout)),
        // 安全行（Task 11）：信任开关点一下切换；身份注记只读（禁用叶，
        // 点不到），不用登记。
        ("security", "security-trusted") => Some(CenterAction::ToggleTrusted),
        ("exit", "") => Some(CenterAction::Disconnect),
        ("sound", "sound-on") => Some(CenterAction::Sound(SoundLeaf::SoundOn)),
        ("sound", "mute-remote") => Some(CenterAction::Sound(SoundLeaf::MuteRemote)),
        ("sound", "restore-sound") => Some(CenterAction::Sound(SoundLeaf::RestoreSound)),
        // 显示屏行的叶 id 是 "display-{display_id}"（display_row 装配的）。
        ("display", leaf) => leaf
            .strip_prefix("display-")
            .and_then(|id| id.parse::<u8>().ok())
            .map(CenterAction::Display),
        _ => None,
    }
}

/// 声音行的输入状态（纯数据）：三个开关是会话里的 watch，两个常量在连接
/// 时定下。测试直接构造（tests/session_audio.rs）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SoundRowState {
    pub sound_on: bool,
    pub speaker_muted: bool,
    pub restore_on_end: bool,
    /// 对端（被控端）宣布了 `FEATURE_AUDIO`。
    pub peer_audio: bool,
    /// 会话权限是 CONTROL。
    pub control: bool,
}

impl SoundRowState {
    /// 没有会话时的读数：行灰着，恢复策略保持默认开。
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

/// 声音行的装配（纯函数，词与参考 §4 逐字）：行的 `enabled` 是对端宣布的
/// `FEATURE_AUDIO`（R-2C-8：核心对没宣布特性的启动请求一律 `Err`，界面先
/// 不给点）；静音叶的可用位是 CONTROL 权限（R-2C-3：声音跟观看权限走，
/// 静音要可控制）；静音叶的说明只在静音时显示。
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

/// 声音行的会话读数：界面线程的 [`center_items`] 借着读，会话接线装上、
/// tokio 侧（`sound.rs` 的 `run_sound`）搬动。`watch::Receiver::borrow()` 只是读值，
/// 不需要运行时，跨线程安全。
pub(crate) struct SoundWatches {
    sound_on: watch::Receiver<bool>,
    speaker_muted: watch::Receiver<bool>,
    restore_on_end: watch::Receiver<bool>,
    peer_audio: bool,
    control: bool,
}

/// 一个进程只跑一条主控会话（controlled.rs 的 single-flight）：会话接线时
/// 装一次。没装上（还没有会话）时 [`center_items`] 读 [`SoundRowState::off`]。
static SOUND_W: OnceLock<SoundWatches> = OnceLock::new();

/// 声音行此刻的读数（界面线程重排时用）。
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

/// 界面线程投声音动作的邮箱：stream_panel.rs 的 center-action 分发只把叶
/// 交进来，tokio 侧的接线（`sound.rs` 的 `run_sound`）在另一头执行。
static SOUND_ACTIONS: OnceLock<tokio::sync::mpsc::UnboundedSender<SoundLeaf>> = OnceLock::new();

/// center-action 的声音叶从这里转交（stream_panel.rs 的 match 调）。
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

// ===== 2C：显示屏行 =====

/// 显示屏行的输入状态（纯数据）：对端的清单、当前在看哪一台、对端宣布的
/// `FEATURE_MULTI_DISPLAY`。测试直接构造（controller.rs 的模块测试）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayRowState {
    /// 对端（被控端）在 `DisplayList` 里带来的清单。
    pub displays: Vec<DisplayEntry>,
    /// 当前正在看的一台（welcome 的 display_id 起，`DisplaySwitched` 更新）。
    pub current: u8,
    /// 对端宣布了 `FEATURE_MULTI_DISPLAY`。
    pub peer_multi_display: bool,
}

impl DisplayRowState {
    /// 没有会话时的读数：行灰着、没有叶、标签保持外壳的「显示屏 1」。
    pub fn off() -> Self {
        Self {
            displays: Vec::new(),
            current: 0,
            peer_multi_display: false,
        }
    }
}

/// 显示屏行的装配（纯函数，一台显示器一个叶）：行的 `enabled` 是对端宣布
/// 的 `FEATURE_MULTI_DISPLAY` **且**多于一台（单显示器没有可切换的对象，
/// 行灰着）；叶的勾选跟着 `current` 走；叶的标签是友好名（空名退回
/// 「显示屏 N」）。词与参考 §4 一致：行显示当前显示器的序号。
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

/// 显示屏行的会话读数：界面线程的 [`center_items`] 借着读，会话接线
/// （[`run_display`]）搬动。`watch::Receiver::borrow()` 只是读值，不需要
/// 运行时，跨线程安全。
pub(crate) struct DisplayWatches {
    row: watch::Receiver<DisplayRowState>,
}

/// 一个进程只跑一条主控会话（controlled.rs 的 single-flight）：会话接线时
/// 装一次。没装上（还没有会话）时 [`center_items`] 读 [`DisplayRowState::off`]。
static DISPLAY_W: OnceLock<DisplayWatches> = OnceLock::new();

/// 显示屏行此刻的读数（界面线程重排时用）。
fn display_state() -> DisplayRowState {
    match DISPLAY_W.get() {
        Some(watches) => watches.row.borrow().clone(),
        None => DisplayRowState::off(),
    }
}

/// 界面线程投显示器切换动作的邮箱：stream_panel.rs 的 center-action 分发只
/// 把 display_id 交进来，tokio 侧的接线（[`run_display`]）在另一头执行。
static DISPLAY_ACTIONS: OnceLock<tokio::sync::mpsc::UnboundedSender<u8>> = OnceLock::new();

/// center-action 的显示屏叶从这里转交（stream_panel.rs 的 match 调）。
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

/// 控制中心的列表（brief 定的：菜单由 Rust 供）。外壳的行：显示屏（2C
/// 才做多显示器切换，标签带显示器序号）、窗口（全屏叶）、声音（2C Task 8：
/// 三叶的勾选跟着会话的 watch 走）、安全（Task 11：已信任此设备、被控端
/// 身份）、更多（剪贴板同步、统计面板、相对鼠标模式、发送文字、关于）、
/// 全屏、退出远控——条目次序照参考 §4。在界面线程上调用（读窗口属性、建
/// 模型）；重排的时机在 stream_panel.rs 的状态出口（show → refresh_center）、
/// 相对模式的开关处、声音状态的变化处与安全行信任开关的切换处。
pub fn center_items(ui: &StreamWindow) -> Vec<CenterItem> {
    fn leaves(items: Vec<CenterLeaf>) -> slint::ModelRc<CenterLeaf> {
        slint::ModelRc::from(Rc::new(slint::VecModel::from(items)))
    }
    let no_shortcut = slint::SharedString::new();
    let no_note = slint::SharedString::new();
    // 全屏叶的文案跟着状态走：开着时给「退出全屏」。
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
        // 显示屏行（2C Task 9）：一台显示器一个叶，当前勾选；行灰着当对端
        // 没宣布 FEATURE_MULTI_DISPLAY 或只有一台。装配在 display_row，这里
        // 只喂现值（没有会话时是 off：行灰着、没有叶）。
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
        // 声音行在窗口与安全之间（参考 §4 的条目次序）：装配在 sound_row，
        // 这里只喂现值（没有会话时是 off：行灰着）。
        sound_row(sound_state()),
        // 安全行（Task 11）：「已信任此设备」的勾选态 = 对端在可信名单里
        // （点击切换，落盘在 controller_flow 的接线）；「被控端身份」只读
        // （note = 对端节点 id 缩写 + pin 状态）。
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
                    // 只读：身份是对方出示的，这里不能改。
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
                    // 与旧工具栏一致：开关始终可点，只读会话里 apply 不动它。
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
                // 文件传输（Task 10，设计 7.10 的工具栏入口落在这里）。可
                // 用位由接线在会话建立后定（本端拿到 CONTROL 授予且对端宣
                // 告了特性位才亮，file_transfer.rs 的中心条目）——拿不到
                // 真值时先灰着。装配失败的原因写在叶子的 note 里（Task 10
                // 复审 SF2：人得知道为什么什么都打不开）。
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

/// 标题条的信号格档位（参考 §4 的三格）：往返与丢包都有数时按档给
/// good/fair/poor，缺哪个数都给 ""（一格都不画——往返估计建立之前不多
/// 说一个字）。阈值是外壳的近似值：good = 往返 <50 ms 且丢包 <1%，fair =
/// <150 ms 且 <5%，其余 poor。
pub(crate) fn signal_for(rtt_ms: Option<f64>, lost_fraction: Option<f32>) -> &'static str {
    // 丢包的界在 f32 域里比（0.01f32 升到 f64 会差一点，恰在界上的值就分
    // 错档了）；严格小于，恰在界上落到下一档。
    match (rtt_ms, lost_fraction) {
        (Some(rtt), Some(lost)) if rtt < 50.0 && lost < 0.01 => "good",
        (Some(rtt), Some(lost)) if rtt < 150.0 && lost < 0.05 => "fair",
        (Some(_), Some(_)) => "poor",
        _ => "",
    }
}

/// 会话计时（"00:02:01"）：t0 到现在的秒数，时:分:秒，两位补零。
pub(crate) fn format_elapsed(start_ns: u64, now_ns: u64) -> String {
    let secs = now_ns.saturating_sub(start_ns) / 1_000_000_000;
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3600,
        (secs / 60) % 60,
        secs % 60
    )
}

/// 安全行的身份注记（Task 11）：对端节点 id 的缩写 + pin 状态（已固定 /
/// 首连已记 / 已变更；`--no-pin` 直说未启用）。只读叶子，一屏说完。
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

/// 等界面线程起好、等句柄交回的上界（与被控端一致）。
const UI_START_TIMEOUT: Duration = Duration::from_secs(15);
const UI_HANDOFF_TIMEOUT: Duration = Duration::from_secs(3);
/// 收尾等待的上界（界面线程、接收管线）。
pub(crate) const TEARDOWN_BOUND: Duration = Duration::from_secs(3);
/// 连接失败后窗口停留的时间，让用户读完状态。
const ERROR_WINDOW_STAY: Duration = Duration::from_secs(3);
/// 浮层刷新间隔。
pub(crate) const STATS_INTERVAL: Duration = Duration::from_millis(200);

/// 等被控端 `Features` 到账的上界：握手返回在读取任务记账之前，连接后立刻
/// 读 `peer_features()` 会拿到"还没到"的零（Task 6 的测试同一纪律）。
const PEER_FEATURES_BOUND: Duration = Duration::from_secs(2);

/// 解码器预建线程的句柄（`run` 在起界面线程之前启动；`controller_flow` 的
/// 产品管线在握手后按 [`can_reuse_prebuilt`] 复用或现建；连接失败等未消费
/// 的路径就地丢弃——分离线程自己销毁产物）。握着它去等的那条阻塞任务可能
/// 比会话活得久，所以运行时收尾用 `Runtime::shutdown_timeout`（见 `run`，
/// 上限 [`crate::RUNTIME_SHUTDOWN_BOUND`]）：任何退出都不无限期等预建线程。
pub type PrebuiltDecoderHandle = std::thread::JoinHandle<Result<MfDecoder, PlatformError>>;

/// 起解码器预建线程（`spawn_controller_ui` 与主窗口的连接分发在起界面
/// 之前调）。
pub(crate) fn spawn_prebuild(gpu: &Gpu) -> Result<PrebuiltDecoderHandle, AppError> {
    let gpu = gpu.clone();
    std::thread::Builder::new()
        .name("decoder-prebuild".to_string())
        .spawn(move || controller_decoder_prebuilt(&gpu))
        .map_err(|e| AppError::Startup(format!("解码器预建线程：{e}")))
}

/// 占位的预建句柄（Task 10 的注入点用）：注入管线的路径不碰 MF 解码器，
/// 但 [`ControllerUi`] 的形状要一个值。线程立即以 Err 收场；起不来（线程
/// 资源耗尽这类）按启动错误交回。
pub fn idle_prebuild() -> Result<PrebuiltDecoderHandle, AppError> {
    std::thread::Builder::new()
        .name("decoder-prebuild-idle".to_string())
        .spawn(|| Err(PlatformError::Other("未预建解码器：注入管线不用它".into())))
        .map_err(|e| AppError::Startup(format!("占位预建线程：{e}")))
}

/// 界面收尾句柄：退出事件循环前先把窗口藏起来（与基准的
/// `BenchWindowHandle` 同一收尾）。窗口带着在制的交换链内容被销毁会让
/// Slint 上下文（含 wgpu 设备/队列）在线程本地析构里的销毁在显卡被对端
/// 占用时拖到秒级（测得 ≥3 s，窗口先藏则 ~0.1 s）；先藏窗口就是让销毁
/// 发生在合成器不再引用它之后。闭包在事件循环线程上跑（`shutdown` 由
/// [`UiThread`] 的定时器在那条线程上调），持有 `slint::Weak`（`Send`）。
struct HideStreamWindowOnShutdown {
    hide: std::sync::Arc<dyn Fn() + Send + Sync>,
}

impl UiHandle for HideStreamWindowOnShutdown {
    fn shutdown(&self) {
        (self.hide)();
    }
}

/// 界面线程交回所有者的东西：窗口句柄、Slint 渲染所用的 wgpu 设备/队列
/// （presenter 必须建在同一个设备上）、以及必须在界面线程上创建的 [`VideoView`]。
/// 字段公开（Task 10 的 Produces 形状）：无头测试就地构造 [`ControllerUi`]。
pub struct UiHandoff {
    pub window: StreamWindowHandle,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub view: Box<dyn VideoBridge>,
}

/// 什么都不做的 [`VideoBridge`]（无头 handoff 用；注入的假管线不读它）。
struct DeadBridge;

impl VideoBridge for DeadBridge {
    fn submit_frame(&self, _texture: wgpu::Texture, _on_rendered: Box<dyn FnOnce(u64) + Send>) {}
    fn set_stats(&self, _text: String) {}
}

impl UiHandoff {
    /// 无头构造（Task 10 的注入点，外部测试用；产品路径走 `build_ui`）：
    /// wgpu 设备按现有适配器申请一次——只建设备，注入的假管线不读它、
    /// 永不渲染；view 是空实现。
    #[doc(hidden)]
    pub fn headless(window: StreamWindowHandle) -> Result<Self, PlatformError> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::None,
            compatible_surface: None,
            force_fallback_adapter: false,
            ..Default::default()
        }))
        .map_err(|e| PlatformError::Other(format!("无头 wgpu 适配器：{e}")))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("yqdesk headless handoff"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            experimental_features: wgpu::ExperimentalFeatures::default(),
            memory_hints: wgpu::MemoryHints::default(),
            trace: wgpu::Trace::Off,
        }))
        .map_err(|e| PlatformError::Other(format!("无头 wgpu 设备：{e}")))?;
        Ok(Self {
            window,
            device,
            queue,
            view: Box::new(DeadBridge),
        })
    }
}

/// 主控端的中继模式跟着票据走：票据带中继地址就从默认（公共中继）端点拨号；
/// 不带就从禁用中继的端点拨号——被控端 `--relay disabled` 时主控端不触网。
pub fn relay_mode_for(ticket: &Ticket) -> RelayOpt {
    if ticket.addr.relay_urls().next().is_some() {
        RelayOpt::Default
    } else {
        RelayOpt::Disabled
    }
}

/// 连接目标（Task 10）：`ControllerOpts` 的目标从单一票据文本换成这个枚举
/// （`classify_target` 的结果）。`Directory` 携带的注册码非空时随
/// `PasswordInput` 走（被控端挑战时作答）。`Lan` 同理带伙伴验证码（Task
/// 12）：局域网对端走与其他对端同一架验证阶梯，挑战要能应答就得把验证
/// 码带到 `connect_controller_addr`。`Lan` 还带着分发半边解析好的设备
/// （裁决 R-2A-20：浏览的命中随目标交给流程，流程不再浏览——一场连接
/// 至多一个 2 s 的浏览窗口，在分发半边；未命中的输入在那里就地收到提示，
/// 起不了流程）。
///
/// `Debug` 手写（评审 N-T10-1）：`Ticket(..)` 与 `code` 带着票据文本和伙
/// 伴验证码的明文——机密不进任何日志或断言消息，与 `PasswordInput` 的手
/// 写 Debug 同一纪律。`PartialEq` 供 cli.rs 的断言用（`LanDevice` 只有
/// `PartialEq` 没有 `Eq`，这个枚举也就到 PartialEq 为止）。
#[derive(Clone, PartialEq)]
pub enum ConnectTarget {
    Ticket(String),
    Directory {
        short_id: String,
        code: Option<String>,
    },
    Lan {
        device: discovery::LanDevice,
        code: Option<String>,
    },
}

impl std::fmt::Debug for ConnectTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ticket(_) => f.write_str("Ticket(<redacted>)"),
            Self::Directory { short_id, .. } => {
                write!(f, "Directory {{ short_id: {short_id}, code: <redacted> }}")
            }
            // id_b64 与地址是公开材料（公告在 mDNS 里的就是它们）。
            Self::Lan { device, .. } => write!(
                f,
                "Lan {{ device: {}@{}, code: <redacted> }}",
                device.id_b64, device.addr
            ),
        }
    }
}

/// `connect()`/`enter-desktop` 输入的分发结果（Task 10）：`YQ1.` 前缀走
/// 票据、恰好 9 位数字走目录、带点的地址或 IPv6 字面量当局域网（Task 12
/// 接手；裁决 R-2A-21），其余不认。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Ticket,
    ShortId,
    LanAddress,
    Invalid,
}

/// connect() 的分发（Task 10）：`partner-id` 以 "YQ1." 开头 → 既有票据
/// 路径；9 位数字 → 目录 lookup + `connect_controller_addr`；带点的地址
/// 或 IPv6 字面量（裸写、方括号、方括号带端口——裁决 R-2A-21，判定与核
/// 心的 [`discovery::is_ipv6_literal`] 共用，两边规则不会漂移）→ 局域网
/// （Task 12 接手，之前 assist-hint 提示未找到局域网设备）；其余（裸主
/// 机名等）→ 不认。前后空白先去掉（用户粘贴的常见形态）。
pub fn classify_target(partner_id: &str) -> TargetKind {
    let trimmed = partner_id.trim();
    if trimmed.starts_with("YQ1.") {
        TargetKind::Ticket
    } else if trimmed.len() == 9 && trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        TargetKind::ShortId
    } else if !trimmed.is_empty() && (trimmed.contains('.') || discovery::is_ipv6_literal(trimmed))
    {
        // IPv4、带域后缀的主机名，或 IPv6 字面量（R-2A-21）：当局域网
        // 地址交给 Task 12。
        TargetKind::LanAddress
    } else {
        TargetKind::Invalid
    }
}

/// 局域网浏览的窗口期（Task 12 的 brief：`browse(Duration::from_secs(2))`）。
pub const LAN_BROWSE_WINDOW: Duration = Duration::from_secs(2);

/// 输入没有命中浏览缓存时 assist-hint 的文案（brief 的「未找到局域网设备」）。
pub const LAN_NOT_FOUND_HINT: &str = "未找到局域网设备";

/// 主流程的依赖（Task 10）：节点密钥、设置、目录句柄（没配置服务器 =
/// `None`，裁决 R-2A-2）、pin 库。pin 标签按目标算（票据 = 被控端公钥的
/// JSON；地址路径 = 对端节点 id 的 `to_string()`，见下面 label 的注释）。
/// pin 库在 `Arc` 里：守护路径的
/// connect 闭包要跨多次拨号持有它（Task 13）。
pub struct ControllerDeps {
    pub node_key: yq_core::transport::keys::NodeKey,
    pub pins: Option<Arc<PinStore>>,
    pub directory: Option<DirectoryHandle>,
    pub settings: SettingsFile,
}

impl ControllerDeps {
    /// 从数据目录装配（`controller` 子命令与主窗口路径共用）：节点密钥、
    /// pin 库（`no_pin` 时完全不碰）、设置与目录句柄。
    pub fn from_data_dir(no_pin: bool) -> Result<Self, AppError> {
        let node_key = crate::controlled::load_node_key()?;
        let dir =
            crate::paths::data_dir().map_err(|e| AppError::Startup(format!("数据目录：{e}")))?;
        let pins = if no_pin {
            None
        } else {
            Some(Arc::new(
                PinStore::open(&dir).map_err(|e| AppError::Connect(ConnectError::Pin(e)))?,
            ))
        };
        let settings_store = SettingsStore::open(&dir)
            .and_then(|store| store.load())
            .map_err(|e| AppError::Startup(format!("设置存储：{e}")))?;
        let directory = DirectoryHandle::from_settings(&settings_store, node_key.key.clone());
        Ok(Self {
            node_key,
            pins,
            directory,
            settings: settings_store,
        })
    }
}

/// 「起界面」与「跑会话」拆分后的界面半边（Task 10，裁决 R-2A-8）：
/// `controller` 子命令自起（[`spawn_controller_ui`]）；主窗口路径在已运行
/// 的界面线程上就地构造（字段公开就是给这一路用的）。
pub struct ControllerUi {
    /// UI 线程 + 事件循环（子命令自起；主窗口用已运行的——`controller_flow`
    /// 只读它的 `gone`，从不收它）。
    pub host: UiHost,
    pub window: StreamWindowHandle,
    pub handoff: UiHandoff,
    pub gpu: Gpu,
    pub decoder_build: PrebuiltDecoderHandle,
    pub answers: tokio::sync::mpsc::UnboundedReceiver<PinAnswer>,
}

/// 子命令路径（Task 10）：起解码器预建线程 → 在新 UI 线程上建串流窗口与
/// pin 告警按钮 → 交回句柄。
pub fn spawn_controller_ui(gpu: &Gpu) -> Result<ControllerUi, AppError> {
    let decoder_build = spawn_prebuild(gpu)?;
    let (answer_tx, answers) = tokio::sync::mpsc::unbounded_channel::<PinAnswer>();
    let (ui_tx, ui_rx) = std::sync::mpsc::channel::<UiHandoff>();
    let host = UiHost::spawn(
        gpu,
        move |globals: &UiGlobals| build_ui(globals, ui_tx, answer_tx),
        UI_START_TIMEOUT,
    )
    .map_err(|e| AppError::Startup(format!("界面线程：{e}")))?;
    let handoff = ui_rx
        .recv_timeout(UI_HANDOFF_TIMEOUT)
        .map_err(|_| AppError::Startup("界面线程没有交回窗口句柄".into()))?;
    Ok(ControllerUi {
        host,
        window: handoff.window.clone(),
        handoff,
        gpu: gpu.clone(),
        decoder_build,
        answers,
    })
}

/// 产品接收管线的构造器（Task 10）：解码器预建句柄的取用（按
/// [`can_reuse_prebuilt`] 复用或按协商结果现建）+ MF 解码器 + Slint 上屏
/// 器 + [`run_receiver`]。无头测试注入自己的假管线（假解码 + 假上屏器），
/// 不走这里。
/// 注入的接收管线构造器（Task 10）：产品 = MF 解码器 + SlintPresenter
/// （[`product_pipeline_factory`]）；无头测试 = 假解码 + 假上屏器（同基
/// 准的形态）。会话以 `Arc` 交给工厂：`controller_flow` 自己还要留着它等
/// 关闭、读连接信息与驱动剪贴板开关，不能把唯一句柄交出去。`FnMut`（Task
/// 13）：守护重连的每场 `Connected` 各建一条管线，同一工厂可调多次。
pub type PipelineFactory = Box<
    dyn FnMut(Arc<ControllerSession>, Gpu, UiHandoff) -> Result<BuiltPipeline, AppError> + Send,
>;

/// 一次建成的接收管线：句柄，加上换显示器重建所需的材料（计划 2C Task 9，
/// [`drive_receiver`] 在 `DisplaySwitched` 到了时用）。产品的工厂把窗口的
/// 设备、队列与共享的 bridge 交在这里；无头测试的假管线没有设备，材料给
/// `None`——没有材料的管线收到切换不重建。
pub struct BuiltPipeline {
    pub receiver: ReceiverHandle,
    pub kit: Option<RebuildKit>,
}

pub(crate) fn product_pipeline_factory(decoder_build: PrebuiltDecoderHandle) -> PipelineFactory {
    // 预建句柄是一次性的（一场连接的解码器热身）：`FnMut` 工厂的第一次
    // 调用可取用它，之后（守护重连的重建）按协商结果现建。
    let mut decoder_build = Some(decoder_build);
    Box::new(move |session, gpu, handoff| {
        let UiHandoff {
            window,
            device,
            queue,
            view,
        } = handoff;
        // 窗口的渲染 notifier 只能注册一次（VideoView 在界面线程建好交过
        // 来），bridge 存成共享的：这一次与每次换显示器重建都包一层
        // [`BridgeShare`] 交给新的 SlintPresenter。设备/队列随材料留给重建。
        let view: Arc<Mutex<Box<dyn VideoBridge>>> = Arc::new(Mutex::new(view));
        // 按协商出的编码尺寸调整窗口，建解码器和 presenter，启动接收管线。
        let welcome = session.welcome();
        let (width, height) = (welcome.width, welcome.height);
        window.set_physical_size(width as u32, height as u32);
        // 解码器：预建可用（协商出的就是 H.264）就直接取预建线程的产物；
        // join 是阻塞调用，等它的线程限时 [`UI_START_TIMEOUT`]（纯 std 的
        // 通道 + recv_timeout——工厂是同步闭包，不进 tokio 的异步等待），
        // 限时内没完成按启动失败交回。不可用（其他编解码器）或预建已用过
        // （Task 13 的重连重建）就按协商出的编解码器和尺寸现建。
        let prebuilt = decoder_build.take();
        let decoder = match prebuilt {
            // 预建可用（协商出的就是 H.264）就走 join；句柄不是 Clone，
            // 模式守卫把它吃进来。
            Some(decoder_build) if can_reuse_prebuilt(welcome.codec) => {
                let (done_tx, done_rx) = std::sync::mpsc::channel();
                std::thread::Builder::new()
                    .name("decoder-prebuild-join".to_string())
                    .spawn(move || {
                        let _ = done_tx.send(decoder_build.join());
                    })
                    .map_err(|e| AppError::Startup(format!("解码器预建等待线程：{e}")))?;
                match done_rx.recv_timeout(UI_START_TIMEOUT) {
                    Ok(Ok(Ok(decoder))) => decoder,
                    Ok(Ok(Err(e))) => return Err(AppError::Startup(format!("解码器预建：{e}"))),
                    Ok(Err(_)) => return Err(AppError::Startup("解码器预建线程 panic".into())),
                    Err(_) => {
                        return Err(AppError::Startup(format!(
                            "解码器预建没有在 {} s 内完成",
                            UI_START_TIMEOUT.as_secs()
                        )));
                    }
                }
            }
            // 不可用（其他编解码器）或预建已用过（Task 13 的重连重建）：
            // 按协商出的编解码器和尺寸现建。
            other => {
                drop(other);
                controller_decoder_on(&gpu, welcome.codec, width, height)?
            }
        };
        let presenter = SlintPresenter::new(
            &gpu,
            device.clone(),
            queue.clone(),
            width as u32,
            height as u32,
            Box::new(BridgeShare(Arc::clone(&view))),
        )
        .map_err(AppError::from)?;
        let receiver = run_receiver(
            Arc::clone(&session),
            decoder,
            presenter,
            ReceiverConfig::default(),
        )
        .map_err(|e| AppError::Startup(format!("接收管线：{e}")))?;
        Ok(BuiltPipeline {
            receiver,
            kit: Some(RebuildKit {
                gpu,
                device,
                queue,
                bridge: view,
                codec: welcome.codec,
            }),
        })
    })
}

/// 主控端入口：起界面（[`spawn_controller_ui`]）、备好依赖、建运行时、
/// 跑 [`controller_flow`]（产品管线）。界面收尾仍在这里（子命令自己的
/// 事件循环随流程退出）。
pub fn run(opts: ControllerOpts) -> Result<(), AppError> {
    let gpu = pick_render_gpu()?;
    let mut ui = spawn_controller_ui(&gpu)?;
    // 产品工厂要捕获预建句柄（握手后按协商结果复用或现建）；把它从 ui 里
    // 取出，ui 留一个立即收场的占位（controller_flow 不碰这个字段）。
    let decoder_build = std::mem::replace(&mut ui.decoder_build, idle_prebuild()?);
    let host = ui.host.clone();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| AppError::Startup(format!("tokio 运行时：{e}")))?;
    let deps = ControllerDeps::from_data_dir(opts.no_pin)?;
    let pipeline = product_pipeline_factory(decoder_build);
    // 每条退出路径都以“请求界面退出并限时确认”收尾（with_ui_teardown）。
    let outcome = runtime.block_on(with_ui_teardown(
        &host,
        TEARDOWN_BOUND,
        controller_flow(ui, opts, deps, pipeline),
    ));
    // 运行时收尾不无限期等后台阻塞任务：握着解码器预建线程句柄的那条
    // （限时放弃后仍在跑）可能比会话活得久，进程的退出不能被它拖住。
    runtime.shutdown_timeout(crate::RUNTIME_SHUTDOWN_BOUND);
    outcome
}

/// 等对端的特性宣告记到账（最多 5 s，20 ms 一轮——被控端接线 Task 11 的
/// 同一形状）：握手把 Features 放上了线，读任务异步记账，接上就读会竞出
/// 空。宣告一到（任何位都算）就返回快照；超时把空快照交回去（老构建，
/// 文件叶子灰着）。
async fn wait_peer_features(session: &Arc<ControllerSession>) -> PeerFeatures {
    const FEATURES_WAIT: Duration = Duration::from_secs(5);
    const FEATURES_POLL: Duration = Duration::from_millis(20);
    let deadline = std::time::Instant::now() + FEATURES_WAIT;
    loop {
        let peer = session.peer_features();
        if !peer.is_empty() || std::time::Instant::now() >= deadline {
            return peer;
        }
        tokio::time::sleep(FEATURES_POLL).await;
    }
}

/// 主流程（Task 10 的「跑会话」半边，裁决 R-2A-8）：按目标建端点 → 连接
/// → 注入的接收管线 → 等离开条件。不建运行时、不开事件循环、不做界面
/// 收尾：调用方带着自己的运行时与已存在的窗口来（子命令用
/// [`with_ui_teardown`] 包住它；主窗口路径直接 spawn，串流窗口由这里在
/// 收场时隐藏）。`gpu` 就是窗口所用（界面线程建的 handoff 同源）的那块
/// 渲染 GPU：产品管线的解码器也建在它上面。子命令路径带着计划 2C 的声音
/// 与显示屏接线、计划 2B 的文件叶子；主进程的守护路径把它们装在
/// `supervise.rs` 里。
pub async fn controller_flow(
    ui: ControllerUi,
    opts: ControllerOpts,
    deps: ControllerDeps,
    mut pipeline: PipelineFactory,
) -> Result<(), AppError> {
    let ControllerUi {
        host,
        window,
        handoff,
        gpu,
        decoder_build,
        mut answers,
    } = ui;
    // 1. 目标解析（票据解码错误走 AppError::Connect(Ticket(..))；票据文本
    //    常从聊天窗口粘贴而来，先 trim 再解码，评审 A-M5）。目录目标在这
    //    里再 lookup 一次（主窗口分发已把离线/未知挡在前面——人手快过目录
    //    的窗口期里对端可能刚掉线）。局域网目标不再解析（裁决 R-2A-20）：
    //    分发的命中把设备随目标带来，这里没有浏览。
    let (relay, dial) = match &opts.target {
        ConnectTarget::Ticket(text) => {
            let ticket = Ticket::decode_from_string(text.trim())
                .map_err(|e| AppError::Connect(ConnectError::Ticket(e)))?;
            (relay_mode_for(&ticket), Dial::Ticket(ticket))
        }
        ConnectTarget::Directory { short_id, code } => {
            let handle = deps.directory.as_ref().ok_or_else(|| {
                window.set_status("还没有配置服务器".into());
                AppError::Startup("按设备 ID 连接需要服务器地址：设置 › 网络".into())
            })?;
            let reply = handle
                .dir
                .lookup(&handle.secret, short_id)
                .await
                .map_err(|error| {
                    window.set_status("未找到设备".into());
                    AppError::Startup(format!("目录查询失败：{error}"))
                })?;
            if !reply.online {
                window.set_status("对方不在线".into());
                return Err(AppError::Startup("对方不在线".into()));
            }
            let Some(addr) = reply.endpoint_addr else {
                window.set_status("对方不在线".into());
                return Err(AppError::Startup("对方没有可连接的地址".into()));
            };
            // partner-code 非空 → 随目标带给流程（拨号时现包 PasswordInput）。
            let password = code.clone().filter(|code| !code.trim().is_empty());
            (RelayOpt::Default, Dial::Addr(addr, password))
        }
        ConnectTarget::Lan { device, code } => {
            // Task 12 的局域网直连（设计 7.2），R-2A-20 之后流程半边没有
            // 浏览：分发的命中把解析好的设备随目标带来，拨号地址直接从它
            // 组装。不经服务器、无中继（目标在本地网段：中继关着，直连不
            // 成就是不成，不悄悄绕公共中继）。
            lan_dial(device, code.as_deref())?
        }
    };
    // pin 标签按目标算：票据 = 被控端公钥的 JSON（既有形式）；地址路径
    // （目录/局域网）= 对端节点 id 的字符串形式，`addr.id.to_string()`。
    // 注意这不是目录回包里的 `public_key` 字符串（评审 N-T10-4 的措辞）：
    // 两者从同一把节点私钥派生、同一台设备永远同一个值，TOFU 认的就是
    // `to_string()` 这个形式——别把它「改」回公钥串，那是另一个条目形状。
    let label = match &dial {
        Dial::Ticket(ticket) => serde_json::to_string(&ticket.addr.id)
            .map_err(|e| AppError::Startup(format!("序列化节点公钥：{e}")))?,
        Dial::Addr(addr, _) => addr.id.to_string(),
    };
    let pins = deps.pins.as_deref().map(|store| (store, label.as_str()));

    // 端点：中继模式跟目标走；这一侧不接受入站连接。节点私钥给端点一
    //    个跨重启的身份；读不出来换新了就记一句。
    let node_key = deps.node_key;
    if node_key.replaced_unreadable {
        tracing::warn!("节点密钥读不出来，已换成新的：这台机器的身份变了");
    }
    let node = build_endpoint(&EndpointConfig {
        relay,
        bind: None,
        accept: false,
        secret_key: Some(node_key.key),
        cc: Default::default(),
    })
    .await
    .map_err(|e| AppError::Startup(format!("建立端点：{e}")))?;

    // 3. t0 紧贴连接——FIRST_FRAME 的起点与基准的 first_frame_ms 一致。
    let t0 = monotonic_ns();
    let capabilities = Capabilities {
        codecs: vec![Codec::H264.as_u8()],
        max_width: 3840,
        max_height: 2160,
    };
    // 「对方正在确认授权…」的状态行提示，两条路径共用。
    let authorizing = |window: &StreamWindowHandle| {
        let window = window.clone();
        move || window.set_status("对方正在确认授权…".into())
    };
    // 4a. 主进程路径（R-2A-8）的会话守护（Task 13）：connect 闭包把一次拨
    //     号（含 pin 告警的交互）封成可反复调的形态交给 `supervise_sessions`，
    //     事件由 `crate::supervise::run_supervised` 消费——Connected 换新会
    //     话对象重建接收管线、Down 状态条「网络切换中…」不拆窗口、用户点
    //     断开 → shutdown。子命令路径不守护（见 4b）：脚本与基准期望「对端
    //     收线 = 进程收场」，静默重连会把它们吊住；R-2A-8 的理由（设备页信
    //     息条、守护重连、状态条都读活会话）本来就是主进程的事。
    if opts.in_process {
        // pin 告警的答案接收端跨拨号共享（Arc + 互斥）：守护的拨号是串行
        // 的，互斥锁只是把接收端借给在飞的那一场。
        let answers = Arc::new(Mutex::new(Some(answers)));
        let connect = {
            let (node, dial, caps, window, permission, pins_arc, label) = (
                node.clone(),
                dial.clone(),
                capabilities.clone(),
                window.clone(),
                opts.permission,
                deps.pins.clone(),
                label.clone(),
            );
            move || {
                let (node, dial, caps, window, permission, pins_arc, label, answers) = (
                    node.clone(),
                    dial.clone(),
                    caps.clone(),
                    window.clone(),
                    permission,
                    pins_arc.clone(),
                    label.clone(),
                    Arc::clone(&answers),
                );
                Box::pin(async move {
                    let pins = pins_arc.as_deref().map(|store| (store, label.as_str()));
                    // std 互斥的守卫不能跨 await（future 要 Send）：把接收端
                    // 从槽里取出来借给这一场，回来再放回去。守护串行拨号，
                    // 槽空着只是上一场还没放回——用备用空通道顶住形状。
                    let (spare_tx, spare_rx) = tokio::sync::mpsc::unbounded_channel();
                    let mut rx = {
                        let mut guard = answers.lock().unwrap_or_else(PoisonError::into_inner);
                        guard.take().unwrap_or(spare_rx)
                    };
                    drop(spare_tx);
                    let outcome = connect_trusting_new_key(
                        || dial_once(&node, &dial, &caps, permission, pins, authorizing(&window)),
                        pins,
                        &mut rx,
                        {
                            let window = window.clone();
                            move |text| window.set_pin_alert_text(text)
                        },
                    )
                    .await;
                    answers
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .replace(rx);
                    outcome
                })
                    as Pin<Box<dyn Future<Output = Result<ControllerSession, ConnectError>> + Send>>
            }
        };
        let (events_tx, events_rx) = tokio::sync::mpsc::channel(8);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        supervise_sessions(connect, events_tx, shutdown_rx);
        let (disconnect_tx, disconnect) = tokio::sync::mpsc::unbounded_channel::<()>();
        return crate::supervise::run_supervised(SupervisedFlow {
            opts,
            window,
            gpu,
            handoff,
            pipeline,
            decoder_build,
            events: events_rx,
            shutdown: shutdown_tx,
            gone: host.gone(),
            disconnect_tx,
            disconnect,
            disconnecting: Arc::new(AtomicBool::new(false)),
            live_input: LiveSink::empty(),
            current: CurrentSession::empty(),
            node,
            pins: deps.pins.clone(),
            label,
            t0,
        })
        .await;
    }
    // 4b. 连接换“先问再信”（子命令路径，不守护）：被控端出示的公钥与 pin
    //    记录不符时（IdentityChanged），connect_trusting_new_key 把两个公
    //    钥摆到窗口的模态告警里等人回答（60 s）——“信任并连接”把新公钥
    //    记进 pin 再连一次；“取消”、超时、`--no-pin` 都原样返回错误。对方
    //    确认授权时状态行先说一声。
    let outcome = connect_trusting_new_key(
        || {
            dial_once(
                &node,
                &dial,
                &capabilities,
                opts.permission,
                pins,
                authorizing(&window),
            )
        },
        pins,
        &mut answers,
        {
            let window = window.clone();
            move |text| window.set_pin_alert_text(text)
        },
    )
    .await;
    // 人没来得及回答（60 秒）时告警还挂着：不管怎么结束都先收起来。
    window.set_pin_alert_text(Default::default());
    let session = match outcome {
        Ok(session) => session,
        // 连接失败：状态行给用户看（IdentityChanged 会写出两个公钥，Busy
        // 亦然）。子命令的窗口留 3 s 让人读完；主进程路径不阻塞主窗口，
        // 状态留着等收场隐藏。预建的解码器没人要了：占位就地丢弃。
        Err(error) => {
            drop(decoder_build);
            window.set_status(error.to_string());
            tracing::warn!(error = %error, "连接被控端失败");
            if !opts.in_process {
                tokio::time::sleep(ERROR_WINDOW_STAY).await;
            }
            hide_stream_window(&window);
            return Err(AppError::Connect(error));
        }
    };
    let session = Arc::new(session);
    // 能不能控制看被控端给的，不看自己要的。
    let control = session.permission() == permission::CONTROL;
    if !control {
        tracing::info!("只读会话：被控端只允许观看");
    }

    // 控制广播的订阅越早越好：被控端握手一完就发 `DisplayList`，广播只发
    // 给订阅时已在的接收端——订阅先于一切会话工作，清单就不可能漏（真正
    // 的接收端 run_display 在窗口接线之后才 spawn，用这份提前订阅的）。
    let display_control = session.subscribe_control();

    // 裁决 R34：连接一建立就打印 `CONNECTED` 并立刻刷新（冒烟测试等这一
    // 行确认建链）。它在一切特性等待之前（评审 SF-A）：对端一条可选特性都
    // 不宣布时，这行也不能等 2 s。主进程路径不打印：标准输出是被控端的
    // 协议行（TICKET / …），混进 CONNECTED 会把两头的协议流都弄坏。
    if !opts.in_process {
        println!("CONNECTED");
        let _ = std::io::stdout().flush();
    }

    // ===== 2C：声音接线 =====
    // 三个 watch 驱动 center_items 的勾选（center_items 经 SOUND_W 读现值），
    // 装在窗口接线之前：attach_panel 的首次重排就要读到正确的行。对端的
    // 特性宣布先等它到账（握手返回在记账之前），只读会话的行也在这里定形。
    let peer_audio = wait_peer_audio(&session).await;
    let (sound_on_tx, sound_on_rx) = watch::channel(false);
    let (muted_tx, muted_rx) = watch::channel(false);
    let (restore_tx, restore_rx) = watch::channel(true);
    if SOUND_W
        .set(SoundWatches {
            sound_on: sound_on_rx,
            speaker_muted: muted_rx,
            restore_on_end: restore_rx,
            peer_audio,
            control,
        })
        .is_err()
    {
        tracing::warn!("声音行的 watch 已装过（一个进程只有一条主控会话）");
    }
    let (sound_action_tx, sound_action_rx) = tokio::sync::mpsc::unbounded_channel::<SoundLeaf>();
    if SOUND_ACTIONS.set(sound_action_tx).is_err() {
        tracing::warn!("声音动作的邮箱已装过（一个进程只有一条主控会话）");
    }
    // ===== 2C：显示屏行的接线（数据装在窗口接线之前，动作的邮箱同理）=====
    let (display_row_tx, display_row_rx) = watch::channel(DisplayRowState::off());
    if DISPLAY_W
        .set(DisplayWatches {
            row: display_row_rx,
        })
        .is_err()
    {
        tracing::warn!("显示屏行的 watch 已装过（一个进程只有一条主控会话）");
    }
    let (display_action_tx, display_action_rx) = tokio::sync::mpsc::unbounded_channel::<u8>();
    if DISPLAY_ACTIONS.set(display_action_tx).is_err() {
        tracing::warn!("切换动作的邮箱已装过（一个进程只有一条主控会话）");
    }
    // 可控制会话开输入通道（Task 4 的 open_input 在核心里也拒绝只读会话，
    // 这里按 control 判断：只读会话从源头就没有输入流）。`input` 原件留给
    // 下面的 drive_receiver，交给界面线程的那一份在窗口接线里克隆。
    let input = if control {
        Some(
            session
                .open_input()
                .await
                .map_err(|e| AppError::Startup(format!("打开输入通道：{e}")))?,
        )
    } else {
        None
    };

    // 5. 接收管线（注入的构造器：产品 = MF 解码器 + SlintPresenter，带着换
    //    显示器的重建材料；无头测试 = 假上屏器，没有材料）。会话句柄留在手
    //    里：下面的接线与 drive_receiver 还要用它（wait_closed、
    //    connection_info、剪贴板开关）。
    drop(decoder_build);
    let welcome = session.welcome();
    let BuiltPipeline { receiver, kit } = pipeline(Arc::clone(&session), gpu, handoff)?;
    // 连接成功后的状态行按权限写：只读会话明说。
    window.set_status(if control {
        "已连接，等待第一帧…".into()
    } else {
        "已连接（只读），等待第一帧…".into()
    });

    // 窗口接线（一次排到界面线程上）：采集面开关与只读标记、输入采集、
    // 控制中心与断开。剪贴板开关的 watch 默认关着（Task 5 的同步在
    // 开关打开那一刻取基线，会话之前剪贴板里的内容不会被发出去）；可控制
    // 会话在下面把开关打开。`input` 与 `session` 交给闭包的都是克隆的那份。
    let (disconnect_tx, disconnect) = tokio::sync::mpsc::unbounded_channel::<()>();
    let (clipboard_tx, clipboard_rx) = tokio::sync::watch::channel(false);
    // 断开按钮按下过的标志：按下后提示条归按钮所有，统计 tick 不再碰它
    //（见 [`drive_receiver`] 与 [`set_notice_unless_disconnecting`]）。
    let disconnecting = Arc::new(AtomicBool::new(false));
    let runtime = tokio::runtime::Handle::current();
    let sink = input
        .clone()
        .map(|input| Arc::new(input) as Arc<dyn InputSink>);
    let ui_session = Arc::clone(&session);
    let ui_clipboard_tx = clipboard_tx.clone();
    let ui_disconnecting = Arc::clone(&disconnecting);
    // 评审 R-T10-1：串流窗口的 ✕ = 藏起 + 断开（第二次注册覆盖
    // open_stream_window 的只藏不断）。子进程路径里隐藏本就结束事件循环，
    // 这里的断开让收尾更干净（先 ReleaseAll 再停管线）；主进程路径里没有
    // 这一下，会话会吊在藏起来的窗口后面，single-flight 也不放行。克隆在
    // 闭包外取好：闭包是 move，receiver 借着 `window`。
    let close_weak = window.component();
    let close_tx = disconnect_tx.clone();
    let close_disconnecting = Arc::clone(&disconnecting);
    // 安全行（Task 11）的数据：对端在名单里吗、身份注记（节点 id 缩写 +
    // pin 状态）。名单与 pin 库在这里读一次（会话建立时的事实）。
    let security_peer = session.remote_id();
    let security_trusted = crate::paths::data_dir()
        .ok()
        .and_then(|dir| yq_core::settings::TrustedDevices::open(&dir).ok())
        .and_then(|trusted| trusted.permission_of(&security_peer).ok())
        .flatten()
        .is_some();
    let security_note_text = security_note(deps.pins.as_deref(), &label, &security_peer);
    window.with_component(move |ui| {
        ui.set_input_enabled(control);
        ui.set_read_only(!control);
        let capture = sink.map(|sink| Rc::new(RefCell::new(Capture::new(sink))));
        if let Some(capture) = &capture {
            crate::stream_input::attach(ui, Rc::clone(capture));
        }
        let weak = ui.as_weak();
        let remote = ui_session.clone();
        crate::stream_panel::attach_panel(
            ui,
            Rc::new(RefCell::new(PanelState {
                control,
                // 开关的初始值就是会话的真相：可控制会话的同步随连随开，
                // 只读会话的按钮老实读“关”（attach_panel 把这份状态推给
                // 窗口，按钮从接线起就说真话）。主进程路径（in_process）不
                // 起本机剪贴板三件套（一个进程两套同步会搅了两台机器的剪贴
                // 板，评审 S-T10-3），初始的远端开关消息也不发——开关老实读
                // “关”，这就是本计划的边界；主窗口路径的剪贴板同步是后续
                // 的进程内仲裁设计（评审 Dev 6 判词）。
                clipboard_on: control && !opts.in_process,
                ..PanelState::default()
            })),
            Rc::new(move |on: bool| {
                if let Some(ui) = weak.upgrade() {
                    ui.window().set_fullscreen(on);
                }
            }),
            // 文字框发出去的文字由 attach_panel 交给采集（它编序号、切段）。
            capture.clone(),
            // 全屏和文字由 attach_panel 自己接走，这里只收剪贴板开关。
            Rc::new(RefCell::new(move |effect: Effect| match effect {
                Effect::Fullscreen(_) | Effect::SendText(_) => {}
                Effect::ClipboardSync(on) => {
                    // 只读会话在这里也拦一道：开关的保证不只靠
                    // yq_core::panel::apply 的闸门（那道闸仍在）。
                    if control {
                        let _ = ui_clipboard_tx.send(on);
                        let remote = remote.clone();
                        runtime.spawn(async move {
                            if let Err(error) = remote.set_clipboard_sync(on).await {
                                tracing::warn!(error = %error, "剪贴板开关没有送到被控端");
                            }
                        });
                    }
                }
            })),
        );
        // 评审 R-T10-1：串流窗口的 ✕ = 藏起 + 断开（第二次注册覆盖
        // open_stream_window 的只藏不断）。
        ui.on_close_window(move || {
            let _ = close_tx.send(());
            close_disconnecting.store(true, Ordering::Relaxed);
            if let Some(ui) = close_weak.upgrade()
                && let Err(error) = ui.hide()
            {
                tracing::warn!(error = %error, "串流窗口藏不起来：关闭按钮没有生效");
            }
        });
        // 安全行（Task 11）：勾选态喂进去，信任开关就地切换——名单的读写
        // 走 settings_ui（信任按节点公钥记，存的是「可通过设备列表远控」
        // 的控制权限），落盘后就地重排菜单。勾选态只在会话开始时喂这一次
        // （评审 N-T11-4）：会话中途在设置 › 安全 里把这台设备移出名单，
        // 「已信任此设备」不会自己跟上，要等重连；中途同步需要一条从设置
        // 页到活会话窗口的通路，超出本次修复的几行，留作后续。
        ui.set_security_trusted(security_trusted);
        ui.set_security_note(security_note_text.into());
        let toggle_weak = ui.as_weak();
        let toggle_peer = security_peer;
        ui.on_toggle_security_trusted(move || {
            let Some(ui) = toggle_weak.upgrade() else {
                return;
            };
            let next = !ui.get_security_trusted();
            let Ok(dir) = crate::paths::data_dir() else {
                tracing::warn!("数据目录不可用，信任开关没有写进名单");
                return;
            };
            let result = if next {
                crate::settings_ui::trust_current(
                    &dir,
                    &toggle_peer,
                    permission::CONTROL,
                    &crate::controlled::short_id(&toggle_peer),
                )
            } else {
                // 名单的键是节点 id 的 JSON 串（核心 revoke 的键形状）：序
                // 列化失败就警告并返回，不拿空键去删——空键的删除是无声的
                // 空操作，失败必须响（评审 N-T11-3）。
                let key = match serde_json::to_string(&toggle_peer) {
                    Ok(key) => key,
                    Err(error) => {
                        tracing::warn!(error = %error, "信任开关：节点 id 没有序列化出来，名单没有改");
                        return;
                    }
                };
                crate::settings_ui::untrust(&dir, &key)
            };
            if let Err(error) = result {
                tracing::warn!(error = %error, "信任开关没有写进名单");
                return;
            }
            ui.set_security_trusted(next);
            crate::stream_panel::refresh_center(&ui);
        });
        let weak = ui.as_weak();
        ui.on_disconnect(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_notice("正在断开…".into());
            }
            ui_disconnecting.store(true, Ordering::Relaxed);
            let _ = disconnect_tx.send(());
        });
    });

    // 文件传输叶子的可用位（Task 10，裁决 R-2B-12 的等待形状）：等对端的
    // 特性宣告记到账（握手把它放上了线，读任务异步记账），然后按「本端拿
    // 到 CONTROL 授予且对端宣告了」点亮控制中心的叶子并重排；`--files`
    // （设备页的文件传输入口）时顺带装配并打开文件窗口。老构建安静超时，
    // 叶子保持灰。真正的引擎装配在点叶子的那一刻（file_transfer.rs）。
    {
        let file_session = Arc::clone(&session);
        let file_window_handle = window.clone();
        let entry_window = window.clone();
        let file_runtime = tokio::runtime::Handle::current();
        let file_auto_open = opts.files;
        tokio::spawn(async move {
            let peer = wait_peer_features(&file_session).await;
            let available = control && peer.has(FEATURE_FILE_TRANSFER);
            if !available {
                tracing::debug!("对端没有宣告文件传输或本端只读，控制中心的叶子保持灰");
            }
            file_window_handle.with_component(move |ui| {
                if available {
                    crate::file_transfer::install_center_entry(
                        Arc::clone(&file_session),
                        peer,
                        file_runtime,
                        entry_window,
                    );
                }
                crate::stream_panel::refresh_center(ui);
                // 自动打开也在界面线程上（Task 10 复审 R1）：CENTER_ENTRY
                // 是界面线程的 thread-local，工作线程上的调用读到的是这条
                // 线程自己的空槽，设备页的入口永远打不开。装条目、点叶子
                // 与打开窗口落在同一条线程上，入口才是活的。
                if available && file_auto_open {
                    crate::file_transfer::open_from_center();
                }
            });
        });
    }

    // 剪贴板同步，只在可控制会话里（且只在子进程路径）：本机剪贴板 ↔ 会
    // 话的三件套，然后把开关打开（远端的 set_clipboard_sync(true) 也随开
    // 关一起发）。主进程路径（in_process）两样都不做——主进程自己可能正
    // 开着被控端的剪贴板同步，一个进程里两套同步会把两台机器的剪贴板搅在
    // 一起；无头测试也因此不碰本机剪贴板。控制中心的开关按上面 PanelState
    // 的初始值老实读“关”（评审 S-T10-3）。
    let mut clipboard_tasks = Vec::new();
    if control && !opts.in_process {
        let (outgoing_tx, outgoing_rx) = tokio::sync::mpsc::channel(16);
        let (incoming_tx, incoming_rx) = tokio::sync::mpsc::channel(16);
        clipboard_tasks.push(tokio::spawn(yq_core::clipboard::run_clipboard_sync(
            Box::new(WinClipboard::new()),
            outgoing_tx,
            incoming_rx,
            clipboard_rx,
        )));
        clipboard_tasks.push(tokio::spawn(yq_core::clipboard::send_controller_clipboard(
            outgoing_rx,
            Arc::clone(&session),
        )));
        clipboard_tasks.push(tokio::spawn(
            yq_core::clipboard::receive_controller_clipboard(Arc::clone(&session), incoming_tx),
        ));
        let _ = clipboard_tx.send(true);
        if let Err(error) = session.set_clipboard_sync(true).await {
            tracing::warn!(error = %error, "无法告诉被控端开始同步剪贴板");
        }
    }

    // 驱动接收管线直到离开；join 的结果在这里决定退出码。
    let mut gone = host.gone();
    // 声音接线：叶动作 → 协议消息/声音接收端的启停（在会话收尾时一并收）。
    // video_latency 的换手通道：drive_receiver 重建接收管线后把新快照交给
    // run_sound 的搬运任务（评审 SF-2）。
    let (sound_shutdown_tx, sound_shutdown_rx) = watch::channel(false);
    let (latency_swap_tx, latency_swap_rx) =
        tokio::sync::mpsc::unbounded_channel::<watch::Receiver<ReceiverSnapshot>>();
    let mut sound_task = tokio::spawn(run_sound(
        Arc::clone(&session),
        window.clone(),
        receiver.snapshot.clone(),
        latency_swap_rx,
        sound_on_tx,
        muted_tx,
        restore_tx,
        sound_action_rx,
        sound_shutdown_rx,
    ));
    // 显示屏接线：清单/切换回执驱动行的勾选，叶动作发 SelectDisplay；
    // DisplaySwitched 经 switch_rx 交给 drive_receiver 重建接收管线（在
    // 会话收尾时一并收）。
    let (display_shutdown_tx, display_shutdown_rx) = watch::channel(false);
    let (switch_tx, switch_rx) = tokio::sync::mpsc::unbounded_channel::<(u8, u16, u16)>();
    let mut display_task = tokio::spawn(run_display(
        Arc::clone(&session),
        window.clone(),
        display_row_tx,
        display_action_rx,
        switch_tx,
        welcome.display.display_id,
        display_control,
        display_shutdown_rx,
    ));
    let mut wiring = Control {
        input,
        disconnect,
        disconnecting,
    };
    let end = drive_receiver(
        &session,
        receiver,
        &window,
        &mut gone,
        &mut wiring,
        kit,
        switch_rx,
        latency_swap_tx,
        t0,
        opts.exit_after_first_frame,
    )
    .await;
    // 剪贴板三件套随会话收：abort 让它们立刻停下来（通道关闭后它们自己也
    // 会退出，这里只是不等下一轮轮询）。
    for task in clipboard_tasks {
        task.abort();
    }
    // 文件会话随会话收（Task 10）：泵中止、文件窗口藏起、串流窗口的拖放
    // 处理器摘掉，控制中心的条目清掉。
    window.with_component(|_| crate::file_transfer::teardown_center_entry());

    // 声音接线随会话收：请求退出（任务在退出路上 stop + join 声音接收端），
    // 限时等它；到时没停就中止——取消路径上接收端句柄的 Drop 自己会再发
    // 一次停。
    let _ = sound_shutdown_tx.send(true);
    match tokio::time::timeout(TEARDOWN_BOUND, &mut sound_task).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(error = %error, "声音接线任务 panic"),
        Err(_) => {
            sound_task.abort();
            tracing::warn!("声音接线没有在 {} s 内停下", TEARDOWN_BOUND.as_secs());
        }
    }
    // 显示屏接线随会话收：它不持有任何设备，限时收不上就中止。
    let _ = display_shutdown_tx.send(true);
    match tokio::time::timeout(TEARDOWN_BOUND, &mut display_task).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(error = %error, "显示屏接线任务 panic"),
        Err(_) => {
            display_task.abort();
            tracing::warn!("显示屏接线没有在 {} s 内停下", TEARDOWN_BOUND.as_secs());
        }
    }

    // 收尾：`ControllerSession` 没有 close()——关掉本端端点（连带关掉与被控
    // 端的连接），被控端会看到连接结束并走它自己的收尾。限时内没关上只记
    // 日志：端点随即随 `node` 一起被丢弃。
    if tokio::time::timeout(TEARDOWN_BOUND, node.endpoint.close())
        .await
        .is_err()
    {
        tracing::warn!("端点没有在 {} s 内关闭", TEARDOWN_BOUND.as_secs());
    }
    // 主进程路径：会话收场就藏起串流窗口（主窗口还在，事件循环不退）。
    if opts.in_process {
        hide_stream_window(&window);
    }
    match end {
        ReceiverEnd::FirstFrame(past_ms) => {
            if !opts.in_process {
                // 协议行只走标准输出，立刻刷新（冒烟测试在读它）。
                println!("FIRST_FRAME {past_ms:.3}");
                let _ = std::io::stdout().flush();
            }
            Ok(())
        }
        ReceiverEnd::UiGone => Ok(()),
        // 断开也是用户要走的路：与窗口关闭同样干净地结束。
        ReceiverEnd::Disconnected => Ok(()),
        // 窗口马上随进程关闭，状态行写了也没人能读到。
        ReceiverEnd::ConnectionEnded => Ok(()),
        ReceiverEnd::Failed(reason) => Err(AppError::Stream(reason)),
    }
}

/// LAN 目标的拨号决策（裁决 R-2A-20 的可测芯）：目标带着分发半边解析好
/// 的设备（浏览的命中），拨号地址就从它组装——LAN 连接的流程半边没有浏
/// 览可调，一场连接至多一个 2 s 的浏览窗口，在分发半边；未命中的输入在
/// 那里就地收到「未找到局域网设备」，起不了流程。中继关着（目标在本地
/// 网段：直连不成就是不成，不悄悄绕公共中继）；验证码非空才随行（拨号
/// 时才包进 `PasswordInput`）。
fn lan_dial(
    device: &discovery::LanDevice,
    code: Option<&str>,
) -> Result<(RelayOpt, Dial), AppError> {
    let dial_addr = discovery::lan_endpoint_addr(device)
        .map_err(|error| AppError::Startup(format!("局域网地址没有组装出来：{error}")))?;
    let password = code
        .filter(|code| !code.trim().is_empty())
        .map(str::to_owned);
    Ok((RelayOpt::Disabled, Dial::Addr(dial_addr, password)))
}

/// 拨号目标（内部）：票据（`connect_controller_report`）或目录地址
/// （`connect_controller_addr`）。验证码以明文字符串随行（克隆要用——
/// connect_trusting_new_key 的“信任并连接”会再拨一次），进
/// `PasswordInput` 的那一刻才开始存在为载体。
#[derive(Clone)]
enum Dial {
    Ticket(Ticket),
    Addr(iroh::EndpointAddr, Option<String>),
}

/// 一次拨号（Task 13 从两条路径的共同段里提出来的那一臂）：票据走
/// [`connect_controller_report`]，地址走 [`connect_controller_addr`]（令牌
/// `ZERO_TOKEN`、宣布 `our_features`——与既有行为逐字相同）；pin 告警的
/// 交互由调用方包（`connect_trusting_new_key`）。目标与能力表按引用借入，
/// future 随借用活。
fn dial_once<'a>(
    node: &'a NodeEndpoint,
    dial: &'a Dial,
    caps: &'a Capabilities,
    permission: u8,
    pins: Option<(&'a PinStore, &'a str)>,
    on_authorizing: impl FnOnce() + Send + 'a,
) -> Pin<Box<dyn Future<Output = Result<ControllerSession, ConnectError>> + Send + 'a>> {
    Box::pin(async move {
        match dial {
            Dial::Ticket(ticket) => {
                connect_controller_report(
                    node,
                    ticket,
                    caps.clone(),
                    permission,
                    pins,
                    on_authorizing,
                )
                .await
            }
            Dial::Addr(addr, password) => {
                let password = password
                    .as_deref()
                    .map(|code| PasswordInput::new(code.to_owned()));
                connect_controller_addr(
                    node,
                    addr,
                    caps.clone(),
                    permission,
                    pins,
                    password.as_ref(),
                    on_authorizing,
                    our_features(),
                )
                .await
            }
        }
    })
}

/// 把串流窗口藏起来（主进程路径的会话收场；跨线程派发，窗口已丢时无事
/// 可做——with_component 的既有行为）。
pub(crate) fn hide_stream_window(window: &StreamWindowHandle) {
    window.with_component(|ui| {
        if let Err(error) = ui.hide() {
            tracing::warn!(error = %error, "串流窗口藏不起来");
        }
    });
}

/// 会话的输入通道和窗口回调交给 `drive_receiver` 的东西。
struct Control {
    /// 只读会话没有。
    input: Option<InputSender>,
    /// 控制中心的“退出远控”。
    disconnect: tokio::sync::mpsc::UnboundedReceiver<()>,
    /// 断开按钮按下过的标志（按下后统计 tick 不再碰提示条）。
    disconnecting: Arc<AtomicBool>,
}

/// 接收管线的五种结束方式。
enum ReceiverEnd {
    /// 首帧已确认渲染，参数是 `(render_done_ns - t0) / 1e6`。
    FirstFrame(f64),
    /// 窗口被关（界面线程退出）。
    UiGone,
    /// 用户点了控制中心的“退出远控”。
    Disconnected,
    /// 连接结束、管线干净收场。
    ConnectionEnded,
    /// 管线自己放弃：非 0 退出（`AppError::Stream`）。
    Failed(String),
}

/// 驱动接收管线（所有者持有句柄）：统计浮层与标题条每 200 ms 刷新；等
/// “界面关闭 / 会话断开 / 管线自己停了 / 首帧 / 退出远控”里最早的一件。
/// 离开后由所有者
/// 按收尾顺序自己执行 `stop()` → 有界 `join()`；join 报 Err（或限时内没停）
/// 按管线失败以非 0 退出（`AppError::Stream`），干净收场按离开原因结束。
///
/// 统计与首帧用句柄的 watch 克隆，等待期间句柄不参与任何调用；“管线自己
/// 停了”在统计 tick 里用 [`ReceiverHandle::running`] 察觉（对端断开后的止损、
/// 或 30 连败放弃）。换显示器（2C Task 9）的 (d, w, h) 从 `switches` 到了
/// 就全重建：停旧（有界）→ 按新尺寸建解码器/[`SlintPresenter`]/
/// `run_receiver` → `set_physical_size`；重建出的新快照经
/// `latency_swap_tx` 交给声音的 video_latency 转发（评审 SF-2）。没有重建
/// 材料的管线（[`BuiltPipeline::kit`] 为 `None`，注入的假管线）收到切换不
/// 重建，旧管线继续。
// 签名是任务定的：参数表加上重建材料与切换通道后超过 clippy 的默认上限
// （与 flow 的同一处理）。
#[allow(clippy::too_many_arguments)]
async fn drive_receiver(
    session: &Arc<ControllerSession>,
    receiver: ReceiverHandle,
    window: &StreamWindowHandle,
    gone: &mut watch::Receiver<bool>,
    control: &mut Control,
    kit: Option<RebuildKit>,
    mut switches: tokio::sync::mpsc::UnboundedReceiver<(u8, u16, u16)>,
    latency_swap_tx: tokio::sync::mpsc::UnboundedSender<watch::Receiver<ReceiverSnapshot>>,
    t0: u64,
    exit_after_first_frame: bool,
) -> ReceiverEnd {
    let mut snapshot = receiver.snapshot.clone();
    let mut first = receiver.first_frame.clone();
    // 句柄装在 Option 里：换显示器的重建要"停旧 → 按新尺寸重建 → 换新"，
    // teardown 消费句柄，取走才能换。
    let mut receiver = Some(receiver);
    let mut stats_ticker = tokio::time::interval(STATS_INTERVAL);
    let mut disconnect_open = true;
    let mut switch_open = true;

    enum Leaving {
        FirstFrame(f64),
        UiGone,
        UserDisconnect,
        ConnectionClosed,
        ReceiverStopped,
    }
    let leaving = loop {
        // 首帧可能在循环开始前就已确认过：watch 的 changed() 只报之后的
        // 变化，所以每轮先查一次现值。
        if exit_after_first_frame && let Some(past_ms) = first_frame_ms(&mut first, t0) {
            break Leaving::FirstFrame(past_ms);
        }
        tokio::select! {
            _ = gone.changed() => break Leaving::UiGone,
            _ = session.wait_closed() => break Leaving::ConnectionClosed,
            answer = control.disconnect.recv(), if disconnect_open => {
                match answer {
                    Some(()) => break Leaving::UserDisconnect,
                    // The window is gone and took its sender with it: stop asking.
                    None => disconnect_open = false,
                }
            }
            _ = stats_ticker.tick() => {
                let snap = snapshot.borrow_and_update().clone();
                let info = session.connection_info();
                window.set_stats(format_stats(&snap));
                window.set_panel_text(format_panel(&panel_numbers(&snap, &info)));
                // 标题条的两格数据与浮层同源同刻：信号档来自往返与丢包
                // （统计面板归的类），计时来自会话的 t0。浮层 200 ms 一跳，
                // 条跟着跳（brief：以面板更新的速率）。
                window.set_signal(signal_for(info.rtt_ms, info.lost_fraction).to_string());
                window.set_session_time(format_elapsed(t0, monotonic_ns()));
                // 断开按钮按下后提示条是“正在断开…”：tick 不再覆盖它。
                set_notice_unless_disconnecting(
                    window,
                    &control.disconnecting,
                    if snap.awaiting_keyframe {
                        "画面中断，等待恢复…".into()
                    } else {
                        String::new()
                    },
                );
                // 管线自己停了（对端断开后的止损、30 连败放弃），或者不在
                // （一次失败的重建之后没有新管线可等）。
                let running = receiver.as_ref().is_some_and(|handle| handle.running());
                if !running {
                    break Leaving::ReceiverStopped;
                }
            }
            // 换显示器（2C Task 9）：DisplaySwitched 的 (d, w, h) 到了就全
            // 重建——停旧接收管线（有界）→ 按新尺寸建解码器/presenter/
            // run_receiver → 窗口按新尺寸走。接收端重建后从起步态等关键帧
            // （awaiting_keyframe 的既有语义），旧管线的在途序号进不来。
            switched = switches.recv(), if switch_open => {
                match switched {
                    Some((display_id, width, height)) => {
                        let Some(kit) = kit.as_ref() else {
                            tracing::debug!("这条接收管线没有重建材料，DisplaySwitched 不重建");
                            continue;
                        };
                        tracing::info!(display = display_id, width, height, "按 DisplaySwitched 重建接收管线");
                        if let Some(old) = receiver.take()
                            && let Err(reason) = teardown(old).await
                        {
                            tracing::warn!(reason = %reason, "旧接收管线没有干净停下；继续重建");
                        }
                        match rebuild_receiver(kit, session, width, height).await {
                            Ok(new) => {
                                snapshot = new.snapshot.clone();
                                first = new.first_frame.clone();
                                receiver = Some(new);
                                window.set_physical_size(width as u32, height as u32);
                                // 声音的 video_latency 转发换手到新接收端的
                                // 快照（评审 SF-2）；声音接线已收（通道关闭）
                                // 时送不进，无碍。
                                let _ = latency_swap_tx.send(snapshot.clone());
                            }
                            Err(reason) => {
                                tracing::warn!(reason = %reason, display = display_id, "接收管线重建失败");
                                set_notice_unless_disconnecting(
                                    window,
                                    &control.disconnecting,
                                    format!("切换显示器失败：{reason}"),
                                );
                            }
                        }
                    }
                    // 接线任务没了（会话在收尾）：不再等下一个切换。
                    None => switch_open = false,
                }
            }
            // watch API 等首帧，不轮询；只在冒烟模式下参与竞争。
            _ = first.changed(), if exit_after_first_frame => {
                if let Some(past_ms) = first_frame_ms(&mut first, t0) {
                    break Leaving::FirstFrame(past_ms);
                }
            }
        }
    };
    // 离开条件的时刻是收尾计时的起点（日志落标准错误，信息级）。
    tracing::info!(
        reason = match &leaving {
            Leaving::FirstFrame(_) => "first frame",
            Leaving::UiGone => "window closed",
            Leaving::UserDisconnect => "disconnect button",
            Leaving::ConnectionClosed => "connection ended",
            Leaving::ReceiverStopped => "receiver stopped",
        },
        "leave condition reached; tearing down"
    );

    // 让被控端把还按着的键和鼠标键都松开；会话随后就关了。
    if let Some(input) = &control.input {
        let _ = input.send(InputEvent {
            seq: u32::MAX,
            t_ns: monotonic_ns(),
            kind: InputKind::ReleaseAll,
        });
    }

    // 收尾顺序（brief）：`stop()` → 有界 `join()`。Err（含超时）一律按管线
    // 失败处理；干净收场按离开原因结束。管线不在（重建失败）时没有可等的，
    // 按已停处理。
    let join_result = match receiver.take() {
        Some(receiver) => teardown(receiver).await,
        None => Ok(()),
    };
    if let Err(reason) = join_result {
        return ReceiverEnd::Failed(reason);
    }
    match leaving {
        Leaving::FirstFrame(past_ms) => ReceiverEnd::FirstFrame(past_ms),
        Leaving::UiGone => ReceiverEnd::UiGone,
        Leaving::UserDisconnect => ReceiverEnd::Disconnected,
        Leaving::ConnectionClosed | Leaving::ReceiverStopped => ReceiverEnd::ConnectionEnded,
    }
}

// ===== 2C：显示屏行的会话接线 =====

/// 重建 [`SlintPresenter`] 时对窗口 [`VideoBridge`] 的委托壳：窗口的渲染
/// notifier 只能注册一次（第二次 `VideoView::new` 会 AlreadySet，且它只能
/// 在界面线程上构造），所以 bridge 建一次，每次重建包一层委托壳交给新的
/// presenter。`VideoBridge` 只要求 `Send`（presenter 从解码线程拿它够用），
/// 共享要跨线程，桥装进 `Mutex`（锁内的转发很轻——两半都只是往事件循环
/// 派发）；旧管线先停再重建，实际不会有两头并发转发。
struct BridgeShare(Arc<Mutex<Box<dyn VideoBridge>>>);

impl VideoBridge for BridgeShare {
    fn submit_frame(&self, texture: wgpu::Texture, on_rendered: Box<dyn FnOnce(u64) + Send>) {
        crate::controlled::lock_shared(&self.0).submit_frame(texture, on_rendered);
    }

    fn set_stats(&self, text: String) {
        crate::controlled::lock_shared(&self.0).set_stats(text);
    }
}

/// [`drive_receiver`] 换显示器重建接收管线所需的材料：渲染 GPU（解码器与
/// presenter 建在同一块卡上）、窗口的 wgpu 设备/队列（presenter 必须建在
/// Slint 渲染所用的那个设备上）、共享的 bridge 与协商出的编解码器。产品的
/// 工厂随 [`BuiltPipeline`] 交出来；字段只在这个模块里填。
pub struct RebuildKit {
    gpu: Gpu,
    device: wgpu::Device,
    queue: wgpu::Queue,
    bridge: Arc<Mutex<Box<dyn VideoBridge>>>,
    codec: Codec,
}

/// 按新尺寸重建接收管线：解码器与 [`SlintPresenter`]（阻塞的 D3D/MF 构建
/// 丢给 blocking 线程并限时）→ `run_receiver`。bridge 是 [`BridgeShare`]
/// 委托的窗口 bridge；接收端从起步态等关键帧，重建后的画面由新管线的
/// 第 0 帧关键帧喂活（R-2C-5）。
async fn rebuild_receiver(
    kit: &RebuildKit,
    session: &Arc<ControllerSession>,
    width: u16,
    height: u16,
) -> Result<ReceiverHandle, String> {
    let gpu = kit.gpu.clone();
    let device = kit.device.clone();
    let queue = kit.queue.clone();
    let bridge = Box::new(BridgeShare(Arc::clone(&kit.bridge)));
    let codec = kit.codec;
    let build = tokio::task::spawn_blocking(
        move || -> Result<(MfDecoder, SlintPresenter), PlatformError> {
            let decoder = controller_decoder_on(&gpu, codec, width, height)?;
            let presenter =
                SlintPresenter::new(&gpu, device, queue, width as u32, height as u32, bridge)?;
            Ok((decoder, presenter))
        },
    );
    let (decoder, presenter) = tokio::time::timeout(UI_START_TIMEOUT, build)
        .await
        .map_err(|_| format!("重建没有在 {} s 内完成", UI_START_TIMEOUT.as_secs()))?
        .map_err(|error| format!("重建任务失败：{error}"))?
        .map_err(|error| format!("重建解码器与呈现器失败：{error}"))?;
    run_receiver(
        Arc::clone(session),
        decoder,
        presenter,
        ReceiverConfig::default(),
    )
    .map_err(|_| "接收管线起不来（会话已结束）".to_string())
}

/// 显示屏接线的执行端：`DisplayList`/`DisplaySwitched` 更新行的读数（watch
/// 里的现值与一次重排），叶动作发 `SelectDisplay`；`DisplaySwitched` 同时把
/// (d, w, h) 交给 switch 通道——[`drive_receiver`] 在那头重建接收管线。
/// 收尾：不持有任何设备，退出循环即可。
// 签名是任务定的：参数表加上 switch 通道后超过 clippy 的默认上限（与 flow
// 的同一处理）。
#[allow(clippy::too_many_arguments)]
async fn run_display(
    session: Arc<ControllerSession>,
    window: StreamWindowHandle,
    row_tx: watch::Sender<DisplayRowState>,
    mut actions: tokio::sync::mpsc::UnboundedReceiver<u8>,
    switch_tx: tokio::sync::mpsc::UnboundedSender<(u8, u16, u16)>,
    initial_current: u8,
    mut control: tokio::sync::broadcast::Receiver<ControlMessage>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut row = DisplayRowState {
        displays: Vec::new(),
        current: initial_current,
        peer_multi_display: session.peer_features().has(FEATURE_MULTI_DISPLAY),
    };
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            action = actions.recv() => match action {
                // 界面线程没了：收尾。
                None => break,
                Some(display_id) => {
                    // 行的灰态已经拦过一道（对端没宣布或只有一台时点不开）。
                    if let Err(error) = session
                        .send_control(ControlMessage::SelectDisplay { display_id })
                        .await
                    {
                        tracing::warn!(error = %error, display_id, "SelectDisplay 没有送到被控端");
                    }
                }
            },
            message = control.recv() => match message {
                Ok(ControlMessage::DisplayList { displays }) => {
                    row.displays = displays;
                    let _ = row_tx.send(row.clone());
                    refresh_center_rows(&window);
                }
                Ok(ControlMessage::DisplaySwitched { display_id, width, height }) => {
                    row.current = display_id;
                    let _ = row_tx.send(row.clone());
                    refresh_center_rows(&window);
                    let _ = switch_tx.send((display_id, width, height));
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "控制消息落后了，显示屏行可能不是最新值");
                }
                // 会话的广播关了：会话已经在收尾的路上。
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },
        }
    }
}

/// 提示条的统计 tick 写入：断开按钮按下过（`disconnecting`）就不再写——
/// 按钮在界面线程上写了“正在断开…”，这条写从运行时线程派发过去，与按钮
/// 的写入之间没有先后保证，所以标志在界面线程上、写入之前查：事件按入队
/// 顺序处理，按钮先写就轮不到这条把它清掉。事件循环不在跑时与句柄的
/// `set_notice` 一样记一句日志。
pub(crate) fn set_notice_unless_disconnecting(
    window: &StreamWindowHandle,
    disconnecting: &Arc<AtomicBool>,
    text: String,
) {
    let disconnecting = Arc::clone(disconnecting);
    if let Err(error) = window.component().upgrade_in_event_loop(move |ui| {
        if !disconnecting.load(Ordering::Relaxed) {
            ui.set_notice(text.into());
        }
    }) {
        tracing::warn!(error = %error, "UI update dropped: the event loop is not running");
    }
}

/// 收尾顺序：`stop()` → 有界 `join()`。join 的 Err（或限时内没停）带原因返回。
pub(crate) async fn teardown(receiver: ReceiverHandle) -> Result<(), String> {
    receiver.stop();
    match tokio::time::timeout(TEARDOWN_BOUND, receiver.join()).await {
        Ok(result) => {
            if let Err(reason) = &result {
                tracing::warn!(reason = %reason, "接收管线以错误结束");
            }
            result
        }
        Err(_) => {
            let reason = format!("接收管线没有在 {} s 内停下", TEARDOWN_BOUND.as_secs());
            tracing::warn!("{reason}");
            Err(reason)
        }
    }
}

/// 控制中心有一行的读数变了（声音的勾选、显示屏的清单/当前）：请求一次
/// 等被控端的 `Features` 到账（握手返回在读取任务记账之前——零也可能是
/// "还没到"）：上界内读到非零就按位判断，超时按没宣布算（老构建对端）。
async fn wait_peer_audio(session: &ControllerSession) -> bool {
    let settled = tokio::time::timeout(PEER_FEATURES_BOUND, async {
        while session.peer_features().bits() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    if settled.is_err() {
        tracing::info!("被控端没有宣布任何可选特性：可选功能全关");
    }
    session.peer_features().has(FEATURE_AUDIO)
}

/// 重排（重排读 SOUND_W/DISPLAY_W 的现值）。事件循环不在跑时只记一句
/// （窗口已关，勾选无所谓了）。
pub(crate) fn refresh_center_rows(window: &StreamWindowHandle) {
    if let Err(error) = window
        .component()
        .upgrade_in_event_loop(|ui| crate::stream_panel::refresh_center(&ui))
    {
        tracing::warn!(error = %error, "UI update dropped: the event loop is not running");
    }
}

/// 读 first_frame 并换算成毫秒；还没有首帧时返回 None。
pub(crate) fn first_frame_ms(
    first: &mut tokio::sync::watch::Receiver<Option<u64>>,
    t0: u64,
) -> Option<f64> {
    let render_done_ns = (*first.borrow_and_update())?;
    // 单调时钟上首帧不会早于 t0；防御性饱和减法避免意外回绕。
    Some((render_done_ns.saturating_sub(t0) as f64) / 1e6)
}

/// 浮层文本：`{fps} fps  g2g {ms} ms  seq {last}`，等待关键帧时加提示。
/// g2g 在时钟估计建立之前不存在，用“—”占位。
pub(crate) fn format_stats(snapshot: &ReceiverSnapshot) -> String {
    let mut text = match snapshot.glass_to_glass_p50_ns {
        Some(ns) => format!(
            "{:.0} fps  g2g {:.1} ms  seq {}",
            snapshot.fps,
            ns as f64 / 1e6,
            snapshot.last_seq
        ),
        None => format!(
            "{:.0} fps  g2g — ms  seq {}",
            snapshot.fps, snapshot.last_seq
        ),
    };
    if snapshot.awaiting_keyframe {
        text.push_str("  等待关键帧…");
    }
    text
}

/// 统计面板的数：接收快照和连接信息各取一半。
pub(crate) fn panel_numbers(snapshot: &ReceiverSnapshot, info: &ConnectionInfo) -> PanelNumbers {
    PanelNumbers {
        path: match info.path {
            PathKind::Direct => "直连",
            PathKind::Relay => "中继",
            PathKind::Unknown => "未知",
        },
        rtt_ms: info.rtt_ms,
        lost_fraction: info.lost_fraction,
        decoded_bytes_per_sec: snapshot.decoded_bytes_per_sec,
        fps: snapshot.fps,
        glass_to_glass_p50_ns: snapshot.glass_to_glass_p50_ns,
        capture_to_recv_p50_ns: snapshot.capture_to_recv_p50_ns,
        decode_p50_ns: snapshot.decode_p50_ns,
        render_p50_ns: snapshot.render_p50_ns,
        late: snapshot.report.late,
        dropped_stale: snapshot.report.dropped_stale,
        last_seq: snapshot.last_seq,
    }
}

/// 在当前线程上就地建串流窗口并接好窗口按钮、公钥告警按钮与 [`VideoView`]
/// （Task 10 主窗口路径的启动半边，裁决 R-2A-8：本函数必须在界面线程上调
/// 用——Slint 的窗口是线程亲和的；`controller` 子命令经由 [`build_ui`] 走
/// 同一段代码）。返回交接包：窗口句柄、本线程的 wgpu 设备/队列克隆与视图。
pub(crate) fn open_stream_window(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    answer_tx: tokio::sync::mpsc::UnboundedSender<PinAnswer>,
) -> Result<UiHandoff, String> {
    let window = StreamWindowHandle::new().map_err(|e| format!("创建串流窗口失败：{e}"))?;
    // 画面 640×360；窗口化时 set_physical_size 自己把标题条的高度加上。
    window.set_physical_size(640, 360);
    window.set_status("连接中…".into());
    window
        .show()
        .map_err(|e| format!("显示串流窗口失败：{e}"))?;

    // 无边框窗口的三个窗口按钮（S2 的标题条）：最小化、最大化/还原、关闭
    // （关 = 隐藏窗口；controller_flow 的接线随后会覆盖本回调，把「关闭」
    // 也当作断开——子进程路径里隐藏即事件循环结束，主进程路径里由断开把
    // 流程收干净）。
    let weak = window.component();
    window.on_minimize(move || {
        if let Some(ui) = weak.upgrade() {
            ui.window().set_minimized(true);
        }
    });
    let weak = window.component();
    window.on_toggle_maximize(move || {
        if let Some(ui) = weak.upgrade() {
            let maximize = !ui.window().is_maximized();
            ui.window().set_maximized(maximize);
        }
    });
    let weak = window.component();
    window.on_close_window(move || {
        if let Some(ui) = weak.upgrade() {
            // 藏不起来就是用户点了 ✕ 没有任何反应：记一句（与 show 的失败
            // 同款），不致命——收尾路径自己还会再藏一次。
            if let Err(error) = ui.hide() {
                tracing::warn!(error = %error, "串流窗口藏不起来：关闭按钮没有生效");
            }
        }
    });

    // 公钥告警的两个按钮只把答案投进通道并收起告警；连接流程那边等答案。
    let weak = window.component();
    let trust = answer_tx.clone();
    window.on_trust_key(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_pin_alert_text(Default::default());
        }
        let _ = trust.send(PinAnswer::Trust);
    });
    let weak = window.component();
    window.on_cancel_key(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_pin_alert_text(Default::default());
        }
        let _ = answer_tx.send(PinAnswer::Cancel);
    });

    let weak = window.component();
    let show_frame = move |img: slint::Image| {
        if let Some(ui) = weak.upgrade() {
            ui.set_frame(img);
            request_redraw_now(ui.window());
        }
    };
    let weak = window.component();
    let set_stats = move |text: String| {
        if let Some(ui) = weak.upgrade() {
            ui.set_stats(text.into());
        }
    };
    let component = window
        .component()
        .upgrade()
        .ok_or_else(|| "串流窗口组件已被丢弃".to_string())?;
    let view = VideoView::new(component.window(), show_frame, set_stats);

    Ok(UiHandoff {
        window,
        device: device.clone(),
        queue: queue.clone(),
        view: Box::new(view),
    })
}

/// 界面线程上建串流窗口（子命令路径）： [`open_stream_window`] 的窗口半
/// 边 + 「收尾时先藏窗口」的界面句柄 + 把交接包交回所有者线程。
fn build_ui(
    globals: &UiGlobals,
    ui_tx: std::sync::mpsc::Sender<UiHandoff>,
    answer_tx: tokio::sync::mpsc::UnboundedSender<PinAnswer>,
) -> Result<Box<dyn UiHandle>, String> {
    let handoff = open_stream_window(&globals.device, &globals.queue, answer_tx)?;
    let window = handoff.window.clone();
    let weak = window.component();
    let hide = std::sync::Arc::new(move || {
        if let Some(ui) = weak.upgrade() {
            let _ = ui.hide();
        }
    });
    let _ = ui_tx.send(handoff);
    Ok(Box::new(HideStreamWindowOnShutdown { hide }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model as _;
    use yq_core::protocol::{DisplayEntry, DisplayInfo};

    /// 两台合成显示器：display 0（3072×1920 @150 %，原点）与 display 1
    /// （1920×1080 @100 %，位于 (3072,0)）。
    fn two_displays() -> Vec<DisplayEntry> {
        vec![
            DisplayEntry::new(
                DisplayInfo {
                    display_id: 0,
                    width: 3072,
                    height: 1920,
                },
                "主屏 3072".into(),
                0,
                0,
                60_000,
                1500,
            ),
            DisplayEntry::new(
                DisplayInfo {
                    display_id: 1,
                    width: 1920,
                    height: 1080,
                },
                "副屏 1920".into(),
                3072,
                0,
                60_000,
                1000,
            ),
        ]
    }

    /// 显示屏行：一台显示器一个叶，当前勾选；`enabled` 是
    /// `peer.has(FEATURE_MULTI_DISPLAY) && len > 1`——对端没宣布或只有一台
    /// 都灰着；没有会话时行灰着且没有叶。
    #[test]
    fn display_row_lists_one_leaf_per_display_with_the_current_checked() {
        let displays = two_displays();
        // 对端宣布了 FEATURE_MULTI_DISPLAY，两台：行可用，1 号勾着。
        let row = display_row(DisplayRowState {
            displays: displays.clone(),
            current: 1,
            peer_multi_display: true,
        });
        assert_eq!(row.id.as_str(), "display");
        assert!(row.enabled, "宣布了特性且多于一台：行可用");
        let children = &row.children;
        assert_eq!(children.row_count(), 2, "一台显示器一个叶");
        let leaf0 = children.row_data(0).unwrap();
        let leaf1 = children.row_data(1).unwrap();
        assert_eq!(leaf0.id.as_str(), "display-0");
        assert_eq!(leaf0.label.as_str(), "主屏 3072");
        assert!(!leaf0.checked, "0 号不是当前");
        assert_eq!(leaf1.id.as_str(), "display-1");
        assert_eq!(leaf1.label.as_str(), "副屏 1920");
        assert!(leaf1.checked, "当前显示器勾着");
        assert!(leaf1.enabled);

        // 对端没宣布 FEATURE_MULTI_DISPLAY：行灰着（叶再多也点不开）。
        let row = display_row(DisplayRowState {
            displays: displays.clone(),
            current: 0,
            peer_multi_display: false,
        });
        assert!(!row.enabled);

        // 只有一台显示器：行灰着——没有可切换的对象。
        let row = display_row(DisplayRowState {
            displays: vec![displays[0].clone()],
            current: 0,
            peer_multi_display: true,
        });
        assert!(!row.enabled, "单显示器：行灰着");
        assert_eq!(row.children.row_count(), 1);

        // 没有会话（off）：行灰着、没有叶、标签保持外壳的「显示屏 1」。
        let row = display_row(DisplayRowState::off());
        assert!(!row.enabled);
        assert_eq!(row.label.as_str(), "显示屏 1");
        assert_eq!(row.children.row_count(), 0);
    }

    #[test]
    fn the_panel_takes_its_numbers_from_the_snapshot_and_the_connection() {
        let mut snapshot = ReceiverSnapshot::default();
        snapshot.report.late = 2;
        snapshot.report.dropped_stale = 3;
        snapshot.decoded_bytes_per_sec = 5_000_000;
        snapshot.last_seq = 1234;
        let info = ConnectionInfo {
            path: PathKind::Relay,
            rtt_ms: Some(42.0),
            lost_fraction: Some(0.01),
        };
        let numbers = panel_numbers(&snapshot, &info);
        assert_eq!(numbers.path, "中继");
        assert_eq!(numbers.rtt_ms, Some(42.0));
        assert_eq!(
            (numbers.late, numbers.dropped_stale, numbers.last_seq),
            (2, 3, 1234)
        );
        assert_eq!(numbers.decoded_bytes_per_sec, 5_000_000);
        assert!(format_panel(&numbers).contains("往返        42.00 ms"));
    }

    #[test]
    fn the_signal_classes_follow_round_trip_and_loss() {
        // 好：往返与丢包都在最优档；差一样就降档；没有数就不画格。
        assert_eq!(signal_for(Some(20.0), Some(0.001)), "good");
        assert_eq!(signal_for(Some(49.9), Some(0.009)), "good");
        assert_eq!(signal_for(Some(50.0), Some(0.001)), "fair");
        assert_eq!(signal_for(Some(20.0), Some(0.01)), "fair");
        assert_eq!(signal_for(Some(80.0), Some(0.02)), "fair");
        assert_eq!(signal_for(Some(150.0), Some(0.001)), "poor");
        assert_eq!(signal_for(Some(20.0), Some(0.05)), "poor");
        assert_eq!(signal_for(Some(300.0), Some(0.2)), "poor");
        assert_eq!(signal_for(None, Some(0.0)), "");
        assert_eq!(signal_for(Some(20.0), None), "");
        assert_eq!(signal_for(None, None), "");
    }

    #[test]
    fn the_session_time_formats_elapsed_hms() {
        assert_eq!(format_elapsed(0, 0), "00:00:00");
        assert_eq!(format_elapsed(0, 1_000_000_000), "00:00:01");
        assert_eq!(format_elapsed(0, 121_000_000_000), "00:02:01");
        assert_eq!(format_elapsed(0, 3_660_000_000_000), "01:01:00");
        // 时钟单调：首帧不会早于 t0，防御性的饱和减法兜住意外。
        assert_eq!(format_elapsed(10, 5), "00:00:00");
    }

    #[test]
    fn the_center_match_maps_ids_to_actions() {
        assert!(matches!(
            center_action("window", "fullscreen"),
            Some(CenterAction::Panel(Action::ToggleFullscreen))
        ));
        assert!(matches!(
            center_action("fullscreen", ""),
            Some(CenterAction::Panel(Action::ToggleFullscreen))
        ));
        assert!(matches!(
            center_action("more", "clipboard-sync"),
            Some(CenterAction::Panel(Action::ToggleClipboard))
        ));
        assert!(matches!(
            center_action("more", "stats-panel"),
            Some(CenterAction::Panel(Action::ToggleStats))
        ));
        assert!(matches!(
            center_action("more", "about"),
            Some(CenterAction::Panel(Action::ShowAbout))
        ));
        assert!(matches!(
            center_action("more", "relative-mouse"),
            Some(CenterAction::ToggleRelative)
        ));
        assert!(matches!(
            center_action("more", "send-text"),
            Some(CenterAction::TextBar)
        ));
        assert!(matches!(
            center_action("exit", ""),
            Some(CenterAction::Disconnect)
        ));
        // 显示屏行（2C Task 9）：叶 id 是 "display-{display_id}"。
        assert!(matches!(
            center_action("display", "display-0"),
            Some(CenterAction::Display(0))
        ));
        assert!(matches!(
            center_action("display", "display-3"),
            Some(CenterAction::Display(3))
        ));
        // 未知 id 没有动作；顶级的显示屏行（没有叶）也没有。
        assert!(center_action("display", "").is_none());
        assert!(center_action("display", "display-x").is_none());
        assert!(center_action("more", "nope").is_none());
        assert!(center_action("", "").is_none());
    }

    /// LAN 目标的拨号决策（裁决 R-2A-20 的可测芯）：分发的浏览命中把解析
    /// 好的设备随目标带来，流程的拨号地址就从它组装——一场 LAN 连接只有
    /// 分发半边的那一次浏览（2 s 窗口），流程半边没有浏览可调（未命中的
    /// 输入在那里就地收到「未找到局域网设备」，起不了流程）。
    #[test]
    fn a_lan_target_dials_the_handed_over_device_without_browsing() {
        let id = iroh::SecretKey::generate().public();
        let device = discovery::LanDevice {
            id_b64: discovery::txt_id(&id),
            addr: "192.0.2.10:48120".parse().expect("测试：文档地址"),
        };
        let (relay, dial) = lan_dial(&device, Some(" 6 6 6 6 ")).expect("测试：LAN 拨号决策");
        assert_eq!(
            relay,
            RelayOpt::Disabled,
            "LAN 目标不开中继（brief：不经服务器、无中继）"
        );
        match dial {
            Dial::Addr(addr, password) => {
                assert_eq!(
                    addr,
                    discovery::lan_endpoint_addr(&device).expect("测试：端点地址"),
                    "拨号地址就是分发的命中带过来的那台设备的地址"
                );
                assert_eq!(
                    password.expect("非空验证码要进载体"),
                    " 6 6 6 6 ",
                    "非空验证码原样随行（拨号时才包 PasswordInput）"
                );
            }
            _ => panic!("LAN 目标必须直拨地址"),
        }
        // 空白验证码与没有验证码都不进载体（与目录路径同一语义）。
        let (_, dial) = lan_dial(&device, Some("   ")).expect("测试：LAN 拨号决策");
        assert!(matches!(dial, Dial::Addr(_, None)), "空白验证码不进载体");
        let (_, dial) = lan_dial(&device, None).expect("测试：LAN 拨号决策");
        assert!(matches!(dial, Dial::Addr(_, None)), "没有验证码不进载体");
    }

    /// R-2A-22（应用侧核实，绿钉）：守护的重连闭包（本文件 4a 的 connect
    /// 闭包）没有目录查询——它拨的是起程时解析好的地址。网络断掉时这一
    /// 拨必须落在「重试」的两档里（Transport / Timeout），不能是终局档：
    /// 换网恰恰是必须继续重试的情形。回环上一个没有监听者的端口就是最短
    /// 的死路——当场失败按 Transport、到点超时按 Timeout。绿钉：这个性
    /// 质今天成立（拨号失败映射在核心的 dial_and_handshake 里），钉住它
    /// 是让核心那半边的分类收紧之后它保持成立。
    #[tokio::test(flavor = "multi_thread")]
    async fn a_dial_over_a_dead_path_stays_a_retryable_error() {
        let node = build_endpoint(&EndpointConfig {
            relay: RelayOpt::Disabled,
            bind: Some("127.0.0.1:0".parse().expect("测试：解析回环地址")),
            accept: false,
            secret_key: Some(iroh::SecretKey::generate()),
            cc: Default::default(),
        })
        .await
        .expect("测试：绑定回环端点");
        let dead = iroh::EndpointAddr::from_parts(
            iroh::SecretKey::generate().public(),
            [iroh::TransportAddr::Ip(
                "127.0.0.1:9".parse().expect("测试：回环死端口"),
            )],
        );
        let caps = Capabilities {
            codecs: vec![Codec::H264.as_u8()],
            max_width: 3840,
            max_height: 2160,
        };
        let outcome = tokio::time::timeout(
            Duration::from_secs(30),
            dial_once(
                &node,
                &Dial::Addr(dead, None),
                &caps,
                permission::CONTROL,
                None,
                || {},
            ),
        )
        .await
        .expect("测试：死路拨号要在界内给回结果");
        let error = outcome.expect_err("死路拨号必须失败");
        assert!(
            matches!(error, ConnectError::Transport(_) | ConnectError::Timeout),
            "死路拨号必须是重试档（Transport/Timeout），实际：{error}"
        );
    }
}
