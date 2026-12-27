//! The machine's rich Windows clipboard: `CF_HDROP` (file lists with
//! `Preferred DropEffect = DROPEFFECT_COPY`), `CF_DIB` <-> PNG (24/32-bit
//! `BI_RGB` & `BI_BITFIELDS`, bottom-up & top-down, GDI all-zero alpha fix),
//! and `CF_UNICODETEXT`.

use std::ffi::OsString;
use std::io::Cursor;
use std::mem::size_of;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use std::thread::sleep;
use std::time::Duration;

use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{CF_DIB, CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY};
use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
use windows::core::w;

use yq_core::platform::{
    Clipboard, ClipboardContent, ClipboardImage, PlatformError, default_image_fingerprint,
};
use yq_core::protocol::{CLIPBOARD_IMAGE_MAX_DIM, CLIPBOARD_IMAGE_MAX_LEN};

/// How many times the clipboard is tried while another program holds it open,
/// and how long between tries (25 ms in total, on a tokio worker thread).
const OPEN_ATTEMPTS: usize = 5;
const OPEN_RETRY: Duration = Duration::from_millis(5);

/// `BITMAPINFOHEADER` size and `biCompression` constants (`wingdi.h`).
const BITMAPINFOHEADER_LEN: usize = 40;
const DIB_BI_RGB: u32 = 0;
const DIB_BI_BITFIELDS: u32 = 3;

/// `DROPFILES` header size (`shlobj_core.h`: `pFiles` u32, `pt` 2xi32, `fNC` BOOL, `fWide` BOOL).
const DROPFILES_HEADER_LEN: usize = 20;

/// Maximum paths extracted from a single `CF_HDROP` handle.
const MAX_HDROP_QUERY_PATHS: u32 = 4096;

/// The Windows system clipboard supporting `CF_HDROP`, `CF_DIB`, and `CF_UNICODETEXT`.
#[derive(Clone, Copy, Debug, Default)]
pub struct WinClipboard;

impl WinClipboard {
    pub fn new() -> Self {
        Self
    }
}

/// A clipboard opened by this thread, closed on every exit path.
struct ClipboardOpen;

impl Drop for ClipboardOpen {
    fn drop(&mut self) {
        // SAFETY: pairs with the `OpenClipboard` that built this value.
        let _ = unsafe { CloseClipboard() };
    }
}

fn open_clipboard() -> Result<ClipboardOpen, PlatformError> {
    let mut last = None;
    for attempt in 1..=OPEN_ATTEMPTS {
        // SAFETY: no arguments.
        match unsafe { OpenClipboard(None) } {
            Ok(()) => return Ok(ClipboardOpen),
            Err(error) => {
                last = Some(error);
                if attempt < OPEN_ATTEMPTS {
                    sleep(OPEN_RETRY);
                }
            }
        }
    }
    Err(PlatformError::Other(match last {
        Some(error) => format!("剪贴板被别的程序占用（试了 {OPEN_ATTEMPTS} 次）：{error}"),
        None => format!("剪贴板被别的程序占用（试了 {OPEN_ATTEMPTS} 次，没有记录到错误）"),
    }))
}

/// Allocates a movable `HGLOBAL` block and copies `bytes` into it.
fn alloc_bytes(bytes: &[u8]) -> Result<HGLOBAL, PlatformError> {
    if bytes.is_empty() {
        return Err(PlatformError::Other("不能分配空剪贴板内存块".into()));
    }
    // SAFETY: the block is allocated, locked, filled and unlocked right here.
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len())
            .map_err(|error| PlatformError::Other(format!("GlobalAlloc：{error}")))?;
        let pointer = GlobalLock(handle);
        if pointer.is_null() {
            let _ = GlobalFree(Some(handle));
            return Err(PlatformError::Other("GlobalLock 失败".into()));
        }
        pointer
            .cast::<u8>()
            .copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
        // In windows 0.101, GlobalUnlock returns FALSE + NO_ERROR when the
        // lock count reaches zero (the normal case).
        let _ = GlobalUnlock(handle);
        Ok(handle)
    }
}

/// Reads the NUL-terminated UTF-16 text in a locked block of `bytes` bytes.
fn locked_text(units: *const u16, bytes: usize) -> Option<String> {
    let capacity = bytes / size_of::<u16>();
    let mut len = 0usize;
    // SAFETY: every index is inside the `capacity` units the block holds.
    while len < capacity && unsafe { *units.add(len) } != 0 {
        len += 1;
    }
    if len == 0 {
        return None;
    }
    // SAFETY: the first `len` units were just read.
    Some(String::from_utf16_lossy(unsafe {
        std::slice::from_raw_parts(units, len)
    }))
}

