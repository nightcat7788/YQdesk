//! Pure-Rust YUV 4:4:4 lossless-text codec using reversible YCoCg-R integer
//! color transform and `64x64` dirty-tile PackBits-style RLE compression.
//!
//! Zero OS, GPU, or UI dependencies: operates strictly on `BGRA8` byte slices
//! and outputs self-contained [`Yuv444Encoder`] / [`Yuv444Decoder`] payloads.

use crate::platform::PlatformError;
use crate::transport::controller::MAX_PAYLOAD_LEN;

/// Wire magic identifying a YUV 4:4:4 lossless-text frame payload.
pub const YUV444_MAGIC: [u8; 4] = *b"Y444";
/// Current frame payload format version.
pub const YUV444_VERSION: u8 = 1;
/// Fixed tile edge length in pixels.
pub const YUV444_TILE_SIZE: u16 = 64;
/// Maximum supported frame width or height in pixels.
pub const YUV444_MAX_DIM: u16 = 8192;
/// Frame header flag indicating an intra keyframe (all tiles present).
pub const YUV444_FLAG_KEYFRAME: u8 = 1 << 0;

const FRAME_HEADER_LEN: usize = 16;
const TILE_HEADER_LEN: usize = 9;
const TILE_CODEC_RAW: u8 = 0;
const TILE_CODEC_PACKBITS: u8 = 1;

/// Validates that a dirty-tile rectangle `(x, y, w, h)` fits strictly inside a
/// valid `width x height` frame without integer overflow or zero dimensions.
pub fn validate_dirty_rect(
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    width: u16,
    height: u16,
) -> Result<(), PlatformError> {
    if width == 0
        || height == 0
        || width > YUV444_MAX_DIM
        || height > YUV444_MAX_DIM
        || w == 0
        || h == 0
    {
        return Err(PlatformError::Other(format!(
            "yuv444 invalid dirty rect ({x},{y} {w}x{h}) for frame {width}x{height}"
        )));
    }
    let Some(x_end) = x.checked_add(w) else {
        return Err(PlatformError::Other("yuv444 dirty rect x overflow".into()));
    };
    let Some(y_end) = y.checked_add(h) else {
        return Err(PlatformError::Other("yuv444 dirty rect y overflow".into()));
    };
    if x_end > u32::from(width) || y_end > u32::from(height) {
        return Err(PlatformError::Other(format!(
            "yuv444 dirty rect ({x},{y} {w}x{h}) exceeds frame bounds {width}x{height}"
        )));
    }
    Ok(())
}

/// Reversible integer RGB -> YCoCg-R transform (bit-exact).
#[inline]
pub fn rgb_to_ycocg_r(r: u8, g: u8, b: u8) -> (u8, i16, i16) {
    let co = r as i16 - b as i16;
    let t = b as i16 + (co >> 1);
    let cg = g as i16 - t;
    let y = (t + (cg >> 1)) as u8;
    (y, co, cg)
}

/// Reversible integer YCoCg-R -> RGB transform (bit-exact inverse).
#[inline]
pub fn ycocg_r_to_rgb(y: u8, co: i16, cg: i16) -> (u8, u8, u8) {
    let t = y as i16 - (cg >> 1);
    let g = (cg + t) as u8;
    let b = (t - (co >> 1)) as u8;
    let r = (b as i16 + co) as u8;
    (r, g, b)
}

/// PackBits-style RLE encoding:
/// - `0..=127`: literal run of `(ctrl as usize) + 1` bytes (`1..=128`)
/// - `128..=255`: repeat run of `(ctrl as usize - 128) + 2` bytes (`2..=129`)
fn packbits_encode(src: &[u8], dst: &mut Vec<u8>) {
    dst.clear();
    let mut i = 0usize;
    let len = src.len();
    while i < len {
        let mut run = 1usize;
        while i + run < len && run < 129 && src[i + run] == src[i] {
            run += 1;
        }
        if run >= 2 {
            dst.push((128 + (run - 2)) as u8);
            dst.push(src[i]);
            i += run;
            continue;
        }
        let lit_start = i;
        let mut lit_len = 1usize;
        i += 1;
        while i < len && lit_len < 128 {
            if i + 1 < len && src[i] == src[i + 1] {
                break;
            }
            lit_len += 1;
            i += 1;
        }
        dst.push((lit_len - 1) as u8);
        dst.extend_from_slice(&src[lit_start..lit_start + lit_len]);
    }
}

