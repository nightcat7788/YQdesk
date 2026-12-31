//! A synthetic [`Capture`]: deterministic, per-frame-varying BGRA textures
//! at a requested size and cadence, drawn on a given [`Gpu`]'s D3D11
//! device. It exists because the reference machine's only panel is
//! 3072x1920 at 60 Hz (design section 4): the 4K targets (the M6 median,
//! the M8 bitrate band, the 35 ms exit condition) can only be exercised
//! end to end with a synthetic 4K source standing in for the capture.
//!
//! Where the pixels come from: the expensive parts never cross the bus
//! twice. The static pattern is uploaded once at construction; every frame
//! is GPU-side work (a full-frame window copy of a scroll base for
//! [`SynthDetail::Rich`], a 64x64 block restore for [`SynthDetail::Plain`])
//! plus at most a few hundred KB of fresh CPU-side noise. A full 4K BGRA
//! frame is 33 MB; uploading one per frame from the CPU would cost ~16 ms
//! at the machine's measured ~2 GB/s - an entire frame budget - so nothing
//! per-frame crosses the bus except the noise strips.
//!
//! Cadence: a frame is due every `1_000_000_000 / fps` ns on the
//! `monotonic_ns()` timeline. The wait is `std::thread::sleep` down to the
//! last ~1.5 ms and a spin after that: the plan C probe measured
//! `thread::sleep` rounding (up to ~2.2 ms) and tokio timers firing a
//! whole system tick late (p50 8-9 ms), and neither fits a 16.7 ms frame
//! interval. `next_frame` returns the due frame, or `Ok(None)` when the
//! caller's timeout expires first - the same polling contract the DXGI
//! capture gives the sender pipeline and the fps cap. The first frame goes
//! out at once (a session's first frame waits for nothing) and anchors the
//! grid; a frame whose generation overran its interval re-anchors at
//! "now + interval" instead of catching up with a burst.
//!
//! Textures rotate through a small pool, one more consumer-depth than the
//! pipeline ever holds: a consumer may still be reading frame n while n+1
//! is drawn, so a texture is only reused several frames later. Every frame
//! is flushed before it is handed over, so its content is final at
//! `capture_ns` - the same discipline the DXGI capture keeps before
//! `ReleaseFrame`.

use core::ffi::c_void;
use std::time::Duration;

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_BOX, D3D11_RESOURCE_MISC_FLAG, ID3D11DeviceContext, ID3D11Texture2D,
};

use yq_core::clock::monotonic_ns;
use yq_core::platform::{Capture, CapturedFrame, PlatformError};
use yq_core::protocol::DisplayInfo;

use crate::gpu::{Gpu, create_bgra_texture, upload_bytes};
use crate::gpu_wait::GpuSync;
use crate::texture::WinTexture;

/// How many frames may be in flight before a texture is reused (the DXGI
/// capture's pool carries the same bound).
const POOL: usize = 4;

/// The scroll modulus of the rich pattern: its checker repeats every 8 px,
/// so the base is `SCROLL` px wider and taller than the frame and the
/// window offset is `frame_no % SCROLL`.
const SCROLL: u32 = 8;

/// The moving block's size on the plain pattern.
const BLOCK: u32 = 64;

/// How much entropy the source carries per frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SynthDetail {
    /// Cheap content: a static gradient background, one 64x64 block that
    /// moves per frame. Two small GPU ops per frame, no CPU pattern work -
    /// the cheap side the CBR padding budget is read against (Task 4).
    Plain,
    /// Expensive content: a checkerboard scrolled one pixel per frame (one
    /// full-frame GPU copy) plus two fresh LCG noise blocks per frame
    /// (incompressible, so the encoder really has bits to spend). At
    /// 1080p60 this is Task 4's rich pattern (~9-10 Mbit/s); at 4K60 it
    /// demands roughly four times that.
    Rich,
}

