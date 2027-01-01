//! Zero-copy adaptive (2–4 slot) D3D11 BGRA8 DXGI shared-handle presenter for
//! Flutter Windows (`FlutterDesktopTextureRegistrar` GPU surface descriptor).
//!
//! Architecture:
//! - Two (up to four on demand) `DXGI_FORMAT_B8G8R8A8_UNORM` textures created with
//!   `D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE` and
//!   `D3D11_RESOURCE_MISC_SHARED`, each exposing its legacy DXGI shared handle
//!   via `IDXGIResource::GetSharedHandle`.
//! - The decode thread selects a writable slot checking `acquired_keeps`
//!   directly (so overlapping or out-of-order acquires on Flutter's raster
//!   thread can never have their texture overwritten):
//!   1. Pass 1: pick a slot that is neither `latest_ready` nor in
//!      `acquired_keeps` (with 4 slots, even when 2 slots are concurrently held
//!      by Flutter's dual-buffered raster thread and 1 slot is `latest_ready`,
//!      the 4th slot remains available).
//!   2. Pass 2: if 3 slots are in `acquired_keeps` and the 4th is an
//!      unacquired `latest_ready`, reclaim that 4th slot and clear
//!      `latest_ready = None` under the lock before conversion starts.
//!   3. Pass 3: if all 4 slots are simultaneously held in `acquired_keeps`,
//!      allocate a fresh shared BGRA8 texture outside the lock and swap it
//!      into a slot while leaving the old `ID3D11Texture2D` alive in
//!      `acquired_keeps` until `release_surface` fires.
//! - After `ColorConverter::nv12_to_bgra` + `GpuSync::flush_and_wait`,
//!   `latest_ready` is updated and the registered C callback fires so the
//!   Flutter Windows runner calls `MarkExternalTextureFrameAvailable`.
//! - `release_surface(slot_id, submitted_ns)` decrements `acquired_keeps` and
//!   pushes `(submitted_ns, monotonic_ns())` into the render-confirmation
//!   queue drained by [`Presenter::take_rendered`].

use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::{Arc, Mutex, PoisonError};

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_RESOURCE_MISC_SHARED,
    D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11DeviceContext, ID3D11ShaderResourceView,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12};
use windows::Win32::Graphics::Dxgi::IDXGIResource;
use windows::core::Interface;
use yq_core::clock::monotonic_ns;
use yq_core::platform::{PlatformError, Presenter, VideoTexture};

use crate::color::ColorConverter;
use crate::gpu::{Gpu, create_bgra_texture};
use crate::gpu_wait::GpuSync;
use crate::hdr_tonemap::BgraPass;
use crate::texture::WinTexture;

/// C callback fired after a converted BGRA8 frame finishes GPU sync.
pub type FrameReadyCallback = Option<unsafe extern "C" fn(user_data: *mut c_void)>;

/// Snapshot of a locked DXGI shared surface handed to the Flutter C++ runner.
#[derive(Clone, Copy, Debug)]
pub struct AcquiredDxgiSurface {
    pub dxgi_shared_handle: *mut c_void,
    pub width: u32,
    pub height: u32,
    pub slot_id: u32,
    pub submitted_ns: u64,
}

/// Maximum number of BGRA8 DXGI shared texture slots in the ring pool.
pub const SURFACE_SLOT_COUNT: usize = 4;

/// Cap on the render-confirmation queue so orphaned releases cannot grow
/// unbounded when no presenter is actively draining it.
const MAX_RENDERED_QUEUE: usize = 256;

struct TextureSlot {
    slot_id: u32,
    texture: ID3D11Texture2D,
    shared_handle: usize,
    width: u32,
    height: u32,
    submitted_ns: u64,
}

struct PoolState {
    generation: u64,
    frame_seq: u64,
    next_slot_id: u32,
    width: u32,
    height: u32,
    slots: [Option<TextureSlot>; SURFACE_SLOT_COUNT],
    latest_ready: Option<usize>,
    /// Keeps every slot texture currently checked out by Flutter alive (with
    /// refcount) even across out-of-order releases, resolution changes, or
    /// session teardowns.
    acquired_keeps: HashMap<u32, (ID3D11Texture2D, u32)>,
}

impl Default for PoolState {
    fn default() -> Self {
        Self {
            generation: 0,
            frame_seq: 0,
            next_slot_id: 1,
            width: 0,
            height: 0,
            slots: std::array::from_fn(|_| None),
            latest_ready: None,
            acquired_keeps: HashMap::new(),
        }
    }
}

