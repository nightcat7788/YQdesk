//! Cross-platform encoded-video & PCM-audio ring bridge for Android hardware
//! `MediaCodec` + `SurfaceTexture` + `AudioTrack` rendering.
//!
//! Compiled on all targets so unit tests verify ring backpressure, keyframe
//! preservation, and C-ABI buffer sizing invariants on desktop CI as well.

use std::collections::VecDeque;
#[cfg(target_os = "android")]
use std::sync::Arc;
use std::sync::{Mutex, OnceLock, PoisonError};
#[cfg(target_os = "android")]
use std::time::{Duration, Instant};

use yq_core::platform::{AudioSink, PlatformError};
use yq_core::protocol::AudioFormat;
#[cfg(target_os = "android")]
use yq_core::protocol::{Codec, ControlMessage, FEATURE_AUDIO};
#[cfg(target_os = "android")]
use yq_core::transport::controller::ControllerSession;

#[cfg(target_os = "android")]
use crate::state::AppState;
#[cfg(target_os = "android")]
use crate::video_surface::VideoSurfaceBridge;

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

/// Bounded lock-protected media bridge consumed by Android Kotlin/Flutter runner.
#[derive(Default)]
pub struct AndroidMediaBridge {
    video: Mutex<VecDeque<AndroidVideoFrame>>,
    audio: Mutex<VecDeque<AndroidAudioChunk>>,
}

impl AndroidMediaBridge {
    pub fn global() -> &'static Self {
        static INSTANCE: OnceLock<AndroidMediaBridge> = OnceLock::new();
        INSTANCE.get_or_init(AndroidMediaBridge::default)
    }

    #[allow(dead_code)]
    pub fn clear(&self) {
        self.video
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.audio
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    /// Enqueues an encoded video frame, dropping stale delta frames first when
    /// backlogged so low-latency `MediaCodec` playback never accumulates lag.
    #[allow(dead_code)]
    pub fn push_video(&self, frame: AndroidVideoFrame) {
        let mut q = self.video.lock().unwrap_or_else(PoisonError::into_inner);
        if frame.keyframe {
            // A fresh keyframe supersedes any queued frames waiting behind it.
            if q.len() >= MAX_VIDEO_QUEUE {
                q.clear();
            }
        } else if q.len() >= MAX_VIDEO_QUEUE {
            if let Some(pos) = q.iter().position(|f| !f.keyframe) {
                q.remove(pos);
            } else {
                q.pop_front();
            }
        }
        q.push_back(frame);
    }

    /// Pops the oldest queued video frame if `buf_cap` fits its payload.
    ///
    /// Returns:
    /// - `Ok(Some(frame))` when popped,
    /// - `Ok(None)` when queue is empty,
    /// - `Err(required_len)` (keeping the frame queued!) when `buf_cap < payload.len()`.
    pub fn pop_video_if_fits(&self, buf_cap: usize) -> Result<Option<AndroidVideoFrame>, usize> {
        let mut q = self.video.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(front) = q.front() else {
            return Ok(None);
        };
        if front.payload.len() > buf_cap {
            return Err(front.payload.len());
        }
        Ok(q.pop_front())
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

/// Spawns the Android QUIC video-stream pump feeding `AndroidMediaBridge`.
#[cfg(target_os = "android")]
pub(crate) fn spawn_android_video_pump(
    session: Arc<ControllerSession>,
    state: AppState,
    negotiated_codec: Codec,
) -> tokio::task::JoinHandle<()> {
    AndroidMediaBridge::global().clear();
    tokio::spawn(async move {
        let mut needs_kf = true;
        while let Ok(Some(stream)) = session.next_frame_stream().await {
            let hdr = stream.header.clone();
            let budget = if hdr.is_keyframe() {
                Duration::from_secs(2)
            } else {
                Duration::from_millis(120)
            };
            let Ok(payload) = stream.read_payload(Instant::now() + budget).await else {
                needs_kf = true;
                let _ = session
                    .send_control(ControlMessage::KeyframeRequest { after_seq: hdr.seq })
                    .await;
                continue;
            };
            if hdr.is_keyframe() {
                needs_kf = false;
            } else if needs_kf {
                continue;
            }
            if hdr.width > 0 && hdr.height > 0 {
                VideoSurfaceBridge::global()
                    .record_frame_dims(u32::from(hdr.width), u32::from(hdr.height));
                state.update(|s| {
                    s.session.width = u32::from(hdr.width);
                    s.session.height = u32::from(hdr.height);
                });
            }
            AndroidMediaBridge::global().push_video(AndroidVideoFrame {
                codec: negotiated_codec.as_u8(),
                keyframe: hdr.is_keyframe(),
                width: hdr.width,
                height: hdr.height,
                pts_us: hdr.capture_ns / 1_000,
                payload,
            });
        }
        AndroidMediaBridge::global().clear();
    })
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

    #[test]
    fn android_media_bridge_preserves_keyframes_under_backpressure_and_enforces_buffer_sizing() {
        let bridge = AndroidMediaBridge::default();

        // Push 1 keyframe + 15 delta frames (> MAX_VIDEO_QUEUE = 12).
        bridge.push_video(AndroidVideoFrame {
            codec: 0,
            keyframe: true,
            width: 1920,
            height: 1080,
            pts_us: 1000,
            payload: vec![0, 0, 0, 1, 0x67, 0x64],
        });
        for i in 1..=15u64 {
            bridge.push_video(AndroidVideoFrame {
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