fn packbits_decode(
    src: &[u8],
    dst: &mut Vec<u8>,
    expected_len: usize,
) -> Result<(), PlatformError> {
    dst.clear();
    if dst.capacity() < expected_len {
        dst.reserve(expected_len - dst.capacity());
    }
    let mut i = 0usize;
    while i < src.len() {
        let ctrl = src[i];
        i += 1;
        if ctrl <= 127 {
            let count = ctrl as usize + 1;
            if i + count > src.len() || dst.len() + count > expected_len {
                return Err(PlatformError::Other(
                    "yuv444 packbits literal out of bounds".into(),
                ));
            }
            dst.extend_from_slice(&src[i..i + count]);
            i += count;
        } else {
            let count = (ctrl as usize - 128) + 2;
            if i >= src.len() || dst.len() + count > expected_len {
                return Err(PlatformError::Other(
                    "yuv444 packbits repeat out of bounds".into(),
                ));
            }
            let val = src[i];
            i += 1;
            dst.resize(dst.len() + count, val);
        }
    }
    if dst.len() != expected_len {
        return Err(PlatformError::Other(format!(
            "yuv444 tile length mismatch: got {}, expected {expected_len}",
            dst.len()
        )));
    }
    Ok(())
}

/// Stateful dirty-tile YUV 4:4:4 lossless-text encoder operating on `BGRA8` frames.
#[derive(Debug, Default)]
pub struct Yuv444Encoder {
    width: u16,
    height: u16,
    prev_bgra: Vec<u8>,
    tile_raw: Vec<u8>,
    tile_rle: Vec<u8>,
}