impl PoolState {
    fn check_generation(&self, generation: u64) -> Result<(), PlatformError> {
        if self.generation != generation {
            return Err(PlatformError::Other("retired video presenter".into()));
        }
        Ok(())
    }

    fn alloc_slot_id(&mut self) -> u32 {
        let id = self.next_slot_id;
        self.next_slot_id = self.next_slot_id.wrapping_add(1).max(1);
        id
    }
}

struct CallbackState {
    cb: FrameReadyCallback,
    user_data: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotPick {
    /// Pass 1: slot is neither `latest_ready` nor acquired.
    ReuseIdle(usize),
    /// Pass 2: 3 slots are acquired; 4th is unacquired `latest_ready`, so
    /// reclaim it and clear `latest_ready` before writing.
    ReclaimLatest(usize),
    /// Pass 3: all 4 slots are currently acquired; allocate a fresh shared
    /// texture and swap it into the chosen slot index.
    ReplaceAcquired(usize),
}

/// Pure 3-pass slot selection over `[slot_id; 4]`, `latest_ready`, and the
/// set of currently acquired slot IDs (`is_acquired`).
fn select_writable_slot(
    slot_ids: [u32; SURFACE_SLOT_COUNT],
    latest_ready: Option<usize>,
    mut is_acquired: impl FnMut(u32) -> bool,
) -> SlotPick {
    let acquired = slot_ids.map(&mut is_acquired);

    // Pass 1: neither latest_ready nor acquired.
    for (idx, &acq) in acquired.iter().enumerate() {
        if Some(idx) != latest_ready && !acq {
            return SlotPick::ReuseIdle(idx);
        }
    }

    // Pass 2: unacquired latest_ready (when the other 3 slots are acquired).
    if let Some(latest) = latest_ready
        && !acquired[latest]
    {
        return SlotPick::ReclaimLatest(latest);
    }

    // Pass 3: all 4 slots are currently acquired; never overwrite an acquired
    // texture in-place — pick a non-latest slot to swap a fresh texture into.
    for idx in 0..SURFACE_SLOT_COUNT {
        if Some(idx) != latest_ready {
            return SlotPick::ReplaceAcquired(idx);
        }
    }
    SlotPick::ReplaceAcquired(0)
}

/// Allocates one BGRA8 shared D3D11 texture and returns `(texture, handle)`.
fn allocate_shared_bgra(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<(ID3D11Texture2D, usize), PlatformError> {
    let texture = create_bgra_texture(
        device,
        width,
        height,
        D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE,
        D3D11_RESOURCE_MISC_SHARED,
    )?;
    let resource: IDXGIResource = texture
        .cast()
        .map_err(|e| PlatformError::Other(format!("cast IDXGIResource: {e}")))?;
    // SAFETY: `texture` was created with `D3D11_RESOURCE_MISC_SHARED`;
    // the returned legacy DXGI shared handle remains valid while
    // `texture` is alive and must not be passed to `CloseHandle`.
    let handle = unsafe { resource.GetSharedHandle() }
        .map_err(|e| PlatformError::Other(format!("GetSharedHandle: {e}")))?;
    if handle.is_invalid() {
        return Err(PlatformError::Other(
            "IDXGIResource::GetSharedHandle returned null handle".into(),
        ));
    }
    Ok((texture, handle.0 as usize))
}

/// Thread-safe quad-buffered DXGI shared-surface pool shared between the
/// FFI boundary (Flutter raster thread) and [`FlutterDxgiPresenter`] (decode
/// thread).
pub struct FlutterSurfacePool {
    state: Mutex<PoolState>,
    callback: Mutex<CallbackState>,
    rendered: Mutex<VecDeque<(u64, u64)>>,
}

impl Default for FlutterSurfacePool {
    fn default() -> Self {
        Self::new()
    }
}

impl FlutterSurfacePool {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(PoolState::default()),
            callback: Mutex::new(CallbackState {
                cb: None,
                user_data: 0,
            }),
            rendered: Mutex::new(VecDeque::new()),
        }
    }

    /// Registers or clears the C callback invoked whenever a new frame is
    /// ready to be acquired by Flutter.
    pub fn set_frame_callback(&self, cb: FrameReadyCallback, user_data: *mut c_void) {
        let mut guard = self.callback.lock().unwrap_or_else(PoisonError::into_inner);
        guard.cb = cb;
        guard.user_data = user_data as usize;
    }

