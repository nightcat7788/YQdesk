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
//! 声音」发 `AudioRequest` 并在 2 s 内等回执起停 [`run_audio_receiver`]（视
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
use std::io::Write as _;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use slint::ComponentHandle as _;
use slint::wgpu_30::wgpu;
use tokio::sync::watch;
use yq_core::audio::opus::OpusCodec;
use yq_core::audio::recv::{AudioReceiverHandle, run_audio_receiver};
use yq_core::clock::monotonic_ns;
use yq_core::media::recv::{ReceiverConfig, ReceiverHandle, ReceiverSnapshot, run_receiver};
use yq_core::panel::{Action, Effect, PanelNumbers, PanelState, format_panel};
use yq_core::pin::PinStore;
use yq_core::platform::PlatformError;
use yq_core::protocol::{
    AudioFormat, Capabilities, Codec, ControlMessage, DisplayEntry, FEATURE_AUDIO,
    FEATURE_MULTI_DISPLAY, InputEvent, InputKind,
};
use yq_core::ticket::Ticket;
use yq_core::transport::RelayOpt;
use yq_core::transport::controller::ControllerSession;
use yq_core::transport::controller::{ConnectError, connect_controller_report};
use yq_core::transport::endpoint::{EndpointConfig, build_endpoint};
use yq_core::transport::pin_alert::{PinAnswer, connect_trusting_new_key};
use yq_core::transport::{ConnectionInfo, InputSender, PathKind};

use crate::stream_input::{Capture, InputSink};

use yq_platform_windows::audio_playback::WasapiSink;
use yq_platform_windows::clipboard::WinClipboard;
use yq_platform_windows::decoder::MfDecoder;
use yq_platform_windows::gpu::{Gpu, pick_render_gpu};
use yq_platform_windows::media::{
    can_reuse_prebuilt, controller_decoder_on, controller_decoder_prebuilt,
};
use yq_platform_windows::present::{SlintPresenter, VideoBridge};
use yq_platform_windows::slint_ui::{UiGlobals, UiHandle, VideoView, request_redraw_now};

use crate::controlled::{UiHost, with_ui_teardown};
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
        ("more", "about") => Some(CenterAction::Panel(Action::ShowAbout)),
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
/// tokio 侧（[`run_sound`]）搬动。`watch::Receiver::borrow()` 只是读值，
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
/// 交进来，tokio 侧的接线（[`run_sound`]）在另一头执行。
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
/// 三叶的勾选跟着会话的 watch 走）、更多（剪贴板同步、统计面板、相对鼠标
/// 模式、发送文字、关于）、全屏、退出远控。在界面线程上调用（读窗口属性、
/// 建模型）；重排的时机在 stream_panel.rs 的状态出口（show → refresh_center）、
/// 相对模式的开关处与声音状态的变化处。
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
        // 声音行在窗口与更多之间（参考 §4 的条目次序）：装配在 sound_row，
        // 这里只喂现值（没有会话时是 off：行灰着）。
        sound_row(sound_state()),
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
fn signal_for(rtt_ms: Option<f64>, lost_fraction: Option<f32>) -> &'static str {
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
fn format_elapsed(start_ns: u64, now_ns: u64) -> String {
    let secs = now_ns.saturating_sub(start_ns) / 1_000_000_000;
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3600,
        (secs / 60) % 60,
        secs % 60
    )
}

/// 等界面线程起好、等句柄交回的上界（与被控端一致）。
const UI_START_TIMEOUT: Duration = Duration::from_secs(15);
const UI_HANDOFF_TIMEOUT: Duration = Duration::from_secs(3);
/// 收尾等待的上界（界面线程、接收管线）。
const TEARDOWN_BOUND: Duration = Duration::from_secs(3);
/// 连接失败后窗口停留的时间，让用户读完状态。
const ERROR_WINDOW_STAY: Duration = Duration::from_secs(3);
/// 浮层刷新间隔。
const STATS_INTERVAL: Duration = Duration::from_millis(200);

/// Opus 码率：R-2C-6，64 kbps 起步（96 kbps 是上限，不是起步值）。接收端
/// 只解码，码率只进编码器参数；线格式在 `AudioStarted` 里由被控端带来。
const AUDIO_BITRATE_BPS: u32 = 64_000;
/// 等被控端声音回执的上界（brief：2 s，超时回退并提示）。
const AUDIO_REPLY_BOUND: Duration = Duration::from_secs(2);
/// 等被控端 `Features` 到账的上界：握手返回在读取任务记账之前，连接后立刻
/// 读 `peer_features()` 会拿到"还没到"的零（Task 6 的测试同一纪律）。
const PEER_FEATURES_BOUND: Duration = Duration::from_secs(2);

