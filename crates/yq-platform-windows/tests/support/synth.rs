//! Synthetic frame patterns: deterministic, every frame distinct, cheap
//! enough to run 600 frames at 4K on a debug or release build. Ported
//! unchanged from the phase 0 `media-loop` spike (`synth.rs`).

/// BGRA (bytes B, G, R, A per pixel) test frame: horizontal gradient on B,
/// vertical gradient on G, 64-pixel checkerboard color blocks on R, and a
/// solid white square that moves with `frame_no`.
pub fn make_bgra_pattern(w: u32, h: u32, frame_no: u32) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut buf = vec![0u8; w * h * 4];
    let gx: Vec<u8> = (0..w)
        .map(|x| ((x * 255) / w.saturating_sub(1).max(1)) as u8)
        .collect();
    let gy: Vec<u8> = (0..h)
        .map(|y| ((y * 255) / h.saturating_sub(1).max(1)) as u8)
        .collect();
    let sq = 64.min(w).min(h);
    let sx = ((frame_no as u64 * 13) as usize) % (w.saturating_sub(sq) + 1);
    let sy = ((frame_no as u64 * 7) as usize) % (h.saturating_sub(sq) + 1);
    for (y, &g) in gy.iter().enumerate() {
        let checker_row = (y >> 6) & 1;
        for (x, &b) in gx.iter().enumerate() {
            let px = (y * w + x) * 4;
            buf[px] = b;
            buf[px + 1] = g;
            buf[px + 2] = if ((x >> 6) ^ checker_row) & 1 == 1 {
                90
            } else {
                30
            };
            buf[px + 3] = 255;
        }
    }
    for y in sy..sy + sq {
        for x in sx..sx + sq {
            let px = (y * w + x) * 4;
            buf[px] = 255;
            buf[px + 1] = 255;
            buf[px + 2] = 255;
            buf[px + 3] = 255;
        }
    }
    buf
}

/// NV12 test frame (`w * h * 3 / 2` bytes): Y plane is a horizontal
/// gradient, UV plane is neutral 128, plus a fine-detail block that moves
/// with `frame_no` so every frame is different.
pub fn make_nv12_pattern(w: u32, h: u32, frame_no: u32) -> Vec<u8> {
    debug_assert!(
        w.is_multiple_of(2) && h.is_multiple_of(2),
        "NV12 requires even dimensions"
    );
    let (w, h) = (w as usize, h as usize);
    let mut buf = vec![0u8; w * h * 3 / 2];
    for y in 0..h {
        let row = &mut buf[y * w..(y + 1) * w];
        for (x, px) in row.iter_mut().enumerate() {
            *px = ((x * 255) / w.saturating_sub(1).max(1)) as u8;
        }
    }
    let sq = 64.min(w).min(h);
    let sx = ((frame_no as u64 * 13) as usize) % (w.saturating_sub(sq) + 1);
    let sy = ((frame_no as u64 * 7) as usize) % (h.saturating_sub(sq) + 1);
    let frame = frame_no as usize;
    for y in sy..sy + sq {
        for x in sx..sx + sq {
            buf[y * w + x] = ((x + frame) & 0xFF) as u8;
        }
    }
    buf[w * h..w * h * 3 / 2].fill(128);
    buf
}
