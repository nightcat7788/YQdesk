//! The platform-side texture handle behind [`VideoTexture`].
//!
//! `windows` 0.101 gives its COM/WinRT interface types (`ID3D11Texture2D`,
//! `Direct3D11CaptureFrame`, ...) `Send` and `Sync` impls, so [`WinTexture`]
//! is `Send + Sync` without any wrapper.

use std::any::Any;
use std::sync::Arc;

use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use yq_core::platform::{PlatformError, VideoTexture};

/// A video texture owned by this platform: the plain D3D11 texture the
/// encoder and presenter work on, plus an optional keepalive.
///
/// The keepalive's job is side effects at drop time: for WGC capture it
/// holds the live `Direct3D11CaptureFrame`, which keeps one of the capture
/// pool's buffers checked out for as long as the texture is in use. It is
/// never read back as its concrete type; only its Drop runs.
pub struct WinTexture {
    pub texture: ID3D11Texture2D,
    keepalive: Option<Box<dyn Any + Send + Sync>>,
}

// Stored as an `Arc` so [`WinTexture::as_video_texture`] can share one
// keepalive between every texture handle derived from it.
type SharedKeepalive = Arc<dyn Any + Send + Sync>;

impl WinTexture {
    /// Wraps a texture with no keepalive (owned copies, such as the DXGI
    /// per-frame safety copy).
    pub fn new(texture: ID3D11Texture2D) -> Self {
        Self {
            texture,
            keepalive: None,
        }
    }

    /// Wraps a texture whose backing storage is only valid while
    /// `keepalive` is alive (e.g. a WGC pool frame).
    pub fn with_keepalive(texture: ID3D11Texture2D, keepalive: impl Any + Send + Sync) -> Self {
        Self {
            texture,
            keepalive: Some(Box::new(Arc::new(keepalive) as SharedKeepalive)),
        }
    }

    /// The texture as the type-erased handle the core traits pass around.
    ///
    /// A keepalive travels along (shared via `Arc`), so a
    /// [`VideoTexture`] produced from a pooled WGC frame keeps that frame
    /// checked out for as long as it lives.
    pub fn as_video_texture(&self) -> VideoTexture {
        let keepalive = self
            .keepalive
            .as_ref()
            .and_then(|k| k.downcast_ref::<SharedKeepalive>())
            .cloned();
        VideoTexture::new(WinTexture {
            texture: self.texture.clone(),
            keepalive: keepalive.map(|k| Box::new(k) as Box<dyn Any + Send + Sync>),
        })
    }

    /// Recovers the D3D11 texture from a [`VideoTexture`] produced by this
    /// platform.
    pub fn from_video(video: &VideoTexture) -> Result<&ID3D11Texture2D, PlatformError> {
        video
            .downcast_ref::<WinTexture>()
            .map(|win| &win.texture)
            .ok_or_else(|| {
                PlatformError::Other("texture was not produced by yq-platform-windows".into())
            })
    }
}
