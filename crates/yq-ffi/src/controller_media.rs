//! Windows video-receiver and audio-playback helpers extracted from
//! `controller_host.rs` to keep every crate module comfortably below the
//! 2,000-line ceiling.

#![cfg(windows)]

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use yq_core::audio::opus::OpusCodec;
use yq_core::audio::recv::{AudioReceiverHandle, run_audio_receiver};
use yq_core::clock::monotonic_ns;
use yq_core::media::recv::{
    ReceiverConfig, ReceiverHandle, ReceiverSnapshot, run_playback_receiver,
};
use yq_core::platform::{CodedFrame, Decoder, PlatformError, Presenter, VideoTexture};
use yq_core::protocol::{AudioFormat, Codec, ControlMessage, FEATURE_AUDIO};
use yq_core::transport::controller::ControllerSession;
use yq_platform_windows::audio_playback::WasapiSink;
use yq_platform_windows::flutter_present::FlutterDxgiPresenter;
use yq_platform_windows::gpu::Gpu;
use yq_platform_windows::media::controller_decoder_for;

use crate::connection_trace::{FailureReason, MediaObserver, Stage};
use crate::state::AppState;
use crate::video_surface::VideoSurfaceBridge;

const TEARDOWN_BOUND: Duration = Duration::from_secs(3);
const AUDIO_REPLY_BOUND: Duration = Duration::from_secs(2);

pub(crate) type StartedAudioReceiver = (
    AudioReceiverHandle,
    watch::Sender<bool>,
    watch::Sender<Option<u64>>,
);

#[allow(clippy::too_many_arguments)]
pub(crate) async fn rebuild_windows_receiver(
    gpu: &Gpu,
    session: &Arc<ControllerSession>,
    state: &Arc<AppState>,
    codec: Codec,
    width: u16,
    height: u16,
    receiver: &mut Option<ReceiverHandle>,
    snapshot_rx: &mut Option<watch::Receiver<ReceiverSnapshot>>,
) {
    if let Some(old) = receiver.take() {
        old.stop();
        let _ = tokio::time::timeout(TEARDOWN_BOUND, old.join()).await;
    }
    *snapshot_rx = None;
    match build_windows_receiver(gpu, session, state, codec, width, height) {
        Ok(new_recv) => {
            *snapshot_rx = Some(new_recv.snapshot.clone());
            *receiver = Some(new_recv);
        }
        Err(err) => {
            state.trace_event(Stage::Unavailable, None, Some(FailureReason::DecodeFailed));
            tracing::warn!(error = %err, width, height, ?codec, "重建主控端视频解码管线失败");
        }
    }
}

struct BoxedDecoder(Box<dyn Decoder>, Option<MediaObserver>);

struct ObservedPresenter(FlutterDxgiPresenter, Option<MediaObserver>);

impl Presenter for ObservedPresenter {
    fn present(&mut self, texture: &VideoTexture) -> Result<u64, PlatformError> {
        let submitted = self.0.present(texture)?;
        if let Some(observer) = self.1.take() {
            observer.record(Stage::FirstFrame, None);
        }
        Ok(submitted)
    }

    fn take_rendered(&mut self) -> Option<(u64, u64)> {
        self.0.take_rendered()
    }
}

impl Decoder for BoxedDecoder {
    fn decode(&mut self, frame: &CodedFrame) -> Result<Option<VideoTexture>, PlatformError> {
        self.0.decode(frame).inspect_err(|_| {
            if let Some(observer) = self.1.take() {
                observer.record(Stage::Unavailable, Some(FailureReason::DecodeFailed));
            }
        })
    }
}

pub(crate) fn build_windows_receiver(
    gpu: &Gpu,
    session: &Arc<ControllerSession>,
    state: &Arc<AppState>,
    codec: Codec,
    width: u16,
    height: u16,
) -> Result<ReceiverHandle, String> {
    tracing::info!(?codec, width, height, "启动主控端视频解码管线");
    let decoder = controller_decoder_for(gpu, codec, width, height).map_err(|e| e.to_string())?;
    let pool = VideoSurfaceBridge::global().pool();
    let presenter = FlutterDxgiPresenter::new(gpu, pool, u32::from(width), u32::from(height))
        .map_err(|e| e.to_string())?;
    run_playback_receiver(
        Arc::clone(session),
        BoxedDecoder(decoder, Some(MediaObserver::new(state))),
        ObservedPresenter(presenter, Some(MediaObserver::new(state))),
        ReceiverConfig {
            expected_codec: Some(codec),
            ..ReceiverConfig::default()
        },
    )
    .map_err(|e| e.to_string())
}

