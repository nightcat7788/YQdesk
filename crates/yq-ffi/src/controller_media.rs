//! Shared desktop receiver lifecycle and Windows-specific video/audio helpers.

#[cfg(any(windows, test))]
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
#[cfg(windows)]
use yq_core::audio::opus::OpusCodec;
use yq_core::audio::recv::AudioReceiverHandle;
#[cfg(windows)]
use yq_core::audio::recv::run_audio_receiver;
use yq_core::clock::monotonic_ns;
use yq_core::media::recv::ReceiverHandle;
#[cfg(any(windows, test))]
use yq_core::media::recv::{ReceiverConfig, run_playback_receiver};
#[cfg(windows)]
use yq_core::platform::{CodedFrame, Decoder, PlatformError, Presenter, VideoTexture};
use yq_core::protocol::ControlMessage;
#[cfg(windows)]
use yq_core::protocol::{AudioFormat, Codec, FEATURE_AUDIO};
use yq_core::transport::controller::ControllerSession;
#[cfg(windows)]
use yq_platform_windows::audio_playback::WasapiSink;
#[cfg(windows)]
use yq_platform_windows::flutter_present::FlutterDxgiPresenter;
#[cfg(windows)]
use yq_platform_windows::gpu::Gpu;
#[cfg(windows)]
use yq_platform_windows::media::controller_decoder_for;

#[cfg(windows)]
use crate::connection_trace::MediaObserver;
use crate::connection_trace::{FailureReason, Stage};
use crate::input_sink::LiveInputSink;
use crate::state::{AppState, FrameStats, SessionSnapshot};
use crate::video_surface::VideoSurfaceBridge;

const TEARDOWN_BOUND: Duration = Duration::from_secs(3);
#[cfg(windows)]
const AUDIO_REPLY_BOUND: Duration = Duration::from_secs(2);

#[cfg(windows)]
pub(crate) type StartedAudioReceiver = (
    AudioReceiverHandle,
    watch::Sender<bool>,
    watch::Sender<Option<u64>>,
);

const RETRY_NOTICE: &str = "正在恢复画面…";
const FAILURE_NOTICE: &str = "画面恢复失败，请重试画面或重新连接。";
pub(crate) const SWITCH_TIMEOUT: &str = "切屏未确认，请重试画面或重新连接。";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FollowRecovery {
    KeepQueuedIdr,
    RestartSender,
}

/// Hold input independently of video size while a new screen is being
/// negotiated. A timeout can offer recovery, but cannot release input.
#[derive(Default)]
pub(crate) struct DisplayWait {
    selected: Option<u8>,
    virtual_requests: u32,
    follow_display: Option<u8>,
    follow_switched: bool,
    follow_retry_at: Option<u64>,
    last_follow_id: u64,
    deadline: u64,
}

impl DisplayWait {
    pub(crate) fn select(&mut self, id: u8, now: u64) {
        self.follow_display = None;
        self.follow_retry_at = None;
        self.selected = Some(id);
        self.deadline = now.saturating_add(5_000_000_000);
    }

    pub(crate) fn resize(&mut self, now: u64) {
        self.follow_display = None;
        self.follow_retry_at = None;
        self.virtual_requests = self.virtual_requests.saturating_add(1);
        self.deadline = now.saturating_add(5_000_000_000);
    }

    pub(crate) fn switched(&mut self, id: u8) {
        self.follow_switched = self.follow_display == Some(id);
        self.follow_retry_at = None;
        if self.selected == Some(id) {
            self.selected = None;
        }
    }

    pub(crate) fn observed(&mut self) {
        self.virtual_requests = self.virtual_requests.saturating_sub(1);
    }

    pub(crate) fn follow(&mut self, request_id: u64, display_id: u8, now: u64) -> bool {
        if self.waiting() || request_id <= self.last_follow_id {
            return false;
        }
        self.follow_display = Some(display_id);
        self.follow_switched = false;
        self.follow_retry_at = None;
        self.last_follow_id = request_id;
        self.deadline = now.saturating_add(5_000_000_000);
        true
    }

    pub(crate) fn following(&self) -> bool {
        self.follow_display.is_some()
    }

