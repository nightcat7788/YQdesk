//! Cross-platform encoded-video & PCM-audio ring bridge for Android hardware
//! `MediaCodec` + `SurfaceTexture` + `AudioTrack` rendering.
//!
//! Compiled on all targets so unit tests verify ring backpressure, keyframe
//! preservation, and C-ABI buffer sizing invariants on desktop CI as well.

use std::collections::VecDeque;
#[cfg(any(target_os = "android", test))]
use std::sync::Arc;
use std::sync::{Mutex, OnceLock, PoisonError};
#[cfg(any(target_os = "android", test))]
use std::time::{Duration, Instant};

use yq_core::platform::{AudioSink, PlatformError};
use yq_core::protocol::AudioFormat;
#[cfg(target_os = "android")]
use yq_core::protocol::FEATURE_AUDIO;
#[cfg(any(target_os = "android", test))]
use yq_core::protocol::{Codec, ControlMessage};
#[cfg(any(target_os = "android", test))]
use yq_core::transport::controller::ControllerSession;

#[cfg(any(target_os = "android", test))]
use crate::state::AppState;

#[allow(dead_code)]
const MAX_VIDEO_QUEUE: usize = 12;
#[allow(dead_code)]
const MAX_AUDIO_QUEUE: usize = 24;

/// Encoded Annex-B video frame awaiting push into Android `MediaCodec`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AndroidVideoFrame {
    pub codec: u8,
    pub keyframe: bool,
    pub width: u16,
    pub height: u16,
    pub pts_us: u64,
    pub payload: Vec<u8>,
}

/// Decoded s16le PCM audio chunk awaiting push into Android `AudioTrack`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AndroidAudioChunk {
    pub sample_rate: u32,
    pub channels: u16,
    pub pcm_le: Vec<u8>,
}

#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
#[derive(Default)]
struct VideoQueue {
    generation: u64,
    display: u8,
    requested: Option<u8>,
    needs_keyframe: bool,
    frames: VecDeque<AndroidVideoFrame>,
}

#[cfg(any(target_os = "android", test))]
impl VideoQueue {
    fn select(&mut self, display: u8) {
        self.requested = None;
        if self.display != display {
            self.display = display;
            self.needs_keyframe = true;
            self.frames.clear();
        }
    }

    fn push(&mut self, display: u8, frame: AndroidVideoFrame) -> bool {
        if self.display != display {
            // The first IDR can beat DisplaySwitched on a separate QUIC stream.
            // A late keyframe from the old screen must never switch us back.
            if self.requested != Some(display) || !frame.keyframe {
                return false;
            }
            self.select(display);
        }
        if self.needs_keyframe && !frame.keyframe {
            return false;
        }
        self.needs_keyframe = false;
        if self.frames.len() >= MAX_VIDEO_QUEUE {
            if frame.keyframe {
                self.frames.clear();
            } else if let Some(pos) = self.frames.iter().position(|f| !f.keyframe) {
                self.frames.remove(pos);
            } else {
                self.frames.pop_front();
            }
        }
        self.frames.push_back(frame);
        true
    }
}

/// Bounded lock-protected media bridge consumed by Android Kotlin/Flutter runner.
#[derive(Default)]
pub struct AndroidMediaBridge {
    video: Mutex<VideoQueue>,
    audio: Mutex<VecDeque<AndroidAudioChunk>>,
}