pub(crate) async fn teardown_windows_session(
    receiver: &mut Option<ReceiverHandle>,
    audio_handle: &mut Option<(AudioReceiverHandle, watch::Sender<bool>)>,
) {
    if let Some((handle, _tx)) = audio_handle.take() {
        handle.stop();
        let _ = tokio::time::timeout(TEARDOWN_BOUND, handle.join()).await;
    }
    if let Some(recv) = receiver.take() {
        recv.stop();
        let _ = tokio::time::timeout(TEARDOWN_BOUND, recv.join()).await;
    }
}

pub(crate) async fn handle_audio_toggle_windows(
    session: &Arc<ControllerSession>,
    enabled: bool,
    audio_handle: &mut Option<(AudioReceiverHandle, watch::Sender<bool>)>,
    audio_lat_tx: &mut Option<watch::Sender<Option<u64>>>,
    state: &Arc<AppState>,
) {
    if !enabled {
        let _ = session
            .send_control(ControlMessage::AudioRequest { on: false })
            .await;
        if let Some((handle, _tx)) = audio_handle.take() {
            handle.stop();
            let _ = tokio::time::timeout(TEARDOWN_BOUND, handle.join()).await;
        }
        *audio_lat_tx = None;
        state.update(|s| s.session.audio_on = false);
        return;
    }

    if !session.peer_features().has(FEATURE_AUDIO) {
        state.update(|s| s.session.notice = "对端不支持声音传输".to_owned());
        return;
    }
    if audio_handle.is_some() {
        state.update(|s| s.session.audio_on = true);
        return;
    }

    let mut ctrl = session.subscribe_control();
    if session
        .send_control(ControlMessage::AudioRequest { on: true })
        .await
        .is_err()
    {
        return;
    }
    let reply = tokio::time::timeout(AUDIO_REPLY_BOUND, async {
        loop {
            match ctrl.recv().await {
                Ok(ControlMessage::AudioStarted { format }) => return Ok(format),
                Ok(ControlMessage::AudioRefused { reason }) => return Err(reason),
                Ok(_) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => return Err("会话已结束".to_owned()),
            }
        }
    })
    .await;

    match reply {
        Ok(Ok(format)) => match start_audio_receiver_windows(session, format) {
            Ok((handle, en_tx, lat_tx)) => {
                *audio_handle = Some((handle, en_tx));
                *audio_lat_tx = Some(lat_tx);
                state.update(|s| s.session.audio_on = true);
            }
            Err(err) => {
                let _ = session
                    .send_control(ControlMessage::AudioRequest { on: false })
                    .await;
                state.update(|s| {
                    s.session.audio_on = false;
                    s.session.notice = format!("本地音频播放启动失败：{err}");
                });
            }
        },
        Ok(Err(reason)) => {
            state.update(|s| {
                s.session.audio_on = false;
                s.session.notice = format!("开启声音失败：{reason}");
            });
        }
        Err(_) => {
            state.update(|s| {
                s.session.audio_on = false;
                s.session.notice = "被控端未回应声音请求".to_owned();
            });
        }
    }
}

fn start_audio_receiver_windows(
    session: &Arc<ControllerSession>,
    format: AudioFormat,
) -> Result<StartedAudioReceiver, String> {
    let sink = WasapiSink::new().map_err(|e| e.to_string())?;
    let codec = OpusCodec::new(format, 64_000).map_err(|e| e.to_string())?;
    let (en_tx, en_rx) = watch::channel(true);
    let (lat_tx, lat_rx) = watch::channel(None);
    let handle = run_audio_receiver(
        Arc::clone(session),
        codec,
        Box::new(sink),
        en_rx,
        lat_rx,
        monotonic_ns,
    )
    .map_err(|e| e.to_string())?;
    Ok((handle, en_tx, lat_tx))
}
