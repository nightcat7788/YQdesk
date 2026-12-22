//! The real display switch over loopback: the controlled side stops its send
//! pipeline, rebuilds capture + encoder for the chosen display and restarts
//! from seq 0 with the first frame a keyframe (R-2C-5); the receiver re-syncs
//! from its startup state and the picture returns.
//!
//! Needs an unlocked desktop session with a real display adapter — and to be
//! meaningful as a *switch*, a second display. On a single-display machine
//! the run below exercises the same full rebuild path 0 -> 0 (the path
//! Review Focus 5 pins: the sequence restarts, the receiver starts
//! `awaiting_keyframe` again and the keyframe feeds it), but it still
//! captures the user's real desktop. It is therefore `#[ignore]`d and never
//! run by the build lane on the user's machine — never pass `--ignored`.

use std::sync::Arc;
use std::time::Duration;

use yq_core::media::recv::{ReceiverConfig, ReceiverHandle, run_receiver};
use yq_core::media::send::{SenderConfig, run_sender};
use yq_core::protocol::Codec;
use yq_core::testutil::{FakePresenter, connected_pair, settle_clock};
use yq_platform_windows::gpu::pick_render_gpu;
use yq_platform_windows::media::{controlled_media, controller_decoder, enumerate_displays};

/// 0→0（有多台显示器时切到第二台）：真停旧发送管线、真重建（新
/// `DxgiCapture`）、`run_sender` 重来；断言切换后画面回来（接收端在切换
/// 的空窗后又收到关键帧并继续出帧）。
#[tokio::test]
#[ignore = "需要桌面会话和显卡（真切换还要第二台显示器才有意义；单屏机器跑 0→0 的全重建路径）"]
async fn the_switch_rebuilds_the_pipeline_and_the_picture_returns() {
    let (remote, session) = connected_pair().await;
    settle_clock(&session).await;

    // 清单：EnumOutputs 序，display_id 的定义序（0→0 也走全重建路径）。
    let gpu = pick_render_gpu().unwrap();
    let displays = enumerate_displays(&gpu).unwrap();
    assert!(!displays.is_empty(), "没有 desktop-attached 的输出可切");
    let target = if displays.len() > 1 { 1 } else { 0 };
    let entry = displays
        .iter()
        .find(|display| display.entry.info.display_id == target)
        .unwrap();
    let (width, height) = (entry.entry.info.width, entry.entry.info.height);

    // 被控端：真实抓屏 + 硬件编码（与产品路径同一构建）。会话句柄克隆一份
    // 给切换后的重启（run_sender 按值拿 Arc）。
    let media = controlled_media(Codec::H264, width, height, 8000, 120, target, false).unwrap();
    let remote_for_restart = Arc::clone(&remote);
    let sender = run_sender(
        remote,
        media.capture,
        media.encoder,
        SenderConfig::default(),
    )
    .unwrap();

    // 主控端：硬件解码 + 零延迟假呈现器。
    let (_gpu, decoder) = controller_decoder(Codec::H264, width, height).unwrap();
    let receiver = run_receiver(
        session,
        decoder,
        FakePresenter::default(),
        ReceiverConfig::default(),
    )
    .unwrap();

    // 先收到一批帧。
    let before = wait_presented_beyond(&receiver, 0, 10).await;
    assert!(before > 0, "切换前接收端没有出过帧");

    // 切换（R-2C-5 全重建）：停旧（stop + 有界 join）→ controlled_media
    // 重建（新 DxgiCapture）→ run_sender 重来（seq 0、第 0 帧关键帧）。
    sender.stop();
    tokio::time::timeout(Duration::from_secs(5), sender.join())
        .await
        .expect("旧发送管线有界停下")
        .expect("旧发送管线干净收场");
    let media = controlled_media(Codec::H264, width, height, 8000, 120, target, false).unwrap();
    let sender = run_sender(
        remote_for_restart,
        media.capture,
        media.encoder,
        SenderConfig::default(),
    )
    .unwrap();

    // 画面回来：切换后又收到新的关键帧并出帧。
    let after = wait_presented_beyond(&receiver, before, 10).await;
    assert!(
        after > before,
        "切换后画面没有回来（presented 停在 {after}）"
    );

    sender.stop();
    tokio::time::timeout(Duration::from_secs(5), sender.join())
        .await
        .expect("新发送管线有界停下")
        .expect("新发送管线干净收场");
}

/// 等接收端的 presented 越过 `beyond`（带上界，不无限等）。
async fn wait_presented_beyond(receiver: &ReceiverHandle, beyond: u64, seconds: u64) -> u64 {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
    loop {
        let presented = receiver.snapshot.borrow().presented;
        if presented > beyond {
            return presented;
        }
        if tokio::time::Instant::now() >= deadline {
            return presented;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