/// The moving block's size on the plain pattern, clamped to the frame (a
/// source smaller than the block still gets the biggest block that fits -
/// the same rule [`noise_layout`] applies to the noise blocks - so every
/// size the constructor accepts draws a box inside the texture).
fn block_size(w: u32, h: u32) -> (u32, u32) {
    (BLOCK.min(w), BLOCK.min(h))
}

/// Position of the plain pattern's moving block for `frame_no` (the same
/// recipe as `synth::make_bgra_pattern`'s square); the position range
/// follows from [`block_size`], so the block never leaves the frame.
fn moving_block(w: u32, h: u32, frame_no: u64) -> (u32, u32) {
    let (bw, bh) = block_size(w, h);
    let x = frame_no.wrapping_mul(13) % u64::from(w.saturating_sub(bw) + 1);
    let y = frame_no.wrapping_mul(7) % u64::from(h.saturating_sub(bh) + 1);
    (x as u32, y as u32)
}

/// Sizes of the two noise blocks at a frame height: Task 4's rich pattern
/// at 1080p (96x54 and 56x56), scaled linearly in whole steps of the
/// height, so 4K carries four times the area - and roughly four times the
/// per-frame demand.
fn noise_block_sizes(height: u32) -> [(u32, u32); 2] {
    let step = (height / 1080).max(1);
    [(96 * step, 54 * step), (56 * step, 56 * step)]
}

/// The noise blocks clamped to a capture size (a source smaller than the
/// pattern's largest block still gets the biggest blocks that fit).
fn noise_layout(width: u32, height: u32) -> [(u32, u32); 2] {
    noise_block_sizes(height).map(|(bw, bh)| (bw.min(width), bh.min(height)))
}

/// Origin of noise block `which` for `frame_no` (Task 4's movement: the
/// first block sweeps from the top left, the second from the bottom right).
fn noise_block_origin(w: u32, h: u32, bw: u32, bh: u32, frame_no: u64, which: usize) -> (u32, u32) {
    let f = frame_no;
    let (span_x, span_y) = (
        u64::from(w.saturating_sub(bw).max(1)),
        u64::from(h.saturating_sub(bh).max(1)),
    );
    match which {
        0 => (
            (f.wrapping_mul(37) % span_x) as u32,
            (f.wrapping_mul(23) % span_y) as u32,
        ),
        _ => (
            w.saturating_sub(bw)
                .saturating_sub((f.wrapping_mul(19) % span_x) as u32),
            h.saturating_sub(bh)
                .saturating_sub((f.wrapping_mul(29) % span_y) as u32),
        ),
    }
}

/// Per-frame seed of noise block `which`: varies every frame, differs
/// between the blocks, never zero (the LCG below keeps its low bit set).
fn noise_seed(frame_no: u64, which: usize) -> u64 {
    frame_no ^ 0x5DEE_CE66Du64.wrapping_mul(which as u64 + 1) | 1
}

/// Fills a tightly packed BGRA buffer with fresh LCG noise (B, G, R from
/// three bit slices of one state, alpha opaque). Deterministic in `seed`.
fn fill_noise(out: &mut [u8], seed: u64) {
    let mut s = seed;
    for px in out.as_chunks_mut::<4>().0 {
        s = s
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        px[0] = (s >> 33) as u8;
        px[1] = (s >> 41) as u8;
        px[2] = (s >> 25) as u8;
        px[3] = 255;
    }
}

/// The static plain background (the recipe of `synth::make_bgra_pattern`
/// without the moving square): horizontal gradient on B, vertical gradient
/// on G, a 64-pixel checker on R, opaque alpha. Uploaded once.
fn plain_background(w: u32, h: u32) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut buf = vec![0u8; w * h * 4];
    let (pixels, _) = buf.as_chunks_mut::<4>();
    for (y, row) in pixels.chunks_exact_mut(w).enumerate() {
        let g = ((y * 255) / h.saturating_sub(1).max(1)) as u8;
        let checker_row = (y >> 6) & 1;
        for (x, px) in row.iter_mut().enumerate() {
            px[0] = ((x * 255) / w.saturating_sub(1).max(1)) as u8;
            px[1] = g;
            px[2] = if ((x >> 6) ^ checker_row) & 1 == 1 {
                90
            } else {
                30
            };
            px[3] = 255;
        }
    }
    buf
}

