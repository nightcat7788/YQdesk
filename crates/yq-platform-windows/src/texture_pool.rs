//! A small pool of BGRA copy targets for the DXGI capture path.
//!
//! The duplicated desktop image is only guaranteed valid until
//! `ReleaseFrame`, so `DxgiCapture` copies every frame into a texture it
//! owns. One shared copy target would tear when capture and encode run on
//! concurrent threads - the capture thread could copy the next frame into
//! it while the encoder is still reading the previous one - so the pool
//! keeps up to four copy targets in rotation: [`TexturePool::take`] hands
//! out a free texture (or lazily creates one while fewer than four are
//! outstanding), and the [`PooledTexture`] guard returns it to the free
//! list on drop. When all four are still outstanding the frame is skipped
//! (`take` returns `Ok(None)`, latest-wins) and the skip is counted in
//! [`TexturePool::exhausted_skips`].

use std::sync::{Arc, Mutex};

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_RESOURCE_MISC_FLAG, ID3D11Device, ID3D11Texture2D,
};

use yq_core::platform::PlatformError;

use crate::gpu::create_bgra_texture;

/// How many copy targets may be outstanding (handed out and not yet
/// returned) at once.
const MAX_OUTSTANDING: usize = 4;

/// The pool state behind the guard-sharing [`Arc`].
struct PoolInner {
    device: ID3D11Device,
    /// Every texture is created with the duplication's size, so
    /// `CopyResource` never needs a resize check beyond the one
    /// `DxgiCapture` already performs against the delivered frame.
    size: (u32, u32),
    bind: D3D11_BIND_FLAG,
    free: Vec<ID3D11Texture2D>,
    outstanding: usize,
    exhausted: u64,
}

/// Up to four BGRA copy targets of one fixed size, handed out as
/// [`PooledTexture`] guards.
pub(crate) struct TexturePool {
    inner: Arc<Mutex<PoolInner>>,
}

/// One pool texture while it is handed out. Returns its texture to the
/// pool's free list on drop, so the frame it backs stays valid for exactly
/// as long as the holder keeps it.
pub(crate) struct PooledTexture {
    texture: ID3D11Texture2D,
    inner: Arc<Mutex<PoolInner>>,
}

impl TexturePool {
    /// Creates an empty pool; textures are created lazily in
    /// [`TexturePool::take`] at the given size.
    pub(crate) fn new(device: ID3D11Device, size: (u32, u32)) -> Self {
        Self::new_with_bind(device, size, D3D11_BIND_FLAG(0))
    }

    /// Creates an empty pool whose BGRA textures carry `bind` (for example
    /// `D3D11_BIND_RENDER_TARGET` when converting HDR/ACM FP16 frames on GPU).
    pub(crate) fn new_with_bind(
        device: ID3D11Device,
        size: (u32, u32),
        bind: D3D11_BIND_FLAG,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new(PoolInner {
                device,
                size,
                bind,
                free: Vec::new(),
                outstanding: 0,
                exhausted: 0,
            })),
        }
    }

    /// Hands out a free copy target, creating one while fewer than
    /// [`MAX_OUTSTANDING`] are outstanding. `Ok(None)` when the pool is
    /// exhausted: every texture is still in flight, the caller should skip
    /// the frame (latest-wins), and the skip shows up in
    /// [`TexturePool::exhausted_skips`].
    pub(crate) fn take(&self) -> Result<Option<PooledTexture>, PlatformError> {
        let mut inner = match self.inner.lock() {
            Ok(inner) => inner,
            // Recoverable only by the poisoner panicking; nothing inside the
            // lock scope below can panic, so treat this as a GPU-path error.
            Err(_) => {
                return Err(PlatformError::Other("texture pool lock poisoned".into()));
            }
        };
        let texture = if let Some(texture) = inner.free.pop() {
            texture
        } else if inner.outstanding < MAX_OUTSTANDING {
            create_bgra_texture(
                &inner.device,
                inner.size.0,
                inner.size.1,
                inner.bind,
                D3D11_RESOURCE_MISC_FLAG(0),
            )?
        } else {
            inner.exhausted += 1;
            return Ok(None);
        };
        inner.outstanding += 1;
        Ok(Some(PooledTexture {
            texture,
            inner: Arc::clone(&self.inner),
        }))
    }

    /// `take` calls that found the pool exhausted (frames skipped,
    /// latest-wins).
    pub(crate) fn exhausted_skips(&self) -> u64 {
        // A poisoned lock cannot report a count; the zero case is
        // unreachable in practice (see `take`).
        self.inner.lock().map(|inner| inner.exhausted).unwrap_or(0)
    }
}

impl PooledTexture {
    /// The copy target to blit the desktop image into.
    pub(crate) fn texture(&self) -> &ID3D11Texture2D {
        &self.texture
    }
}

impl Drop for PooledTexture {
    fn drop(&mut self) {
        // Push a fresh reference; this guard's own reference drops right
        // after. On a poisoned lock the texture is simply released instead
        // of pooled, which only costs an allocation on the next take.
        if let Ok(mut inner) = self.inner.lock() {
            inner.free.push(self.texture.clone());
            inner.outstanding -= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    // Both handles travel across threads in the product (the guard lives
    // and drops wherever the encoder's frame handle ends up), so pin the
    // guarantee down at compile time; this needs no GPU.
    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn pool_and_guard_are_send_and_sync() {
        assert_send_sync::<super::TexturePool>();
        assert_send_sync::<super::PooledTexture>();
    }
}