    /// A refusal can restore the previous screen through a fresh receiver.
    /// A late or misdirected reply needs an explicit recovery instead.
    pub(crate) fn confirm_follow(
        &mut self,
        request_id: u64,
        display_id: u8,
        now: u64,
    ) -> Option<FollowRecovery> {
        if self.follow_display != Some(display_id)
            || self.last_follow_id != request_id
            || self.timed_out(now)
        {
            return None;
        }
        self.follow_display = None;
        Some(if self.follow_switched {
            FollowRecovery::KeepQueuedIdr
        } else {
            FollowRecovery::RestartSender
        })
    }

    /// A switched sender's only static IDR can precede the numbered ACK.
    /// We already drained the old generation before sending the request.
    /// A refusal or unchanged mode, on the other hand, leaves the sender
    /// running at seq > 0. A keyframe request alone cannot wake idle capture.
    pub(crate) async fn recover_follow(
        &mut self,
        action: FollowRecovery,
        session: &ControllerSession,
        receiver: &mut Option<ReceiverHandle>,
        resumed: &mut ResumeAck,
        (id, dims): (u8, (u16, u16)),
        build: impl FnOnce() -> Result<ReceiverHandle, String>,
    ) -> Result<(), String> {
        if action == FollowRecovery::KeepQueuedIdr {
            rebuild_desktop_receiver(receiver, build).await?;
            self.follow_retry_at = Some(monotonic_ns().saturating_add(1_200_000_000));
            return Ok(());
        }
        // Require a fresh DisplaySwitched in addition to a presented frame.
        self.select(id, monotonic_ns());
        session
            .send_control(ControlMessage::SetVideoPaused { paused: true })
            .await
            .map_err(|err| err.to_string())?;
        stop_desktop_receiver(receiver).await;
        session.discard_queued_video();
        *receiver = Some(build()?);
        resumed.arm(id, dims, monotonic_ns());
        session
            .send_control(ControlMessage::SetVideoPaused { paused: false })
            .await
            .map_err(|err| err.to_string())
    }

    /// Retry a lost initial IDR once, only on the original live receiver.
    pub(crate) fn follow_retry(&mut self, now: u64, still_waiting: bool) -> Option<FollowRecovery> {
        if !still_waiting {
            self.follow_retry_at = None;
        }
        if now < self.follow_retry_at? {
            return None;
        }
        self.follow_retry_at = None;
        Some(FollowRecovery::RestartSender)
    }

    pub(crate) fn cancel(&mut self) {
        *self = Self {
            last_follow_id: self.last_follow_id,
            ..Self::default()
        };
    }

    pub(crate) fn waiting(&self) -> bool {
        self.selected.is_some() || self.virtual_requests > 0 || self.following()
    }

    pub(crate) fn timed_out(&self, now: u64) -> bool {
        self.waiting() && now >= self.deadline
    }
}

impl FrameStats {
    pub(crate) fn from_receiver(s: &yq_core::media::recv::ReceiverSnapshot) -> Self {
        Self {
            video_seq: s.latest_trace_ns,
            input_ack_rtt_ns: s.input_ack_rtt_ns,
            input_echo_ns: s.input_echo_ns,
            last_submit_age_ns: s.last_submit_ns.and_then(|t| monotonic_ns().checked_sub(t)),
            submit_interval_p95_ns: s.submit_interval_p95_ns,
            submit_interval_samples: s.submit_interval_samples,
            capture_to_recv_p50_ns: s.capture_to_recv_p50_ns,
            decode_p50_ns: s.decode_p50_ns,
            render_p50_ns: s.render_p50_ns,
            glass_to_glass_p50_ns: s.glass_to_glass_p50_ns,
            capture_to_recv_samples: s.capture_to_recv_samples,
            decode_samples: s.decode_samples,
            render_samples: s.render_samples,
            glass_to_glass_samples: s.glass_to_glass_samples,
            ..Self::default()
        }
    }

    pub(crate) fn clear_video(&mut self) {
        *self = Self {
            network_seq: self.network_seq,
            ..Self::default()
        };
    }
}

/// A Windows sender can acknowledge an unpause *after* its first IDR has
/// arrived. Only that first, prompt confirmation may reuse the receiver.
#[derive(Default)]
pub(crate) struct ResumeAck(Option<(u8, (u16, u16), u64)>);

