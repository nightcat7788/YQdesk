//! Hardware abstraction traits: capture, encode, decode, present and input.
//!
//! `yq-core` must stay free of Windows, GPU and UI dependencies; the real
//! platform crate implements these traits on top of the actual media hardware.

use std::any::Any;
use std::sync::Arc;
use std::time::Duration;

use crate::protocol::{Codec, DisplayInfo, FrameHeader, InputKind};

use crate::protocol::AudioFormat;

/// Everything that can go wrong on the media hardware path.
#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    #[error("unsupported on this machine: {0}")]
    Unsupported(String),
    #[error("the GPU device was lost: {0}")]
    DeviceLost(String),
    #[error("the display is not available (locked or secure desktop): {0}")]
    SessionUnavailable(String),
    #[error("{0}")]
    Other(String),
}

/// Type-erased handle to a video frame owned by the platform.
///
/// The platform crate stores its own texture type inside and gets it back
/// with [`VideoTexture::downcast_ref`] right before presenting.
pub struct VideoTexture(pub Arc<dyn Any + Send + Sync>);

impl VideoTexture {
    pub fn new<T: Any + Send + Sync>(value: T) -> Self {
        Self(Arc::new(value))
    }

    pub fn downcast_ref<T: Any>(&self) -> Option<&T> {
        self.0.downcast_ref::<T>()
    }
}

/// A frame fresh off the capture path, still living as a GPU texture.
pub struct CapturedFrame {
    pub texture: VideoTexture,
    pub capture_ns: u64,
    pub display: DisplayInfo,
}

/// Compressed bytes ready to go on the wire.
pub struct EncodedBytes {
    pub width: u16,
    pub height: u16,
    pub keyframe: bool,
    pub codec: Codec,
    pub data: Vec<u8>,
    pub encode_done_ns: u64,
}

/// Compressed bytes paired with the wire header they belong in.
pub struct CodedFrame {
    pub header: FrameHeader,
    pub data: Vec<u8>,
}

/// Source of [`CapturedFrame`]s from the machine's displays.
pub trait Capture: Send {
    fn display(&self) -> DisplayInfo;
    /// Wait up to `timeout` for the next captured frame; `Ok(None)` on timeout.
    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>, PlatformError>;
}

/// A boxed capture is still a capture. Exists so a platform crate can hand
/// [`crate::media::send::run_sender`] a capture whose concrete type is
/// chosen at runtime (`Box<dyn Capture>`) without another wrapper type:
/// `run_sender` is generic over `C: Capture + 'static` and takes the capture
/// by value, and this impl lets the boxed trait object satisfy that bound.
impl<T: Capture + ?Sized> Capture for Box<T> {
    fn display(&self) -> DisplayInfo {
        (**self).display()
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>, PlatformError> {
        (**self).next_frame(timeout)
    }
}

/// The rate-control mode an encoder is constructed with.
///
/// Measured on the reference machine's Intel hardware H.264 MFT ("Intel®
/// Quick Sync Video H.264 Encoder MF") on synthetic 1080p60 NV12 content
/// (plan C probe, 180-frame segments at the 60 fps cadence):
///
/// - `Cbr` pads every frame up to the per-frame budget the construction
///   bitrate implies (8000 kbps → exactly 16666 B/frame once the budget
///   window fills, 2000 kbps → exactly 4166 B/frame). The padding is a
///   budget for *cheap* content, not a cap for expensive content: a rich
///   source that demands ~9-10 Mbit/s is emitted at ~9.1-10.0 Mbit/s
///   regardless of a 2000 kbps construction.
/// - `UnconstrainedVbr` pads nothing: the same plain content comes out at
///   0.15-0.25 Mbit/s (frames of a few hundred bytes) and the rich source
///   still at ~9.1-9.8 Mbit/s — the construction bitrate changes neither.
///
/// Neither mode holds rich content to the bitrate; the choice between
/// padding (steady filler bytes, steady decoder load) and no padding
/// (small quiet-screen output) is the user's, made at construction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RateControl {
    /// Constant bitrate: the encoder pads cheap frames up to the per-frame
    /// budget implied by the construction bitrate; expensive content is not
    /// capped (see the enum docs for the measurements).
    #[default]
    Cbr,
    /// Unconstrained VBR: no padding at all, output follows the content's
    /// entropy; the construction bitrate is recorded but never clamps
    /// anything (see the enum docs for the measurements).
    UnconstrainedVbr,
}

/// Turns captured frames into [`EncodedBytes`].
///
/// The construction bitrate is the only bitrate most encoders act on; the
/// runtime knobs below exist so the adaptation controller can *ask* and
/// fall back to [`Encoder::rebuild_at`] when the answer is "accepted but
/// not followed".
pub trait Encoder: Send {
    fn encode(
        &mut self,
        frame: CapturedFrame,
        force_keyframe: bool,
    ) -> Result<EncodedBytes, PlatformError>;

