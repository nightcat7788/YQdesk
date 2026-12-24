//! GDI painting, DPI scaling, font management, and pill layout helpers for
//! [`crate::overlay`].

use windows::Win32::Foundation::{COLORREF, HWND, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateRoundRectRgn, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject,
    DrawTextW, Ellipse, FF_DONTCARE, FW_MEDIUM, FW_NORMAL, FW_SEMIBOLD, FillRect,
    GetTextExtentPoint32W, HDC, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS, PS_SOLID, RoundRect,
    SelectObject, SetBkMode, SetTextColor, SetWindowRgn, TRANSPARENT,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::core::w;
use yq_core::overlay::{OverlayAlign, Rect};

/// Standard 100% Windows DPI baseline.
pub(crate) const BASE_DPI: u32 = 96;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ButtonKind {
    Hide,
    Disconnect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FullBarLayout {
    pub(crate) dot_rect: Rect,
    pub(crate) text_rect: Rect,
    pub(crate) hide_rect: Rect,
    pub(crate) disconnect_rect: Rect,
}

/// Scales a 96-DPI logical pixel count to physical pixels at `dpi`.
pub(crate) fn scale_px(px: i32, dpi: u32) -> i32 {
    let dpi = if dpi == 0 { BASE_DPI } else { dpi };
    ((px as f32) * (dpi as f32 / BASE_DPI as f32)).round() as i32
}

/// Queries per-monitor DPI for `hwnd`, falling back to `96` if unavailable.
pub(crate) fn query_window_dpi(hwnd: HWND) -> u32 {
    // SAFETY: `GetDpiForWindow` returns 0 for invalid handles or unsupported OS.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { BASE_DPI } else { dpi }
}

pub(crate) struct OverlayFonts {
    pub(crate) ui: HFONT,
    pub(crate) ui_bold: HFONT,
    pub(crate) mono: HFONT,
}

impl OverlayFonts {
    pub(crate) fn create(dpi: u32) -> Self {
        let ui_h = -scale_px(14, dpi).max(1);
        let bold_h = -scale_px(13, dpi).max(1);
        let mono_h = -scale_px(13, dpi).max(1);
        // SAFETY: creating standard system GDI fonts; handles are checked
        // before use and freed in `destroy`.
        unsafe {
            let ui = CreateFontW(
                ui_h,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                w!("Microsoft YaHei UI"),
            );
            let ui_bold = CreateFontW(
                bold_h,
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                w!("Microsoft YaHei UI"),
            );
            let mono = CreateFontW(
                mono_h,
                0,
                0,
                0,
                FW_MEDIUM.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                w!("Consolas"),
            );
            Self { ui, ui_bold, mono }
        }
    }

    pub(crate) fn destroy(&mut self) {
        // SAFETY: destroying GDI fonts owned solely by the overlay thread.
        unsafe {
            if !self.ui.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.ui.0));
                self.ui = HFONT::default();
            }
            if !self.ui_bold.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.ui_bold.0));
                self.ui_bold = HFONT::default();
            }
            if !self.mono.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.mono.0));
                self.mono = HFONT::default();
            }
        }
    }
}

