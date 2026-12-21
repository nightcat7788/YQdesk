//! Hardware abstraction traits: capture, encode, decode, present and input.
//!
//! `yq-core` must stay free of Windows, GPU and UI dependencies; the real
//! platform crate implements these traits on top of the actual media hardware.

use std::any::Any;
use std::sync::Arc;
use std::time::Duration;

use crate::protocol::{Codec, DisplayInfo, FrameHeader, InputKind};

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

/// Turns captured frames into [`EncodedBytes`]. The bitrate is fixed at
/// construction time; mid-stream adjustment is left to plan C.
pub trait Encoder: Send {
    fn encode(
        &mut self,
        frame: CapturedFrame,
        force_keyframe: bool,
    ) -> Result<EncodedBytes, PlatformError>;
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