    /// Asks for a new target bitrate, in effect from the next frame on.
    /// `Ok(true)`: the encoder will follow the new target. `Ok(false)`: the
    /// request was accepted but the encoder will *not* follow it — callers
    /// must treat the old bitrate as still in force. A hard failure of the
    /// request itself is an `Err`.
    ///
    /// The default is `Ok(false)`: an encoder that reads its bitrate only at
    /// construction cannot follow, and implementors that can should
    /// override.
    fn set_bitrate_kbps(&mut self, _bitrate_kbps: u32) -> Result<bool, PlatformError> {
        Ok(false)
    }

    /// Rebuilds the encoder in place at `bitrate_kbps`, keeping codec,
    /// resolution and rate-control mode. The next frame is a keyframe, so
    /// the receiver can resynchronize on it. Frames the old instance still
    /// had queued internally are dropped.
    ///
    /// The default fails with [`PlatformError::Unsupported`]: implementors
    /// that can reconstruct their hardware encoder should override.
    fn rebuild_at(&mut self, _bitrate_kbps: u32) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported(
            "this encoder cannot be rebuilt at a new bitrate".into(),
        ))
    }
}

/// Turns [`CodedFrame`]s back into textures; `Ok(None)` while buffering.
pub trait Decoder: Send {
    fn decode(&mut self, frame: &CodedFrame) -> Result<Option<VideoTexture>, PlatformError>;
}

/// Puts decoded textures on screen. `present` returns the submit timestamp;
/// `take_rendered` yields `(submit_ns, render_done_ns)` pairs for completed
/// frames, oldest first.
pub trait Presenter: Send {
    fn present(&mut self, texture: &VideoTexture) -> Result<u64, PlatformError>;
    fn take_rendered(&mut self) -> Option<(u64, u64)>;
}

/// Turns [`InputKind`] events into real keyboard and mouse input on the
/// controlled machine. The contract callers rely on:
/// [`InputInjector::release_all`] releases every key and mouse button still
/// held, and callers run it on every exit path — a stream that ends
/// mid-keystroke must not leave a key or button stuck down.
pub trait InputInjector: Send {
    fn inject(&mut self, event: &InputKind) -> Result<(), PlatformError>;
    fn release_all(&mut self) -> Result<(), PlatformError>;
}

/// A boxed injector is still an injector, so the input loop can hold a
/// `Box<dyn InputInjector>` whose concrete type is chosen at runtime.
impl<T: InputInjector + ?Sized> InputInjector for Box<T> {
    fn inject(&mut self, event: &InputKind) -> Result<(), PlatformError> {
        (**self).inject(event)
    }

    fn release_all(&mut self) -> Result<(), PlatformError> {
        (**self).release_all()
    }
}

/// Reads and writes the machine's text clipboard. The methods take `&self`
/// so one implementation can be shared: the clipboard sync polls it through
/// its own handle while its owner keeps reading through another. The
/// platform's change counter ([`Clipboard::sequence`]) advances on every
/// write — including the sync's own [`Clipboard::set_text`] — which is how
/// the sync tells its own writes from the user's copies.
pub trait Clipboard: Send {
    /// The clipboard's change counter; it advances on every write, whoever
    /// made it.
    fn sequence(&self) -> Result<u64, PlatformError>;
    /// The current text, or `None` when the clipboard holds no text.
    fn text(&self) -> Result<Option<String>, PlatformError>;
    /// Replaces the clipboard's text; advances the sequence counter like
    /// any user-made copy.
    fn set_text(&self, text: &str) -> Result<(), PlatformError>;
}

/// An `Arc` around a clipboard is still a clipboard: the methods take
/// `&self`, so a caller can hold the implementation for its own reads while
/// handing the same `Arc` to [`crate::clipboard::run_clipboard_sync`] as a
/// `Box<dyn Clipboard>`. The `Sync` bound is what `Arc<T>: Send` needs —
/// the `Send` supertrait of [`Clipboard`] demands it on the trait object.
impl<T: Clipboard + Sync + ?Sized> Clipboard for Arc<T> {
    fn sequence(&self) -> Result<u64, PlatformError> {
        (**self).sequence()
    }

    fn text(&self) -> Result<Option<String>, PlatformError> {
        (**self).text()
    }

    fn set_text(&self, text: &str) -> Result<(), PlatformError> {
        (**self).set_text(text)
    }
}

/// A boxed clipboard is still a clipboard. Same pattern as [`Capture`].
impl<T: Clipboard + ?Sized> Clipboard for Box<T> {
    fn sequence(&self) -> Result<u64, PlatformError> {
        (**self).sequence()
    }