    /// Locks the newest completed BGRA8 shared texture slot for Flutter's
    /// compositor and returns its descriptor.
    pub fn acquire_surface(&self) -> Option<AcquiredDxgiSurface> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let idx = state.latest_ready?;
        let (slot_id, shared_handle, width, height, submitted_ns, tex_clone) = {
            let slot = state.slots[idx].as_ref()?;
            (
                slot.slot_id,
                slot.shared_handle,
                slot.width,
                slot.height,
                slot.submitted_ns,
                slot.texture.clone(),
            )
        };
        state
            .acquired_keeps
            .entry(slot_id)
            .and_modify(|(_, count)| *count = count.saturating_add(1))
            .or_insert((tex_clone, 1));
        Some(AcquiredDxgiSurface {
            dxgi_shared_handle: shared_handle as *mut c_void,
            width,
            height,
            slot_id,
            submitted_ns,
        })
    }

    /// Unlocks a previously acquired slot and records the hardware render
    /// completion timestamp for glass-to-glass latency accounting.
    pub fn release_surface(&self, slot_id: u32, submitted_ns: u64) {
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((_, count)) = state.acquired_keeps.get_mut(&slot_id) {
                if *count > 1 {
                    *count -= 1;
                } else {
                    state.acquired_keeps.remove(&slot_id);
                }
            }
        }

        if submitted_ns > 0 {
            let done_ns = monotonic_ns();
            let mut queue = self.rendered.lock().unwrap_or_else(PoisonError::into_inner);
            if queue.len() >= MAX_RENDERED_QUEUE {
                queue.pop_front();
            }
            queue.push_back((submitted_ns, done_ns));
        }
    }

    /// Clears active slots when a streaming session ends while keeping any
    /// in-flight textures in `acquired_keeps` alive until Flutter releases them.
    pub fn clear_active(&self) {
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.generation = state.generation.wrapping_add(1);
            state.slots = std::array::from_fn(|_| None);
            state.latest_ready = None;
            state.width = 0;
            state.height = 0;
        }
        self.rendered
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    /// Preallocated slots and failed conversions are not published frames.
    /// Read the counter and dimensions in the same critical section as publish.
    pub fn frame_metrics(&self) -> (u64, u32, u32) {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.latest_ready.is_none() {
            return (0, 0, 0);
        }
        (state.frame_seq, state.width, state.height)
    }

    /// Pops one `(submitted_ns, render_done_ns)` pair, oldest first.
    pub fn take_rendered(&self) -> Option<(u64, u64)> {
        self.rendered
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
    }

    fn ensure_slots_and_pick_writable(
        &self,
        generation: u64,
        device: &ID3D11Device,
        width: u32,
        height: u32,
    ) -> Result<(usize, u32, ID3D11Texture2D), PlatformError> {
        // Keep two buffers warm. Grow only when Flutter is still reading
        // an older frame and the next write needs a separate texture.
        let pending = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.check_generation(generation)?;
            if state.width == width && state.height == height && state.slots[0].is_some() {
                // Zero is reserved by alloc_slot_id and never checked out.
                let ids = state
                    .slots
                    .each_ref()
                    .map(|s| s.as_ref().map_or(0, |s| s.slot_id));
                let pick = select_writable_slot(ids, state.latest_ready, |id| {
                    id != 0 && state.acquired_keeps.contains_key(&id)
                });
                match pick {
                    SlotPick::ReuseIdle(idx) | SlotPick::ReclaimLatest(idx) => {
                        if pick == SlotPick::ReclaimLatest(idx) {
                            state.latest_ready = None;
                        }
                        if let Some(slot) = &state.slots[idx] {
                            return Ok((idx, slot.slot_id, slot.texture.clone()));
                        }
                        Some(idx)
                    }
                    SlotPick::ReplaceAcquired(idx) => Some(idx),
                }
            } else {
                None
            }
        };

        // Allocate outside the lock. Even if all four slots were held,
        // acquired_keeps retains every old texture until the raster callback.
        let (texture, shared_handle) = allocate_shared_bgra(device, width, height)?;
        let mut slot = TextureSlot {
            slot_id: 0,
            texture,
            shared_handle,
            width,
            height,
            submitted_ns: 0,
        };
        if let Some(idx) = pending {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.check_generation(generation)?;
            if state.width == width && state.height == height && state.slots[0].is_some() {
                slot.slot_id = state.alloc_slot_id();
                let result = (idx, slot.slot_id, slot.texture.clone());
                if state.latest_ready == Some(idx) {
                    state.latest_ready = None;
                }
                state.slots[idx] = Some(slot);
                return Ok(result);
            }
        }

        // First frame or resize. Don't drop the old pool if allocation fails.
        let (texture, shared_handle) = allocate_shared_bgra(device, width, height)?;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.check_generation(generation)?;
        slot.slot_id = state.alloc_slot_id();
        let result = (0, slot.slot_id, slot.texture.clone());
        state.slots = std::array::from_fn(|_| None);
        state.slots[0] = Some(slot);
        state.slots[1] = Some(TextureSlot {
            slot_id: state.alloc_slot_id(),
            texture,
            shared_handle,
            width,
            height,
            submitted_ns: 0,
        });
        state.width = width;
        state.height = height;
        state.latest_ready = None;
        Ok(result)
    }

    fn publish_slot(
        &self,
        generation: u64,
        idx: usize,
        slot_id: u32,
        submitted_ns: u64,
    ) -> Result<(), PlatformError> {
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.check_generation(generation)?;
            if let Some(slot) = state.slots[idx].as_mut()
                && slot.slot_id == slot_id
            {
                slot.submitted_ns = submitted_ns;
                state.latest_ready = Some(idx);
                state.frame_seq = state.frame_seq.wrapping_add(1).max(1);
            } else {
                return Err(PlatformError::Other("retired video slot".into()));
            }
        }

        // Copy callback out before invoking so a re-entrant acquire cannot deadlock.
        let (cb, user_data) = {
            let guard = self.callback.lock().unwrap_or_else(PoisonError::into_inner);
            (guard.cb, guard.user_data)
        };
        if let Some(func) = cb {
            // SAFETY: caller registered `func` and `user_data` via FFI for
            // cross-thread frame-ready notifications.
            unsafe {
                func(user_data as *mut c_void);
            }
        }
        Ok(())
    }
}