/// Copies `text` into a new movable global block, NUL-terminated.
fn alloc_text(text: &str) -> Result<HGLOBAL, PlatformError> {
    let utf16: Vec<u16> = text.encode_utf16().chain(core::iter::once(0)).collect();
    let mut bytes = Vec::with_capacity(utf16.len() * size_of::<u16>());
    for unit in utf16 {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    alloc_bytes(&bytes)
}

/// Builds a 20-byte `DROPFILES` (`pFiles = 20, fWide = TRUE`) + UTF-16LE
/// double-NUL-terminated file list block ready for `CF_HDROP`.
pub fn build_dropfiles_bytes(paths: &[PathBuf]) -> Result<Vec<u8>, PlatformError> {
    if paths.is_empty() {
        return Err(PlatformError::Other("CF_HDROP 文件列表不能为空".into()));
    }
    let mut wide_units: Vec<u16> = Vec::new();
    for path in paths {
        let encoded: Vec<u16> = path.as_os_str().encode_wide().collect();
        if encoded.is_empty() {
            return Err(PlatformError::Other("CF_HDROP 包含空路径".into()));
        }
        if encoded.contains(&0) {
            return Err(PlatformError::Other("CF_HDROP 路径不能包含内部 NUL".into()));
        }
        wide_units.extend_from_slice(&encoded);
        wide_units.push(0);
    }
    // Second trailing NUL terminating the multi-string block.
    wide_units.push(0);

    let mut out = Vec::with_capacity(DROPFILES_HEADER_LEN + wide_units.len() * size_of::<u16>());
    out.extend_from_slice(&(DROPFILES_HEADER_LEN as u32).to_le_bytes()); // pFiles = 20
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.x = 0
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.y = 0
    out.extend_from_slice(&0i32.to_le_bytes()); // fNC = FALSE
    out.extend_from_slice(&1i32.to_le_bytes()); // fWide = TRUE (UTF-16LE)
    for unit in wide_units {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    Ok(out)
}

/// Allocates a movable `HGLOBAL` containing a `DROPFILES` structure for `paths`.
fn alloc_dropfiles(paths: &[PathBuf]) -> Result<HGLOBAL, PlatformError> {
    let bytes = build_dropfiles_bytes(paths)?;
    alloc_bytes(&bytes)
}

/// Queries all file paths from an `HDROP` handle via Win32 `DragQueryFileW`.
///
/// # Safety
/// `hdrop` must be a valid `HDROP` backed by a `DROPFILES` global memory block.
unsafe fn query_hdrop_paths(hdrop: HDROP) -> Vec<PathBuf> {
    // SAFETY: `0xFFFF_FFFF` queries the file count without writing a buffer.
    let count = unsafe { DragQueryFileW(hdrop, 0xFFFF_FFFF, None) }.min(MAX_HDROP_QUERY_PATHS);
    let mut paths = Vec::with_capacity(count as usize);
    for idx in 0..count {
        // SAFETY: `None` queries the required UTF-16 character count (excluding NUL).
        let chars = unsafe { DragQueryFileW(hdrop, idx, None) };
        if chars == 0 {
            continue;
        }
        let mut buf = vec![0u16; (chars as usize) + 1];
        // SAFETY: `buf` holds `chars + 1` u16 units including the trailing NUL.
        let copied = unsafe { DragQueryFileW(hdrop, idx, Some(&mut buf)) } as usize;
        if copied > 0 && copied < buf.len() {
            paths.push(PathBuf::from(OsString::from_wide(&buf[..copied])));
        }
    }
    paths
}

fn read_u16_le(buf: &[u8], offset: usize) -> u16 {
    let mut arr = [0u8; 2];
    arr.copy_from_slice(&buf[offset..offset + 2]);
    u16::from_le_bytes(arr)
}

fn read_u32_le(buf: &[u8], offset: usize) -> u32 {
    let mut arr = [0u8; 4];
    arr.copy_from_slice(&buf[offset..offset + 4]);
    u32::from_le_bytes(arr)
}

fn read_i32_le(buf: &[u8], offset: usize) -> i32 {
    let mut arr = [0u8; 4];
    arr.copy_from_slice(&buf[offset..offset + 4]);
    i32::from_le_bytes(arr)
}

fn extract_masked_u8(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    let val = (pixel & mask) >> shift;
    if max_val == 255 {
        val as u8
    } else {
        ((u64::from(val) * 255 + u64::from(max_val) / 2) / u64::from(max_val)) as u8
    }
}

/// Decodes a Win32 `CF_DIB` memory block (24/32-bit `BI_RGB` or 32-bit
/// `BI_BITFIELDS`, bottom-up or top-down, fixing GDI 32bpp all-zero alpha to
/// opaque `255`) into top-down `RGBA8` pixels `(width, height, rgba)`.
pub fn dib_to_rgba(dib: &[u8]) -> Result<(u32, u32, Vec<u8>), PlatformError> {
    if dib.len() < BITMAPINFOHEADER_LEN {
        return Err(PlatformError::Other("CF_DIB 数据不足 40 字节头".into()));
    }
    let bi_size = read_u32_le(dib, 0) as usize;
    if bi_size < BITMAPINFOHEADER_LEN || bi_size > dib.len() {
        return Err(PlatformError::Other(format!(
            "CF_DIB 头大小异常：{bi_size}"
        )));
    }
    let bi_width = read_i32_le(dib, 4);
    let bi_height = read_i32_le(dib, 8);
    if bi_width <= 0 || bi_height == 0 || bi_height == i32::MIN {
        return Err(PlatformError::Other(format!(
            "CF_DIB 尺寸非法：{bi_width}x{bi_height}"
        )));
    }
    let width = bi_width as u32;
    let top_down = bi_height < 0;
    let height = bi_height.unsigned_abs();
    if width > CLIPBOARD_IMAGE_MAX_DIM || height > CLIPBOARD_IMAGE_MAX_DIM {
        return Err(PlatformError::Unsupported(format!(
            "CF_DIB 尺寸 {width}x{height} 超过最大限制 {CLIPBOARD_IMAGE_MAX_DIM}x{CLIPBOARD_IMAGE_MAX_DIM}"
        )));
    }
    let bi_planes = read_u16_le(dib, 12);
    let bi_bit_count = read_u16_le(dib, 14);
    let bi_compression = read_u32_le(dib, 16);
    let bi_clr_used = read_u32_le(dib, 32) as usize;

    if bi_planes != 1 {
        return Err(PlatformError::Unsupported(format!(
            "不支持的 CF_DIB 位平面数：{bi_planes}"
        )));
    }
    if bi_bit_count != 24 && bi_bit_count != 32 {
        return Err(PlatformError::Unsupported(format!(
            "暂不支持 {bi_bit_count}-bit CF_DIB，仅支持 24/32-bit"
        )));
    }

    let stride = match bi_bit_count {
        24 => ((width as usize) * 3 + 3) & !3,
        32 => (width as usize) * 4,
        _ => unreachable!(),
    };
    let pixel_bytes = stride
        .checked_mul(height as usize)
        .ok_or_else(|| PlatformError::Other("CF_DIB 像素字节数溢出".into()))?;

    let (pixel_offset, masks) = match (bi_bit_count, bi_compression) {
        (24 | 32, DIB_BI_RGB) => {
            let color_table_bytes = bi_clr_used.saturating_mul(4);
            let with_table = bi_size.saturating_add(color_table_bytes);
            let offset =
                if color_table_bytes > 0 && with_table.saturating_add(pixel_bytes) <= dib.len() {
                    with_table
                } else {
                    bi_size
                };
            (offset, None)
        }
        (32, DIB_BI_BITFIELDS) => {
            if dib.len() < 52 {
                return Err(PlatformError::Other(
                    "CF_DIB BI_BITFIELDS 缺少 12 字节颜色掩码".into(),
                ));
            }
            let r_mask = read_u32_le(dib, 40);
            let g_mask = read_u32_le(dib, 44);
            let b_mask = read_u32_le(dib, 48);
            if r_mask == 0 && g_mask == 0 && b_mask == 0 {
                return Err(PlatformError::Other(
                    "CF_DIB BI_BITFIELDS RGB 掩码全为 0".into(),
                ));
            }
            let rgb_union = r_mask | g_mask | b_mask;
            let has_explicit_alpha_mask = (bi_size >= 56 && dib.len() >= 56)
                || (bi_size == BITMAPINFOHEADER_LEN && dib.len() == 56 + pixel_bytes);
            let a_mask = if has_explicit_alpha_mask {
                read_u32_le(dib, 52)
            } else if rgb_union != u32::MAX {
                !rgb_union
            } else {
                0
            };
            let offset = if bi_size == BITMAPINFOHEADER_LEN {
                if dib.len() == 56 + pixel_bytes {
                    56
                } else {
                    52
                }
            } else if dib.len() == bi_size + 12 + pixel_bytes {
                // GDI / Chromium BITMAPV4/V5HEADER quirk where 3 mask DWORDs
                // are also appended immediately after the extended header.
                bi_size + 12
            } else {
                bi_size
            };
            (offset, Some((r_mask, g_mask, b_mask, a_mask)))
        }
        _ => {
            return Err(PlatformError::Unsupported(format!(
                "不支持的 CF_DIB 压缩格式：bit_count={bi_bit_count}, compression={bi_compression}"
            )));
        }
    };

    let end_offset = pixel_offset
        .checked_add(pixel_bytes)
        .ok_or_else(|| PlatformError::Other("CF_DIB 偏移计算溢出".into()))?;
    if end_offset > dib.len() {
        return Err(PlatformError::Other(format!(
            "CF_DIB 像素缓冲区截断：需要 {end_offset} 字节，实际 {} 字节",
            dib.len()
        )));
    }

    let w_usize = width as usize;
    let h_usize = height as usize;
    let mut rgba = vec![0u8; w_usize * h_usize * 4];

    for out_y in 0..h_usize {
        let src_row = if top_down { out_y } else { h_usize - 1 - out_y };
        let src = &dib[pixel_offset + src_row * stride..pixel_offset + (src_row + 1) * stride];
        let dst = &mut rgba[out_y * w_usize * 4..(out_y + 1) * w_usize * 4];

        match (bi_bit_count, masks) {
            (24, _) => {
                for x in 0..w_usize {
                    let s = x * 3;
                    let d = x * 4;
                    dst[d] = src[s + 2];
                    dst[d + 1] = src[s + 1];
                    dst[d + 2] = src[s];
                    dst[d + 3] = 255;
                }
            }
            (32, None) => {
                for x in 0..w_usize {
                    let s = x * 4;
                    let d = x * 4;
                    dst[d] = src[s + 2];
                    dst[d + 1] = src[s + 1];
                    dst[d + 2] = src[s];
                    dst[d + 3] = src[s + 3];
                }
            }
            (32, Some((r_mask, g_mask, b_mask, a_mask))) => {
                for x in 0..w_usize {
                    let px = read_u32_le(src, x * 4);
                    let d = x * 4;
                    dst[d] = extract_masked_u8(px, r_mask);
                    dst[d + 1] = extract_masked_u8(px, g_mask);
                    dst[d + 2] = extract_masked_u8(px, b_mask);
                    dst[d + 3] = extract_masked_u8(px, a_mask);
                }
            }
            _ => unreachable!(),
        }
    }

    // GDI BitBlt screenshots into 32bpp DIBs leave every pixel's alpha byte 0;
    // promote all-zero alpha buffers to opaque 255 so they do not turn invisible.
    if bi_bit_count == 32 && rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 0) {
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }

    Ok((width, height, rgba))
}

/// Converts top-down `RGBA8` pixels into a standard 40-byte `BITMAPINFOHEADER`
/// 32-bit `BI_RGB` bottom-up BGRA `CF_DIB` block.
pub fn rgba_to_dib_bytes(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, PlatformError> {
    if width == 0
        || height == 0
        || width > CLIPBOARD_IMAGE_MAX_DIM
        || height > CLIPBOARD_IMAGE_MAX_DIM
    {
        return Err(PlatformError::Other(format!(
            "无效的图片尺寸：{width}x{height}"
        )));
    }
    let w_usize = width as usize;
    let h_usize = height as usize;
    let expected = w_usize
        .checked_mul(h_usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| PlatformError::Other("DIB 图像缓冲区大小溢出".into()))?;
    if rgba.len() != expected {
        return Err(PlatformError::Other(format!(
            "RGBA 字节长度不匹配：期望 {expected}，实际 {}",
            rgba.len()
        )));
    }

    let fix_zero_alpha = rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 0);
    let mut dib = Vec::with_capacity(BITMAPINFOHEADER_LEN + expected);
    dib.extend_from_slice(&(BITMAPINFOHEADER_LEN as u32).to_le_bytes()); // biSize = 40
    dib.extend_from_slice(&(width as i32).to_le_bytes()); // biWidth
    dib.extend_from_slice(&(height as i32).to_le_bytes()); // biHeight (>0 bottom-up)
    dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes = 1
    dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount = 32
    dib.extend_from_slice(&DIB_BI_RGB.to_le_bytes()); // biCompression = BI_RGB
    dib.extend_from_slice(&(expected as u32).to_le_bytes()); // biSizeImage
    dib.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    dib.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant

    for y in (0..h_usize).rev() {
        let row = &rgba[y * w_usize * 4..(y + 1) * w_usize * 4];
        for px in row.as_chunks::<4>().0 {
            let alpha = if fix_zero_alpha { 255 } else { px[3] };
            dib.extend_from_slice(&[px[2], px[1], px[0], alpha]);
        }
    }
    Ok(dib)
}

/// Encodes top-down `RGBA8` pixels into PNG bytes using `png = "0.18.1"`.
pub fn encode_rgba_to_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, PlatformError> {
    if width == 0
        || height == 0
        || width > CLIPBOARD_IMAGE_MAX_DIM
        || height > CLIPBOARD_IMAGE_MAX_DIM
    {
        return Err(PlatformError::Other(format!(
            "PNG 编码尺寸超出范围：{width}x{height}"
        )));
    }
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| PlatformError::Other("PNG 缓冲区大小溢出".into()))?;
    if rgba.len() != expected {
        return Err(PlatformError::Other("PNG 编码输入长度与尺寸不符".into()));
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| PlatformError::Other(format!("写入 PNG 头失败：{e}")))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| PlatformError::Other(format!("编码 PNG 像素失败：{e}")))?;
    }
    if out.len() > CLIPBOARD_IMAGE_MAX_LEN {
        return Err(PlatformError::Unsupported(format!(
            "编码后的 PNG 超过 {} MiB 上限",
            CLIPBOARD_IMAGE_MAX_LEN / (1024 * 1024)
        )));
    }
    Ok(out)
}

