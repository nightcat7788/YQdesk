//! Controlled-side audio control and speaker mute guard.

use super::*;

pub(super) const AUDIO_WIRE_FORMAT: AudioFormat = AudioFormat {
    sample_rate: 48_000,
    channels: 2,
    frame_ms: 20,
    codec: AUDIO_CODEC_OPUS,
};

/// Opus bitrate: 64 kbps starting point (96 kbps is the ceiling).
pub(super) const AUDIO_BITRATE_BPS: u32 = 64_000;

/// 静音的状态机（纯结构，测试直接打它）：[`MuteGuard::arm`] 记下原值，
/// [`MuteGuard::set`] 按请求翻动设备并记下收尾策略，[`MuteGuard::restore`]
/// 按 `restore_on_end` 还原——策略为假或从未改过设备时不动。收尾（含
/// panic/取消路径）由 `Drop` 兜底。
pub struct MuteGuard<'m> {
    device: &'m mut dyn SpeakerMute,
    original: Option<bool>,
    restore: bool,
    changed: bool,
}

impl<'m> MuteGuard<'m> {
    /// 记下原值（首次静音前调用）。
    pub fn arm(device: &'m mut dyn SpeakerMute) -> Result<Self, PlatformError> {
        let original = device.get_muted()?;
        Ok(Self {
            device,
            original: Some(original),
            restore: true,
            changed: false,
        })
    }

    /// 翻动设备的静音并记下收尾策略。
    pub fn set(&mut self, muted: bool, restore_on_end: bool) -> Result<(), PlatformError> {
        let outcome = self.device.set_muted(muted);
        self.restore = restore_on_end;
        self.changed = true;
        outcome
    }

    /// 按 `restore_on_end` 还原；没改过设备或策略为假时不动。
    pub fn restore(&mut self) -> Result<(), PlatformError> {
        if !self.restore || !self.changed {
            return Ok(());
        }
        match self.original.take() {
            Some(original) => {
                self.changed = false;
                self.device.set_muted(original)
            }
            None => Ok(()),
        }
    }
}

impl Drop for MuteGuard<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            tracing::warn!(error = %error, "静音还原失败");
        }
    }
}

/// 一条会话的音频控制块。
pub(super) async fn run_audio_control(
    session: Arc<ControlledSession>,
    granted_control: bool,
    mut shutdown: watch::Receiver<bool>,
) -> u64 {
    let mut control = session.subscribe_control();
    let mut sender: Option<(AudioSenderHandle, watch::Sender<bool>, AudioFormat)> = None;
    let mut refused: u64 = 0;
    let mut mute_device = match EndpointMute::new() {
        Ok(device) => Some(device),
        Err(error) => {
            tracing::warn!(error = %error, "音频端点拿不到：静音请求将被拒绝");
            None
        }
    };
    let mut mute_guard: Option<MuteGuard<'_>> = None;
    let mute_missing = mute_device.is_none();
    if let Some(device) = mute_device.as_mut() {
        match MuteGuard::arm(device) {
            Ok(guard) => mute_guard = Some(guard),
            Err(error) => {
                tracing::warn!(error = %error, "静音原值读不出来：静音请求将被拒绝");
            }
        }
    }

    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            message = control.recv() => match message {
                Ok(ControlMessage::AudioRequest { on }) => {
                    let live = sender.as_ref().map(|(_, _, format)| *format);
                    match audio_request_decision(live, on) {
                        AudioDecision::Start => audio_start(&session, &mut sender).await,
                        AudioDecision::ReAnswer(format) => {
                            tracing::info!("音频已在放：重发 AudioStarted 回执");
                            audio_reply(&session, ControlMessage::AudioStarted { format }).await;
                        }
                        AudioDecision::Stop => audio_stop(&mut sender).await,
                        AudioDecision::Ignore => {}
                    }
                }
                Ok(ControlMessage::SetSpeakerMute { muted, restore_on_end }) => {
                    if !granted_control {
                        refused += 1;
                        tracing::warn!(refused, "只读会话拒绝 SetSpeakerMute");
                        continue;
                    }
                    match mute_guard.as_mut() {
                        Some(guard) => {
                            if let Err(error) = guard.set(muted, restore_on_end) {
                                tracing::warn!(error = %error, muted, "静音没有落上");
                            }
                        }
                        None => {
                            refused += 1;
                            let why = if mute_missing {
                                "没有可用的音频端点：静音请求被拒绝"
                            } else {
                                "静音原值读不出来：静音请求被拒绝"
                            };
                            tracing::warn!(refused, muted, "{why}");
                        }
                    }
                }
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "控制消息落后了，音频的开关可能不是最新值");
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },
        }
    }

    audio_stop(&mut sender).await;
    if let Some(guard) = mute_guard.as_mut()
        && let Err(error) = guard.restore()
    {
        tracing::warn!(error = %error, "静音还原失败");
    }
    refused
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AudioDecision {
    Start,
    ReAnswer(AudioFormat),
    Stop,
    Ignore,
}

