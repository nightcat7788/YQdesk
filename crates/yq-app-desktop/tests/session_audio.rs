//! 声音接线的测试（Task 8，全部无头、无真设备）：控制中心声音行的纯装配
//! （controller.rs 的 `sound_row`，输入是纯数据）与被控端静音恢复的状态机
//! （controlled.rs 的 `MuteGuard`，打在测试本地的假 `SpeakerMute` 上）。
//! 真采集/真播放/真静音的路径不在这里——产品路径才构造真设备。

use std::cell::RefCell;

use slint::Model as _;

use yq_app_desktop::controlled::MuteGuard;
use yq_app_desktop::controller::{SoundRowState, sound_row};
use yq_app_desktop::ui::{CenterItem, CenterLeaf};
use yq_core::platform::{PlatformError, SpeakerMute};

/// 按叶 id 取声音行的子叶（装配出来的行里三叶永远齐全；缺了就是装配错）。
fn leaf(row: &CenterItem, id: &str) -> CenterLeaf {
    (0..row.children.row_count())
        .map(|index| row.children.row_data(index).expect("叶的行号在界内"))
        .find(|leaf| leaf.id.as_str() == id)
        .unwrap_or_else(|| panic!("声音行没有 {id} 叶"))
}

/// 三个勾与可用位跟着状态走；静音叶的说明只在静音时显示。
#[test]
fn sound_row_reflects_the_three_toggles() {
    // 全关（恢复策略默认开）：行可用、危险位不亮，三叶无一勾。
    let row = sound_row(SoundRowState {
        sound_on: false,
        speaker_muted: false,
        restore_on_end: true,
        peer_audio: true,
        control: true,
    });
    assert_eq!(row.id.as_str(), "sound");
    assert_eq!(row.icon.as_str(), "sound");
    assert_eq!(row.label.as_str(), "声音");
    assert!(row.enabled);
    assert!(!row.danger);
    let sound_on = leaf(&row, "sound-on");
    assert_eq!(sound_on.label.as_str(), "开启声音");
    assert!(sound_on.enabled);
    assert!(!sound_on.checked);
    let mute = leaf(&row, "mute-remote");
    assert_eq!(mute.label.as_str(), "被控端静音远行");
    assert!(mute.enabled);
    assert!(!mute.checked);
    assert_eq!(mute.note.as_str(), "", "说明只在静音时显示");
    let restore = leaf(&row, "restore-sound");
    assert_eq!(restore.label.as_str(), "远程结束后恢复被控端声音设置");
    assert!(restore.enabled);
    assert!(restore.checked, "恢复策略默认开");

    // 全开（恢复策略关）：勾跟着走，静音叶带上说明。
    let row = sound_row(SoundRowState {
        sound_on: true,
        speaker_muted: true,
        restore_on_end: false,
        peer_audio: true,
        control: true,
    });
    assert!(leaf(&row, "sound-on").checked);
    let mute = leaf(&row, "mute-remote");
    assert!(mute.checked);
    assert_eq!(
        mute.note.as_str(),
        "被控端已静音。关闭后恢复被控端声音设置。"
    );
    assert!(!leaf(&row, "restore-sound").checked);
}

/// 对端没宣布 `FEATURE_AUDIO`：整行灰着（内核的启动闸会拒，界面先不给点）。
#[test]
fn sound_row_is_disabled_without_the_peer_flag() {
    let row = sound_row(SoundRowState {
        sound_on: false,
        speaker_muted: false,
        restore_on_end: true,
        peer_audio: false,
        control: true,
    });
    assert!(!row.enabled);
    assert!(!leaf(&row, "sound-on").checked);
    assert!(!leaf(&row, "mute-remote").checked);
}

/// 只读会话仍能收音（声音跟观看权限走，R-2C-3），但静音叶要 CONTROL。
#[test]
fn a_view_only_session_disables_the_mute_leaf() {
    let row = sound_row(SoundRowState {
        sound_on: false,
        speaker_muted: false,
        restore_on_end: true,
        peer_audio: true,
        control: false,
    });
    assert!(row.enabled, "只读会话的声音行本身可用");
    assert!(!leaf(&row, "mute-remote").enabled, "静音要 CONTROL 权限");
    assert!(leaf(&row, "sound-on").enabled);
    assert!(leaf(&row, "restore-sound").enabled);
}

/// 假静音设备：记下每一次调用（MuteGuard 的调用序列直接断言）。调用日志
/// 用 `RefCell`：trait 的 `get_muted` 拿 `&self`，只能内部可变。
struct FakeMute {
    muted: bool,
    calls: RefCell<Vec<String>>,
}

impl FakeMute {
    fn new(muted: bool) -> Self {
        Self {
            muted,
            calls: RefCell::new(Vec::new()),
        }
    }

    fn muted(&self) -> bool {
        self.muted
    }

    fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }
}

impl SpeakerMute for FakeMute {
    fn get_muted(&self) -> Result<bool, PlatformError> {
        self.calls.borrow_mut().push("get".into());
        Ok(self.muted)
    }

    fn set_muted(&mut self, muted: bool) -> Result<(), PlatformError> {
        self.calls.borrow_mut().push(format!("set({muted})"));
        self.muted = muted;
        Ok(())
    }
}

/// 会话收尾还原原值：`set(true)` 后作用域结束（= 收尾的 `Drop`）把 arm 时
/// 记下的原值还原；`restore_on_end=false` 或从未改过设备时，收尾不动设备；
/// 显式 `restore()` 落过一次后 `Drop` 不再重复写。设备的状态断言都在守卫
/// 的借用之外（守卫攥着 `&mut device`），调用的序列由日志断言。
#[test]
fn the_session_end_restores_the_original_mute() {
    // 原值是"未静音"：arm 记 false，set(true) 静音（日志里的 set(true)），
    // 收尾还原成 false。
    let mut device = FakeMute::new(false);
    {
        let mut guard = MuteGuard::arm(&mut device).expect("arm 记原值");
        guard.set(true, true).expect("set 静音");
    }
    assert!(!device.muted(), "会话收尾（Drop）还原了原值");
    assert_eq!(device.calls(), ["get", "set(true)", "set(false)"]);

    // restore_on_end=false：收尾不动（用户要远行后保持静音）。
    let mut device = FakeMute::new(false);
    {
        let mut guard = MuteGuard::arm(&mut device).expect("arm 记原值");
        guard.set(true, false).expect("set 静音");
    }
    assert!(device.muted(), "restore_on_end=false 时收尾不还原");
    assert_eq!(device.calls(), ["get", "set(true)"]);

    // 从未改过（只 arm）：Drop 不碰设备。
    let mut device = FakeMute::new(true);
    {
        let _guard = MuteGuard::arm(&mut device).expect("arm 记原值");
    }
    assert!(device.muted(), "从未改过设备时 Drop 不动它");
    assert_eq!(device.calls(), ["get"]);

    // 显式 restore 之后 Drop 不再重复写设备（restore 只落一次）。
    let mut device = FakeMute::new(false);
    {
        let mut guard = MuteGuard::arm(&mut device).expect("arm 记原值");
        guard.set(true, true).expect("set 静音");
        guard.restore().expect("显式还原");
    }
    assert!(!device.muted());
    assert_eq!(device.calls(), ["get", "set(true)", "set(false)"]);
}
