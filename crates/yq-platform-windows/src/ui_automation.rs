//! Windows window enumeration, GDI / `PrintWindow` screenshot capture, and
//! COM `IUIAutomation` (`CUIAutomation`) bounded control-tree inspection &
//! foreground/background GUI automation.

#[path = "ui_automation_actions.rs"]
mod actions;

pub use actions::{perform_ui_action, perform_ui_action_with_impersonation};

use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::size_of;
use std::path::Path;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors, GetDC, GetMonitorInfoW,
    GetWindowDC, HDC, HGDIOBJ, HMONITOR, MONITORINFO, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTreeWalker,
    IUIAutomationValuePattern, UIA_ButtonControlTypeId, UIA_CONTROLTYPE_ID,
    UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId, UIA_CustomControlTypeId,
    UIA_DataGridControlTypeId, UIA_DataItemControlTypeId, UIA_DocumentControlTypeId,
    UIA_EditControlTypeId, UIA_GroupControlTypeId, UIA_HeaderControlTypeId,
    UIA_HyperlinkControlTypeId, UIA_ImageControlTypeId, UIA_ListControlTypeId,
    UIA_ListItemControlTypeId, UIA_MenuBarControlTypeId, UIA_MenuControlTypeId,
    UIA_MenuItemControlTypeId, UIA_PaneControlTypeId, UIA_ProgressBarControlTypeId,
    UIA_RadioButtonControlTypeId, UIA_ScrollBarControlTypeId, UIA_SliderControlTypeId,
    UIA_SpinnerControlTypeId, UIA_SplitButtonControlTypeId, UIA_StatusBarControlTypeId,
    UIA_TabControlTypeId, UIA_TabItemControlTypeId, UIA_TableControlTypeId, UIA_TextControlTypeId,
    UIA_TitleBarControlTypeId, UIA_ToolBarControlTypeId, UIA_TreeControlTypeId,
    UIA_TreeItemControlTypeId, UIA_ValuePatternId, UIA_WindowControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetSystemMetrics, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SM_CXSCREEN,
    SM_CYSCREEN,
};
use windows::core::{BOOL, PWSTR};

use yq_core::platform::PlatformError;
use yq_core::protocol::{
    AGENT_MAX_SCREENSHOT_PNG_BYTES, AGENT_UI_TREE_MAX_DEPTH, AGENT_UI_TREE_MAX_NODES,
    AgentWindowInfo, ListWindowsResponse, ScreenshotResponse, ScreenshotTarget, UiNodeInfo, UiRect,
    UiTreeResponse,
};

const MAX_LISTED_WINDOWS: usize = 512;
const MAX_SCREENSHOT_DIM: u32 = 8192;
const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;
const MONITORINFOF_PRIMARY_FLAG: u32 = 1;

#[link(name = "user32")]
unsafe extern "system" {
    fn PrintWindow(hwnd: HWND, hdc_blt: HDC, n_flags: u32) -> BOOL;
}

pub(crate) fn hwnd_from_u64(raw: u64) -> Result<HWND, PlatformError> {
    let target = if raw == 0 {
        // SAFETY: queries foreground window handle.
        unsafe { GetForegroundWindow() }
    } else {
        HWND(raw as usize as *mut c_void)
    };
    if target.0.is_null() || !unsafe { IsWindow(Some(target)) }.as_bool() {
        return Err(PlatformError::Other(format!(
            "目标窗口句柄无效或已关闭 (hwnd={raw})"
        )));
    }
    Ok(target)
}

pub(crate) fn hwnd_to_u64(hwnd: HWND) -> u64 {
    hwnd.0 as usize as u64
}

pub(crate) fn read_window_title(hwnd: HWND) -> String {
    // SAFETY: queries UTF-16 character length and copies into bounded stack/vec buffer.
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        if copied <= 0 {
            return String::new();
        }
        String::from_utf16_lossy(&buf[..(copied as usize)])
            .trim()
            .to_owned()
    }
}