pub(super) fn audio_request_decision(live: Option<AudioFormat>, on: bool) -> AudioDecision {
    match (live, on) {
        (None, true) => AudioDecision::Start,
        (Some(format), true) => AudioDecision::ReAnswer(format),
        (Some(_), false) => AudioDecision::Stop,
        (None, false) => AudioDecision::Ignore,
    }
}

async fn audio_start(
    session: &Arc<ControlledSession>,
    sender: &mut Option<(AudioSenderHandle, watch::Sender<bool>, AudioFormat)>,
) {
    if sender.is_some() {
        tracing::debug!("音频已在放：忽略重复的开启请求");
        return;
    }
    if !session.peer_features().has(FEATURE_AUDIO) {
        audio_reply(
            session,
            ControlMessage::AudioRefused {
                reason: "主控端未宣布音频特性".into(),
            },
        )
        .await;
        return;
    }
    let capture = match LoopbackCapture::new() {
        Ok(capture) => capture,
        Err(error) => {
            tracing::warn!(error = %error, "回环采集打不开");
            audio_reply(
                session,
                ControlMessage::AudioRefused {
                    reason: "音频设备不可用".into(),
                },
            )
            .await;
            return;
        }
    };
    let codec = match OpusCodec::new(AUDIO_WIRE_FORMAT, AUDIO_BITRATE_BPS) {
        Ok(codec) => codec,
        Err(error) => {
            tracing::warn!(error = %error, "Opus 编解码器建不起来");
            audio_reply(
                session,
                ControlMessage::AudioRefused {
                    reason: "音频设备不可用".into(),
                },
            )
            .await;
            return;
        }
    };
    let format = codec.format();
    let (enabled_tx, enabled_rx) = watch::channel(true);
    match run_audio_sender(Arc::clone(session), capture, codec, enabled_rx) {
        Ok(handle) => {
            *sender = Some((handle, enabled_tx, format));
            tracing::info!(format = ?format, "音频发送端已起");
            audio_reply(session, ControlMessage::AudioStarted { format }).await;
        }
        Err(_) => {
            audio_reply(
                session,
                ControlMessage::AudioRefused {
                    reason: "音频发送端无法启动".into(),
                },
            )
            .await;
        }
    }
}

async fn audio_stop(sender: &mut Option<(AudioSenderHandle, watch::Sender<bool>, AudioFormat)>) {
    let Some((handle, _enabled, _format)) = sender.take() else {
        return;
    };
    handle.stop();
    match tokio::time::timeout(PIPELINE_JOIN_BOUND, handle.join()).await {
        Ok(Ok(_)) => {}
        Ok(Err(reason)) => tracing::warn!(reason = %reason, "音频发送端以错误结束"),
        Err(_) => tracing::warn!(
            "音频发送端没有在 {} s 内停下",
            PIPELINE_JOIN_BOUND.as_secs()
        ),
    }
}

async fn audio_reply(session: &Arc<ControlledSession>, message: ControlMessage) {
    if let Err(error) = session.send_control(message).await {
        tracing::warn!(error = %error, "音频回执没有送到主控端");
    }
}
