//! Hardware abstraction traits: capture, encode, decode, present and input.
//!
//! `yq-core` must stay free of Windows, GPU and UI dependencies; the real
//! platform crate implements these traits on top of the actual media hardware.

use std::any::Any;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::protocol::{AudioFormat, Codec, DisplayInfo, FrameHeader, InputKind};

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
#[derive(Clone)]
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
#[derive(Clone)]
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

    /// The parameterised rebuild: reopens the encoder at `bitrate_kbps` on
    /// the size `scale` scales the stream's size to; the next frame is a
    /// keyframe (inheriting [`Encoder::rebuild_at`]'s contract). The scaled
    /// size is always computed from the size the stream was first negotiated
    /// at, never multiplied on the current one, so successive scaled
    /// rebuilds cannot compound. The default delegates `Full` to
    /// [`Encoder::rebuild_at`] and refuses every other tier.
    fn rebuild_scaled(&mut self, bitrate_kbps: u32, scale: ScaleTier) -> Result<(), PlatformError> {
        match scale {
            ScaleTier::Full => self.rebuild_at(bitrate_kbps),
            other => Err(PlatformError::Unsupported(format!(
                "this encoder cannot rebuild at scale tier {other:?}"
            ))),
        }
    }

    /// Gradual intra refresh: `Some(period)` enables it with a full-frame
    /// refresh spread over every `period` frames, `None` turns it off.
    /// `Ok(true)`: accepted. `Ok(false)`: the encoder does not provide it or
    /// refused it - a degradation the caller adapts to, not an error.
    fn set_intra_refresh(&mut self, _period: Option<u32>) -> Result<bool, PlatformError> {
        Ok(false)
    }

    /// The capability report, read once at construction; the default claims
    /// nothing, so a caller that believes it falls back to "bitrate changes
    /// only" behaviour for any encoder that does not override it.
    fn capabilities(&self) -> EncoderCapabilities {
        EncoderCapabilities::default()
    }
}

/// Turns [`CodedFrame`]s back into textures; `Ok(None)` while buffering.
pub trait Decoder: Send {
    /// A display-bound decoder must never let stale frames from another
    /// display advance the new receiver's sequence or loss tracking.
    fn expected_display_id(&self) -> Option<u8> {
        None
    }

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

    /// Inject once and say whether this input warrants a receipt. Platforms
    /// that silently filter events must report those as `Ok(false)`.
    fn inject_for_receipt(&mut self, event: &InputKind) -> Result<bool, PlatformError> {
        self.inject(event)?;
        Ok(match event {
            InputKind::Text(text) => !text.is_empty(),
            InputKind::Wheel { dx: 0, dy: 0, .. } | InputKind::PointerMode { .. } => false,
            _ => true,
        })
    }

    fn release_all(&mut self) -> Result<(), PlatformError>;
}

/// A boxed injector is still an injector, so the input loop can hold a
/// `Box<dyn InputInjector>` whose concrete type is chosen at runtime.
impl<T: InputInjector + ?Sized> InputInjector for Box<T> {
    fn inject(&mut self, event: &InputKind) -> Result<(), PlatformError> {
        (**self).inject(event)
    }

    fn inject_for_receipt(&mut self, event: &InputKind) -> Result<bool, PlatformError> {
        (**self).inject_for_receipt(event)
    }

    fn release_all(&mut self) -> Result<(), PlatformError> {
        (**self).release_all()
    }
}

/// An image carried through the platform clipboard, encoded as PNG bytes with
/// verified pixel dimensions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardImage {
    pub width: u32,
    pub height: u32,
    pub png: Vec<u8>,
}

/// Computes the default SHA-256 fingerprint over `(width, height, png)`.
pub fn default_image_fingerprint(image: &ClipboardImage) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(image.width.to_le_bytes());
    hasher.update(image.height.to_le_bytes());
    hasher.update(&image.png);
    hasher.finalize().into()
}