impl ResumeAck {
    pub(crate) fn arm(&mut self, display: u8, size: (u16, u16), now_ns: u64) {
        self.0 = Some((display, size, now_ns.saturating_add(3_000_000_000)));
    }

    pub(crate) fn consume(
        &mut self,
        display: u8,
        size: (u16, u16),
        now_ns: u64,
        running: bool,
    ) -> bool {
        self.0.take().is_some_and(|(id, expected, deadline)| {
            running && id == display && expected == size && now_ns <= deadline
        })
    }
}

/// Update first-frame readiness in the same snapshot as the display change.
/// Keep the rest of the session (including active transfers) running.
pub(crate) fn invalidate_desktop(session: &mut SessionSnapshot, input: &LiveInputSink) -> bool {
    if session.headless_files || session.headless_terminal {
        return false;
    }
    input.wait_for_frame(true);
    #[cfg(target_os = "macos")]
    {
        // Revoke the old texture before publishing the new display selection.
        crate::mac_controller::clear_active();
        session.width = 0;
        session.height = 0;
    }
    session.frame_seq = 0;
    session.frame_stats.clear_video();
    session.fps = 0;
    session.bitrate_kbps = 0;
    if session.notice == FAILURE_NOTICE {
        session.notice = RETRY_NOTICE.to_owned();
    }
    true
}

pub(crate) fn report_video_failure(state: &AppState, err: &str) {
    tracing::warn!(error = %err, "重建主控端视频解码管线失败");
    state.update(|s| {
        s.event(Stage::Unavailable, None, Some(FailureReason::DecodeFailed));
        s.session.frame_seq = 0;
        s.session.frame_stats.clear_video();
        s.session.notice = FAILURE_NOTICE.to_owned();
    });
}

pub(crate) fn accept_desktop_frame(
    session: &mut SessionSnapshot,
    input: &LiveInputSink,
    (seq, width, height): (u64, u32, u32),
) {
    if session.phase == "connected"
        && !session.headless_files
        && !session.headless_terminal
        && session.frame_seq == 0
        && seq > 0
        && width > 0
        && height > 0
    {
        // A remote sender can restart at seq=0. Dart must distinguish a
        // resumed desktop even if its poll missed the intervening zero.
        #[cfg(target_os = "macos")]
        let seq = {
            use std::sync::atomic::{AtomicU64, Ordering};
            static RECEIPT: AtomicU64 = AtomicU64::new(1);
            RECEIPT.fetch_add(1, Ordering::Relaxed).max(1)
        };
        session.frame_seq = seq;
        if matches!(
            session.notice.as_str(),
            RETRY_NOTICE | FAILURE_NOTICE | SWITCH_TIMEOUT
        ) {
            session.notice.clear();
        }
        input.wait_for_frame(false);
    }
}

/// Keep transfers and the terminal alive while discarding the video generation.
pub(crate) async fn stop_desktop_receiver(receiver: &mut Option<ReceiverHandle>) {
    let old = receiver.take();
    if let Some(handle) = &old {
        handle.stop();
    }
    VideoSurfaceBridge::global().clear_active();
    if let Some(handle) = old {
        let _ = tokio::time::timeout(TEARDOWN_BOUND, handle.join()).await;
    }
}

pub(crate) async fn rebuild_desktop_receiver(
    receiver: &mut Option<ReceiverHandle>,
    build: impl FnOnce() -> Result<ReceiverHandle, String>,
) -> Result<(), String> {
    stop_desktop_receiver(receiver).await;
    *receiver = Some(build()?);
    Ok(())
}

#[cfg(windows)]
struct BoxedDecoder(Box<dyn Decoder>, Option<MediaObserver>, u8);

#[cfg(windows)]
struct ObservedPresenter(FlutterDxgiPresenter, Option<MediaObserver>);

#[cfg(windows)]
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

#[cfg(windows)]
impl Decoder for BoxedDecoder {
    fn expected_display_id(&self) -> Option<u8> {
        Some(self.2)
    }

    fn decode(&mut self, frame: &CodedFrame) -> Result<Option<VideoTexture>, PlatformError> {
        self.0.decode(frame).inspect_err(|_| {
            if let Some(observer) = self.1.take() {
                observer.record(Stage::Unavailable, Some(FailureReason::DecodeFailed));
            }
        })
    }
}