/// A single reusable GPU surface for the HD receiver. The measurement harness
/// scores the conversion and its filtered result from the exact same frame.
pub struct HdTextPass {
    shader: BgraPass,
    input: ID3D11Texture2D,
    input_srv: ID3D11ShaderResourceView,
    size: (u32, u32),
}

impl HdTextPass {
    /// Leave smaller desktops alone. The HD profiles are measured from full HD up.
    pub fn new(
        device: &ID3D11Device,
        width: u32,
        height: u32,
    ) -> Result<Option<Self>, PlatformError> {
        if u64::from(width) * u64::from(height) < 1920 * 1080 {
            return Ok(None);
        }
        let input = create_bgra_texture(
            device,
            width,
            height,
            D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE,
            Default::default(),
        )?;
        let mut input_srv: Option<ID3D11ShaderResourceView> = None;
        unsafe {
            device
                .CreateShaderResourceView(&input, None, Some(&mut input_srv))
                .map_err(|e| PlatformError::Other(format!("CreateShaderResourceView(hd_text): {e}")))?;
        }
        let input_srv = input_srv.ok_or_else(|| {
            PlatformError::Other("CreateShaderResourceView(hd_text) returned null".into())
        })?;
        Ok(Some(Self {
            shader: BgraPass::for_hd_text(device)?,
            input,
            input_srv,
            size: (width, height),
        }))
    }

    /// Destination of the existing NV12 to BGRA video processor.
    pub fn input(&self) -> &ID3D11Texture2D {
        &self.input
    }

    /// Draw into the selected shared surface before the presenter's normal fence.
    pub fn draw(
        &mut self,
        context: &ID3D11DeviceContext,
        dst: &ID3D11Texture2D,
    ) -> Result<(), PlatformError> {
        self.shader.draw_with_srv(context, &self.input_srv, dst)
    }
}

/// [`Presenter`] implementation that converts decoded NV12 frames into the
/// shared [`FlutterSurfacePool`]'s quad-buffered BGRA8 DXGI shared textures.
pub struct FlutterDxgiPresenter {
    generation: u64,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    gpu_sync: GpuSync,
    converter: ColorConverter,
    hd_text: Option<HdTextPass>,
    pool: Arc<FlutterSurfacePool>,
}