/// Computes DPI-scaled sub-element rects for the expanded pill bar.
///
/// When `align == OverlayAlign::Right`, `[断开][隐藏]` sit on the LEFT side and
/// the live dot + status text sit on the RIGHT side, keeping destructive
/// buttons away from where the user hovered the mini capsule.
pub(crate) fn compute_full_layout(
    width: i32,
    height: i32,
    align: OverlayAlign,
    dpi: u32,
) -> FullBarLayout {
    let btn_h = scale_px(28, dpi).min(height.saturating_sub(4).max(1));
    let btn_y = (height - btn_h) / 2;
    let disc_w = scale_px(56, dpi);
    let hide_w = scale_px(52, dpi);
    let dot_size = scale_px(8, dpi).max(2);
    let dot_y = (height - dot_size) / 2;
    let pad_outer = scale_px(12, dpi);
    let pad_dot = scale_px(14, dpi);
    let gap_btn = scale_px(8, dpi);
    let gap_dot_text = scale_px(8, dpi);
    let gap_text_btn = scale_px(10, dpi);

    match align {
        OverlayAlign::Right => {
            let disconnect_rect = Rect {
                x: pad_outer,
                y: btn_y,
                width: disc_w,
                height: btn_h,
            };
            let hide_rect = Rect {
                x: disconnect_rect.right() + gap_btn,
                y: btn_y,
                width: hide_w,
                height: btn_h,
            };
            let dot_rect = Rect {
                x: hide_rect.right() + pad_dot,
                y: dot_y,
                width: dot_size,
                height: dot_size,
            };
            let text_x = dot_rect.right() + gap_dot_text;
            let text_rect = Rect {
                x: text_x,
                y: 0,
                width: (width - pad_dot - text_x).max(0),
                height,
            };
            FullBarLayout {
                dot_rect,
                text_rect,
                hide_rect,
                disconnect_rect,
            }
        }
        OverlayAlign::Left | OverlayAlign::Center => {
            let dot_rect = Rect {
                x: pad_dot,
                y: dot_y,
                width: dot_size,
                height: dot_size,
            };
            let disconnect_rect = Rect {
                x: width - pad_outer - disc_w,
                y: btn_y,
                width: disc_w,
                height: btn_h,
            };
            let hide_rect = Rect {
                x: disconnect_rect.x - gap_btn - hide_w,
                y: btn_y,
                width: hide_w,
                height: btn_h,
            };
            let text_x = dot_rect.right() + gap_dot_text;
            let text_rect = Rect {
                x: text_x,
                y: 0,
                width: (hide_rect.x - gap_text_btn - text_x).max(0),
                height,
            };
            FullBarLayout {
                dot_rect,
                text_rect,
                hide_rect,
                disconnect_rect,
            }
        }
    }
}

pub(crate) fn measure_text_width(hwnd: HWND, font: HFONT, text: &str, dpi: u32) -> i32 {
    let fallback_char_w = scale_px(10, dpi).max(1);
    // SAFETY: temporary memory DC measurement using our GDI font, freed immediately.
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            let _ = hwnd;
            return (text.chars().count() as i32).saturating_mul(fallback_char_w);
        }
        let old_font = if !font.is_invalid() {
            Some(SelectObject(dc, HGDIOBJ(font.0)))
        } else {
            None
        };
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut sz = SIZE::default();
        let ok = GetTextExtentPoint32W(dc, &wide, &mut sz).as_bool();
        if let Some(prev) = old_font {
            SelectObject(dc, prev);
        }
        let _ = DeleteDC(dc);
        if ok && sz.cx > 0 {
            sz.cx
        } else {
            (text.chars().count() as i32).saturating_mul(fallback_char_w)
        }
    }
}

pub(crate) fn apply_pill_region(hwnd: HWND, width: i32, height: i32) {
    // SAFETY: `SetWindowRgn` takes ownership of `hrgn` when it returns non-zero;
    // on failure (0), we delete `hrgn` ourselves so it never leaks.
    unsafe {
        let hrgn = CreateRoundRectRgn(0, 0, width + 1, height + 1, height, height);
        if !hrgn.is_invalid() {
            let ok = SetWindowRgn(hwnd, Some(hrgn), true);
            if ok == 0 {
                let _ = DeleteObject(HGDIOBJ(hrgn.0));
            }
        }
    }
}

pub(crate) struct SurfacePaintParams<'a> {
    pub(crate) w: i32,
    pub(crate) h: i32,
    pub(crate) dpi: u32,
    pub(crate) expanded: bool,
    pub(crate) align: OverlayAlign,
    pub(crate) has_warning: bool,
    pub(crate) tray_available: bool,
    pub(crate) hover_btn: Option<ButtonKind>,
    pub(crate) pressed_btn: Option<ButtonKind>,
    pub(crate) text: &'a str,
    pub(crate) fonts: &'a OverlayFonts,
}