/// The rich scroll base, `SCROLL` px wider and taller than the frame so a
/// window at offset `frame_no % SCROLL` never reads past it: the same
/// gradients as the plain background, plus a 4x4 checker on R (period 8)
/// whose phase the scrolling window advances one pixel per frame.
/// Uploaded once.
fn rich_base(w: u32, h: u32) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut buf = vec![0u8; w * h * 4];
    let (pixels, _) = buf.as_chunks_mut::<4>();
    for (y, row) in pixels.chunks_exact_mut(w).enumerate() {
        let g = ((y * 255) / h.saturating_sub(1).max(1)) as u8;
        for (x, px) in row.iter_mut().enumerate() {
            px[0] = ((x * 255) / w.saturating_sub(1).max(1)) as u8;
            px[1] = g;
            px[2] = if ((x >> 2) ^ (y >> 2)) & 1 == 1 {
                70
            } else {
                30
            };
            px[3] = 255;
        }
    }
    buf
}

/// A `D3D11_BOX` for the pixel rectangle at (`x`, `y`) of `size`.
fn pixel_region(x: u32, y: u32, w: u32, h: u32) -> D3D11_BOX {
    D3D11_BOX {
        left: x,
        top: y,
        front: 0,
        right: x + w,
        bottom: y + h,
        back: 1,
    }
}

/// Uploads a tightly packed BGRA buffer into the pixel rectangle `region`
/// (the per-frame noise strips and the plain block: small
/// `UpdateSubresource` calls, never a whole frame).
fn update_region(
    context: &ID3D11DeviceContext,
    tex: &ID3D11Texture2D,
    region: &D3D11_BOX,
    data: &[u8],
) -> Result<(), PlatformError> {
    let (w, h) = (region.right - region.left, region.bottom - region.top);
    let row = w * 4;
    let expected = row as usize * h as usize;
    if data.len() != expected {
        return Err(PlatformError::Other(format!(
            "region {w}x{h} needs {expected} bytes, got {}",
            data.len()
        )));
    }
    let region_ptr = region as *const D3D11_BOX;
    unsafe {
        // SAFETY: `tex` is a live texture on `context`'s device, `region`
        // stays inside subresource 0, and `data` carries exactly the
        // `region`'s tightly packed bytes (checked above).
        context.UpdateSubresource(
            tex,
            0,
            Some(region_ptr),
            data.as_ptr().cast::<c_void>(),
            row,
            row * h,
        );
    }
    Ok(())
}

/// Copies the `size` rectangle from `src` at `src_xy` to `dst` at `dst_xy`
/// (GPU -> GPU, same adapter: the rich scroll and the plain block's erase).
fn copy_region(
    context: &ID3D11DeviceContext,
    dst: &ID3D11Texture2D,
    dst_xy: (u32, u32),
    src: &ID3D11Texture2D,
    src_xy: (u32, u32),
    size: (u32, u32),
) -> Result<(), PlatformError> {
    let region = pixel_region(src_xy.0, src_xy.1, size.0, size.1);
    let region_ptr = &region as *const D3D11_BOX;
    unsafe {
        // SAFETY: both textures are live on `context`'s device; the source
        // rectangle stays inside `src` (the rich base is `SCROLL` px wider
        // and taller than the frame; the plain block is clamped to the
        // frame at a position inside it), and `dst_xy + size` stays inside
        // `dst` as well (the plain restore lands at its original position
        // in a same-size texture; the rich window lands at the origin of
        // a same-size frame).
        context.CopySubresourceRegion(dst, 0, dst_xy.0, dst_xy.1, 0, src, 0, Some(region_ptr));
    }
    Ok(())
}