impl FlutterDxgiPresenter {
    /// Creates a presenter bound to `gpu` and publishing frames into `pool`.
    /// Pre-allocates two shared textures for known dimensions. The pool
    /// automatically grows up to four slots and resets on resize.
    pub fn new(
        gpu: &Gpu,
        pool: Arc<FlutterSurfacePool>,
        initial_width: u32,
        initial_height: u32,
    ) -> Result<Self, PlatformError> {
        let generation = pool
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .generation;
        let converter = ColorConverter::new(gpu)?;
        let gpu_sync = GpuSync::new(&gpu.device)?;
        if initial_width > 0 && initial_height > 0 {
            let _ = pool.ensure_slots_and_pick_writable(
                generation,
                &gpu.device,
                initial_width,
                initial_height,
            )?;
        }
        Ok(Self {
            generation,
            device: gpu.device.clone(),
            context: gpu.context.clone(),
            gpu_sync,
            converter,
            hd_text: None,
            pool,
        })
    }

    /// Opt in only for the negotiated HD tier. Filter setup must never prevent
    /// the session from displaying video on an unsupported device.
    pub fn enable_hd_text(&mut self, width: u32, height: u32) {
        self.hd_text = HdTextPass::new(&self.device, width, height).unwrap_or_else(|e| {
            tracing::warn!(%e, "HD text filter unavailable");
            None
        });
    }
}

impl Presenter for FlutterDxgiPresenter {
    fn present(&mut self, texture: &VideoTexture) -> Result<u64, PlatformError> {
        let src_tex = WinTexture::from_video(texture)?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `src_tex` is a valid D3D11 texture reference.
        unsafe { src_tex.GetDesc(&mut desc) };
        let width = desc.Width;
        let height = desc.Height;
        if width == 0 || height == 0 {
            return Err(PlatformError::Other(
                "decoded texture has zero dimensions".into(),
            ));
        }

        let (idx, slot_id, dst_tex) = self.pool.ensure_slots_and_pick_writable(
            self.generation,
            &self.device,
            width,
            height,
        )?;

        match desc.Format {
            DXGI_FORMAT_NV12 => {
                if self.hd_text.as_ref().is_some_and(|p| p.size != (width, height)) {
                    // Release old-resolution input surface and retired RTV refs immediately on resize.
                    self.hd_text = HdTextPass::new(&self.device, width, height).ok().flatten();
                }
                let pass = self.hd_text.as_mut().filter(|p| p.size == (width, height));
                let target = pass.as_deref().map_or(&dst_tex, HdTextPass::input);
                self.converter
                    .nv12_to_bgra(&self.context, src_tex, target, width, height)?;
                if let Some(pass) = pass
                    && let Err(e) = pass.draw(&self.context, &dst_tex)
                {
                    tracing::warn!(%e, "HD text filter failed, reverting to unfiltered video");
                    // Both textures are same-sized BGRA surfaces on this device.
                    unsafe { self.context.CopyResource(&dst_tex, pass.input()) };
                    self.hd_text = None;
                }
            }
            DXGI_FORMAT_B8G8R8A8_UNORM => {
                // Direct GPU copy for true-color 4:4:4 BGRA8 frames — zero chroma subsampling.
                unsafe {
                    self.context.CopyResource(&dst_tex, src_tex);
                }
            }
            other => {
                return Err(PlatformError::Other(format!(
                    "unsupported decoded texture format for Flutter presenter: {other:?}"
                )));
            }
        }
        self.gpu_sync.flush_and_wait(&self.context)?;

        let submitted_ns = monotonic_ns();
        self.pool
            .publish_slot(self.generation, idx, slot_id, submitted_ns)?;
        Ok(submitted_ns)
    }