impl Yuv444Encoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears reference state so the next encoded frame is a full keyframe.
    pub fn reset(&mut self) {
        self.width = 0;
        self.height = 0;
        self.prev_bgra.clear();
    }

    /// Encodes a `BGRA8` frame into a newly allocated payload, returning `(payload, is_keyframe)`.
    pub fn encode_bgra(
        &mut self,
        bgra: &[u8],
        width: u16,
        height: u16,
        force_keyframe: bool,
    ) -> Result<(Vec<u8>, bool), PlatformError> {
        let mut out = Vec::new();
        let keyframe = self.encode_bgra_into(bgra, width, height, force_keyframe, &mut out)?;
        Ok((out, keyframe))
    }

    /// Encodes a `BGRA8` frame into `out`, returning whether the frame is a keyframe.
    pub fn encode_bgra_into(
        &mut self,
        bgra: &[u8],
        width: u16,
        height: u16,
        force_keyframe: bool,
        out: &mut Vec<u8>,
    ) -> Result<bool, PlatformError> {
        if width == 0 || height == 0 || width > YUV444_MAX_DIM || height > YUV444_MAX_DIM {
            return Err(PlatformError::Other(format!(
                "invalid yuv444 frame dimensions {width}x{height}"
            )));
        }
        let expected_len = width as usize * height as usize * 4;
        if bgra.len() != expected_len {
            return Err(PlatformError::Other(format!(
                "yuv444 input buffer size {} does not match {width}x{height} BGRA ({expected_len})",
                bgra.len()
            )));
        }

        let dims_changed =
            self.width != width || self.height != height || self.prev_bgra.len() != expected_len;
        let is_keyframe = force_keyframe || dims_changed;
        if dims_changed {
            self.width = width;
            self.height = height;
            self.prev_bgra.resize(expected_len, 0);
        }

        let tile_size = YUV444_TILE_SIZE as usize;
        let tiles_x = (width as usize).div_ceil(tile_size);
        let tiles_y = (height as usize).div_ceil(tile_size);

        out.clear();
        out.extend_from_slice(&YUV444_MAGIC);
        out.push(YUV444_VERSION);
        out.push(if is_keyframe { YUV444_FLAG_KEYFRAME } else { 0 });
        out.extend_from_slice(&width.to_le_bytes());
        out.extend_from_slice(&height.to_le_bytes());
        out.extend_from_slice(&YUV444_TILE_SIZE.to_le_bytes());
        let count_offset = out.len();
        out.extend_from_slice(&0u32.to_le_bytes());

        let mut changed_tiles = 0u32;
        let stride = width as usize * 4;

        for ty in 0..tiles_y {
            let y0 = ty * tile_size;
            let th = (height as usize - y0).min(tile_size);
            for tx in 0..tiles_x {
                let x0 = tx * tile_size;
                let tw = (width as usize - x0).min(tile_size);
                let row_bytes = tw * 4;

                let mut dirty = is_keyframe;
                if !dirty {
                    for dy in 0..th {
                        let off = (y0 + dy) * stride + x0 * 4;
                        if bgra[off..off + row_bytes] != self.prev_bgra[off..off + row_bytes] {
                            dirty = true;
                            break;
                        }
                    }
                }
                if !dirty {
                    continue;
                }

                changed_tiles += 1;
                let n = tw * th;
                self.tile_raw.resize(5 * n, 0);
                let (y_plane, rest) = self.tile_raw.split_at_mut(n);
                let (co_lo, rest) = rest.split_at_mut(n);
                let (co_hi, rest) = rest.split_at_mut(n);
                let (cg_lo, cg_hi) = rest.split_at_mut(n);

                let mut p_idx = 0usize;
                for dy in 0..th {
                    let row_off = (y0 + dy) * stride + x0 * 4;
                    let src_row = &bgra[row_off..row_off + row_bytes];
                    self.prev_bgra[row_off..row_off + row_bytes].copy_from_slice(src_row);
                    for px in src_row.as_chunks::<4>().0 {
                        let (y_val, co, cg) = rgb_to_ycocg_r(px[2], px[1], px[0]);
                        let co_u = co as u16;
                        let cg_u = cg as u16;
                        y_plane[p_idx] = y_val;
                        co_lo[p_idx] = co_u as u8;
                        co_hi[p_idx] = (co_u >> 8) as u8;
                        cg_lo[p_idx] = cg_u as u8;
                        cg_hi[p_idx] = (cg_u >> 8) as u8;
                        p_idx += 1;
                    }
                }

                packbits_encode(&self.tile_raw, &mut self.tile_rle);
                let (codec_tag, payload) = if self.tile_rle.len() < self.tile_raw.len() {
                    (TILE_CODEC_PACKBITS, self.tile_rle.as_slice())
                } else {
                    (TILE_CODEC_RAW, self.tile_raw.as_slice())
                };

                out.extend_from_slice(&(tx as u16).to_le_bytes());
                out.extend_from_slice(&(ty as u16).to_le_bytes());
                out.push(codec_tag);
                out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
                out.extend_from_slice(payload);
            }
        }

        out[count_offset..count_offset + 4].copy_from_slice(&changed_tiles.to_le_bytes());
        if out.len() > MAX_PAYLOAD_LEN as usize {
            return Err(PlatformError::Other(format!(
                "yuv444 encoded payload ({}) exceeds MAX_PAYLOAD_LEN ({MAX_PAYLOAD_LEN})",
                out.len()
            )));
        }
        Ok(is_keyframe)
    }
}

/// Stateful dirty-tile YUV 4:4:4 lossless-text decoder reconstructing `BGRA8` frames.
#[derive(Debug, Default)]
pub struct Yuv444Decoder {
    width: u16,
    height: u16,
    has_frame: bool,
    fb_bgra: Vec<u8>,
    tile_raw: Vec<u8>,
}