    fn text(&self) -> Result<Option<String>, PlatformError> {
        (**self).text()
    }

    fn set_text(&self, text: &str) -> Result<(), PlatformError> {
        (**self).set_text(text)
    }
}

/// One capture period of decoded system audio: s16 interleaved samples, with
/// the capture timestamp on the controlled machine's `monotonic_ns` timeline.
pub struct AudioChunk {
    pub samples: Arc<Vec<i16>>,
    pub sample_rate: u32,
    pub channels: u8,
    pub t_ns: u64,
    /// WASAPI's `AUDCLNT_BUFFERFLAGS_SILENT`: the machine played nothing
    /// during this period, whatever the (zero) samples contain.
    pub silent: bool,
}

/// Source of [`AudioChunk`]s from the controlled machine's audio: the
/// loopback of what it plays, or a microphone. The real implementation lives
/// in the platform crate; `yq-core` never touches an OS audio type.
pub trait AudioCapture: Send {
    /// Waits at most `timeout` for the next chunk; `Ok(None)` on timeout. A
    /// silent period is not an `Err`: the machine simply played nothing, and
    /// the receiver answers silence with concealment or a silent frame.
    fn next_chunk(&mut self, timeout: Duration) -> Result<Option<AudioChunk>, PlatformError>;
    /// How many times the capture was rebuilt after an audio device change
    /// (always 0 while the device stays the same). The core only logs and
    /// counts this; it never rebuilds the pipeline on it.
    fn device_changes(&self) -> u64 {
        0
    }
}

/// Consumes decoded audio, one frame per device beat. The sink converts to
/// the device's mix format itself, so callers always deal in s16 linear PCM.
pub trait AudioSink: Send {
    /// Writes one frame (a blocking write on the device's beat, about
    /// `frame_ms`).
    fn write(&mut self, samples: &[i16], format: AudioFormat) -> Result<(), PlatformError>;
    /// The latency the sink itself buffers (ns); part of the sync budget.
    fn latency_ns(&mut self) -> u64 {
        0
    }
}

/// Reads and writes the machine's speaker mute. The session records the
/// original value before its first mute and restores it on the way out, so
/// a remote session never leaves the user's machine silent.
pub trait SpeakerMute: Send {
    fn get_muted(&self) -> Result<bool, PlatformError>;
    fn set_muted(&mut self, muted: bool) -> Result<(), PlatformError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An implementor that overrides nothing: it must inherit the defaults
    /// (the bitrate request is not followed, the rebuild is unsupported) so
    /// the adaptation controller can rely on those answers for any encoder.
    struct MinimalEncoder;

    impl Encoder for MinimalEncoder {
        fn encode(
            &mut self,
            _frame: CapturedFrame,
            _force_keyframe: bool,
        ) -> Result<EncodedBytes, PlatformError> {
            Err(PlatformError::Unsupported("not a real encoder".into()))
        }
    }

    #[test]
    fn the_default_encoder_does_not_follow_a_bitrate_request() {
        let mut enc = MinimalEncoder;
        assert!(
            !enc.set_bitrate_kbps(2000).unwrap(),
            "the default must answer Ok(false): accepted but not followed"
        );
    }

    #[test]
    fn the_default_encoder_cannot_be_rebuilt() {
        let mut enc = MinimalEncoder;
        let err = enc.rebuild_at(2000).unwrap_err();
        assert!(
            matches!(err, PlatformError::Unsupported(_)),
            "the default rebuild must be Unsupported, got: {err}"
        );
    }

    /// An audio implementor that overrides nothing: it must inherit the
    /// defaults (zero device changes, zero sink latency) so the sync budget
    /// treats any implementation that reports no numbers of its own as free
    /// (the [`MinimalEncoder`] precedent).
    struct MinimalAudioDevice;

    impl AudioCapture for MinimalAudioDevice {
        fn next_chunk(&mut self, _timeout: Duration) -> Result<Option<AudioChunk>, PlatformError> {
            Ok(None)
        }
    }

    impl AudioSink for MinimalAudioDevice {
        fn write(&mut self, _samples: &[i16], _format: AudioFormat) -> Result<(), PlatformError> {
            Ok(())
        }
    }

    #[test]
    fn the_default_capture_counts_zero_device_changes() {
        let device = MinimalAudioDevice;
        assert_eq!(
            device.device_changes(),
            0,
            "a capture that never rebuilt must report 0 device changes"
        );
    }

    #[test]
    fn the_default_sink_reports_zero_latency() {
        let mut device = MinimalAudioDevice;
        assert_eq!(
            device.latency_ns(),
            0,
            "a sink with no buffering of its own must report 0 ns latency"
        );
    }
}