#[cfg(windows)]
pub(crate) fn build_windows_receiver(
    gpu: &Gpu,
    session: &Arc<ControllerSession>,
    state: &Arc<AppState>,
    codec: Codec,
    (width, height): (u16, u16),
    display_id: u8,
    hd: bool,
) -> Result<ReceiverHandle, String> {
    tracing::info!(?codec, width, height, "启动主控端视频解码管线");
    let decoder = controller_decoder_for(gpu, codec, width, height).map_err(|e| e.to_string())?;
    let pool = VideoSurfaceBridge::global().pool();
    let mut presenter = FlutterDxgiPresenter::new(gpu, pool, u32::from(width), u32::from(height))
        .map_err(|e| e.to_string())?;
    if hd && codec == Codec::H264 {
        presenter.enable_hd_text(u32::from(width), u32::from(height));
    }
    run_playback_receiver(
        Arc::clone(session),
        BoxedDecoder(decoder, Some(MediaObserver::new(state)), display_id),
        ObservedPresenter(presenter, Some(MediaObserver::new(state))),
        ReceiverConfig {
            expected_codec: Some(codec),
            ..ReceiverConfig::default()
        },
    )
    .map_err(|e| e.to_string())
}

pub(crate) async fn teardown_desktop_session(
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

#[cfg(windows)]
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

#[cfg(windows)]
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

#[cfg(test)]
mod tests {
    use super::*;
    use yq_core::protocol::InputKind;
    use yq_core::testutil::{FakeDecoder, FakePresenter, connected_pair};

    #[test]
    fn submission_age_is_local_and_cleared_with_video() {
        let snap = yq_core::media::recv::ReceiverSnapshot {
            input_ack_rtt_ns: Some(18_000_000),
            last_submit_ns: Some(monotonic_ns()),
            submit_interval_p95_ns: Some(17_000_000),
            submit_interval_samples: 11,
            ..Default::default()
        };
        let mut stats = FrameStats::from_receiver(&snap);
        assert_eq!(stats.input_ack_rtt_ns, Some(18_000_000));
        assert!(stats.input_echo_ns.is_none());
        assert!(stats.last_submit_age_ns.is_some());
        assert_eq!(stats.submit_interval_samples, 11);
        assert_eq!(stats.submit_interval_p95_ns, Some(17_000_000));
        assert_eq!(stats.video_seq, 0);
        stats.clear_video();
        assert_eq!(stats, FrameStats::default());
    }

    #[test]
    fn follow_requires_a_fresh_numbered_report_for_the_same_display() {
        let mut wait = DisplayWait::default();
        assert!(!wait.follow(0, 1, 0));
        assert!(wait.follow(7, 1, 10));
        assert!(!wait.follow(8, 1, 20));
        wait.switched(1);
        wait.observed();
        assert_eq!(wait.confirm_follow(6, 1, 30), None);
        assert_eq!(wait.confirm_follow(7, 2, 40), None);
        assert!(wait.waiting());
        assert_eq!(
            wait.confirm_follow(7, 1, 50),
            Some(FollowRecovery::KeepQueuedIdr)
        );
        assert!(!wait.waiting());
        assert_eq!(wait.confirm_follow(7, 1, 60), None);
        assert!(!wait.follow(7, 1, 70));
        assert!(wait.follow(8, 1, 80));
        assert_eq!(wait.confirm_follow(8, 1, 5_000_000_080), None);
        assert!(wait.waiting());
        wait.cancel();
        assert!(!wait.follow(8, 1, 90));
        assert!(wait.follow(9, 1, 100));
        wait.select(2, 110);
        assert_eq!(wait.confirm_follow(9, 1, 120), None);
        assert!(wait.waiting());
        wait.switched(2);
        assert!(wait.follow(10, 2, 140));
        wait.resize(150);
        assert_eq!(wait.confirm_follow(10, 2, 160), None);
        assert!(wait.waiting());
        wait.observed();
        assert!(!wait.waiting());
    }

    #[tokio::test]
    async fn follow_recovers_static_desktops_with_and_without_a_sender_restart() {
        use yq_core::protocol::{Codec, FLAG_KEYFRAME, FrameHeader, permission};
        use yq_core::testutil::connected_pair_with_permission;

        // Only a control grant can issue the pause/resume used on a no-op.
        let (remote, session) = connected_pair_with_permission(permission::CONTROL).await;
        let mut control = remote.subscribe_control();
        let mut wait = DisplayWait::default();
        let mut resumed = ResumeAck::default();
        let mut receiver = None;
        let build = || {
            run_playback_receiver(
                Arc::clone(&session),
                FakeDecoder {
                    delay: Duration::ZERO,
                },
                FakePresenter::default(),
                ReceiverConfig::default(),
            )
            .map_err(|err| err.to_string())
        };
        let send_idr = async |seq| {
            let mut writer = remote
                .open_video(&FrameHeader {
                    seq,
                    capture_ns: monotonic_ns(),
                    codec: Codec::H264.as_u8(),
                    flags: FLAG_KEYFRAME,
                    display_id: 0,
                    width: 1920,
                    height: 1080,
                    payload_len: 8,
                })
                .await
                .unwrap();
            writer.write_payload(&seq.to_le_bytes()).await.unwrap();
            writer.finish().unwrap();
        };
        tokio::time::timeout(Duration::from_secs(5), async {
            for (request, switched) in [(1, true), (2, false)] {
                assert!(wait.follow(request, 0, monotonic_ns()));
                stop_desktop_receiver(&mut receiver).await;
                session.discard_queued_video();
                if switched {
                    // The static sender has already finished its one IDR before
                    // DisplaySwitched and the numbered report reach the UI.
                    send_idr(0).await;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    wait.switched(0);
                }
                let action = wait.confirm_follow(request, 0, monotonic_ns()).unwrap();
                wait.recover_follow(
                    action,
                    &session,
                    &mut receiver,
                    &mut resumed,
                    (0, (1920, 1080)),
                    build,
                )
                .await
                .unwrap();
                if !switched {
                    // No-op / rejection: a normal keyframe request cannot
                    // produce another frame from the idle sender.
                    for expected in [true, false] {
                        loop {
                            if let ControlMessage::SetVideoPaused { paused } =
                                control.recv().await.unwrap()
                            {
                                assert_eq!(paused, expected);
                                break;
                            }
                        }
                    }
                    send_idr(0).await;
                }
                let mut snapshots = receiver.as_ref().unwrap().snapshot.clone();
                snapshots.wait_for(|s| s.report.decoded == 1).await.unwrap();
                if !switched {
                    assert!(wait.waiting());
                    wait.switched(0);
                    assert!(resumed.consume(0, (1920, 1080), monotonic_ns(), true));
                }
                assert!(!wait.waiting());
                assert_eq!(wait.follow_retry(monotonic_ns(), false), None);
                assert_eq!(wait.follow_retry(u64::MAX, true), None);
            }
        })
        .await
        .expect("a static desktop must recover without another captured frame");
        stop_desktop_receiver(&mut receiver).await;
    }

    #[test]
    fn follow_retries_a_missing_idr_once_and_cancels_on_other_transitions() {
        let mut wait = DisplayWait {
            follow_retry_at: Some(100),
            ..Default::default()
        };
        assert_eq!(wait.follow_retry(99, true), None);
        assert_eq!(
            wait.follow_retry(100, true),
            Some(FollowRecovery::RestartSender)
        );
        assert_eq!(wait.follow_retry(110, true), None);
        wait.follow_retry_at = Some(200);
        wait.select(1, 120);
        assert_eq!(wait.follow_retry(210, true), None);
        wait.follow_retry_at = Some(300);
        wait.resize(220);
        assert_eq!(wait.follow_retry(310, true), None);
    }

    #[test]
    fn screen_wait_never_unlocks_on_wrong_display_timer_or_intermediate_report() {
        let mut wait = DisplayWait::default();
        wait.select(3, 10);
        wait.switched(1);
        wait.observed();
        assert!(wait.waiting());
        assert!(!wait.timed_out(5_000_000_009));
        assert!(wait.timed_out(5_000_000_010));
        assert!(wait.waiting());
        wait.resize(100);
        wait.resize(110);
        wait.switched(3);
        wait.observed();
        assert!(wait.waiting());
        wait.observed();
        assert!(!wait.waiting());
    }

    #[tokio::test]
    async fn failed_rebuild_keeps_the_session_and_blocks_input_until_retry_publishes() {
        let (_remote, session) = connected_pair().await;
        let build = || {
            run_playback_receiver(
                Arc::clone(&session),
                FakeDecoder {
                    delay: Duration::ZERO,
                },
                FakePresenter::default(),
                ReceiverConfig::default(),
            )
            .map_err(|err| err.to_string())
        };
        let state = AppState::default();
        let input = LiveInputSink::default();
        let mut receiver = Some(build().unwrap());
        state.update(|s| {
            s.session.phase = "connected".into();
            s.session.frame_seq = 71;
            s.session.fps = 60;
            s.session.file_supported = true;
            assert!(invalidate_desktop(&mut s.session, &input));
        });
        let down = InputKind::KeyDown {
            scan: 30,
            extended: false,
        };
        assert!(!input.accepts(&down));
        assert!(input.accepts(&InputKind::KeyUp {
            scan: 30,
            extended: false
        }));
        assert!(input.accepts(&InputKind::ReleaseAll));
        assert_eq!(state.lock().session.frame_seq, 0);
        assert_eq!(state.lock().session.fps, 0);
        let err = rebuild_desktop_receiver(&mut receiver, || {
            Err("simulated decoder initialization failure".into())
        })
        .await
        .unwrap_err();
        assert!(receiver.is_none());
        report_video_failure(&state, &err);
        assert_eq!(state.lock().session.phase, "connected");
        assert_eq!(state.lock().session.notice, FAILURE_NOTICE);
        assert!(state.lock().session.file_supported);
        state.update(|s| {
            assert!(invalidate_desktop(&mut s.session, &input));
            assert_eq!(s.session.notice, RETRY_NOTICE);
        });
        rebuild_desktop_receiver(&mut receiver, build)
            .await
            .unwrap();
        assert!(receiver.as_ref().unwrap().running());
        state.update_hud(|s| {
            accept_desktop_frame(&mut s.session, &input, (0, 1920, 1080));
            assert_eq!(s.session.frame_seq, 0);
            assert!(!input.accepts(&down));
            accept_desktop_frame(&mut s.session, &input, (72, 1920, 1080));
            #[cfg(windows)]
            assert_eq!(s.session.frame_seq, 72);
            #[cfg(target_os = "macos")]
            assert_ne!(s.session.frame_seq, 0);
            assert!(s.session.notice.is_empty());
            // A synthetic receipt alone cannot open the native Mac input gate.
            assert_eq!(input.accepts(&down), !cfg!(target_os = "macos"));
        });
        teardown_desktop_session(&mut receiver, &mut None).await;
    }

    #[test]
    fn resume_confirmation_preserves_a_static_frame_only_once_on_the_same_receiver() {
        let mut ack = ResumeAck::default();
        let size = (1920, 1080);
        for (id, dims, at, live, expected) in [
            (2, size, 500, true, true),
            (3, size, 500, true, false),
            (2, (1280, 720), 500, true, false),
            (2, size, 3_000_000_101, true, false),
            (2, size, 500, false, false),
        ] {
            ack.arm(2, size, 100);
            assert_eq!(ack.consume(id, dims, at, live), expected);
            assert!(!ack.consume(2, size, at + 1, true));
        }
    }

    #[test]
    fn headless_sessions_defer_video_and_disconnected_sessions_ignore_late_frames() {
        let input = LiveInputSink::default();
        for (headless_files, headless_terminal) in [(true, false), (false, true)] {
            let mut session = SessionSnapshot {
                headless_files,
                headless_terminal,
                ..SessionSnapshot::default()
            };
            session.phase = "connected".into();
            assert!(!invalidate_desktop(&mut session, &input));
            accept_desktop_frame(&mut session, &input, (91, 800, 600));
            assert_eq!(session.frame_seq, 0);
        }
        let mut session = SessionSnapshot {
            phase: "reconnecting".into(),
            ..SessionSnapshot::default()
        };
        assert!(invalidate_desktop(&mut session, &input));
        accept_desktop_frame(&mut session, &input, (91, 800, 600));
        assert_eq!(session.frame_seq, 0);
        assert!(!input.accepts(&InputKind::MouseMove { x: 3, y: 4 }));
    }
}