impl AndroidMediaBridge {
    pub fn global() -> &'static Self {
        static INSTANCE: OnceLock<AndroidMediaBridge> = OnceLock::new();
        INSTANCE.get_or_init(AndroidMediaBridge::default)
    }

    #[cfg(any(target_os = "android", test))]
    fn begin(&self, display: u8) -> u64 {
        let mut q = self.video.lock().unwrap_or_else(PoisonError::into_inner);
        *q = VideoQueue {
            generation: q.generation.wrapping_add(1),
            display,
            needs_keyframe: true,
            ..VideoQueue::default()
        };
        self.audio
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        q.generation
    }

    #[cfg(any(target_os = "android", test))]
    fn with_video<T>(&self, generation: u64, f: impl FnOnce(&mut VideoQueue) -> T) -> Option<T> {
        let mut q = self.video.lock().unwrap_or_else(PoisonError::into_inner);
        (q.generation == generation).then(|| f(&mut q))
    }

    #[cfg(any(target_os = "android", test))]
    fn finish(&self, generation: u64) {
        self.with_video(generation, |q| {
            q.generation = q.generation.wrapping_add(1);
            q.frames.clear();
            self.audio
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
        });
    }

    /// Pops the oldest queued video frame if `buf_cap` fits its payload.
    ///
    /// Returns:
    /// - `Ok(Some(frame))` when popped,
    /// - `Ok(None)` when queue is empty,
    /// - `Err(required_len)` (keeping the frame queued!) when `buf_cap < payload.len()`.
    pub fn pop_video_if_fits(&self, buf_cap: usize) -> Result<Option<AndroidVideoFrame>, usize> {
        let mut q = self.video.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(front) = q.frames.front() else {
            return Ok(None);
        };
        if front.payload.len() > buf_cap {
            return Err(front.payload.len());
        }
        Ok(q.frames.pop_front())
    }

    #[allow(dead_code)]
    pub fn push_audio(&self, chunk: AndroidAudioChunk) {
        let mut q = self.audio.lock().unwrap_or_else(PoisonError::into_inner);
        while q.len() >= MAX_AUDIO_QUEUE {
            q.pop_front();
        }
        q.push_back(chunk);
    }

    pub fn pop_audio_if_fits(&self, buf_cap: usize) -> Result<Option<AndroidAudioChunk>, usize> {
        let mut q = self.audio.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(front) = q.front() else {
            return Ok(None);
        };
        if front.pcm_le.len() > buf_cap {
            return Err(front.pcm_le.len());
        }
        Ok(q.pop_front())
    }
}

/// [`AudioSink`] forwarding decoded 48 kHz stereo PCM chunks to [`AndroidMediaBridge`].
#[allow(dead_code)]
pub struct AndroidAudioSink {
    bridge: &'static AndroidMediaBridge,
}

impl Default for AndroidAudioSink {
    fn default() -> Self {
        Self::new()
    }
}

impl AndroidAudioSink {
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self {
            bridge: AndroidMediaBridge::global(),
        }
    }
}

impl AudioSink for AndroidAudioSink {
    fn write(&mut self, samples: &[i16], format: AudioFormat) -> Result<(), PlatformError> {
        if samples.is_empty() {
            return Ok(());
        }
        let mut pcm_le = Vec::with_capacity(samples.len() * 2);
        for &s in samples {
            pcm_le.extend_from_slice(&s.to_le_bytes());
        }
        self.bridge.push_audio(AndroidAudioChunk {
            sample_rate: format.sample_rate,
            channels: u16::from(format.channels),
            pcm_le,
        });
        Ok(())
    }
}

/// Owns exactly one pump. Dropping an old handle cannot clear a newer session.
#[cfg(any(target_os = "android", test))]
pub(crate) struct AndroidVideoPump {
    generation: u64,
    task: tokio::task::JoinHandle<()>,
}

#[cfg(any(target_os = "android", test))]
impl AndroidVideoPump {
    pub(crate) fn request_display(&self, id: u8) {
        AndroidMediaBridge::global().with_video(self.generation, |q| {
            q.requested = (q.display != id).then_some(id);
        });
    }

    pub(crate) fn confirm_display(&self, id: u8) {
        AndroidMediaBridge::global().with_video(self.generation, |q| q.select(id));
    }
}

#[cfg(any(target_os = "android", test))]
impl Drop for AndroidVideoPump {
    fn drop(&mut self) {
        self.task.abort();
        AndroidMediaBridge::global().finish(self.generation);
    }
}