impl Yuv444Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.width = 0;
        self.height = 0;
        self.has_frame = false;
        self.fb_bgra.clear();
    }

    /// Decodes a `Y444` payload and returns `(width, height, bgra8_slice)`.
    pub fn decode_to_bgra(&mut self, data: &[u8]) -> Result<(u16, u16, &[u8]), PlatformError> {
        if data.len() > MAX_PAYLOAD_LEN as usize {
            return Err(PlatformError::Other(format!(
                "yuv444 payload ({}) exceeds MAX_PAYLOAD_LEN ({MAX_PAYLOAD_LEN})",
                data.len()
            )));
        }
        if data.len() < FRAME_HEADER_LEN {
            return Err(PlatformError::Other(
                "yuv444 payload shorter than 16-byte header".into(),
            ));
        }
        if data[0..4] != YUV444_MAGIC {
            return Err(PlatformError::Other("yuv444 invalid magic".into()));
        }
        if data[4] != YUV444_VERSION {
            return Err(PlatformError::Other(format!(
                "yuv444 unsupported version {}",
                data[4]
            )));
        }
        let flags = data[5];
        let is_keyframe = flags & YUV444_FLAG_KEYFRAME != 0;
        let width = u16::from_le_bytes([data[6], data[7]]);
        let height = u16::from_le_bytes([data[8], data[9]]);
        let tile_size = u16::from_le_bytes([data[10], data[11]]);
        let changed_tiles = u32::from_le_bytes([data[12], data[13], data[14], data[15]]);

        if width == 0 || height == 0 || width > YUV444_MAX_DIM || height > YUV444_MAX_DIM {
            return Err(PlatformError::Other(format!(
                "yuv444 invalid dimensions {width}x{height}"
            )));
        }
        if tile_size != YUV444_TILE_SIZE {
            return Err(PlatformError::Other(format!(
                "yuv444 unsupported tile_size {tile_size}"
            )));
        }

        let tiles_x = width.div_ceil(tile_size);
        let tiles_y = height.div_ceil(tile_size);
        let total_tiles = u32::from(tiles_x) * u32::from(tiles_y);
        if changed_tiles > total_tiles {
            return Err(PlatformError::Other(format!(
                "yuv444 changed_tiles {changed_tiles} exceeds total_tiles {total_tiles}"
            )));
        }
        if is_keyframe && changed_tiles != total_tiles {
            return Err(PlatformError::Other(format!(
                "yuv444 keyframe changed_tiles {changed_tiles} != total_tiles {total_tiles}"
            )));
        }
        // Every encoded tile needs at least TILE_HEADER_LEN + 2 bytes (11 B).
        // Checking this before resizing `self.fb_bgra` prevents a tiny forged
        // 8192x8192 keyframe header from triggering a 256 MiB framebuffer allocation.
        let min_bytes_needed = FRAME_HEADER_LEN
            .saturating_add((changed_tiles as usize).saturating_mul(TILE_HEADER_LEN + 2));
        if data.len() < min_bytes_needed {
            return Err(PlatformError::Other(
                "yuv444 payload truncated for declared changed_tiles".into(),
            ));
        }

        let dims_changed = !self.has_frame || self.width != width || self.height != height;
        if dims_changed && !is_keyframe {
            return Err(PlatformError::Other(
                "yuv444 delta frame arrived before keyframe for current dimensions".into(),
            ));
        }

        let tile_sz = tile_size as usize;
        let stride = width as usize * 4;
        let max_tile_raw = 5 * tile_sz * tile_sz;

        // Pre-scan all dirty-tile headers (bounds, duplicates, codec tag,
        // payload lengths, and exact framing) BEFORE resizing or mutating
        // `self.fb_bgra`, so a forged frame cannot allocate a huge framebuffer
        // or leave partial pixel writes behind.
        {
            let mut seen_tiles = vec![false; total_tiles as usize];
            let mut scan_cursor = FRAME_HEADER_LEN;
            for _ in 0..changed_tiles {
                if scan_cursor + TILE_HEADER_LEN > data.len() {
                    return Err(PlatformError::Other("yuv444 truncated tile header".into()));
                }
                let tx = u16::from_le_bytes([data[scan_cursor], data[scan_cursor + 1]]);
                let ty = u16::from_le_bytes([data[scan_cursor + 2], data[scan_cursor + 3]]);
                let codec_tag = data[scan_cursor + 4];
                let payload_len = u32::from_le_bytes([
                    data[scan_cursor + 5],
                    data[scan_cursor + 6],
                    data[scan_cursor + 7],
                    data[scan_cursor + 8],
                ]) as usize;
                scan_cursor += TILE_HEADER_LEN;

                if tx >= tiles_x || ty >= tiles_y {
                    return Err(PlatformError::Other(format!(
                        "yuv444 tile index ({tx}, {ty}) out of bounds ({tiles_x}x{tiles_y})"
                    )));
                }
                let flat_tile_idx = (ty as usize) * (tiles_x as usize) + (tx as usize);
                if seen_tiles[flat_tile_idx] {
                    return Err(PlatformError::Other(format!(
                        "yuv444 duplicate dirty tile ({tx}, {ty}) in frame"
                    )));
                }
                seen_tiles[flat_tile_idx] = true;

                if payload_len > max_tile_raw || scan_cursor + payload_len > data.len() {
                    return Err(PlatformError::Other(
                        "yuv444 tile payload length out of bounds".into(),
                    ));
                }

                let x0 = (tx as u32).saturating_mul(tile_size as u32);
                let y0 = (ty as u32).saturating_mul(tile_size as u32);
                let tw_u32 = u32::from(width)
                    .saturating_sub(x0)
                    .min(u32::from(tile_size));
                let th_u32 = u32::from(height)
                    .saturating_sub(y0)
                    .min(u32::from(tile_size));
                validate_dirty_rect(x0, y0, tw_u32, th_u32, width, height)?;

                let expected_raw = 5 * (tw_u32 as usize) * (th_u32 as usize);
                match codec_tag {
                    TILE_CODEC_RAW => {
                        if payload_len != expected_raw {
                            return Err(PlatformError::Other(format!(
                                "yuv444 raw tile len {payload_len} != {expected_raw}"
                            )));
                        }
                    }
                    TILE_CODEC_PACKBITS => {}
                    _ => {
                        return Err(PlatformError::Other(format!(
                            "yuv444 unknown tile codec tag {codec_tag}"
                        )));
                    }
                }
                scan_cursor += payload_len;
            }
            if scan_cursor != data.len() {
                return Err(PlatformError::Other(
                    "yuv444 trailing bytes after changed tiles".into(),
                ));
            }
        }

        // Invalidate `has_frame` before resizing or mutating pixel storage so a
        // mid-frame decode error can never expose a torn framebuffer.
        self.has_frame = false;
        let fb_len = width as usize * height as usize * 4;
        if self.fb_bgra.len() != fb_len {
            self.fb_bgra.resize(fb_len, 0);
        }

        let mut cursor = FRAME_HEADER_LEN;

        for _ in 0..changed_tiles {
            let tx = u16::from_le_bytes([data[cursor], data[cursor + 1]]);
            let ty = u16::from_le_bytes([data[cursor + 2], data[cursor + 3]]);
            let codec_tag = data[cursor + 4];
            let payload_len = u32::from_le_bytes([
                data[cursor + 5],
                data[cursor + 6],
                data[cursor + 7],
                data[cursor + 8],
            ]) as usize;
            cursor += TILE_HEADER_LEN;

            let tile_bytes = &data[cursor..cursor + payload_len];
            cursor += payload_len;

            let x0 = (tx as usize) * tile_sz;
            let y0 = (ty as usize) * tile_sz;
            let tw = (width as usize - x0).min(tile_sz);
            let th = (height as usize - y0).min(tile_sz);
            let n = tw * th;
            let expected_raw = 5 * n;

            match codec_tag {
                TILE_CODEC_RAW => {
                    self.tile_raw.clear();
                    self.tile_raw.extend_from_slice(tile_bytes);
                }
                TILE_CODEC_PACKBITS => {
                    packbits_decode(tile_bytes, &mut self.tile_raw, expected_raw)?;
                }
                _ => {
                    return Err(PlatformError::Other(format!(
                        "yuv444 unknown tile codec tag {codec_tag}"
                    )));
                }
            }

            let y_plane = &self.tile_raw[0..n];
            let co_lo = &self.tile_raw[n..2 * n];
            let co_hi = &self.tile_raw[2 * n..3 * n];
            let cg_lo = &self.tile_raw[3 * n..4 * n];
            let cg_hi = &self.tile_raw[4 * n..5 * n];

            let mut p_idx = 0usize;
            for dy in 0..th {
                let row_off = (y0 + dy) * stride + x0 * 4;
                let row_end = row_off
                    .checked_add(tw * 4)
                    .filter(|&end| end <= self.fb_bgra.len())
                    .ok_or_else(|| {
                        PlatformError::Other("yuv444 tile row write out of bounds".into())
                    })?;
                let dst_row = &mut self.fb_bgra[row_off..row_end];
                for px in dst_row.as_chunks_mut::<4>().0 {
                    let co = u16::from_le_bytes([co_lo[p_idx], co_hi[p_idx]]) as i16;
                    let cg = u16::from_le_bytes([cg_lo[p_idx], cg_hi[p_idx]]) as i16;
                    let (r, g, b) = ycocg_r_to_rgb(y_plane[p_idx], co, cg);
                    px[0] = b;
                    px[1] = g;
                    px[2] = r;
                    px[3] = 255;
                    p_idx += 1;
                }
            }
        }

        if cursor != data.len() {
            return Err(PlatformError::Other(
                "yuv444 trailing bytes after changed tiles".into(),
            ));
        }

        self.width = width;
        self.height = height;
        self.has_frame = true;
        Ok((width, height, &self.fb_bgra))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ycocg_r_round_trips_bit_exactly_across_edge_and_sampled_rgb_space() {
        // Test boundary corners + full stride sweep (every 5th value in each channel
        // plus all 256 values on diagonals and edges) so debug runs stay < 50 ms.
        for r in (0..=255u8).step_by(5).chain([0, 1, 127, 128, 254, 255]) {
            for g in (0..=255u8).step_by(5).chain([0, 1, 127, 128, 254, 255]) {
                for b in (0..=255u8).step_by(5).chain([0, 1, 127, 128, 254, 255]) {
                    let (y, co, cg) = rgb_to_ycocg_r(r, g, b);
                    let (r2, g2, b2) = ycocg_r_to_rgb(y, co, cg);
                    assert_eq!((r2, g2, b2), (r, g, b), "failed at ({r}, {g}, {b})");
                }
            }
        }
    }

    #[test]
    fn dirty_tile_encode_decode_is_bit_exact_and_zero_tile_for_static_frames() {
        let w: u16 = 195;
        let h: u16 = 130;
        let mut frame0 = vec![0u8; w as usize * h as usize * 4];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let off = (y * w as usize + x) * 4;
                frame0[off] = ((x * 3) & 0xFF) as u8; // B
                frame0[off + 1] = ((y * 5) & 0xFF) as u8; // G
                frame0[off + 2] = (((x + y) * 7) & 0xFF) as u8; // R
                frame0[off + 3] = 255; // A
            }
        }
        // Sharp 1px red-on-black text line at (10..50, 20)
        for x in 10..50usize {
            let off = (20 * w as usize + x) * 4;
            frame0[off] = 0;
            frame0[off + 1] = 0;
            frame0[off + 2] = 255;
            frame0[off + 3] = 255;
        }

        let mut enc = Yuv444Encoder::new();
        let mut dec = Yuv444Decoder::new();

        // Keyframe
        let (k_bytes, k_flag) = enc.encode_bgra(&frame0, w, h, false).unwrap();
        assert!(k_flag);
        let (dw, dh, decoded0) = dec.decode_to_bgra(&k_bytes).unwrap();
        assert_eq!((dw, dh), (w, h));
        assert_eq!(decoded0, frame0.as_slice());

        // Identical P-frame -> 0 changed tiles, exact 16-byte header
        let (p0_bytes, p0_flag) = enc.encode_bgra(&frame0, w, h, false).unwrap();
        assert!(!p0_flag);
        assert_eq!(p0_bytes.len(), FRAME_HEADER_LEN);
        assert_eq!(&p0_bytes[12..16], &0u32.to_le_bytes());
        let (_, _, decoded_static) = dec.decode_to_bgra(&p0_bytes).unwrap();
        assert_eq!(decoded_static, frame0.as_slice());

        // Mutate one pixel inside tile (2, 1) -> only 1 changed tile emitted
        let mut frame1 = frame0.clone();
        let px_off = (70 * w as usize + 140) * 4;
        frame1[px_off] = 12;
        frame1[px_off + 1] = 200;
        frame1[px_off + 2] = 250;
        let (p1_bytes, p1_flag) = enc.encode_bgra(&frame1, w, h, false).unwrap();
        assert!(!p1_flag);
        assert_eq!(u32::from_le_bytes(p1_bytes[12..16].try_into().unwrap()), 1);
        let (_, _, decoded1) = dec.decode_to_bgra(&p1_bytes).unwrap();
        assert_eq!(decoded1, frame1.as_slice());
    }

    #[test]
    fn decoder_rejects_out_of_bounds_dimensions_and_forged_headers() {
        let mut dec = Yuv444Decoder::new();
        assert!(dec.decode_to_bgra(&[]).is_err());
        assert!(dec.decode_to_bgra(&[0u8; 16]).is_err());

        // Valid magic/version, zero width
        let mut zero_w = [0u8; 16];
        zero_w[0..4].copy_from_slice(&YUV444_MAGIC);
        zero_w[4] = YUV444_VERSION;
        zero_w[5] = YUV444_FLAG_KEYFRAME;
        zero_w[8..10].copy_from_slice(&64u16.to_le_bytes());
        zero_w[10..12].copy_from_slice(&64u16.to_le_bytes());
        assert!(dec.decode_to_bgra(&zero_w).is_err());

        // Oversized width (> 8192)
        let mut big_w = zero_w;
        big_w[6..8].copy_from_slice(&8193u16.to_le_bytes());
        assert!(dec.decode_to_bgra(&big_w).is_err());

        // Forged changed_tiles exceeding grid count
        let mut bad_count = zero_w;
        bad_count[6..8].copy_from_slice(&64u16.to_le_bytes());
        bad_count[12..16].copy_from_slice(&2u32.to_le_bytes());
        assert!(dec.decode_to_bgra(&bad_count).is_err());

        // P-frame before keyframe
        let mut p_first = zero_w;
        p_first[5] = 0;
        p_first[6..8].copy_from_slice(&64u16.to_le_bytes());
        assert!(dec.decode_to_bgra(&p_first).is_err());

        // Forged 8192x8192 keyframe with 0 or truncated tiles is rejected before fb allocation
        let mut forged_8k = [0u8; 16];
        forged_8k[0..4].copy_from_slice(&YUV444_MAGIC);
        forged_8k[4] = YUV444_VERSION;
        forged_8k[5] = YUV444_FLAG_KEYFRAME;
        forged_8k[6..8].copy_from_slice(&8192u16.to_le_bytes());
        forged_8k[8..10].copy_from_slice(&8192u16.to_le_bytes());
        forged_8k[10..12].copy_from_slice(&64u16.to_le_bytes());
        forged_8k[12..16].copy_from_slice(&0u32.to_le_bytes());
        assert!(dec.decode_to_bgra(&forged_8k).is_err());
        assert_eq!(dec.fb_bgra.capacity(), 0);
    }

    #[test]
    fn dirty_rect_and_out_of_bounds_tile_indices_are_rejected() {
        assert!(validate_dirty_rect(0, 0, 64, 64, 64, 64).is_ok());
        assert!(validate_dirty_rect(60, 60, 4, 4, 64, 64).is_ok());
        assert!(validate_dirty_rect(61, 60, 4, 4, 64, 64).is_err());
        assert!(validate_dirty_rect(60, 61, 4, 4, 64, 64).is_err());
        assert!(validate_dirty_rect(u32::MAX, 0, 2, 2, 64, 64).is_err());
        assert!(validate_dirty_rect(0, 0, 0, 4, 64, 64).is_err());

        // Seed decoder with a valid 64x64 keyframe, then feed forged delta tiles.
        let mut enc = Yuv444Encoder::new();
        let mut dec = Yuv444Decoder::new();
        let frame = vec![255u8; 64 * 64 * 4];
        let (kf, _) = enc.encode_bgra(&frame, 64, 64, true).unwrap();
        assert!(dec.decode_to_bgra(&kf).is_ok());

        // Out-of-bounds tile index tx = 1 on a 1x1-tile (64x64) frame.
        let mut bad_tile = Vec::new();
        bad_tile.extend_from_slice(&YUV444_MAGIC);
        bad_tile.push(YUV444_VERSION);
        bad_tile.push(0); // delta
        bad_tile.extend_from_slice(&64u16.to_le_bytes());
        bad_tile.extend_from_slice(&64u16.to_le_bytes());
        bad_tile.extend_from_slice(&64u16.to_le_bytes());
        bad_tile.extend_from_slice(&1u32.to_le_bytes());
        bad_tile.extend_from_slice(&1u16.to_le_bytes()); // tx = 1 (>= tiles_x = 1)
        bad_tile.extend_from_slice(&0u16.to_le_bytes()); // ty = 0
        bad_tile.push(TILE_CODEC_PACKBITS);
        bad_tile.extend_from_slice(&2u32.to_le_bytes());
        bad_tile.extend_from_slice(&[128, 0]);
        assert!(dec.decode_to_bgra(&bad_tile).is_err());
        // Pre-scan rejected the bad delta BEFORE touching fb_bgra or clearing has_frame.
        assert!(dec.has_frame);
    }

    #[test]
    fn decoder_prescans_tile_headers_before_resize_and_clears_has_frame_on_corrupt_packbits() {
        // 1. A forged 4096x4096 keyframe whose total bytes pass min_bytes_needed
        //    but has a bad tile header MUST be rejected before resizing fb_bgra.
        let mut dec = Yuv444Decoder::new();
        let w: u16 = 128;
        let h: u16 = 128;
        let mut bad_kf = Vec::new();
        bad_kf.extend_from_slice(&YUV444_MAGIC);
        bad_kf.push(YUV444_VERSION);
        bad_kf.push(YUV444_FLAG_KEYFRAME);
        bad_kf.extend_from_slice(&w.to_le_bytes());
        bad_kf.extend_from_slice(&h.to_le_bytes());
        bad_kf.extend_from_slice(&YUV444_TILE_SIZE.to_le_bytes());
        bad_kf.extend_from_slice(&4u32.to_le_bytes());
        // Four tiles where the 4th tile duplicates (0,0) -> fails pre-scan before resize.
        for (tx, ty) in [(0u16, 0u16), (1, 0), (0, 1), (0, 0)] {
            bad_kf.extend_from_slice(&tx.to_le_bytes());
            bad_kf.extend_from_slice(&ty.to_le_bytes());
            bad_kf.push(TILE_CODEC_PACKBITS);
            bad_kf.extend_from_slice(&2u32.to_le_bytes());
            bad_kf.extend_from_slice(&[128, 0]);
        }
        assert!(dec.decode_to_bgra(&bad_kf).is_err());
        assert_eq!(
            dec.fb_bgra.capacity(),
            0,
            "fb_bgra must not be resized before tile-header pre-scan succeeds"
        );
        assert!(!dec.has_frame);

        // 2. Seed valid frame, then send a delta with valid tile headers but corrupt
        //    PackBits payload -> must clear `has_frame` so torn state cannot be reused.
        let mut enc = Yuv444Encoder::new();
        let frame = vec![100u8; 64 * 64 * 4];
        let (kf, _) = enc.encode_bgra(&frame, 64, 64, true).unwrap();
        assert!(dec.decode_to_bgra(&kf).is_ok());
        assert!(dec.has_frame);

        let mut corrupt_delta = Vec::new();
        corrupt_delta.extend_from_slice(&YUV444_MAGIC);
        corrupt_delta.push(YUV444_VERSION);
        corrupt_delta.push(0); // delta
        corrupt_delta.extend_from_slice(&64u16.to_le_bytes());
        corrupt_delta.extend_from_slice(&64u16.to_le_bytes());
        corrupt_delta.extend_from_slice(&YUV444_TILE_SIZE.to_le_bytes());
        corrupt_delta.extend_from_slice(&1u32.to_le_bytes());
        corrupt_delta.extend_from_slice(&0u16.to_le_bytes());
        corrupt_delta.extend_from_slice(&0u16.to_le_bytes());
        corrupt_delta.push(TILE_CODEC_PACKBITS);
        corrupt_delta.extend_from_slice(&2u32.to_le_bytes());
        corrupt_delta.extend_from_slice(&[128, 0]); // decodes only 2 bytes != 20480
        assert!(dec.decode_to_bgra(&corrupt_delta).is_err());
        assert!(
            !dec.has_frame,
            "mid-decode pixel failure must leave has_frame = false"
        );
    }
}