/// The highest-priority item currently in the machine's clipboard
/// (`Files` -> `Image` -> `Text`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardContent {
    Text(String),
    Image(ClipboardImage),
    Files(Vec<PathBuf>),
}

/// Reads and writes the machine's clipboard (text, images, and file lists).
/// The methods take `&self` so one implementation can be shared: the clipboard
/// sync polls it through its own handle while its owner keeps reading through
/// another. The platform's change counter ([`Clipboard::sequence`]) advances
/// on every write — including the sync's own writes — which, together with
/// content fingerprints, lets the sync tell its own writes from user copies.
pub trait Clipboard: Send {
    /// The clipboard's change counter; it advances on every write, whoever
    /// made it.
    fn sequence(&self) -> Result<u64, PlatformError>;
    /// The current text, or `None` when the clipboard holds no text.
    fn text(&self) -> Result<Option<String>, PlatformError>;
    /// Replaces the clipboard's text; advances the sequence counter like
    /// any user-made copy.
    fn set_text(&self, text: &str) -> Result<(), PlatformError>;

    /// Reads the current clipboard item by priority (`Files` -> `Image` -> `Text`),
    /// or `None` when none of the supported formats is present.
    fn read_content(&self) -> Result<Option<ClipboardContent>, PlatformError> {
        Ok(self.text()?.map(ClipboardContent::Text))
    }

    /// Replaces the clipboard with an image; advances [`Clipboard::sequence`].
    fn set_image(&self, _image: &ClipboardImage) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported(
            "this clipboard does not support images".into(),
        ))
    }

    /// Replaces the clipboard with a file list; advances [`Clipboard::sequence`].
    fn set_files(&self, _paths: &[PathBuf]) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported(
            "this clipboard does not support file lists".into(),
        ))
    }

    /// Returns a 32-byte fingerprint for echo-loop suppression of `image`.
    /// Platform implementations that decode PNG <-> DIB may hash canonical
    /// pixel data so different PNG compression settings still match.
    fn image_fingerprint(&self, image: &ClipboardImage) -> [u8; 32] {
        default_image_fingerprint(image)
    }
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

    fn read_content(&self) -> Result<Option<ClipboardContent>, PlatformError> {
        (**self).read_content()
    }

    fn set_image(&self, image: &ClipboardImage) -> Result<(), PlatformError> {
        (**self).set_image(image)
    }

    fn set_files(&self, paths: &[PathBuf]) -> Result<(), PlatformError> {
        (**self).set_files(paths)
    }

    fn image_fingerprint(&self, image: &ClipboardImage) -> [u8; 32] {
        (**self).image_fingerprint(image)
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

    fn read_content(&self) -> Result<Option<ClipboardContent>, PlatformError> {
        (**self).read_content()
    }

    fn set_image(&self, image: &ClipboardImage) -> Result<(), PlatformError> {
        (**self).set_image(image)
    }

    fn set_files(&self, paths: &[PathBuf]) -> Result<(), PlatformError> {
        (**self).set_files(paths)
    }

    fn image_fingerprint(&self, image: &ClipboardImage) -> [u8; 32] {
        (**self).image_fingerprint(image)
    }
}

/// The output scaling tier (design 7.4: original, 0.85, 0.66, 0.5). The v2
/// adaptation's resolution tiers and [`Encoder::rebuild_scaled`] share this
/// one type, so a tier chosen by the controller is exactly the tier the
/// encoder rebuilds at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScaleTier {
    /// The negotiated size, unscaled.
    #[default]
    Full,
    /// 85 % of the negotiated size, per side.
    S85,
    /// 66 % of the negotiated size, per side.
    S66,
    /// Half the negotiated size, per side.
    S50,
}

impl ScaleTier {
    /// The per-side scale factor: 1.0, 0.85, 0.66, 0.5.
    pub fn factor(self) -> f32 {
        match self {
            ScaleTier::Full => 1.0,
            ScaleTier::S85 => 0.85,
            ScaleTier::S66 => 0.66,
            ScaleTier::S50 => 0.5,
        }
    }

