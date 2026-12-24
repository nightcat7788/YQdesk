//! Controlled-side display inventory and switching logic.

use super::*;

pub(super) const SWITCH_BUILD_BOUND: Duration = Duration::from_secs(10);

/// 在途媒体构建任务（一轮 spawn_blocking）：等待连接期间预建捕获与编码器，
/// 任何退出路径经 Drop 中止。
pub(super) struct PendingBuild(Option<JoinHandle<Result<ControlledMedia, PlatformError>>>);

impl Drop for PendingBuild {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

impl PendingBuild {
    pub(super) fn empty() -> Self {
        Self(None)
    }

    pub(super) fn start(&mut self, opts: &ControlledOpts) {
        if self.0.is_none() {
            let (width, height, bitrate_kbps, display) =
                (opts.width, opts.height, opts.bitrate_kbps, opts.display);
            self.0 = Some(tokio::task::spawn_blocking(move || {
                controlled_media(
                    Codec::H264,
                    width,
                    height,
                    bitrate_kbps,
                    120,
                    display,
                    false,
                )
            }));
        }
    }

    pub(super) fn take(&mut self) -> Option<JoinHandle<Result<ControlledMedia, PlatformError>>> {
        self.0.take()
    }
}

pub(super) async fn display_inventory(
    gpu: &Gpu,
) -> Vec<yq_platform_windows::media::DesktopDisplay> {
    let gpu = gpu.clone();
    let task = tokio::task::spawn_blocking(move || enumerate_displays(&gpu));
    match tokio::time::timeout(SWITCH_BUILD_BOUND, task).await {
        Ok(Ok(Ok(displays))) => {
            tracing::info!(count = displays.len(), "显示器清单已枚举");
            displays
        }
        Ok(Ok(Err(error))) => {
            tracing::warn!(error = %error, "显示器枚举失败：清单按空发");
            Vec::new()
        }
        Ok(Err(error)) => {
            tracing::warn!(error = %error, "显示器枚举任务失败：清单按空发");
            Vec::new()
        }
        Err(_) => {
            tracing::warn!(
                "显示器枚举没有在 {} s 内完成：清单按空发",
                SWITCH_BUILD_BOUND.as_secs()
            );
            Vec::new()
        }
    }
}

pub(super) fn switch_target(
    display_id: u8,
    displays: &[DisplayEntry],
) -> Result<(u8, u16, u16), String> {
    let found = displays
        .iter()
        .find(|display| display.info.display_id == display_id);
    match found {
        Some(display) => Ok((
            display.info.display_id,
            display.info.width,
            display.info.height,
        )),
        None => Err(format!(
            "显示器 {display_id} 不在清单内（清单共 {} 台）",
            displays.len()
        )),
    }
}

pub(super) fn display_rect(display_id: u8, displays: &[DisplayEntry]) -> Option<DisplayRect> {
    displays
        .iter()
        .find(|display| display.info.display_id == display_id)
        .map(|display| DisplayRect {
            x: display.x,
            y: display.y,
            width: i32::from(display.info.width),
            height: i32::from(display.info.height),
        })
}

pub(super) fn desktop_bounds(displays: &[DisplayEntry]) -> Option<DisplayRect> {
    let first = displays.first()?;
    let mut left = first.x;
    let mut top = first.y;
    let mut right = first.x + i32::from(first.info.width);
    let mut bottom = first.y + i32::from(first.info.height);
    for display in displays.iter().skip(1) {
        let width = i32::from(display.info.width);
        let height = i32::from(display.info.height);
        left = left.min(display.x);
        top = top.min(display.y);
        right = right.max(display.x + width);
        bottom = bottom.max(display.y + height);
    }
    Some(DisplayRect {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    })
}

pub(super) fn injector_desktop_bounds(entries: &[DisplayEntry]) -> Option<DisplayRect> {
    virtual_desktop_bounds().or_else(|| desktop_bounds(entries))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn switch_display(
    session: &Arc<ControlledSession>,
    sender: &mut Option<SenderHandle>,
    snapshot: &mut watch::Receiver<SenderSnapshot>,
    opts: &ControlledOpts,
    displays: &[DisplayEntry],
    display_map: &DisplayMap,
    current_display: &mut u8,
    display_id: u8,
) {
    if !session.peer_features().has(FEATURE_MULTI_DISPLAY) {
        tracing::warn!(
            display_id,
            "主控端没有宣布 FEATURE_MULTI_DISPLAY：拒绝 SelectDisplay"
        );
        return;
    }
    let (target, width, height) = match switch_target(display_id, displays) {
        Ok(target) => target,
        Err(reason) => {
            tracing::warn!(reason = %reason, "SelectDisplay 的目标校验失败");
            return;
        }
    };
    if target == *current_display && sender.is_some() {
        tracing::debug!(
            display = target,
            "SelectDisplay 目标已是当前显示器：跳过重建"
        );
        return;
    }
    tracing::info!(display = target, "切换显示器：停旧视频发送管线");

    if let Some(old) = sender.take() {
        old.stop();
        match tokio::time::timeout(PIPELINE_JOIN_BOUND, old.join()).await {
            Ok(Ok(())) => {}
            Ok(Err(reason)) => tracing::warn!(reason = %reason, "旧发送管线以错误结束"),
            Err(_) => tracing::warn!(
                "旧发送管线没有在 {} s 内停下",
                PIPELINE_JOIN_BOUND.as_secs()
            ),
        }
    }

    let (build_width, build_height, build_bitrate, build_display) =
        (width, height, opts.bitrate_kbps, target);
    let build = tokio::task::spawn_blocking(move || {
        controlled_media(
            Codec::H264,
            build_width,
            build_height,
            build_bitrate,
            120,
            build_display,
            false,
        )
    });
    let media = match tokio::time::timeout(SWITCH_BUILD_BOUND, build).await {
        Ok(Ok(Ok(media))) => media,
        Ok(Ok(Err(error))) => {
            tracing::warn!(error = %error, display = target, "重建捕获与编码器失败");
            return;
        }
        Ok(Err(error)) => {
            tracing::warn!(error = %error, display = target, "重建任务失败");
            return;
        }
        Err(_) => {
            tracing::warn!(
                display = target,
                "重建没有在 {} s 内完成",
                SWITCH_BUILD_BOUND.as_secs()
            );
            return;
        }
    };

    let new_sender = match run_sender(
        Arc::clone(session),
        media.capture,
        media.encoder,
        SenderConfig {
            codec: Codec::H264,
            bitrate_kbps: opts.bitrate_kbps,
            keyframe_interval: 120,
            max_fps: 0,
            adapt: yq_core::media::send::AdaptMode::Off,
            rebuild_shrinks_frames: true,
            intra_refresh: false,
            fec: yq_core::media::fec::FecConfig::default(),
        },
    ) {
        Ok(handle) => handle,
        Err(error) => {
            tracing::warn!(error = %error, display = target, "重建的发送管线起不来");
            return;
        }
    };
    *snapshot = new_sender.snapshot.clone();
    *sender = Some(new_sender);
    *current_display = target;
    match (
        display_rect(target, displays),
        injector_desktop_bounds(displays),
    ) {
        (Some(rect), Some(desktop)) => display_map.set(rect, desktop),
        _ => tracing::warn!(display = target, "切换后的注入器映射没有换成：清单缺数据"),
    }
    tracing::info!(display = target, width, height, "已切换到所选显示器");

    if let Err(error) = session
        .send_control(ControlMessage::DisplaySwitched {
            display_id: target,
            width,
            height,
        })
        .await
    {
        tracing::warn!(error = %error, "DisplaySwitched 没有送到主控端");
    }
}