    fn take_rendered(&mut self) -> Option<(u64, u64)> {
        self.pool.take_rendered()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn two_acquired_plus_latest_ready_picks_fourth_idle_slot_without_jitter() {
        // High-refresh dual-buffered rasterization:
        // 2 slots concurrently held by Flutter's raster thread (id=1, id=2) +
        // 1 slot published as `latest_ready` (idx=2, id=3).
        // With 4 slots, idx=3 (id=4) MUST hit Pass 1 `ReuseIdle(3)` directly!
        let slot_ids = [1, 2, 3, 4];
        let acquired: HashSet<u32> = [1, 2].into_iter().collect();

        let pick = select_writable_slot(slot_ids, Some(2), |id| acquired.contains(&id));
        assert_eq!(pick, SlotPick::ReuseIdle(3));
    }

    #[test]
    fn three_acquired_slots_with_unacquired_latest_reclaims_latest_safely() {
        let slot_ids = [10, 11, 12, 13];
        let acquired: HashSet<u32> = [10, 11, 12].into_iter().collect();

        // idx 3 is latest_ready and unacquired -> Pass 2 reclaims idx 3.
        let pick = select_writable_slot(slot_ids, Some(3), |id| acquired.contains(&id));
        assert_eq!(pick, SlotPick::ReclaimLatest(3));
    }

    #[test]
    fn all_four_slots_acquired_requests_fresh_replacement_never_overwrites() {
        let slot_ids = [20, 21, 22, 23];
        let acquired: HashSet<u32> = [20, 21, 22, 23].into_iter().collect();

        let pick = select_writable_slot(slot_ids, Some(1), |id| acquired.contains(&id));
        assert_eq!(pick, SlotPick::ReplaceAcquired(0));
    }

    #[test]
    fn fresh_allocation_never_inherits_a_published_frame_after_reset() {
        let pool = FlutterSurfacePool::new();
        {
            let mut state = pool.state.lock().unwrap();
            state.frame_seq = 19;
            state.width = 800;
            state.height = 600;
            state.latest_ready = Some(0);
        }
        assert_eq!(pool.frame_metrics(), (19, 800, 600));
        pool.clear_active();
        {
            let mut state = pool.state.lock().unwrap();
            state.width = 1920;
            state.height = 1080;
        }
        assert_eq!(pool.frame_metrics(), (0, 0, 0));
        assert!(pool.publish_slot(0, 0, 1, 42).is_err());
        assert!(pool.publish_slot(1, 0, 1, 42).is_err());
        assert_eq!(pool.frame_metrics(), (0, 0, 0));
    }

    #[test]
    fn dxgi_pool_grows_only_for_in_flight_frames_and_resets_on_resize() {
        let Ok(gpu) = crate::gpu::pick_render_gpu() else {
            eprintln!("DXGI hardware unavailable");
            return;
        };
        let pool = FlutterSurfacePool::new();
        let count = || pool.state.lock().unwrap().slots.iter().flatten().count();
        let produce = |width| {
            let (idx, id, _) = pool
                .ensure_slots_and_pick_writable(0, &gpu.device, width, 128)
                .unwrap();
            pool.publish_slot(0, idx, id, 42).unwrap();
            id
        };
        let first = produce(128);
        produce(128);
        assert_eq!(produce(128), first);
        assert_eq!(count(), 2);
        let mut held = Vec::new();
        for expected in [2, 3, 4, 4] {
            held.push(pool.acquire_surface().unwrap().slot_id);
            assert!(!held.contains(&produce(128)));
            assert_eq!(count(), expected);
        }
        assert!(!held.contains(&produce(256)));
        assert_eq!(count(), 2);
        assert_eq!(pool.state.lock().unwrap().acquired_keeps.len(), 4);
        for id in held.into_iter().rev() {
            pool.release_surface(id, 42);
        }
        assert!(pool.state.lock().unwrap().acquired_keeps.is_empty());
        let previous = pool.frame_metrics().0;
        pool.clear_active();
        assert!(
            pool.ensure_slots_and_pick_writable(0, &gpu.device, 256, 128)
                .is_err()
        );
        let (idx, id, _) = pool
            .ensure_slots_and_pick_writable(1, &gpu.device, 256, 128)
            .unwrap();
        assert_eq!(pool.frame_metrics(), (0, 0, 0));
        assert!(pool.publish_slot(0, idx, id, 55).is_err());
        assert_eq!(pool.frame_metrics(), (0, 0, 0));
        pool.publish_slot(1, idx, id, 56).unwrap();
        assert_eq!(pool.frame_metrics(), (previous + 1, 256, 128));
    }

    #[test]
    fn release_surface_pushes_render_confirmation_timestamps() {
        let _ = monotonic_ns();
        std::thread::sleep(std::time::Duration::from_millis(1));
        let pool = FlutterSurfacePool::new();
        assert!(pool.acquire_surface().is_none());
        pool.release_surface(42, 123_456);
        let pair = pool.take_rendered().expect("render confirmation queued");
        assert_eq!(pair.0, 123_456);
        assert!(pair.1 > 0);
        assert!(pool.take_rendered().is_none());
    }
}
