//! 声音的会话接线（主控端）：「开启声音」→ `AudioRequest` → `AudioStarted`
//! → `run_audio_receiver`，静音/恢复 → `SetSpeakerMute`，以及
//! glass-to-glass 估值的搬运与换手。勾选状态在 [`crate::controller`] 的三
//! 个 watch 里（`center_items` 经 `SOUND_W` 读）；这里的任务是它们的执行
//! 端。评审（Task 10，R-1）：从 `controller.rs` 原样搬出——`controller.rs`
//! 超过单文件 2000 行的硬上限，这里是纯搬运，签名与行为零改动。
//!
//! 收尾纪律：会话结束或窗口关闭时 stop + join 接收端（发送端停了之后，接收
//! 端的缓冲会把每个过端的槽都当 `Missing` 填充数下去，所以关要及时）。

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use yq_core::audio::opus::OpusCodec;
use yq_core::audio::recv::{AudioReceiverHandle, run_audio_receiver};
use yq_core::clock::monotonic_ns;
use yq_core::media::recv::ReceiverSnapshot;
use yq_core::protocol::{AudioFormat, ControlMessage, FEATURE_AUDIO};
use yq_core::transport::controller::ControllerSession;
use yq_platform_windows::audio_playback::WasapiSink;

use crate::controller::{SoundLeaf, TEARDOWN_BOUND, refresh_center_rows};
use crate::ui::StreamWindowHandle;

/// Opus 码率：R-2C-6，64 kbps 起步（96 kbps 是上限，不是起步值）。接收端
/// 只解码，码率只进编码器参数；线格式在 `AudioStarted` 里由被控端带来。
const AUDIO_BITRATE_BPS: u32 = 64_000;
/// 等被控端声音回执的上界（brief：2 s，超时回退并提示）。
const AUDIO_REPLY_BOUND: Duration = Duration::from_secs(2);

// ===== 2C：声音的会话接线 =====

/// 声音接线的执行端：界面投来的叶动作 → 协议消息与声音接收端的启停。勾选
/// 状态在三个 watch 里（center_items 经 SOUND_W 读），变化后请求一次重排。
/// 收尾（会话结束或窗口关闭）：stop + join 接收端——发送端停了之后，接收
/// 端的缓冲会把每个过端的槽都当 `Missing` 填充数下去（Task 6 的收尾提醒），
/// 所以关要及时。音频计数器的含义是基准（Task 11）的事，不上界面。
// 签名是任务定的：参数表超过 clippy 的默认上限（Task 8 的门禁日志已记
// 过一次失败但误报了 exit=0；与 flow 的同一处理）。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_sound(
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
    // Drain stale broadcast backlog accumulated while idle (clipboard/display
    // traffic) so we neither trip RecvError::Lagged nor read an old reply.
    while matches!(
        control.try_recv(),
        Ok(_) | Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_))
    ) {}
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
                    let _ = session
                        .send_control(ControlMessage::AudioRequest { on: false })
                        .await;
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
    let mut snapshot_open = true;
    loop {
        if snapshot_open {
            let glass_to_glass = snapshot.borrow_and_update().glass_to_glass_p50_ns;
            if video_latency.send(glass_to_glass).is_err() {
                return; // 声音接收端没了
            }
        }
        tokio::select! {
            // 换手：新接收端的快照接管，回到循环顶喂它的现值。
            swapped = swaps.recv() => match swapped {
                Some(new_snapshot) => {
                    snapshot = new_snapshot;
                    snapshot_open = true;
                }
                None => return, // swap 通道关了：会话在收尾
            },
            // 换显示器时 drive_receiver 先拆旧接收端再建新接收端：旧快照关闭
            // 不能退出搬运任务，暂停监听直到 swaps 送来新快照（或 swaps 关闭）。
            changed = snapshot.changed(), if snapshot_open => {
                if changed.is_err() {
                    snapshot_open = false;
                }
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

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

    #[tokio::test]
    async fn forwarder_survives_old_receiver_drop_before_new_snapshot_arrives() {
        let snapshot = |ns: Option<u64>| ReceiverSnapshot {
            glass_to_glass_p50_ns: ns,
            ..ReceiverSnapshot::default()
        };
        let (first_tx, first_rx) = watch::channel(snapshot(Some(40_000_000)));
        let (swap_tx, swap_rx) = tokio::sync::mpsc::unbounded_channel();
        let (latency_tx, mut latency_rx) = watch::channel(None);
        let task = tokio::spawn(forward_glass_to_glass(first_rx, swap_rx, latency_tx));

        latency_rx.changed().await.unwrap();
        assert_eq!(*latency_rx.borrow_and_update(), Some(40_000_000));

        // Simulate display switch: old receiver tears down BEFORE new one builds.
        drop(first_tx);
        tokio::time::sleep(Duration::from_millis(20)).await;
        let (second_tx, second_rx) = watch::channel(snapshot(Some(25_000_000)));
        swap_tx
            .send(second_rx)
            .expect("forwarder must still be alive");
        tokio::time::timeout(Duration::from_secs(1), latency_rx.changed())
            .await
            .expect("new snapshot must flow after old receiver dropped")
            .unwrap();
        assert_eq!(*latency_rx.borrow_and_update(), Some(25_000_000));

        drop(second_tx);
        drop(swap_tx);
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
    }
}