/// Renders either the mini or full DPI-scaled pill onto `hdc`.
///
/// # Safety
/// Caller must supply a valid memory or window `HDC` of size `params.w × params.h`.
pub(crate) unsafe fn render_surface(hdc: HDC, params: &SurfacePaintParams<'_>) {
    let w = params.w;
    let h = params.h;
    let dpi = params.dpi;
    let bg_color = rgb(0x1E, 0x20, 0x24);
    let border_color = rgb(0x3E, 0x43, 0x4D);
    let red_dot = rgb(0xEF, 0x44, 0x44);

    // Fill background and draw rounded pill body + 1px subtle border.
    let bg_brush = unsafe { CreateSolidBrush(bg_color) };
    let full_rc = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    unsafe {
        FillRect(hdc, &full_rc, bg_brush);
    }
    let border_pen = unsafe { CreatePen(PS_SOLID, 1, border_color) };
    let old_brush = unsafe { SelectObject(hdc, HGDIOBJ(bg_brush.0)) };
    let old_pen = unsafe { SelectObject(hdc, HGDIOBJ(border_pen.0)) };
    unsafe {
        let _ = RoundRect(hdc, 0, 0, w, h, h, h);
        SelectObject(hdc, old_pen);
        SelectObject(hdc, old_brush);
        let _ = DeleteObject(HGDIOBJ(border_pen.0));
        let _ = DeleteObject(HGDIOBJ(bg_brush.0));
        SetBkMode(hdc, TRANSPARENT);
    }

    if !params.expanded {
        let dot_d = scale_px(7, dpi).max(2);
        let dot_x = scale_px(10, dpi);
        let text_left = scale_px(22, dpi);
        let text_right = w - scale_px(6, dpi);
        unsafe {
            draw_filled_circle(hdc, dot_x, (h - dot_d) / 2, dot_d, red_dot);
            let old_font = if !params.fonts.mono.is_invalid() {
                Some(SelectObject(hdc, HGDIOBJ(params.fonts.mono.0)))
            } else {
                None
            };
            SetTextColor(hdc, rgb(0xF3, 0xF4, 0xF6));
            let mut tr = RECT {
                left: text_left,
                top: 0,
                right: text_right.max(text_left),
                bottom: h,
            };
            let mut wide: Vec<u16> = params.text.encode_utf16().collect();
            DrawTextW(
                hdc,
                &mut wide,
                &mut tr,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            if let Some(prev) = old_font {
                SelectObject(hdc, prev);
            }
        }
        return;
    }

    let layout = compute_full_layout(w, h, params.align, dpi);
    unsafe {
        let dot_color = if params.has_warning {
            rgb(0xFB, 0xBF, 0x24)
        } else {
            red_dot
        };
        draw_filled_circle(
            hdc,
            layout.dot_rect.x,
            layout.dot_rect.y,
            layout.dot_rect.width,
            dot_color,
        );

        let text_color = if params.has_warning {
            rgb(0xFB, 0xBF, 0x24)
        } else {
            rgb(0xF3, 0xF4, 0xF6)
        };
        let old_font = if !params.fonts.ui.is_invalid() {
            Some(SelectObject(hdc, HGDIOBJ(params.fonts.ui.0)))
        } else {
            None
        };
        SetTextColor(hdc, text_color);
        let mut tr = to_win_rect(layout.text_rect);
        let mut wide: Vec<u16> = params.text.encode_utf16().collect();
        DrawTextW(
            hdc,
            &mut wide,
            &mut tr,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        if let Some(prev) = old_font {
            SelectObject(hdc, prev);
        }

        // "隐藏" button
        let hide_bg = if params.pressed_btn == Some(ButtonKind::Hide) {
            rgb(0x25, 0x29, 0x30)
        } else if params.hover_btn == Some(ButtonKind::Hide) {
            rgb(0x3B, 0x41, 0x4D)
        } else {
            rgb(0x2D, 0x31, 0x3A)
        };
        let hide_fg = if params.tray_available {
            rgb(0xE5, 0xE7, 0xEB)
        } else {
            rgb(0x9C, 0xA3, 0xAF)
        };
        draw_pill_button(
            hdc,
            layout.hide_rect,
            hide_bg,
            rgb(0x4B, 0x52, 0x60),
            hide_fg,
            params.fonts.ui_bold,
            "隐藏",
        );

        // Solid red "断开" button
        let disc_bg = if params.pressed_btn == Some(ButtonKind::Disconnect) {
            rgb(0xB9, 0x1C, 0x1C)
        } else if params.hover_btn == Some(ButtonKind::Disconnect) {
            rgb(0xEF, 0x44, 0x44)
        } else {
            rgb(0xDC, 0x26, 0x26)
        };
        draw_pill_button(
            hdc,
            layout.disconnect_rect,
            disc_bg,
            disc_bg,
            rgb(0xFF, 0xFF, 0xFF),
            params.fonts.ui_bold,
            "断开",
        );
    }
}

/// # Safety
/// Caller must pass a valid `HDC`.
unsafe fn draw_filled_circle(hdc: HDC, x: i32, y: i32, diameter: i32, color: COLORREF) {
    let brush = unsafe { CreateSolidBrush(color) };
    let pen = unsafe { CreatePen(PS_SOLID, 1, color) };
    let old_b = unsafe { SelectObject(hdc, HGDIOBJ(brush.0)) };
    let old_p = unsafe { SelectObject(hdc, HGDIOBJ(pen.0)) };
    unsafe {
        let _ = Ellipse(hdc, x, y, x + diameter, y + diameter);
        SelectObject(hdc, old_p);
        SelectObject(hdc, old_b);
        let _ = DeleteObject(HGDIOBJ(pen.0));
        let _ = DeleteObject(HGDIOBJ(brush.0));
    }
}

/// # Safety
/// Caller must pass a valid `HDC`.
unsafe fn draw_pill_button(
    hdc: HDC,
    rect: Rect,
    bg: COLORREF,
    border: COLORREF,
    fg: COLORREF,
    font: HFONT,
    label: &str,
) {
    let brush = unsafe { CreateSolidBrush(bg) };
    let pen = unsafe { CreatePen(PS_SOLID, 1, border) };
    let old_b = unsafe { SelectObject(hdc, HGDIOBJ(brush.0)) };
    let old_p = unsafe { SelectObject(hdc, HGDIOBJ(pen.0)) };
    unsafe {
        let _ = RoundRect(
            hdc,
            rect.x,
            rect.y,
            rect.right(),
            rect.bottom(),
            rect.height,
            rect.height,
        );
        SelectObject(hdc, old_p);
        SelectObject(hdc, old_b);
        let _ = DeleteObject(HGDIOBJ(pen.0));
        let _ = DeleteObject(HGDIOBJ(brush.0));

        let old_f = if !font.is_invalid() {
            Some(SelectObject(hdc, HGDIOBJ(font.0)))
        } else {
            None
        };
        SetTextColor(hdc, fg);
        let mut wr = to_win_rect(rect);
        let mut wide: Vec<u16> = label.encode_utf16().collect();
        DrawTextW(
            hdc,
            &mut wide,
            &mut wr,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        if let Some(prev) = old_f {
            SelectObject(hdc, prev);
        }
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

const fn to_win_rect(r: Rect) -> RECT {
    RECT {
        left: r.x,
        top: r.y,
        right: r.right(),
        bottom: r.bottom(),
    }
}