/// Sleeps until `due_ns` on the monotonic timeline, but never longer than
/// `timeout`; `true` when `due_ns` was reached (the frame is due now).
/// Sleeps down to the last ~1.5 ms, then spins: see the module header for
/// why neither `thread::sleep` alone nor a tokio timer fits a frame
/// interval.
fn wait_until_due(due_ns: u64, timeout: Duration) -> bool {
    const SPIN_WINDOW_NS: u64 = 1_500_000;
    let hard_ns = monotonic_ns().saturating_add(timeout.as_nanos() as u64);
    if hard_ns <= due_ns {
        // The caller's timeout expires before the frame is due: sleep it
        // whole, no precision needed.
        std::thread::sleep(timeout);
        return false;
    }
    loop {
        let now = monotonic_ns();
        if now >= due_ns {
            return true;
        }
        if now + SPIN_WINDOW_NS < due_ns {
            std::thread::sleep(Duration::from_nanos(due_ns - now - SPIN_WINDOW_NS));
        } else {
            std::hint::spin_loop();
        }
    }
}

/// The synthetic capture source; see the module header.
pub struct SynthCapture {
    context: ID3D11DeviceContext,
    sync: GpuSync,
    width: u32,
    height: u32,
    interval_ns: u64,
    detail: SynthDetail,
    /// Rotating copy targets; see the module header for the bound.
    pool: [ID3D11Texture2D; POOL],
    slot: usize,
    /// Rich: the scroll base. Plain: the static background the moving
    /// block is restored from.
    base: ID3D11Texture2D,
    /// The block each pool texture currently shows (plain): the next frame
    /// erases it from the untouched background.
    drawn: [Option<(u32, u32)>; POOL],
    /// The opaque white block, uploaded per frame at its new position
    /// (plain).
    block_pixels: Vec<u8>,
    /// Fresh noise per frame, refilled in place (rich).
    noise: [Vec<u8>; 2],
    /// When the next frame is due on the monotonic timeline; `None` before
    /// the first frame, which goes out at once.
    next_due_ns: Option<u64>,
    frame_no: u64,
    /// Cost of the most recent [`SynthCapture::produce_frame`], GPU wait
    /// included: is generation cheap enough for the cadence is answerable
    /// from outside, and the bench prints it.
    last_generate_ns: u64,
}