#[cfg(any(target_os = "android", test))]
pub(crate) fn spawn_android_video_pump(
    session: Arc<ControllerSession>,
    state: Arc<AppState>,
    negotiated_codec: Codec,
    display: u8,
) -> AndroidVideoPump {
    let bridge = AndroidMediaBridge::global();
    let generation = bridge.begin(display);
    let task = tokio::spawn(async move {
        while let Ok(Some(stream)) = session.next_frame_stream().await {
            let hdr = stream.header.clone();
            let budget = if hdr.is_keyframe() {
                Duration::from_secs(2)
            } else {
                Duration::from_millis(120)
            };
            let Ok(payload) = stream.read_payload(Instant::now() + budget).await else {
                let current = bridge.with_video(generation, |q| {
                    if hdr.display_id != q.display && q.requested != Some(hdr.display_id) {
                        return false;
                    }
                    if hdr.display_id == q.display {
                        q.needs_keyframe = true;
                    }
                    true
                });
                if current == Some(true) {
                    let _ = session
                        .send_control(ControlMessage::KeyframeRequest { after_seq: hdr.seq })
                        .await;
                }
                continue;
            };
            let frame = AndroidVideoFrame {
                codec: negotiated_codec.as_u8(),
                keyframe: hdr.is_keyframe(),
                width: hdr.width,
                height: hdr.height,
                pts_us: hdr.capture_ns / 1_000,
                payload,
            };
            if bridge
                .with_video(generation, |q| {
                    if q.push(hdr.display_id, frame) && hdr.width > 0 && hdr.height > 0 {
                        state.update(|s| {
                            s.session.width = u32::from(hdr.width);
                            s.session.height = u32::from(hdr.height);
                        });
                    }
                })
                .is_none()
            {
                break;
            }
        }
        bridge.finish(generation);
    });
    AndroidVideoPump { generation, task }
}