fn query_process_basename(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    // SAFETY: opens process with minimal `PROCESS_QUERY_LIMITED_INFORMATION` and closes immediately.
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        if handle.is_invalid() || handle.0.is_null() {
            return String::new();
        }
        struct ProcGuard(HANDLE);
        impl Drop for ProcGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
        let _guard = ProcGuard(handle);

        let mut buf = [0u16; 1024];
        let mut cch = buf.len() as u32;
        if QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut cch,
        )
        .is_err()
            || cch == 0
        {
            return String::new();
        }
        let full = String::from_utf16_lossy(&buf[..(cch as usize)]);
        Path::new(&full)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(full)
    }
}

struct EnumWindowsCtx {
    fg_hwnd: HWND,
    filter_lower: Option<String>,
    items: Vec<AgentWindowInfo>,
}

unsafe extern "system" fn enum_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` points to `EnumWindowsCtx` on the caller stack for the duration of `EnumWindows`.
    let ctx = unsafe { &mut *(lparam.0 as *mut EnumWindowsCtx) };
    if ctx.items.len() >= MAX_LISTED_WINDOWS {
        return BOOL(0);
    }
    if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return BOOL(1);
    }
    let title = read_window_title(hwnd);
    if title.is_empty() {
        return BOOL(1);
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    let process = query_process_basename(pid);

    if let Some(ref needle) = ctx.filter_lower {
        let hit = title.to_lowercase().contains(needle) || process.to_lowercase().contains(needle);
        if !hit {
            return BOOL(1);
        }
    }

    let mut rc = RECT::default();
    let _ = unsafe { GetWindowRect(hwnd, &mut rc) };
    let width = (rc.right - rc.left).max(0) as u32;
    let height = (rc.bottom - rc.top).max(0) as u32;
    let minimized = unsafe { IsIconic(hwnd) }.as_bool();
    let focused = hwnd == ctx.fg_hwnd;

    ctx.items.push(AgentWindowInfo {
        hwnd: hwnd_to_u64(hwnd),
        title,
        process,
        x: rc.left,
        y: rc.top,
        width,
        height,
        minimized,
        focused,
    });
    BOOL(1)
}

/// Enumerates visible titled top-level windows, optionally filtered by
/// case-insensitive substring on `title` or `process`.
pub fn list_top_windows(filter: Option<&str>) -> Result<ListWindowsResponse, PlatformError> {
    let filter_lower = filter
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let fg_hwnd = unsafe { GetForegroundWindow() };
    let mut ctx = EnumWindowsCtx {
        fg_hwnd,
        filter_lower,
        items: Vec::new(),
    };
    // SAFETY: `ctx` lives on this stack frame throughout synchronous `EnumWindows`.
    unsafe {
        let _ = EnumWindows(
            Some(enum_windows_proc),
            LPARAM((&mut ctx as *mut EnumWindowsCtx) as isize),
        );
    }
    Ok(ListWindowsResponse { windows: ctx.items })
}

#[derive(Clone, Copy)]
struct MonitorBox {
    rect: RECT,
    primary: bool,
}

unsafe extern "system" fn enum_monitors_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _clip: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let list = unsafe { &mut *(lparam.0 as *mut Vec<MonitorBox>) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmon, &mut info) }.as_bool() {
        list.push(MonitorBox {
            rect: info.rcMonitor,
            primary: (info.dwFlags & MONITORINFOF_PRIMARY_FLAG) != 0,
        });
    }
    BOOL(1)
}

fn collect_monitors() -> Vec<MonitorBox> {
    let mut list = Vec::<MonitorBox>::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitors_proc),
            LPARAM((&mut list as *mut Vec<MonitorBox>) as isize),
        );
    }
    list.sort_by_key(|m| (!m.primary, m.rect.left, m.rect.top));
    list
}

/// Captures a screenshot of the requested display, window, or screen region,
/// fixes GDI 32bpp zero-alpha channels to opaque `255`, and encodes PNG (`<= 8 MiB`).
pub fn capture_screenshot(target: &ScreenshotTarget) -> Result<ScreenshotResponse, PlatformError> {
    let (width, height, rgba) = match target {
        ScreenshotTarget::Primary => {
            let monitors = collect_monitors();
            if let Some(m) = monitors.first() {
                let w = (m.rect.right - m.rect.left).max(1) as u32;
                let h = (m.rect.bottom - m.rect.top).max(1) as u32;
                capture_screen_region_rgba(m.rect.left, m.rect.top, w, h)?
            } else {
                let w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1) as u32;
                let h = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(1) as u32;
                capture_screen_region_rgba(0, 0, w, h)?
            }
        }
        ScreenshotTarget::Monitor { index } => {
            let monitors = collect_monitors();
            let Some(m) = monitors.get(*index as usize) else {
                return Err(PlatformError::Other(format!(
                    "显示器索引 {index} 不存在（共检测到 {} 台显示器）",
                    monitors.len()
                )));
            };
            let w = (m.rect.right - m.rect.left).max(1) as u32;
            let h = (m.rect.bottom - m.rect.top).max(1) as u32;
            capture_screen_region_rgba(m.rect.left, m.rect.top, w, h)?
        }
        ScreenshotTarget::Region {
            x,
            y,
            width,
            height,
        } => capture_screen_region_rgba(*x, *y, *width, *height)?,
        ScreenshotTarget::Window { hwnd } => {
            let win = hwnd_from_u64(*hwnd)?;
            capture_window_rgba(win)?
        }
    };

    let png = encode_screenshot_png(width, height, &rgba)?;
    Ok(ScreenshotResponse { width, height, png })
}

struct DibSurface {
    mem_dc: HDC,
    dib: HGDIOBJ,
    old_obj: HGDIOBJ,
    bits: *mut u8,
    byte_len: usize,
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        // SAFETY: restores original bitmap selection before deleting DIB and memory DC.
        unsafe {
            if !self.mem_dc.0.is_null() && !self.old_obj.0.is_null() {
                let _ = SelectObject(self.mem_dc, self.old_obj);
            }
            if !self.dib.0.is_null() {
                let _ = DeleteObject(self.dib);
            }
            if !self.mem_dc.0.is_null() {
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}

fn create_topdown_dib(ref_dc: HDC, width: u32, height: u32) -> Result<DibSurface, PlatformError> {
    if width == 0 || height == 0 || width > MAX_SCREENSHOT_DIM || height > MAX_SCREENSHOT_DIM {
        return Err(PlatformError::Other(format!(
            "截屏尺寸无效或超出上限：{width}x{height}"
        )));
    }
    let byte_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| PlatformError::Other("截屏像素缓冲区溢出".into()))?;

    unsafe {
        let mem_dc = CreateCompatibleDC(Some(ref_dc));
        if mem_dc.0.is_null() {
            return Err(PlatformError::Other("CreateCompatibleDC 失败".into()));
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32), // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: byte_len as u32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let hbmp =
            match CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) {
                Ok(b) if !b.0.is_null() && !bits_ptr.is_null() => b,
                _ => {
                    let _ = DeleteDC(mem_dc);
                    return Err(PlatformError::Other("CreateDIBSection 失败".into()));
                }
            };
        let dib = HGDIOBJ(hbmp.0);
        let old_obj = SelectObject(mem_dc, dib);
        Ok(DibSurface {
            mem_dc,
            dib,
            old_obj,
            bits: bits_ptr.cast::<u8>(),
            byte_len,
        })
    }
}

fn bgra_dib_to_opaque_rgba(surface: &DibSurface) -> Vec<u8> {
    // SAFETY: `surface.bits` points to `surface.byte_len` bytes allocated by `CreateDIBSection`.
    let src = unsafe { std::slice::from_raw_parts(surface.bits, surface.byte_len) };
    let mut rgba = Vec::with_capacity(surface.byte_len);
    let all_zero_alpha = src.as_chunks::<4>().0.iter().all(|px| px[3] == 0);
    for px in src.as_chunks::<4>().0 {
        let alpha = if all_zero_alpha || px[3] == 0 {
            255
        } else {
            px[3]
        };
        rgba.extend_from_slice(&[px[2], px[1], px[0], alpha]);
    }
    rgba
}

fn capture_screen_region_rgba(
    x: i32,
    y: i32,
    width: u32,
    height: u32,
) -> Result<(u32, u32, Vec<u8>), PlatformError> {
    struct ScreenDcGuard(HDC);
    impl Drop for ScreenDcGuard {
        fn drop(&mut self) {
            if !self.0.0.is_null() {
                unsafe {
                    let _ = ReleaseDC(None, self.0);
                }
            }
        }
    }
    let screen_dc = unsafe { GetDC(None) };
    if screen_dc.0.is_null() {
        return Err(PlatformError::Other("GetDC(screen) 失败".into()));
    }
    let _dc_guard = ScreenDcGuard(screen_dc);
    let surface = create_topdown_dib(screen_dc, width, height)?;

    unsafe {
        BitBlt(
            surface.mem_dc,
            0,
            0,
            width as i32,
            height as i32,
            Some(screen_dc),
            x,
            y,
            SRCCOPY,
        )
        .map_err(|e| PlatformError::Other(format!("BitBlt 屏幕抓图失败：{e}")))?;
    }
    Ok((width, height, bgra_dib_to_opaque_rgba(&surface)))
}

fn capture_window_rgba(hwnd: HWND) -> Result<(u32, u32, Vec<u8>), PlatformError> {
    if unsafe { IsIconic(hwnd) }.as_bool() {
        return Err(PlatformError::Other(
            "目标窗口处于最小化状态，无法截取窗口画面".into(),
        ));
    }
    let mut rc = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rc) }
        .map_err(|e| PlatformError::Other(format!("GetWindowRect 失败：{e}")))?;
    let width = (rc.right - rc.left).max(0) as u32;
    let height = (rc.bottom - rc.top).max(0) as u32;
    if width == 0 || height == 0 {
        return Err(PlatformError::Other("目标窗口尺寸为 0，无法截屏".into()));
    }

    struct WinDcGuard(HWND, HDC);
    impl Drop for WinDcGuard {
        fn drop(&mut self) {
            if !self.1.0.is_null() {
                unsafe {
                    let _ = ReleaseDC(Some(self.0), self.1);
                }
            }
        }
    }
    let win_dc = unsafe { GetWindowDC(Some(hwnd)) };
    if win_dc.0.is_null() {
        return Err(PlatformError::Other("GetWindowDC 失败".into()));
    }
    let _dc_guard = WinDcGuard(hwnd, win_dc);
    let surface = create_topdown_dib(win_dc, width, height)?;

    // Prefer `PrintWindow(..., PW_RENDERFULLCONTENT)` so background/occluded or
    // off-screen windows render cleanly; fall back to plain `PrintWindow` then `BitBlt`.
    let printed = unsafe {
        PrintWindow(hwnd, surface.mem_dc, PW_RENDERFULLCONTENT).as_bool()
            || PrintWindow(hwnd, surface.mem_dc, 0).as_bool()
    };
    if !printed {
        unsafe {
            BitBlt(
                surface.mem_dc,
                0,
                0,
                width as i32,
                height as i32,
                Some(win_dc),
                0,
                0,
                SRCCOPY,
            )
            .map_err(|e| PlatformError::Other(format!("PrintWindow 与 BitBlt 均失败：{e}")))?;
        }
    }
    Ok((width, height, bgra_dib_to_opaque_rgba(&surface)))
}

fn encode_screenshot_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, PlatformError> {
    for compression in [png::Compression::Fast, png::Compression::default()] {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, width, height);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_compression(compression);
            let mut writer = enc
                .write_header()
                .map_err(|e| PlatformError::Other(format!("PNG 头编码失败：{e}")))?;
            writer
                .write_image_data(rgba)
                .map_err(|e| PlatformError::Other(format!("PNG 像素编码失败：{e}")))?;
        }
        if out.len() <= AGENT_MAX_SCREENSHOT_PNG_BYTES {
            return Ok(out);
        }
    }
    Err(PlatformError::Unsupported(
        "截屏 PNG 编码后仍超过 8 MiB 传输上限，请改用 --region 或 --hwnd 缩小范围".into(),
    ))
}

/// Optional thread-level impersonation mode applied INSIDE the `yq-uia-worker`
/// OS thread BEFORE `CoInitializeEx` and any UIA/Win32 calls.
pub(crate) enum UiaImpersonation {
    None,
    ConsoleSession(u32),
    #[cfg(test)]
    Token(crate::sysinfo::OwnedHandle),
}

/// Runs `f` on a dedicated MTA `yq-uia-worker` OS thread, entering optional
/// [`crate::sysinfo::ConsoleUserImpersonationGuard`] inside that worker thread
/// BEFORE `CoInitializeEx` and any UIA/Win32 operations so `ImpersonateLoggedOnUser`
/// takes effect on the actual thread executing `InvokePattern`/`PostMessageW`/`SendInput`,
/// and reverting cleanly via `Drop` (`RevertToSelf`) on the same thread.
pub(crate) fn run_with_uia_impersonated<T, F>(
    impersonation: UiaImpersonation,
    f: F,
) -> Result<T, PlatformError>
where
    T: Send + 'static,
    F: FnOnce(&IUIAutomation, &IUIAutomationTreeWalker) -> Result<T, PlatformError>
        + Send
        + 'static,
{
    let join = std::thread::Builder::new()
        .name("yq-uia-worker".into())
        .spawn(move || {
            // Enter impersonation BEFORE COM/UIA initialization; Rust drops
            // locals in reverse order so `_imp_guard` reverts AFTER `CoUninitialize`.
            let _imp_guard = match impersonation {
                UiaImpersonation::None => None,
                UiaImpersonation::ConsoleSession(session_id) => Some(
                    crate::sysinfo::ConsoleUserImpersonationGuard::enter(session_id)
                        .map_err(PlatformError::Other)?,
                ),
                #[cfg(test)]
                UiaImpersonation::Token(token) => Some(
                    crate::sysinfo::ConsoleUserImpersonationGuard::from_token(token)
                        .map_err(PlatformError::Other)?,
                ),
            };

            // SAFETY: fresh worker thread initializes MTA COM and balances `CoUninitialize`.
            unsafe {
                let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
                if hr.is_err() {
                    return Err(PlatformError::Other(format!(
                        "CoInitializeEx(COINIT_MULTITHREADED) 失败：{hr}"
                    )));
                }
                struct ComGuard;
                impl Drop for ComGuard {
                    fn drop(&mut self) {
                        unsafe { CoUninitialize() };
                    }
                }
                let _com = ComGuard;

                let uia: IUIAutomation =
                    CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(|e| {
                        PlatformError::Other(format!("创建 CUIAutomation 失败：{e}"))
                    })?;
                let walker = uia
                    .ControlViewWalker()
                    .or_else(|_| uia.RawViewWalker())
                    .map_err(|e| PlatformError::Other(format!("获取 UIA TreeWalker 失败：{e}")))?;
                f(&uia, &walker)
            }
        })
        .map_err(|e| PlatformError::Other(format!("启动 UIA 线程失败：{e}")))?;

    join.join()
        .map_err(|_| PlatformError::Other("UIA 工作线程发生异常中止".into()))?
}

fn control_type_label(id: UIA_CONTROLTYPE_ID) -> String {
    if id == UIA_ButtonControlTypeId {
        "Button".into()
    } else if id == UIA_EditControlTypeId {
        "Edit".into()
    } else if id == UIA_WindowControlTypeId {
        "Window".into()
    } else if id == UIA_TextControlTypeId {
        "Text".into()
    } else if id == UIA_PaneControlTypeId {
        "Pane".into()
    } else if id == UIA_CheckBoxControlTypeId {
        "CheckBox".into()
    } else if id == UIA_RadioButtonControlTypeId {
        "RadioButton".into()
    } else if id == UIA_ComboBoxControlTypeId {
        "ComboBox".into()
    } else if id == UIA_ListControlTypeId {
        "List".into()
    } else if id == UIA_ListItemControlTypeId {
        "ListItem".into()
    } else if id == UIA_MenuControlTypeId {
        "Menu".into()
    } else if id == UIA_MenuBarControlTypeId {
        "MenuBar".into()
    } else if id == UIA_MenuItemControlTypeId {
        "MenuItem".into()
    } else if id == UIA_TabControlTypeId {
        "Tab".into()
    } else if id == UIA_TabItemControlTypeId {
        "TabItem".into()
    } else if id == UIA_TreeControlTypeId {
        "Tree".into()
    } else if id == UIA_TreeItemControlTypeId {
        "TreeItem".into()
    } else if id == UIA_ToolBarControlTypeId {
        "ToolBar".into()
    } else if id == UIA_StatusBarControlTypeId {
        "StatusBar".into()
    } else if id == UIA_ScrollBarControlTypeId {
        "ScrollBar".into()
    } else if id == UIA_DocumentControlTypeId {
        "Document".into()
    } else if id == UIA_GroupControlTypeId {
        "Group".into()
    } else if id == UIA_HyperlinkControlTypeId {
        "Hyperlink".into()
    } else if id == UIA_ImageControlTypeId {
        "Image".into()
    } else if id == UIA_DataGridControlTypeId {
        "DataGrid".into()
    } else if id == UIA_DataItemControlTypeId {
        "DataItem".into()
    } else if id == UIA_HeaderControlTypeId {
        "Header".into()
    } else if id == UIA_ProgressBarControlTypeId {
        "ProgressBar".into()
    } else if id == UIA_SliderControlTypeId {
        "Slider".into()
    } else if id == UIA_SpinnerControlTypeId {
        "Spinner".into()
    } else if id == UIA_SplitButtonControlTypeId {
        "SplitButton".into()
    } else if id == UIA_TableControlTypeId {
        "Table".into()
    } else if id == UIA_TitleBarControlTypeId {
        "TitleBar".into()
    } else if id == UIA_CustomControlTypeId {
        "Custom".into()
    } else {
        format!("Control({})", id.0)
    }
}

fn clamp_chars(s: String, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s
    } else {
        s.chars().take(max_chars).collect()
    }
}

pub(crate) fn bstr_to_string(b: &windows::core::BSTR) -> String {
    String::from_utf16_lossy(b)
}

pub(crate) fn extract_node_info(node_id: String, elem: &IUIAutomationElement) -> UiNodeInfo {
    unsafe {
        let control_type = elem
            .CurrentControlType()
            .map(control_type_label)
            .unwrap_or_else(|_| "Unknown".into());
        let name = elem
            .CurrentName()
            .map(|b| clamp_chars(bstr_to_string(&b), 256))
            .unwrap_or_default();
        let automation_id = elem
            .CurrentAutomationId()
            .map(|b| clamp_chars(bstr_to_string(&b), 128))
            .unwrap_or_default();
        let class_name = elem
            .CurrentClassName()
            .map(|b| clamp_chars(bstr_to_string(&b), 128))
            .unwrap_or_default();
        let value = elem
            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            .ok()
            .and_then(|pat| pat.CurrentValue().ok())
            .map(|b| clamp_chars(bstr_to_string(&b), 512));
        let rc = elem.CurrentBoundingRectangle().unwrap_or_default();
        let bounds = UiRect {
            x: rc.left,
            y: rc.top,
            width: (rc.right - rc.left).max(0),
            height: (rc.bottom - rc.top).max(0),
        };
        let enabled = elem.CurrentIsEnabled().map(|b| b.as_bool()).unwrap_or(true);

        UiNodeInfo {
            node_id,
            control_type,
            name,
            automation_id,
            class_name,
            value,
            bounds,
            enabled,
        }
    }
}

/// Traverses the UI Automation control tree of `hwnd` using bounded BFS
/// (`max_depth <= 8`, `nodes <= 400`).
pub fn inspect_ui_tree(hwnd: u64, max_depth: u8) -> Result<UiTreeResponse, PlatformError> {
    inspect_ui_tree_with_impersonation(hwnd, max_depth, None)
}

/// Like [`inspect_ui_tree`], additionally entering the active console user's
/// impersonation token inside the `yq-uia-worker` thread so `SYSTEM` service
/// mode cannot read elevated/admin windows on behalf of a non-admin desktop user.
pub fn inspect_ui_tree_with_impersonation(
    hwnd: u64,
    max_depth: u8,
    impersonate_session_id: Option<u32>,
) -> Result<UiTreeResponse, PlatformError> {
    let clamped_depth = if max_depth == 0 {
        5
    } else {
        max_depth.min(AGENT_UI_TREE_MAX_DEPTH)
    };
    let mode = match impersonate_session_id {
        Some(sid) => UiaImpersonation::ConsoleSession(sid),
        None => UiaImpersonation::None,
    };
    run_with_uia_impersonated(mode, move |uia, walker| {
        let target_hwnd = hwnd_from_u64(hwnd)?;
        let resolved_hwnd = hwnd_to_u64(target_hwnd);
        let window_title = read_window_title(target_hwnd);

        let root = unsafe { uia.ElementFromHandle(target_hwnd) }
            .map_err(|e| PlatformError::Other(format!("ElementFromHandle 失败：{e}")))?;

        let mut nodes = Vec::with_capacity(64);
        let mut truncated = false;
        let mut queue: VecDeque<(IUIAutomationElement, u8, String)> = VecDeque::new();
        queue.push_back((root, 0, "0".to_owned()));

        while let Some((elem, depth, path_id)) = queue.pop_front() {
            if nodes.len() >= AGENT_UI_TREE_MAX_NODES {
                truncated = true;
                break;
            }
            nodes.push(extract_node_info(path_id.clone(), &elem));

            let mut cur_child = unsafe { walker.GetFirstChildElement(&elem) }.ok();
            let mut child_idx = 0usize;
            while let Some(child) = cur_child {
                if depth >= clamped_depth {
                    truncated = true;
                    break;
                }
                if nodes.len() + queue.len() >= AGENT_UI_TREE_MAX_NODES {
                    truncated = true;
                    break;
                }
                let child_id = format!("{path_id}.{child_idx}");
                let next_sibling = unsafe { walker.GetNextSiblingElement(&child) }.ok();
                queue.push_back((child, depth + 1, child_id));
                child_idx += 1;
                cur_child = next_sibling;
            }
        }

        Ok(UiTreeResponse {
            hwnd: resolved_hwnd,
            window_title,
            truncated,
            nodes,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sysinfo::OwnedHandle;
    use windows::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, TOKEN_ALL_ACCESS, TOKEN_QUERY, TokenPrimary,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, OpenProcessToken, OpenThreadToken,
    };

    #[test]
    fn uia_worker_thread_activates_impersonation_token_inside_closure() {
        // 1. Without impersonation, `yq-uia-worker` has no thread impersonation token.
        let without_imp = run_with_uia_impersonated(UiaImpersonation::None, |_uia, _walker| {
            let mut tok = HANDLE::default();
            let has_tok =
                unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut tok) }.is_ok();
            let _ = OwnedHandle::new(tok);
            Ok(has_tok)
        })
        .expect("run_with_uia_impersonated(None) succeeds");
        assert!(
            !without_imp,
            "yq-uia-worker must not carry an impersonation token when None is passed"
        );

        // 2. With a duplicated token, `yq-uia-worker` MUST hold an active impersonation
        //    token INSIDE the worker thread closure where UIA/SendInput runs.
        let mut raw_proc = HANDLE::default();
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut raw_proc) }.unwrap();
        let proc_tok = OwnedHandle::new(raw_proc).unwrap();
        let mut raw_dup = HANDLE::default();
        unsafe {
            DuplicateTokenEx(
                proc_tok.raw(),
                TOKEN_ALL_ACCESS,
                None,
                SecurityImpersonation,
                TokenPrimary,
                &mut raw_dup,
            )
        }
        .unwrap();
        let dup_tok = OwnedHandle::new(raw_dup).unwrap();

        let with_imp =
            run_with_uia_impersonated(UiaImpersonation::Token(dup_tok), |_uia, _walker| {
                let mut tok = HANDLE::default();
                let has_tok =
                    unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, true, &mut tok) }
                        .is_ok();
                let _ = OwnedHandle::new(tok);
                Ok(has_tok)
            })
            .expect("run_with_uia_impersonated(Token) succeeds");
        assert!(
            with_imp,
            "OpenThreadToken inside yq-uia-worker closure must observe active impersonation token"
        );

        // 3. Invalid console session fails fast inside yq-uia-worker before touching UIA.
        let err = perform_ui_action_with_impersonation(
            &yq_core::protocol::UiActionRequest {
                hwnd: 0,
                selector: yq_core::protocol::UiSelector::default(),
                kind: yq_core::protocol::UiActionKind::Focus,
                background: true,
            },
            Some(0xFFFF_FFFF),
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains(crate::sysinfo::SERVICE_LOCKED_REFUSAL_MSG),
            "unexpected err: {err}"
        );
    }
}