/// 解码器预建线程的句柄（`run` 在起界面线程之前启动；`flow` 在握手后按
/// [`can_reuse_prebuilt`] 复用或现建；连接失败等未消费的路径就地丢弃——
/// 分离线程自己销毁产物）。握着它去等的那条阻塞任务可能比会话活得久，
/// 所以运行时收尾用 `Runtime::shutdown_timeout`（见 `run`，上限
/// [`crate::RUNTIME_SHUTDOWN_BOUND`]）：任何退出都不无限期等预建线程。
type PrebuiltDecoderHandle = std::thread::JoinHandle<Result<MfDecoder, PlatformError>>;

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
struct UiHandoff {
    window: StreamWindowHandle,
    device: wgpu::Device,
    queue: wgpu::Queue,
    view: Box<dyn VideoBridge>,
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

/// 主控端入口：解票据、备好 pin、起界面、建运行时、跑主流程。
pub fn run(opts: ControllerOpts) -> Result<(), AppError> {
    // 1. 票据解析错误走 AppError::Connect(Ticket(..))。票据文本常从聊天窗口
    //    粘贴而来，引号里带首尾空白或换行：先 trim 再解码（评审 A-M5），
    //    错误文本与退出码不变。
    let ticket = Ticket::decode_from_string(opts.ticket.trim())
        .map_err(|e| AppError::Connect(ConnectError::Ticket(e)))?;
    // 2. pin 标签 = 节点公钥的 JSON 字符串形式（pin 文件里的形式）。
    let label = serde_json::to_string(&ticket.addr.id)
        .map_err(|e| AppError::Startup(format!("序列化节点公钥：{e}")))?;
    let pin_store = if opts.no_pin {
        None
    } else {
        let dir =
            crate::paths::data_dir().map_err(|e| AppError::Startup(format!("数据目录：{e}")))?;
        Some(PinStore::open(&dir).map_err(|e| AppError::Connect(ConnectError::Pin(e)))?)
    };
    let pins = pin_store.as_ref().map(|store| (store, label.as_str()));

    // 公钥告警的按钮在界面线程上，答案要送回连接流程：通道两头分给两边。
    let (answer_tx, answers) = tokio::sync::mpsc::unbounded_channel::<PinAnswer>();

    // 4. 窗口先行：渲染 GPU → 解码器预建线程 → 界面线程（窗口、VideoView、
    //    设备/队列都在线程上建）。预建线程趁窗口起来的时候把 MF 首用枚举付
    //    掉（本进程最贵的启动步，230–450 ms，diag-startup-report Q1）：按名
    //    义尺寸建 H.264 解码器，真实尺寸由首个关键帧的输出类型重协商给出
    //    （fix F7 (a)），所以尺寸可以猜；flow 在握手后按
    //    [`can_reuse_prebuilt`] 复用或按协商结果现建。
    let gpu = pick_render_gpu()?;
    let decoder_build = std::thread::Builder::new()
        .name("decoder-prebuild".to_string())
        .spawn({
            let gpu = gpu.clone();
            move || controller_decoder_prebuilt(&gpu)
        })
        .map_err(|e| AppError::Startup(format!("解码器预建线程：{e}")))?;
    let (ui_tx, ui_rx) = std::sync::mpsc::channel::<UiHandoff>();
    let host = UiHost::spawn(
        &gpu,
        move |globals: &UiGlobals| build_ui(globals, ui_tx, answer_tx),
        UI_START_TIMEOUT,
    )
    .map_err(|e| AppError::Startup(format!("界面线程：{e}")))?;
    let handoff = ui_rx
        .recv_timeout(UI_HANDOFF_TIMEOUT)
        .map_err(|_| AppError::Startup("界面线程没有交回窗口句柄".into()))?;

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| AppError::Startup(format!("tokio 运行时：{e}")))?;
    // 每条退出路径都以“请求界面退出并限时确认”收尾（with_ui_teardown）。
    let outcome = runtime.block_on(with_ui_teardown(
        &host,
        TEARDOWN_BOUND,
        flow(
            opts,
            ticket,
            pins,
            answers,
            &host,
            handoff,
            gpu,
            decoder_build,
        ),
    ));
    // 运行时收尾不无限期等后台阻塞任务：握着解码器预建线程句柄的那条
    // （限时放弃后仍在跑）可能比会话活得久，进程的退出不能被它拖住。
    runtime.shutdown_timeout(crate::RUNTIME_SHUTDOWN_BOUND);
    outcome
}