impl SynthCapture {
    /// Builds the source on `gpu`'s device: `width x height` BGRA textures,
    /// one frame every `1_000_000_000 / fps` ns, content per `detail`. The
    /// reported `display_id` is 0, matching the bench's `VideoOffer`.
    pub fn new(
        gpu: &Gpu,
        width: u32,
        height: u32,
        fps: u32,
        detail: SynthDetail,
    ) -> Result<Self, PlatformError> {
        if fps == 0 {
            return Err(PlatformError::Other(
                "a synthetic capture needs a nonzero fps".into(),
            ));
        }
        if width == 0 || height == 0 {
            return Err(PlatformError::Other(
                "a synthetic capture needs a nonzero size".into(),
            ));
        }
        let (none, misc) = (D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_FLAG(0));
        let mut pool = Vec::with_capacity(POOL);
        for _ in 0..POOL {
            pool.push(create_bgra_texture(&gpu.device, width, height, none, misc)?);
        }
        let pool: [ID3D11Texture2D; POOL] = pool
            .try_into()
            .map_err(|_| PlatformError::Other("texture pool size mismatch".into()))?;

        // The plain pool starts on the untouched background (its frames
        // only ever touch the block's rectangle); the rich pool needs no
        // initialization - every frame overwrites it wholesale.
        let base = match detail {
            SynthDetail::Plain => {
                let background = plain_background(width, height);
                for tex in &pool {
                    upload_bytes(&gpu.context, tex, &background, width as usize * 4)?;
                }
                // The restore source carries the background too: the erase
                // copies from it, so an unfilled base would paint the
                // erased rectangle black.
                let base = create_bgra_texture(&gpu.device, width, height, none, misc)?;
                upload_bytes(&gpu.context, &base, &background, width as usize * 4)?;
                base
            }
            SynthDetail::Rich => {
                let base =
                    create_bgra_texture(&gpu.device, width + SCROLL, height + SCROLL, none, misc)?;
                upload_bytes(
                    &gpu.context,
                    &base,
                    &rich_base(width + SCROLL, height + SCROLL),
                    (width + SCROLL) as usize * 4,
                )?;
                base
            }
        };

        let noise_layout = noise_layout(width, height);
        let noise = match detail {
            SynthDetail::Plain => [Vec::new(), Vec::new()],
            SynthDetail::Rich => [
                vec![0u8; (noise_layout[0].0 * noise_layout[0].1 * 4) as usize],
                vec![0u8; (noise_layout[1].0 * noise_layout[1].1 * 4) as usize],
            ],
        };
        let block_pixels = match detail {
            SynthDetail::Plain => {
                let (bw, bh) = block_size(width, height);
                vec![255u8; (bw * bh * 4) as usize]
            }
            SynthDetail::Rich => Vec::new(),
        };

        Ok(Self {
            context: gpu.context.clone(),
            sync: GpuSync::new(&gpu.device)?,
            width,
            height,
            interval_ns: 1_000_000_000 / u64::from(fps),
            detail,
            pool,
            slot: 0,
            base,
            drawn: [None; POOL],
            block_pixels,
            noise,
            next_due_ns: None,
            frame_no: 0,
            last_generate_ns: 0,
        })
    }

    /// GPU cost of producing the most recent frame (draw + flush, wait
    /// included, cadence wait excluded): printed by the bench and asserted
    /// by the GPU test against the frame budget.
    pub fn last_generate_ns(&self) -> u64 {
        self.last_generate_ns
    }

    /// Draws frame `frame_no` into the next pool texture, flushes, stamps
    /// it. Every per-frame cost lands in `last_generate_ns`.
    fn produce_frame(&mut self) -> Result<CapturedFrame, PlatformError> {
        let started = monotonic_ns();
        let frame_no = self.frame_no;
        self.frame_no += 1;
        let slot = self.slot % POOL;
        self.slot += 1;
        let tex = self.pool[slot].clone();
        match self.detail {
            SynthDetail::Plain => self.produce_plain(slot, &tex, frame_no)?,
            SynthDetail::Rich => self.produce_rich(&tex, frame_no)?,
        }
        self.sync.flush_and_wait(&self.context)?;
        self.last_generate_ns = monotonic_ns().saturating_sub(started);
        Ok(CapturedFrame {
            texture: WinTexture::new(tex).as_video_texture(),
            capture_ns: monotonic_ns(),
            display: DisplayInfo {
                display_id: 0,
                width: self.width.min(u16::MAX as u32) as u16,
                height: self.height.min(u16::MAX as u32) as u16,
            },
        })
    }

    /// Erases the block the texture still shows and draws the new one: two
    /// small region updates at the block's clamped size, no full-frame
    /// work.
    fn produce_plain(
        &mut self,
        slot: usize,
        tex: &ID3D11Texture2D,
        frame_no: u64,
    ) -> Result<(), PlatformError> {
        let (bw, bh) = block_size(self.width, self.height);
        if let Some((x, y)) = self.drawn[slot] {
            copy_region(&self.context, tex, (x, y), &self.base, (x, y), (bw, bh))?;
        }
        let (x, y) = moving_block(self.width, self.height, frame_no);
        let region = pixel_region(x, y, bw, bh);
        update_region(&self.context, tex, &region, &self.block_pixels)?;
        self.drawn[slot] = Some((x, y));
        Ok(())
    }