/// Decodes PNG bytes into top-down `RGBA8` pixels `(width, height, rgba)`,
/// enforcing the `8192x8192` dimension cap before allocating pixel memory.
pub fn decode_png_to_rgba(png_bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), PlatformError> {
    if png_bytes.is_empty() || png_bytes.len() > CLIPBOARD_IMAGE_MAX_LEN {
        return Err(PlatformError::Other(
            "PNG 数据为空或超出 16 MiB 上限".into(),
        ));
    }
    let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| PlatformError::Other(format!("解析 PNG 头失败：{e}")))?;
    let (width, height) = {
        let info = reader.info();
        (info.width, info.height)
    };
    if width == 0
        || height == 0
        || width > CLIPBOARD_IMAGE_MAX_DIM
        || height > CLIPBOARD_IMAGE_MAX_DIM
    {
        return Err(PlatformError::Unsupported(format!(
            "PNG 尺寸 {width}x{height} 超出上限 {CLIPBOARD_IMAGE_MAX_DIM}x{CLIPBOARD_IMAGE_MAX_DIM}"
        )));
    }
    let buf_len = reader
        .output_buffer_size()
        .ok_or_else(|| PlatformError::Other("PNG 输出缓冲区大小溢出".into()))?;
    let mut raw = vec![0u8; buf_len];
    let frame_info = reader
        .next_frame(&mut raw)
        .map_err(|e| PlatformError::Other(format!("解码 PNG 帧失败：{e}")))?;
    let bytes = &raw[..frame_info.buffer_size()];
    let pixel_count = (width as usize) * (height as usize);

    let mut rgba = match frame_info.color_type {
        png::ColorType::Rgba => {
            if bytes.len() != pixel_count * 4 {
                return Err(PlatformError::Other("PNG RGBA 输出长度异常".into()));
            }
            bytes.to_vec()
        }
        png::ColorType::Rgb => {
            if bytes.len() != pixel_count * 3 {
                return Err(PlatformError::Other("PNG RGB 输出长度异常".into()));
            }
            let mut out = Vec::with_capacity(pixel_count * 4);
            for rgb in bytes.as_chunks::<3>().0 {
                out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            if bytes.len() != pixel_count * 2 {
                return Err(PlatformError::Other(
                    "PNG GrayscaleAlpha 输出长度异常".into(),
                ));
            }
            let mut out = Vec::with_capacity(pixel_count * 4);
            for ga in bytes.as_chunks::<2>().0 {
                out.extend_from_slice(&[ga[0], ga[0], ga[0], ga[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            if bytes.len() != pixel_count {
                return Err(PlatformError::Other("PNG Grayscale 输出长度异常".into()));
            }
            let mut out = Vec::with_capacity(pixel_count * 4);
            for &g in bytes {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        other => {
            return Err(PlatformError::Unsupported(format!(
                "不支持的 PNG 颜色类型：{other:?}"
            )));
        }
    };

    if rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 0) {
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }
    Ok((width, height, rgba))
}

fn read_open_text() -> Result<Option<String>, PlatformError> {
    // SAFETY: caller holds the open clipboard on this thread.
    unsafe {
        let data = GetClipboardData(CF_UNICODETEXT.0 as u32)
            .map_err(|error| PlatformError::Other(format!("GetClipboardData：{error}")))?;
        let handle = HGLOBAL(data.0);
        let pointer = GlobalLock(handle);
        if pointer.is_null() {
            return Err(PlatformError::Other("GlobalLock 失败".into()));
        }
        let text = locked_text(pointer.cast::<u16>(), GlobalSize(handle));
        let _ = GlobalUnlock(handle);
        Ok(text)
    }
}

fn read_open_hdrop() -> Result<Option<Vec<PathBuf>>, PlatformError> {
    // SAFETY: caller holds the open clipboard on this thread.
    unsafe {
        let data = GetClipboardData(CF_HDROP.0 as u32).map_err(|error| {
            PlatformError::Other(format!("GetClipboardData(CF_HDROP)：{error}"))
        })?;
        let paths = query_hdrop_paths(HDROP(data.0));
        if paths.is_empty() {
            Ok(None)
        } else {
            Ok(Some(paths))
        }
    }
}

fn read_open_dib_rgba() -> Result<(u32, u32, Vec<u8>), PlatformError> {
    // SAFETY: caller holds the open clipboard on this thread; DIB pixels are
    // decoded before unlocking so the global clipboard lock is never held
    // across PNG compression.
    unsafe {
        let data = GetClipboardData(CF_DIB.0 as u32)
            .map_err(|error| PlatformError::Other(format!("GetClipboardData(CF_DIB)：{error}")))?;
        let handle = HGLOBAL(data.0);
        let pointer = GlobalLock(handle);
        if pointer.is_null() {
            return Err(PlatformError::Other("GlobalLock(CF_DIB) 失败".into()));
        }
        let len = GlobalSize(handle);
        let slice = if len == 0 {
            &[]
        } else {
            std::slice::from_raw_parts(pointer.cast::<u8>(), len)
        };
        // Non-transient DIB header/format errors map to `Unsupported` so the
        // poll loop records the sequence number instead of retrying every 250 ms.
        let decoded = dib_to_rgba(slice).map_err(|err| match err {
            PlatformError::Unsupported(msg) => PlatformError::Unsupported(msg),
            other => PlatformError::Unsupported(other.to_string()),
        });
        let _ = GlobalUnlock(handle);
        decoded
    }
}

impl Clipboard for WinClipboard {
    fn sequence(&self) -> Result<u64, PlatformError> {
        // SAFETY: no arguments; never fails.
        Ok(u64::from(unsafe { GetClipboardSequenceNumber() }))
    }

    fn text(&self) -> Result<Option<String>, PlatformError> {
        if crate::clipboard_stream::is_virtual_clipboard_marker_available() {
            return Ok(None);
        }
        // SAFETY: one argument-only query.
        if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32) }.is_err() {
            return Ok(None);
        }
        let _open = open_clipboard()?;
        if crate::clipboard_stream::is_virtual_clipboard_marker_available() {
            return Ok(None);
        }
        if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32) }.is_err() {
            return Ok(None);
        }
        read_open_text()
    }

    fn set_text(&self, text: &str) -> Result<(), PlatformError> {
        let _commit_guard = crate::input_guard::shared_clipboard_commit_barrier().begin_commit();
        let handle = alloc_text(text)?;
        let _open = match open_clipboard() {
            Ok(open) => open,
            Err(err) => {
                // SAFETY: `handle` is still owned by us.
                let _ = unsafe { GlobalFree(Some(handle)) };
                return Err(err);
            }
        };
        // SAFETY: the clipboard is open on this thread; once handed over, the
        // system owns the block.
        unsafe {
            if let Err(error) = EmptyClipboard() {
                let _ = GlobalFree(Some(handle));
                return Err(PlatformError::Other(format!("EmptyClipboard：{error}")));
            }
            match SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(handle.0))) {
                Ok(_) => Ok(()),
                Err(error) => {
                    let _ = GlobalFree(Some(handle));
                    Err(PlatformError::Other(format!("SetClipboardData：{error}")))
                }
            }
        }
    }

    fn read_content(&self) -> Result<Option<ClipboardContent>, PlatformError> {
        if crate::clipboard_stream::is_virtual_clipboard_marker_available() {
            return Ok(None);
        }
        // Priority: CF_HDROP -> CF_DIB -> CF_UNICODETEXT.
        let has_any = unsafe {
            IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok()
                || IsClipboardFormatAvailable(CF_DIB.0 as u32).is_ok()
                || IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok()
        };
        if !has_any {
            return Ok(None);
        }

        // Hold OpenClipboard only for fast memory reads; PNG compression runs
        // after `_open` drops (`CloseClipboard`).
        let dib_rgba = {
            let _open = open_clipboard()?;
            if crate::clipboard_stream::is_virtual_clipboard_marker_available() {
                return Ok(None);
            }
            if unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32) }.is_ok()
                && let Some(paths) = read_open_hdrop()?
            {
                return Ok(Some(ClipboardContent::Files(paths)));
            }
            let has_text = unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32) }.is_ok();
            if unsafe { IsClipboardFormatAvailable(CF_DIB.0 as u32) }.is_ok() {
                match read_open_dib_rgba() {
                    Ok(rgba_tuple) => Some(rgba_tuple),
                    Err(err) if has_text => {
                        tracing::debug!(error = %err, "CF_DIB 不可用或格式不受支持，回退读取 CF_UNICODETEXT");
                        None
                    }
                    Err(err) => return Err(err),
                }
            } else {
                None
            }
        };

        if let Some((width, height, rgba)) = dib_rgba {
            let png = encode_rgba_to_png(width, height, &rgba)?;
            return Ok(Some(ClipboardContent::Image(ClipboardImage {
                width,
                height,
                png,
            })));
        }

        self.text().map(|opt| opt.map(ClipboardContent::Text))
    }

    fn set_image(&self, image: &ClipboardImage) -> Result<(), PlatformError> {
        let _commit_guard = crate::input_guard::shared_clipboard_commit_barrier().begin_commit();
        let (width, height, rgba) = decode_png_to_rgba(&image.png)?;
        let dib = rgba_to_dib_bytes(width, height, &rgba)?;
        let handle = alloc_bytes(&dib)?;
        let _open = match open_clipboard() {
            Ok(open) => open,
            Err(err) => {
                // SAFETY: `handle` has not been transferred to Windows.
                let _ = unsafe { GlobalFree(Some(handle)) };
                return Err(err);
            }
        };
        // SAFETY: the clipboard is open on this thread; failure paths free `handle`.
        unsafe {
            if let Err(error) = EmptyClipboard() {
                let _ = GlobalFree(Some(handle));
                return Err(PlatformError::Other(format!("EmptyClipboard：{error}")));
            }
            match SetClipboardData(CF_DIB.0 as u32, Some(HANDLE(handle.0))) {
                Ok(_) => Ok(()),
                Err(error) => {
                    let _ = GlobalFree(Some(handle));
                    Err(PlatformError::Other(format!(
                        "SetClipboardData(CF_DIB)：{error}"
                    )))
                }
            }
        }
    }

    fn set_files(&self, paths: &[PathBuf]) -> Result<(), PlatformError> {
        let _commit_guard = crate::input_guard::shared_clipboard_commit_barrier().begin_commit();
        let hdrop_handle = alloc_dropfiles(paths)?;
        let effect_bytes = DROPEFFECT_COPY.0.to_le_bytes();
        let effect_handle = match alloc_bytes(&effect_bytes) {
            Ok(h) => h,
            Err(err) => {
                // SAFETY: `hdrop_handle` is still owned by us.
                let _ = unsafe { GlobalFree(Some(hdrop_handle)) };
                return Err(err);
            }
        };

        let _open = match open_clipboard() {
            Ok(open) => open,
            Err(err) => {
                // SAFETY: neither handle has been transferred to Windows.
                unsafe {
                    let _ = GlobalFree(Some(hdrop_handle));
                    let _ = GlobalFree(Some(effect_handle));
                }
                return Err(err);
            }
        };

        // SAFETY: the clipboard is open on this thread; every failure path
        // releases all handles not yet accepted by `SetClipboardData`.
        unsafe {
            if let Err(error) = EmptyClipboard() {
                let _ = GlobalFree(Some(hdrop_handle));
                let _ = GlobalFree(Some(effect_handle));
                return Err(PlatformError::Other(format!("EmptyClipboard：{error}")));
            }
            if let Err(error) = SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(hdrop_handle.0))) {
                let _ = GlobalFree(Some(hdrop_handle));
                let _ = GlobalFree(Some(effect_handle));
                return Err(PlatformError::Other(format!(
                    "SetClipboardData(CF_HDROP)：{error}"
                )));
            }
            // `hdrop_handle` is now owned by the system; attach `Preferred DropEffect = DROPEFFECT_COPY`.
            let effect_fmt = RegisterClipboardFormatW(w!("Preferred DropEffect"));
            if effect_fmt == 0
                || SetClipboardData(effect_fmt, Some(HANDLE(effect_handle.0))).is_err()
            {
                let _ = GlobalFree(Some(effect_handle));
            }
        }
        Ok(())
    }

    fn image_fingerprint(&self, image: &ClipboardImage) -> [u8; 32] {
        // Canonical pixel-level SHA-256 so incoming PNGs with arbitrary zlib
        // settings match the DIB read back after Windows clipboard indexing.
        match decode_png_to_rgba(&image.png) {
            Ok((w, h, rgba)) => {
                let mut hasher = Sha256::new();
                hasher.update(w.to_le_bytes());
                hasher.update(h.to_le_bytes());
                hasher.update(&rgba);
                hasher.finalize().into()
            }
            Err(_) => default_image_fingerprint(image),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The system clipboard is never touched in unit tests: every test operates
    /// on pure memory buffers or standalone `HGLOBAL` allocations.
    #[test]
    fn a_locked_block_reads_back_as_text_and_stops_at_the_nul() {
        let handle = alloc_text("你好 yqdesk").unwrap();
        // SAFETY: the block was made by `alloc_text` and is unlocked here.
        unsafe {
            let pointer = GlobalLock(handle);
            assert!(!pointer.is_null());
            let text = locked_text(pointer.cast::<u16>(), GlobalSize(handle));
            let _ = GlobalUnlock(handle);
            let _ = GlobalFree(Some(handle));
            assert_eq!(text.as_deref(), Some("你好 yqdesk"));
        }
    }

    #[test]
    fn an_empty_block_reads_as_no_text() {
        let handle = alloc_text("").unwrap();
        // SAFETY: as above.
        unsafe {
            let pointer = GlobalLock(handle);
            let text = locked_text(pointer.cast::<u16>(), GlobalSize(handle));
            let _ = GlobalUnlock(handle);
            let _ = GlobalFree(Some(handle));
            assert_eq!(text, None);
        }
    }

    #[test]
    fn alloc_text_succeeds_although_global_unlock_reports_an_error() {
        let handle = alloc_text("copied").unwrap();
        let _ = unsafe { GlobalFree(Some(handle)) };
    }

    #[test]
    fn dropfiles_header_and_drag_query_file_w_round_trip_unicode_paths() {
        assert_eq!(DROPEFFECT_COPY.0, 1u32);
        let paths = vec![
            PathBuf::from(r"C:\Users\Alice\Downloads\YQdesk\项目报告 2026.pdf"),
            PathBuf::from(r"C:\Users\Alice\Downloads\YQdesk\嵌套文件夹_2026"),
            PathBuf::from(r"D:\截图\screen_01.png"),
        ];
        let raw = build_dropfiles_bytes(&paths).unwrap();
        assert_eq!(read_u32_le(&raw, 0), 20, "pFiles must be 20");
        assert_eq!(read_i32_le(&raw, 16), 1, "fWide must be TRUE (1)");
        // Must end with double UTF-16LE NUL (4 zero bytes).
        assert_eq!(&raw[raw.len() - 4..], &[0, 0, 0, 0]);

        let handle = alloc_dropfiles(&paths).unwrap();
        // SAFETY: `handle` is a valid movable HGLOBAL holding `DROPFILES`;
        // `DragQueryFileW` parses it directly without opening the OS clipboard.
        let parsed = unsafe {
            let out = query_hdrop_paths(HDROP(handle.0));
            let _ = GlobalFree(Some(handle));
            out
        };
        assert_eq!(parsed, paths);
    }

    #[test]
    fn dib_32bit_bottom_up_and_png_round_trip_exact_pixels() {
        // 3x2 top-down RGBA image with distinct pixel colors and semi-transparent alpha.
        let rgba: Vec<u8> = vec![
            255, 0, 0, 255, 0, 255, 0, 128, 0, 0, 255, 64, // row 0 (top)
            10, 20, 30, 200, 40, 50, 60, 255, 70, 80, 90, 10, // row 1 (bottom)
        ];
        let png = encode_rgba_to_png(3, 2, &rgba).unwrap();
        let (pw, ph, decoded_rgba) = decode_png_to_rgba(&png).unwrap();
        assert_eq!((pw, ph), (3, 2));
        assert_eq!(decoded_rgba, rgba);

        let dib = rgba_to_dib_bytes(3, 2, &decoded_rgba).unwrap();
        assert_eq!(read_u32_le(&dib, 0), 40);
        assert_eq!(read_i32_le(&dib, 4), 3);
        assert_eq!(read_i32_le(&dib, 8), 2);
        // Bottom-up row 0 in DIB is bottom row pixel (10, 20, 30, 200) -> BGRA [30, 20, 10, 200].
        assert_eq!(&dib[40..44], &[30, 20, 10, 200]);

        let (dw, dh, back_rgba) = dib_to_rgba(&dib).unwrap();
        assert_eq!((dw, dh), (3, 2));
        assert_eq!(back_rgba, rgba);
    }

    #[test]
    fn dib_32bit_gdi_all_zero_alpha_is_promoted_to_opaque_255() {
        // Simulate GDI BitBlt 2x1 top-down (`biHeight = -1`) 32bpp BI_RGB with alpha == 0.
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
        dib.extend_from_slice(&2i32.to_le_bytes()); // biWidth = 2
        dib.extend_from_slice(&(-1i32).to_le_bytes()); // biHeight = -1 (top-down)
        dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes = 1
        dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount = 32
        dib.extend_from_slice(&DIB_BI_RGB.to_le_bytes()); // BI_RGB
        dib.extend_from_slice(&8u32.to_le_bytes());
        dib.extend_from_slice(&[0u8; 16]);
        // Two BGRA pixels with alpha == 0: (R=200, G=100, B=50, A=0) and (R=1, G=2, B=3, A=0).
        dib.extend_from_slice(&[50, 100, 200, 0, 3, 2, 1, 0]);

        let (w, h, rgba) = dib_to_rgba(&dib).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(rgba, vec![200, 100, 50, 255, 1, 2, 3, 255]);
    }

    #[test]
    fn dib_24bit_stride_padding_and_32bit_bitfields_decode_accurately() {
        // 1) 24-bit BI_RGB width=1, height=2 -> 3 bytes/pixel + 1 byte DWORD row padding (stride=4).
        let mut dib24 = Vec::new();
        dib24.extend_from_slice(&40u32.to_le_bytes());
        dib24.extend_from_slice(&1i32.to_le_bytes()); // width = 1
        dib24.extend_from_slice(&2i32.to_le_bytes()); // height = 2 (bottom-up)
        dib24.extend_from_slice(&1u16.to_le_bytes());
        dib24.extend_from_slice(&24u16.to_le_bytes());
        dib24.extend_from_slice(&DIB_BI_RGB.to_le_bytes());
        dib24.extend_from_slice(&8u32.to_le_bytes());
        dib24.extend_from_slice(&[0u8; 16]);
        // Bottom row (y=1): BGR=[11, 22, 33], pad=0xAA; Top row (y=0): BGR=[44, 55, 66], pad=0xBB.
        dib24.extend_from_slice(&[11, 22, 33, 0xAA, 44, 55, 66, 0xBB]);
        let (w24, h24, rgba24) = dib_to_rgba(&dib24).unwrap();
        assert_eq!((w24, h24), (1, 2));
        assert_eq!(rgba24, vec![66, 55, 44, 255, 33, 22, 11, 255]);

        // 2) 32-bit BI_BITFIELDS with custom RGBX masks (R=0x000000FF, G=0x0000FF00, B=0x00FF0000).
        let mut dib_bf = Vec::new();
        dib_bf.extend_from_slice(&40u32.to_le_bytes());
        dib_bf.extend_from_slice(&1i32.to_le_bytes());
        dib_bf.extend_from_slice(&(-1i32).to_le_bytes()); // top-down
        dib_bf.extend_from_slice(&1u16.to_le_bytes());
        dib_bf.extend_from_slice(&32u16.to_le_bytes());
        dib_bf.extend_from_slice(&DIB_BI_BITFIELDS.to_le_bytes());
        dib_bf.extend_from_slice(&4u32.to_le_bytes());
        dib_bf.extend_from_slice(&[0u8; 16]);
        // 3 DWORD masks immediately following 40-byte BITMAPINFOHEADER.
        dib_bf.extend_from_slice(&0x0000_00FFu32.to_le_bytes()); // R
        dib_bf.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // G
        dib_bf.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // B
        // Pixel 0x00998877 -> R=0x77, G=0x88, B=0x99, A=0 (auto-promoted to 255).
        dib_bf.extend_from_slice(&0x0099_8877u32.to_le_bytes());
        let (wbf, hbf, rgbabf) = dib_to_rgba(&dib_bf).unwrap();
        assert_eq!((wbf, hbf), (1, 1));
        assert_eq!(rgbabf, vec![0x77, 0x88, 0x99, 255]);
    }
}