/// Starts Android Opus audio reception over QUIC datagrams when requested.
#[cfg(target_os = "android")]
pub(crate) async fn handle_audio_toggle_android(
    session: &Arc<ControllerSession>,
    enabled: bool,
    audio_handle: &mut Option<(
        yq_core::audio::recv::AudioReceiverHandle,
        tokio::sync::watch::Sender<bool>,
    )>,
    state: &AppState,
) {
    if !enabled {
        let _ = session
            .send_control(ControlMessage::AudioRequest { on: false })
            .await;
        if let Some((h, _tx)) = audio_handle.take() {
            h.stop();
        }
        state.update(|s| s.session.audio_on = false);
        return;
    }
    if !session.peer_features().has(FEATURE_AUDIO) {
        state.update(|s| s.session.audio_on = false);
        return;
    }
    if audio_handle.is_some() {
        state.update(|s| s.session.audio_on = true);
        return;
    }
    let mut rx = session.subscribe_control();
    if session
        .send_control(ControlMessage::AudioRequest { on: true })
        .await
        .is_err()
    {
        state.update(|s| s.session.audio_on = false);
        return;
    }
    let started = tokio::time::timeout(Duration::from_secs(3), async {
        while let Ok(msg) = rx.recv().await {
            match msg {
                ControlMessage::AudioStarted { format } => return Ok(format),
                ControlMessage::AudioRefused { reason } => return Err(reason),
                _ => {}
            }
        }
        Err("音频协商流已关闭".to_owned())
    })
    .await;
    if let Ok(Ok(format)) = started
        && let Ok(codec) = yq_core::audio::opus::OpusCodec::new(format, 64_000)
    {
        let (en_tx, en_rx) = tokio::sync::watch::channel(true);
        let (_lat_tx, lat_rx) = tokio::sync::watch::channel::<Option<u64>>(None);
        if let Ok(handle) = yq_core::audio::recv::run_audio_receiver(
            Arc::clone(session),
            codec,
            Box::new(AndroidAudioSink::new()),
            en_rx,
            lat_rx,
            yq_core::clock::monotonic_ns,
        ) {
            *audio_handle = Some((handle, en_tx));
            state.update(|s| s.session.audio_on = true);
            return;
        }
    }
    state.update(|s| s.session.audio_on = false);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_frame(keyframe: bool, byte: u8) -> AndroidVideoFrame {
        AndroidVideoFrame {
            codec: 0,
            keyframe,
            width: 64,
            height: 64,
            pts_us: 0,
            payload: vec![byte],
        }
    }

    #[test]
    fn retired_android_pump_cannot_submit_or_clear_another_session() {
        let bridge = AndroidMediaBridge::default();
        let old = bridge.begin(0);
        bridge.with_video(old, |q| assert!(q.push(0, test_frame(true, 1))));
        let new = bridge.begin(0);
        bridge.with_video(new, |q| assert!(q.push(0, test_frame(true, 2))));
        assert_eq!(
            bridge.with_video(old, |q| q.push(0, test_frame(true, 3))),
            None
        );
        bridge.finish(old);
        assert_eq!(bridge.pop_video_if_fits(8), Ok(Some(test_frame(true, 2))));
        assert_eq!(bridge.pop_video_if_fits(8), Ok(None));
        bridge.finish(new);
        assert!(bridge.with_video(new, |_| ()).is_none());
    }

    #[test]
    fn android_display_ack_can_precede_or_follow_the_only_idr() {
        for early in [false, true] {
            let mut q = VideoQueue::default();
            assert!(q.push(0, test_frame(true, 1)));
            q.requested = Some(2);
            if !early {
                q.select(2);
            }
            assert!(!q.push(2, test_frame(false, 2)));
            assert!(q.push(2, test_frame(true, 3)));
            if early {
                q.select(2);
            }
            assert!(!q.push(0, test_frame(true, 4)));
            assert!(q.push(2, test_frame(false, 5)));
            assert_eq!(q.frames, [test_frame(true, 3), test_frame(false, 5)]);
        }
    }

    #[tokio::test]
    async fn android_pump_accepts_new_display_frame_zero_and_stops_on_drop() {
        let (remote, session) = yq_core::testutil::connected_pair().await;
        let state = Arc::new(AppState::default());
        let bridge = AndroidMediaBridge::global();
        let pump = spawn_android_video_pump(session, state.clone(), Codec::H264, 0);
        pump.request_display(2);
        let mut writer = remote
            .open_video(&yq_core::protocol::FrameHeader {
                seq: 0,
                capture_ns: 0,
                codec: 0,
                flags: yq_core::protocol::FLAG_KEYFRAME,
                display_id: 2,
                width: 64,
                height: 64,
                payload_len: 1,
            })
            .await
            .unwrap();
        writer.write_payload(&[7]).await.unwrap();
        writer.finish().unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while state.lock().session.width != 64 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        pump.confirm_display(2);
        assert_eq!(bridge.pop_video_if_fits(8), Ok(Some(test_frame(true, 7))));
        let generation = pump.generation;
        drop(pump);
        assert!(bridge.with_video(generation, |_| ()).is_none());
    }

    #[test]
    fn android_media_bridge_preserves_keyframes_under_backpressure_and_enforces_buffer_sizing() {
        let bridge = AndroidMediaBridge::default();
        let generation = bridge.begin(0);
        let push = |frame| bridge.with_video(generation, |q| q.push(0, frame)).unwrap();

        // Push 1 keyframe + 15 delta frames (> MAX_VIDEO_QUEUE = 12).
        push(AndroidVideoFrame {
            codec: 0,
            keyframe: true,
            width: 1920,
            height: 1080,
            pts_us: 1000,
            payload: vec![0, 0, 0, 1, 0x67, 0x64],
        });
        for i in 1..=15u64 {
            push(AndroidVideoFrame {
                codec: 0,
                keyframe: false,
                width: 1920,
                height: 1080,
                pts_us: 1000 + i * 16_666,
                payload: vec![i as u8; 8],
            });
        }

        // Undersized buffer reports required length without dropping the frame.
        assert_eq!(bridge.pop_video_if_fits(2), Err(6));

        // Keyframe must remain at the front after stale delta frames were shed.
        let first = bridge.pop_video_if_fits(64).unwrap().unwrap();
        assert!(first.keyframe);
        assert_eq!(first.payload, vec![0, 0, 0, 1, 0x67, 0x64]);

        // Audio chunk packing round-trip.
        bridge.push_audio(AndroidAudioChunk {
            sample_rate: 48_000,
            channels: 2,
            pcm_le: vec![1, 2, 3, 4],
        });
        assert_eq!(bridge.pop_audio_if_fits(2), Err(4));
        let audio = bridge.pop_audio_if_fits(16).unwrap().unwrap();
        assert_eq!(audio.sample_rate, 48_000);
        assert_eq!(audio.channels, 2);
        assert_eq!(audio.pcm_le, vec![1, 2, 3, 4]);
    }
}