    /// Scrolls the base one pixel per frame (one full-frame GPU-side copy:
    /// 33 MB inside the device at 4K, never across the bus) and stamps two
    /// fresh noise blocks over it.
    fn produce_rich(&mut self, tex: &ID3D11Texture2D, frame_no: u64) -> Result<(), PlatformError> {
        let scroll = (frame_no % u64::from(SCROLL)) as u32;
        copy_region(
            &self.context,
            tex,
            (0, 0),
            &self.base,
            (scroll, scroll),
            (self.width, self.height),
        )?;
        for (which, (bw, bh)) in noise_layout(self.width, self.height)
            .into_iter()
            .enumerate()
        {
            let (x, y) = noise_block_origin(self.width, self.height, bw, bh, frame_no, which);
            fill_noise(&mut self.noise[which], noise_seed(frame_no, which));
            let region = pixel_region(x, y, bw, bh);
            update_region(&self.context, tex, &region, &self.noise[which])?;
        }
        Ok(())
    }
}

impl Capture for SynthCapture {
    /// The synthetic size (the capture's own display has nothing to do
    /// with the machine's panels).
    fn display(&self) -> DisplayInfo {
        DisplayInfo {
            display_id: 0,
            width: self.width.min(u16::MAX as u32) as u16,
            height: self.height.min(u16::MAX as u32) as u16,
        }
    }