/// 主流程：建端点 → 连接 → 解码器（优先取预建）和 presenter → 接收管线 →
/// 等离开条件。`gpu` 就是窗口所用（`run` 里挑好）的那块渲染 GPU：解码器
/// 也建在它上面，一个主控端只有一块 D3D11 设备（界面线程只从它读适配器
/// LUID，共享安全）。
// 签名是任务定的：参数表加上公钥告警的答案通道后超过 clippy 的默认上限
// （与核心的 connect_controller_within 同一处理）。
#[allow(clippy::too_many_arguments)]
async fn flow(
    opts: ControllerOpts,
    ticket: Ticket,
    pins: Option<(&PinStore, &str)>,
    answers: tokio::sync::mpsc::UnboundedReceiver<PinAnswer>,
    host: &UiHost,
    handoff: UiHandoff,
    gpu: Gpu,
    decoder_build: PrebuiltDecoderHandle,
) -> Result<(), AppError> {
    let UiHandoff {
        window,
        device,
        queue,
        view,
    } = handoff;
    // 窗口的渲染 notifier 只能注册一次（VideoView 在界面线程建好交过来），
    // bridge 存成共享的：第一次与每次换显示器重建都包一层 [`BridgeShare`]
    // 交给新的 SlintPresenter。设备/队列各留一份 clone 给重建。
    let view: Arc<Mutex<Box<dyn VideoBridge>>> = Arc::new(Mutex::new(view));
    // 3. 中继模式跟着票据走；这一侧不接受入站连接。节点私钥（Task 14）给
    //    端点一个跨重启的身份——被控端把它 pin 在这台机器的公钥上；读不出
    //    来换新了就记一句：这台机器的身份变了。
    let node_key = crate::controlled::load_node_key()?;
    if node_key.replaced_unreadable {
        tracing::warn!("节点密钥读不出来，已换成新的：这台机器的身份变了");
    }
    let node = build_endpoint(&EndpointConfig {
        relay: relay_mode_for(&ticket),
        bind: None,
        accept: false,
        secret_key: Some(node_key.key),
        cc: Default::default(),
    })
    .await
    .map_err(|e| AppError::Startup(format!("建立端点：{e}")))?;

    // 4. t0 紧贴连接——FIRST_FRAME 的起点与基准的 first_frame_ms 一致。
    let t0 = monotonic_ns();
    let capabilities = Capabilities {
        codecs: vec![Codec::H264.as_u8()],
        max_width: 3840,
        max_height: 2160,
    };
    // 5. 连接换成“先问再信”：被控端出示的公钥与 pin 记录不符时
    //    （IdentityChanged），connect_trusting_new_key 把两个公钥摆到窗口的
    //    模态告警里等人回答（60 s）——“信任并连接”把新公钥记进 pin 再连
    //    一次；“取消”、超时、`--no-pin` 都原样返回错误。申请的权限来自
    //    命令行（opts.permission）；对方确认授权时状态行先说一声。
    let authorizing = |window: &StreamWindowHandle| {
        let window = window.clone();
        move || window.set_status("对方正在确认授权…".into())
    };
    let outcome = connect_trusting_new_key(
        || {
            let (node, ticket, caps, window) = (
                node.clone(),
                ticket.clone(),
                capabilities.clone(),
                window.clone(),
            );
            async move {
                connect_controller_report(
                    &node,
                    &ticket,
                    caps,
                    opts.permission,
                    pins,
                    authorizing(&window),
                )
                .await
            }
        },
        pins,
        answers,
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
        // 连接失败：状态行给用户看（IdentityChanged 会写出两个公钥，Busy 亦然），
        // 窗口留 3 s，然后带错误退出。预建的解码器没人要了：句柄就地丢弃
        // （分离线程自己结束时把产物一并销毁），退出不等它。
        Err(error) => {
            drop(decoder_build);
            window.set_status(error.to_string());
            tracing::warn!(error = %error, "连接被控端失败");
            tokio::time::sleep(ERROR_WINDOW_STAY).await;
            return Err(AppError::Connect(error));
        }
    };
    let session = Arc::new(session);
    // 能不能控制看被控端给的，不看自己要的。
    let control = session.permission() == yq_core::protocol::permission::CONTROL;
    if !control {
        tracing::info!("只读会话：被控端只允许观看");
    }

    // 控制广播的订阅越早越好：被控端握手一完就发 `DisplayList`，广播只发
    // 给订阅时已在的接收端——订阅先于一切会话工作，清单就不可能漏（真正
    // 的接收端 run_display 在窗口接线之后才 spawn，用这份提前订阅的）。
    let display_control = session.subscribe_control();

    // 裁决 R34：连接一建立就打印 `CONNECTED` 并立刻刷新（冒烟测试等这一行
    // 确认建链，不猜固定宽限）；标准输出只承载协议行
    // （TICKET / CONNECTED / FIRST_FRAME）。它在一切特性等待之前（评审
    // SF-A）：对端一条可选特性都不宣布时，这行也不能等 2 s。
    println!("CONNECTED");
    let _ = std::io::stdout().flush();

    // ===== 2C：声音接线 =====
    // 三个 watch 驱动 center_items 的勾选（center_items 经 SOUND_W 读现值），
    // 装在窗口接线之前：attach_panel 的首次重排就要读到正确的行。对端的
    // 特性宣布先等它到账（握手返回在记账之前），只读会话的行也在这里定形。
    let peer_audio = wait_peer_features(&session).await;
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

    // 按协商出的编码尺寸调整窗口，建解码器和 presenter，启动接收管线。
    let welcome = session.welcome();
    let (width, height) = (welcome.width, welcome.height);
    window.set_physical_size(width as u32, height as u32);
    // 解码器：预建可用（协商出的就是 H.264）就直接取预建线程的产物——那
    // 是 launch 时就开建的构建，正常此刻早已完成；join 是阻塞调用，丢给
    // blocking 线程并限时 [`UI_START_TIMEOUT`]，限时内没完成按启动失败交
    // 回。线程 panic 也是错误，不是 unwrap。不可用（其他编解码器）就按协
    // 商出的编解码器和尺寸现建（与从前一样），预建句柄就地丢弃。
    let decoder = if can_reuse_prebuilt(welcome.codec) {
        let joined = tokio::time::timeout(
            UI_START_TIMEOUT,
            tokio::task::spawn_blocking(move || decoder_build.join()),
        )
        .await;
        match joined {
            // 线程按时结束且构建成功。
            Ok(Ok(Ok(Ok(decoder)))) => decoder,
            // 线程按时结束但构建失败。
            Ok(Ok(Ok(Err(e)))) => return Err(AppError::Startup(format!("解码器预建：{e}"))),
            // 预建线程 panic 了。
            Ok(Ok(Err(_))) => {
                return Err(AppError::Startup("解码器预建线程 panic".into()));
            }
            // blocking 任务自己失败。
            Ok(Err(e)) => return Err(AppError::Startup(format!("解码器预建任务：{e}"))),
            // 限时内没建完：按启动失败交回（限时放弃后 blocking 任务继续
            // 等，其结果随后被丢弃；进程退出时线程随之结束）。
            Err(_) => {
                return Err(AppError::Startup(format!(
                    "解码器预建没有在 {} s 内完成",
                    UI_START_TIMEOUT.as_secs()
                )));
            }
        }
    } else {
        drop(decoder_build);
        controller_decoder_on(&gpu, welcome.codec, width, height)?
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
                // 窗口，按钮从接线起就说真话）。
                clipboard_on: control,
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
        let weak = ui.as_weak();
        ui.on_disconnect(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_notice("正在断开…".into());
            }
            ui_disconnecting.store(true, Ordering::Relaxed);
            let _ = disconnect_tx.send(());
        });
    });

    // 剪贴板同步，只在可控制会话里：本机剪贴板 ↔ 会话的三件套，然后把
    // 开关打开（基线取在打开那一刻，并告诉被控端也开始同步）。
    let mut clipboard_tasks = Vec::new();
    if control {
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
    // 换显示器重建所需的材料（gpu/设备/队列/共享 bridge/编解码器）。
    let kit = RebuildKit {
        gpu: gpu.clone(),
        device,
        queue,
        bridge: Arc::clone(&view),
        codec: welcome.codec,
    };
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
    match end {
        ReceiverEnd::FirstFrame(past_ms) => {
            // 协议行只走标准输出，立刻刷新（冒烟测试在读它）。
            println!("FIRST_FRAME {past_ms:.3}");
            let _ = std::io::stdout().flush();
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
/// `latency_swap_tx` 交给声音的 video_latency 转发（评审 SF-2）。
// 签名是任务定的：参数表加上重建材料与切换通道后超过 clippy 的默认上限
// （与 flow 的同一处理）。
#[allow(clippy::too_many_arguments)]
async fn drive_receiver(
    session: &Arc<ControllerSession>,
    receiver: ReceiverHandle,
    window: &StreamWindowHandle,
    gone: &mut watch::Receiver<bool>,
    control: &mut Control,
    kit: RebuildKit,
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
                        tracing::info!(display = display_id, width, height, "按 DisplaySwitched 重建接收管线");
                        if let Some(old) = receiver.take()
                            && let Err(reason) = teardown(old).await
                        {
                            tracing::warn!(reason = %reason, "旧接收管线没有干净停下；继续重建");
                        }
                        match rebuild_receiver(&kit, session, width, height).await {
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
/// Slint 渲染所用的那个设备上）、共享的 bridge 与协商出的编解码器。
struct RebuildKit {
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
fn set_notice_unless_disconnecting(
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
async fn teardown(receiver: ReceiverHandle) -> Result<(), String> {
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

// ===== 2C：声音的会话接线 =====

/// 等被控端的 `Features` 到账（握手返回在读取任务记账之前——零也可能是
/// "还没到"）：上界内读到非零就按位判断，超时按没宣布算（老构建对端）。
async fn wait_peer_features(session: &ControllerSession) -> bool {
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

/// 声音接线的执行端：界面投来的叶动作 → 协议消息与声音接收端的启停。勾选
/// 状态在三个 watch 里（center_items 经 SOUND_W 读），变化后请求一次重排。
/// 收尾（会话结束或窗口关闭）：stop + join 接收端——发送端停了之后，接收
/// 端的缓冲会把每个过端的槽都当 `Missing` 填充数下去（Task 6 的收尾提醒），
/// 所以关要及时。音频计数器的含义是基准（Task 11）的事，不上界面。
// 签名是任务定的：参数表超过 clippy 的默认上限（Task 8 的门禁日志已记
// 过一次失败但误报了 exit=0；与 flow 的同一处理）。
#[allow(clippy::too_many_arguments)]
async fn run_sound(
    session: Arc<ControllerSession>,
    window: StreamWindowHandle,
    video_snapshot: watch::Receiver<ReceiverSnapshot>,
    latency_swaps: tokio::sync::mpsc::UnboundedReceiver<watch::Receiver<ReceiverSnapshot>>,
    sound_on_tx: watch::Sender<bool>,
    muted_tx: watch::Sender<bool>,
    restore_tx: watch::Sender<bool>,
    mut actions: tokio::sync::mpsc::UnboundedReceiver<SoundLeaf>,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut control = session.subscribe_control();
    // 声音接收端的句柄，开启声音的回执到账后才存在；enabled 的发送端攥在
    // 一起（接收端的 enabled watch 常真，启停走句柄）。
    let mut receiver: Option<(AudioReceiverHandle, watch::Sender<bool>)> = None;
    // video_latency watch：把视频接收快照的 glass-to-glass p50 搬进去（现值
    // 与每次变化；首 offer 前的现值喂入是 run_audio_receiver 自己的纪律）。
    // 换显示器重建后 latency_swaps 交给新接收端的快照，搬运随之换手（评审
    // SF-2），不用重启任务。
    let (video_latency_tx, video_latency_rx) = watch::channel(None);
    let forwarder = tokio::spawn(forward_glass_to_glass(
        video_snapshot,
        latency_swaps,
        video_latency_tx.clone(),
    ));

    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            leaf = actions.recv() => match leaf {
                // 界面线程没了：收尾。
                None => break,
                Some(SoundLeaf::SoundOn) => {
                    if *sound_on_tx.borrow() {
                        sound_off(&session, &window, &mut receiver, &sound_on_tx).await;
                    } else {
                        sound_on(
                            &session,
                            &window,
                            &mut control,
                            &mut receiver,
                            &sound_on_tx,
                            video_latency_rx.clone(),
                        )
                        .await;
                    }
                }
                Some(SoundLeaf::MuteRemote) => {
                    let muted = !*muted_tx.borrow();
                    let restore = *restore_tx.borrow();
                    if send_mute_request(&session, muted, restore).await {
                        // 协议没有静音回执：勾选乐观翻动。
                        let _ = muted_tx.send(muted);
                        refresh_center_rows(&window);
                    }
                }
                Some(SoundLeaf::RestoreSound) => {
                    let restore = !*restore_tx.borrow();
                    let muted = *muted_tx.borrow();
                    if send_mute_request(&session, muted, restore).await {
                        let _ = restore_tx.send(restore);
                        refresh_center_rows(&window);
                    }
                }
            },
        }
    }

    // 收尾：stop + join 接收端。join 的 Err 记日志——会话已经在收尾，声音
    // 的统计不再上界面（那是基准的事）。
    if let Some((handle, _enabled)) = receiver.take() {
        handle.stop();
        match tokio::time::timeout(TEARDOWN_BOUND, handle.join()).await {
            Ok(Ok(_)) => {}
            Ok(Err(reason)) => tracing::warn!(reason = %reason, "声音接收端以错误结束"),
            Err(_) => tracing::warn!("声音接收端没有在 {} s 内停下", TEARDOWN_BOUND.as_secs()),
        }
    }
    forwarder.abort();
}

/// 「开启声音」：自查对端特性（R-2C-8：核心的拒绝不携带原因，应用先自查，
/// 行的灰态只是读数、动作时再拦一道）→ 发 `AudioRequest{on:true}` → 勾选
/// 乐观翻动 → 2 s 内等 `AudioStarted` 起 `run_audio_receiver`（WasapiSink +
/// OpusCodec）；`AudioRefused` 或超时回退并提示。
async fn sound_on(
    session: &Arc<ControllerSession>,
    window: &StreamWindowHandle,
    control: &mut tokio::sync::broadcast::Receiver<ControlMessage>,
    receiver: &mut Option<(AudioReceiverHandle, watch::Sender<bool>)>,
    sound_on_tx: &watch::Sender<bool>,
    video_latency: watch::Receiver<Option<u64>>,
) {
    if !session.peer_features().has(FEATURE_AUDIO) {
        sound_notice(window, "对端不支持声音传输");
        return;
    }
    let _ = sound_on_tx.send(true);
    refresh_center_rows(window);
    if let Err(error) = session
        .send_control(ControlMessage::AudioRequest { on: true })
        .await
    {
        tracing::warn!(error = %error, "声音请求没有送到被控端");
        let _ = sound_on_tx.send(false);
        refresh_center_rows(window);
        return;
    }
    match tokio::time::timeout(AUDIO_REPLY_BOUND, wait_audio_reply(control)).await {
        Ok(Ok(AudioReply::Started(format))) => {
            match start_audio_receiver(session, format, video_latency) {
                Ok(handle) => {
                    *receiver = Some(handle);
                }
                Err(reason) => {
                    let _ = sound_on_tx.send(false);
                    sound_notice(window, reason);
                }
            }
            refresh_center_rows(window);
        }
        Ok(Ok(AudioReply::Refused(reason))) => {
            let _ = sound_on_tx.send(false);
            refresh_center_rows(window);
            // 协议只承诺 ≤ 64 字符，线上没人强制：上提示条前自己截
            // （评审 N-1）。
            let reason = reason.chars().take(64).collect::<String>();
            sound_notice(window, format!("被控端拒绝开启声音：{reason}"));
        }
        // 广播通道关了：会话已经在收尾的路上。
        Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
            let _ = sound_on_tx.send(false);
            refresh_center_rows(window);
            sound_notice(window, "会话已结束，声音开不了");
        }
        // 广播落后了（2 s 里积压超了容量）：一次停滞，不是会话结束——提示
        // 重试，别把"会话已结束"说错（评审 N-3）。
        Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped))) => {
            tracing::warn!(skipped, "等声音回执时控制广播落后了");
            let _ = sound_on_tx.send(false);
            refresh_center_rows(window);
            sound_notice(window, "声音回执没有等到（控制消息落后了），请重试");
        }
        Err(_) => {
            let _ = sound_on_tx.send(false);
            refresh_center_rows(window);
            sound_notice(window, "被控端没有回应声音请求");
        }
    }
}

/// 「关闭声音」：发 `AudioRequest{on:false}`，停并 join 接收端（回退不再等
/// 回执——协议对关闭没有回执，被控端的发送端随请求停下）。
async fn sound_off(
    session: &Arc<ControllerSession>,
    window: &StreamWindowHandle,
    receiver: &mut Option<(AudioReceiverHandle, watch::Sender<bool>)>,
    sound_on_tx: &watch::Sender<bool>,
) {
    let _ = sound_on_tx.send(false);
    refresh_center_rows(window);
    if let Err(error) = session
        .send_control(ControlMessage::AudioRequest { on: false })
        .await
    {
        tracing::warn!(error = %error, "关闭声音的请求没有送到被控端");
    }
    if let Some((handle, _enabled)) = receiver.take() {
        handle.stop();
        match tokio::time::timeout(TEARDOWN_BOUND, handle.join()).await {
            Ok(Ok(_)) => {}
            Ok(Err(reason)) => tracing::warn!(reason = %reason, "声音接收端以错误结束"),
            Err(_) => tracing::warn!("声音接收端没有在 {} s 内停下", TEARDOWN_BOUND.as_secs()),
        }
    }
}

/// 静音/恢复策略的请求（两叶都发 `SetSpeakerMute`：策略可以在静音中途改，
/// 被控端的守卫按每次请求更新）。送达与否是回执：没送达就不翻勾选。
async fn send_mute_request(
    session: &Arc<ControllerSession>,
    muted: bool,
    restore_on_end: bool,
) -> bool {
    match session
        .send_control(ControlMessage::SetSpeakerMute {
            muted,
            restore_on_end,
        })
        .await
    {
        Ok(()) => true,
        Err(error) => {
            tracing::warn!(error = %error, "静音请求没有送到被控端");
            false
        }
    }
}

/// `AudioRequest` 的两种回执（从控制广播里挑出这两种，其余消息略过）。
enum AudioReply {
    Started(AudioFormat),
    Refused(String),
}

/// 等被控端对 `AudioRequest` 的回执；别的控制消息不是这条请求的回执，略过
/// （广播按订阅者复制，别的订阅者不受影响）。广播通道关了把 Err 交回（调
/// 用方按会话结束处理）。
async fn wait_audio_reply(
    control: &mut tokio::sync::broadcast::Receiver<ControlMessage>,
) -> Result<AudioReply, tokio::sync::broadcast::error::RecvError> {
    loop {
        match control.recv().await {
            Ok(ControlMessage::AudioStarted { format }) => {
                return Ok(AudioReply::Started(format));
            }
            Ok(ControlMessage::AudioRefused { reason }) => {
                return Ok(AudioReply::Refused(reason));
            }
            Ok(_) => {}
            Err(error) => return Err(error),
        }
    }
}

/// 起 `run_audio_receiver`（WasapiSink + OpusCodec；enabled 恒真、启停走句
/// 柄；video_latency 由调用方喂）。失败给静态的原因（R-2C-8：核心的
/// `Err(NoRuntime)` 不携带原因；能到这里时对端已宣布音频、运行时在场）。
fn start_audio_receiver(
    session: &Arc<ControllerSession>,
    format: AudioFormat,
    video_latency: watch::Receiver<Option<u64>>,
) -> Result<(AudioReceiverHandle, watch::Sender<bool>), String> {
    let sink = WasapiSink::new().map_err(|error| format!("播放设备打不开：{error}"))?;
    let codec = OpusCodec::new(format, AUDIO_BITRATE_BPS)
        .map_err(|error| format!("音频编解码器建不起来：{error}"))?;
    let (enabled_tx, enabled_rx) = watch::channel(true);
    let handle = run_audio_receiver(
        Arc::clone(session),
        codec,
        Box::new(sink),
        enabled_rx,
        video_latency,
        monotonic_ns,
    )
    .map_err(|_| "声音接收端起不来（会话已结束）".to_string())?;
    Ok((handle, enabled_tx))
}

/// 把视频接收快照的 glass-to-glass p50 搬进声音接收端的 video_latency watch
/// （现值与每次变化）；换显示器重建接收管线后，swap 通道交给新接收端的快
/// 照，搬运随之换手——新快照的现值立刻喂入，旧快照不再跟随（Task 9 评审
/// SF-2：否则切换后音频的播放目标冻结在切换前的最后一个值）。任一端的
/// watch 关了、或 swap 通道关了（会话在收尾），搬运任务随之退出。
async fn forward_glass_to_glass(
    mut snapshot: watch::Receiver<ReceiverSnapshot>,
    mut swaps: tokio::sync::mpsc::UnboundedReceiver<watch::Receiver<ReceiverSnapshot>>,
    video_latency: watch::Sender<Option<u64>>,
) {
    loop {
        let glass_to_glass = snapshot.borrow_and_update().glass_to_glass_p50_ns;
        if video_latency.send(glass_to_glass).is_err() {
            return; // 声音接收端没了
        }
        tokio::select! {
            // 换手：新接收端的快照接管，回到循环顶喂它的现值。
            swapped = swaps.recv() => match swapped {
                Some(new_snapshot) => snapshot = new_snapshot,
                None => return, // swap 通道关了：会话在收尾
            },
            changed = snapshot.changed() => {
                if changed.is_err() {
                    return; // 视频接收端没了
                }
            }
        }
    }
}

/// 控制中心有一行的读数变了（声音的勾选、显示屏的清单/当前）：请求一次
/// 重排（重排读 SOUND_W/DISPLAY_W 的现值）。事件循环不在跑时只记一句
/// （窗口已关，勾选无所谓了）。
fn refresh_center_rows(window: &StreamWindowHandle) {
    if let Err(error) = window
        .component()
        .upgrade_in_event_loop(|ui| crate::stream_panel::refresh_center(&ui))
    {
        tracing::warn!(error = %error, "UI update dropped: the event loop is not running");
    }
}

/// 声音的失败提示走提示条（事件循环不在跑时只记一句，同上）。
fn sound_notice(window: &StreamWindowHandle, text: impl Into<String>) {
    let text = text.into();
    if let Err(error) = window
        .component()
        .upgrade_in_event_loop(move |ui| ui.set_notice(text.into()))
    {
        tracing::warn!(error = %error, "UI update dropped: the event loop is not running");
    }
}

/// 读 first_frame 并换算成毫秒；还没有首帧时返回 None。
fn first_frame_ms(first: &mut tokio::sync::watch::Receiver<Option<u64>>, t0: u64) -> Option<f64> {
    let render_done_ns = (*first.borrow_and_update())?;
    // 单调时钟上首帧不会早于 t0；防御性饱和减法避免意外回绕。
    Some((render_done_ns.saturating_sub(t0) as f64) / 1e6)
}

/// 浮层文本：`{fps} fps  g2g {ms} ms  seq {last}`，等待关键帧时加提示。
/// g2g 在时钟估计建立之前不存在，用“—”占位。
fn format_stats(snapshot: &ReceiverSnapshot) -> String {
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
fn panel_numbers(snapshot: &ReceiverSnapshot, info: &ConnectionInfo) -> PanelNumbers {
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

/// 界面线程上建串流窗口：画面 640×360、“连接中…”、显示，先接好窗口按钮
/// 和公钥告警的按钮（告警可能在连接阶段就弹出来，所以要在交回句柄之前
/// 接好），
/// 然后在窗口上创建 [`VideoView`]（渲染通知每窗口只能注册一次，
/// `slint::Window` 只在界面线程有效），把设备/队列克隆和视图一起交回
/// 所有者线程。
fn build_ui(
    globals: &UiGlobals,
    ui_tx: std::sync::mpsc::Sender<UiHandoff>,
    answer_tx: tokio::sync::mpsc::UnboundedSender<PinAnswer>,
) -> Result<Box<dyn UiHandle>, String> {
    let window = StreamWindowHandle::new().map_err(|e| format!("创建串流窗口失败：{e}"))?;
    // 画面 640×360；窗口化时 set_physical_size 自己把标题条的高度加上。
    window.set_physical_size(640, 360);
    window.set_status("连接中…".into());
    window
        .show()
        .map_err(|e| format!("显示串流窗口失败：{e}"))?;

    // 无边框窗口的三个窗口按钮（S2 的标题条）：最小化、最大化/还原、关闭
    // （关 = 隐藏窗口：最后一个窗口隐藏后事件循环结束，与从前原生 X 一致）。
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

    let weak = window.component();
    let hide = std::sync::Arc::new(move || {
        if let Some(ui) = weak.upgrade() {
            let _ = ui.hide();
        }
    });
    let _ = ui_tx.send(UiHandoff {
        window,
        device: globals.device.clone(),
        queue: globals.queue.clone(),
        view: Box::new(view),
    });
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

    /// 声音的 video_latency 转发跟随当前接收端（评审 SF-2）：现值立刻喂入、
    /// 变化照常跟随；换手通道交给重建出的新快照后，新现值立刻喂入，旧快照
    /// 从此不再进来。纯 watch 驱动，无设备无会话。
    #[tokio::test]
    async fn the_video_latency_forwarder_follows_the_receiver_a_switch_hands_over() {
        let snapshot = |ns: Option<u64>| ReceiverSnapshot {
            glass_to_glass_p50_ns: ns,
            ..ReceiverSnapshot::default()
        };
        let (first_tx, first_rx) = watch::channel(snapshot(Some(40_000_000)));
        let (second_tx, second_rx) = watch::channel(snapshot(Some(30_000_000)));
        let (swap_tx, swap_rx) = tokio::sync::mpsc::unbounded_channel();
        let (latency_tx, mut latency_rx) = watch::channel(None);
        let task = tokio::spawn(forward_glass_to_glass(first_rx, swap_rx, latency_tx));

        // 现值立刻喂入（首 offer 前的现值喂入是 run_audio_receiver 自己的
        // 纪律，Task 4 的 SF-1）。
        tokio::time::timeout(Duration::from_secs(1), latency_rx.changed())
            .await
            .expect("现值没有喂进来")
            .expect("video_latency 的接收端没了");
        assert_eq!(*latency_rx.borrow_and_update(), Some(40_000_000));

        // 旧快照的变化照常跟随。
        first_tx.send_modify(|s| s.glass_to_glass_p50_ns = Some(60_000_000));
        tokio::time::timeout(Duration::from_secs(1), latency_rx.changed())
            .await
            .expect("变化没有跟进来")
            .expect("video_latency 的接收端没了");
        assert_eq!(*latency_rx.borrow_and_update(), Some(60_000_000));

        // 换手：swap 通道交给新接收端的快照，新现值立刻喂入。
        swap_tx.send(second_rx).expect("swap 通道送不进去");
        tokio::time::timeout(Duration::from_secs(1), latency_rx.changed())
            .await
            .expect("换手后的现值没有喂进来")
            .expect("video_latency 的接收端没了");
        assert_eq!(*latency_rx.borrow_and_update(), Some(30_000_000));

        // 新快照的变化跟随；旧快照同时段的变化不再进来。
        first_tx.send_modify(|s| s.glass_to_glass_p50_ns = Some(80_000_000));
        second_tx.send_modify(|s| s.glass_to_glass_p50_ns = Some(20_000_000));
        tokio::time::timeout(Duration::from_secs(1), latency_rx.changed())
            .await
            .expect("新快照的变化没有跟进来")
            .expect("video_latency 的接收端没了");
        assert_eq!(*latency_rx.borrow_and_update(), Some(20_000_000));

        // 旧快照的后续变化进不来：等上一拍，值不动。
        first_tx.send_modify(|s| s.glass_to_glass_p50_ns = Some(90_000_000));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(*latency_rx.borrow(), Some(20_000_000), "旧快照还在被跟随");

        // 两头的 watch 都收了，搬运任务自己退出。
        drop(first_tx);
        drop(second_tx);
        drop(swap_tx);
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("搬运任务没有退出")
            .expect("搬运任务 panic");
    }
}