    /// The scaled `(width, height)`: `floor(w x factor)` floored to the next
    /// even value, each clamped at 2. Even dimensions are what the 4:2:0
    /// chroma format needs; flooring to even keeps one tier's answer
    /// deterministic for a given size, so successive scaled rebuilds cannot
    /// drift.
    pub fn scaled(self, width: u16, height: u16) -> (u16, u16) {
        let shrink = |v: u16| -> u16 {
            let scaled = (f32::from(v) * self.factor()).floor();
            ((scaled as u16) & !1).max(2)
        };
        (shrink(width), shrink(height))
    }
}

/// The encoder's capability report, read once at construction. It is only a
/// declaration: `intra_refresh` is the encoder's own `IsSupported` answer,
/// whether the knob really changes the stream stays on the debt list until
/// it is measured on real hardware.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EncoderCapabilities {
    /// Requests through [`Encoder::set_bitrate_kbps`] are really followed.
    pub bitrate_honoured: bool,
    /// [`Encoder::rebuild_scaled`] holds at the non-Full tiers too.
    pub scaled_rebuild: bool,
    /// The encoder claims to provide gradual intra refresh.
    pub intra_refresh: bool,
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

    #[test]
    fn scaled_sizes_floor_to_even_and_clamp_at_two() {
        // 1080p across the four tiers (design 7.4: original, 0.85, 0.66,
        // 0.5); 1920 x 0.66 floors to 1267, which floors to the even 1266.
        assert_eq!(ScaleTier::Full.scaled(1920, 1080), (1920, 1080));
        assert_eq!(ScaleTier::S85.scaled(1920, 1080), (1632, 918));
        assert_eq!(ScaleTier::S66.scaled(1920, 1080), (1266, 712));
        assert_eq!(ScaleTier::S50.scaled(1920, 1080), (960, 540));
        // 3 x 0.5 floors to 1, floors to the even 0, clamps at 2: the 4:2:0
        // chroma format needs even dimensions of at least 2.
        assert_eq!(ScaleTier::S50.scaled(3, 3), (2, 2));
    }

    #[test]
    fn the_default_encoder_claims_nothing_and_refuses_scaled_rebuilds() {
        let mut enc = MinimalEncoder;
        let caps = enc.capabilities();
        assert!(
            !caps.bitrate_honoured && !caps.scaled_rebuild && !caps.intra_refresh,
            "the default capability report must claim nothing, got: {caps:?}"
        );
        let err = enc.rebuild_scaled(2000, ScaleTier::S85).unwrap_err();
        assert!(
            matches!(err, PlatformError::Unsupported(_)),
            "the default scaled rebuild off Full must be Unsupported, got: {err}"
        );
        assert!(
            !enc.set_intra_refresh(Some(60)).unwrap(),
            "the default must answer Ok(false): intra refresh not provided"
        );
    }

    /// An implementor that overrides only `rebuild_at`, recording the bitrate
    /// it was handed: a `rebuild_scaled(.., Full)` call must land on it, so
    /// the Full tier inherits `rebuild_at`'s contract for free.
    struct RebuildAtRecorder {
        rebuilt_at: Option<u32>,
    }

    impl Encoder for RebuildAtRecorder {
        fn encode(
            &mut self,
            _frame: CapturedFrame,
            _force_keyframe: bool,
        ) -> Result<EncodedBytes, PlatformError> {
            Err(PlatformError::Unsupported("not a real encoder".into()))
        }

        fn rebuild_at(&mut self, bitrate_kbps: u32) -> Result<(), PlatformError> {
            self.rebuilt_at = Some(bitrate_kbps);
            Ok(())
        }
    }

    #[test]
    fn a_full_scale_rebuild_delegates_to_rebuild_at() {
        let mut enc = RebuildAtRecorder { rebuilt_at: None };
        enc.rebuild_scaled(1500, ScaleTier::Full).unwrap();
        assert_eq!(
            enc.rebuilt_at,
            Some(1500),
            "rebuild_scaled(Full) must delegate to rebuild_at with the bitrate"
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