    fn next_frame(&mut self, timeout: Duration) -> Result<Option<CapturedFrame>, PlatformError> {
        let Some(due) = self.next_due_ns else {
            // The first frame goes out at once and anchors the grid.
            let frame = self.produce_frame()?;
            self.next_due_ns = Some(monotonic_ns().saturating_add(self.interval_ns));
            return Ok(Some(frame));
        };
        if !wait_until_due(due, timeout) {
            // The caller's poll window closed first: the frame stays due
            // and the next call resumes the same wait.
            return Ok(None);
        }
        let frame = self.produce_frame()?;
        let now = monotonic_ns();
        self.next_due_ns = Some(if now.saturating_sub(due) > self.interval_ns {
            // Generation overran the interval (a stall): re-anchor at now,
            // never catch up with a burst.
            now.saturating_add(self.interval_ns)
        } else {
            due.saturating_add(self.interval_ns)
        });
        Ok(Some(frame))
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{
        BLOCK, SynthDetail, block_size, moving_block, noise_block_origin, noise_block_sizes,
        noise_layout, noise_seed, wait_until_due,
    };
    use yq_core::clock::monotonic_ns;

    /// The moving block stays inside the frame and moves on consecutive
    /// frames (frame 0 opens at the origin, the synth.rs recipe).
    #[test]
    fn the_moving_block_stays_inside_and_moves() {
        for (w, h) in [(1920u32, 1080u32), (3840u32, 2160u32), (1280u32, 720u32)] {
            let (x0, y0) = moving_block(w, h, 0);
            assert_eq!((x0, y0), (0, 0));
            for f in 1..1_000u64 {
                let (x, y) = moving_block(w, h, f);
                assert!(x + 64 <= w && y + 64 <= h, "{w}x{h} frame {f}: ({x}, {y})");
            }
            let (x1, y1) = moving_block(w, h, 1);
            assert!(
                (x1, y1) != (x0, y0),
                "frame 1 must move the block at {w}x{h}"
            );
        }
    }

    /// Every size the constructor accepts (it rejects only zero) gets a
    /// defined box: the block's clamped size and its position range keep
    /// it inside the frame, sizes under 64 px included (the box would
    /// otherwise run past the texture and make `UpdateSubresource`
    /// undefined).
    #[test]
    fn the_moving_block_fits_every_size_the_constructor_accepts() {
        for (w, h) in [
            (1u32, 1u32),
            (2, 3),
            (47, 48),
            (63, 63),
            (64, 64),
            (65, 65),
            (48, 100),
            (100, 48),
            (3840, 1),
            (1, 2160),
            (3840, 2160),
            (3072, 1920),
        ] {
            let (bw, bh) = block_size(w, h);
            assert_eq!(bw, BLOCK.min(w), "block width clamped at {w}x{h}");
            assert_eq!(bh, BLOCK.min(h), "block height clamped at {w}x{h}");
            for f in [0u64, 1, 13, 63, 64, 1_000, 123_456] {
                let (x, y) = moving_block(w, h, f);
                assert!(
                    x + bw <= w && y + bh <= h,
                    "{w}x{h} frame {f}: block {bw}x{bh} at ({x}, {y}) leaves the frame"
                );
            }
        }
    }

    /// The noise blocks are Task 4's rich pattern at 1080p and four times
    /// the area at 4K; clamping keeps them inside smaller frames.
    #[test]
    fn noise_blocks_match_the_task4_pattern_and_scale_with_height() {
        assert_eq!(noise_block_sizes(1080), [(96, 54), (56, 56)]);
        assert_eq!(noise_block_sizes(2160), [(192, 108), (112, 112)]);
        assert_eq!(noise_block_sizes(720), [(96, 54), (56, 56)], "step min 1");
        assert_eq!(noise_layout(1920, 1080), [(96, 54), (56, 56)]);
        assert_eq!(noise_layout(100, 1080), [(96, 54), (56, 56)], "clamped x");
    }

    /// Both noise blocks' origins keep their blocks inside the frame for a
    /// sweep of frame numbers, at both 1080p and 4K.
    #[test]
    fn noise_block_origins_stay_inside() {
        for (w, h) in [(1920u32, 1080u32), (3840u32, 2160u32)] {
            for (bw, bh) in noise_layout(w, h) {
                for which in 0..2usize {
                    for f in 0..10_000u64 {
                        let (x, y) = noise_block_origin(w, h, bw, bh, f, which);
                        assert!(x + bw <= w && y + bh <= h, "{w}x{h} f={f}: ({x}, {y})");
                    }
                }
            }
        }
    }

    /// The noise seed is deterministic in (frame, block) and varies in
    /// both; the first frame is never zero (the LCG needs a nonzero state).
    #[test]
    fn noise_seeds_are_deterministic_and_vary() {
        assert_eq!(noise_seed(7, 0), noise_seed(7, 0));
        assert_ne!(noise_seed(7, 0), noise_seed(8, 0));
        assert_ne!(noise_seed(7, 0), noise_seed(7, 1));
        assert_ne!(noise_seed(0, 0), 0);
        assert_ne!(noise_seed(0, 1), 0);
    }

    /// The cadence wait: a due time in the past is immediate, a near due
    /// time is met precisely enough to count on, and a caller timeout that
    /// expires first returns false without waiting past it.
    #[test]
    fn the_cadence_wait_meets_its_due_time_or_reports_the_timeout() {
        // Due in the past: immediate.
        assert!(wait_until_due(
            monotonic_ns().saturating_sub(1),
            Duration::from_secs(1)
        ));
        // Due in 5 ms, generous timeout: met, and not early.
        let due = monotonic_ns() + 5_000_000;
        let started = Instant::now();
        assert!(wait_until_due(due, Duration::from_secs(1)));
        assert!(started.elapsed() >= Duration::from_millis(4));
        // Due in 50 ms, timeout 10 ms: the timeout wins.
        let due = monotonic_ns() + 50_000_000;
        let started = Instant::now();
        assert!(!wait_until_due(due, Duration::from_millis(10)));
        assert!(started.elapsed() < Duration::from_millis(50));
    }

    /// The detail enum's variants are the two content levels the bench's
    /// `--detail` names; `Copy` so the capture can carry it by value.
    #[test]
    fn detail_variants_are_plain_and_rich() {
        let rich = SynthDetail::Rich;
        let copy = rich;
        assert_eq!(rich, copy);
        assert_ne!(SynthDetail::Plain, SynthDetail::Rich);
    }
}
