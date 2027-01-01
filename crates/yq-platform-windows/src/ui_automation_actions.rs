//! UI Automation control locator, foreground (`SendInput`) / background
//! (`IUIAutomation*Pattern` + `PostMessageW` / `SendMessageTimeoutW`) action
//! executors, and off-screen Win32 integration unit tests.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationElement, IUIAutomationInvokePattern, IUIAutomationTogglePattern,
    IUIAutomationTreeWalker, IUIAutomationValuePattern, UIA_InvokePatternId, UIA_TogglePatternId,
    UIA_ValuePatternId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    KEYEVENTF_SCANCODE, MAPVK_VK_TO_VSC, MapVirtualKeyW, SendInput, SetFocus,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CWP_SKIPINVISIBLE, ChildWindowFromPointEx, PostMessageW, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
    SetForegroundWindow, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEWHEEL, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SETTEXT,
};
use windows::core::BSTR;

use yq_core::platform::{InputInjector, PlatformError};
use yq_core::protocol::{
    AGENT_UI_TREE_MAX_DEPTH, AGENT_UI_TREE_MAX_NODES, InputKind, MouseButton, UiActionKind,
    UiActionRequest, UiActionResponse, UiMouseButton, UiSelector,
};

use super::{
    UiaImpersonation, bstr_to_string, extract_node_info, hwnd_from_u64, hwnd_to_u64,
    read_window_title, run_with_uia_impersonated,
};
use crate::input::{DisplayMap, SendInputInjector, YQ_INJECT_TAG, virtual_desktop_bounds};

const MK_LBUTTON_FLAG: usize = 0x0001;
const MK_RBUTTON_FLAG: usize = 0x0002;
const MK_MBUTTON_FLAG: usize = 0x0010;
const BM_CLICK_MSG: u32 = 0x00F5;

struct ResolvedTarget {
    root_hwnd: HWND,
    ctrl_hwnd: HWND,
    element: Option<IUIAutomationElement>,
    matched_node_id: Option<String>,
    matched_name: String,
    screen_pt: POINT,
    used_explicit_xy: bool,
}

fn to_wide_nul(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn element_native_hwnd(elem: &IUIAutomationElement) -> Option<HWND> {
    unsafe {
        elem.CurrentNativeWindowHandle()
            .ok()
            .filter(|h| !h.0.is_null())
    }
}

fn element_center_screen(elem: &IUIAutomationElement, fallback_hwnd: HWND) -> POINT {
    if let Ok(rc) = unsafe { elem.CurrentBoundingRectangle() }
        && rc.right > rc.left
        && rc.bottom > rc.top
    {
        return POINT {
            x: rc.left + (rc.right - rc.left) / 2,
            y: rc.top + (rc.bottom - rc.top) / 2,
        };
    }
    let mut rc = windows::Win32::Foundation::RECT::default();
    let _ =
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(fallback_hwnd, &mut rc) };
    POINT {
        x: rc.left + (rc.right - rc.left).max(2) / 2,
        y: rc.top + (rc.bottom - rc.top).max(2) / 2,
    }
}

fn deepest_child_at_screen(root_hwnd: HWND, screen_pt: POINT) -> (HWND, POINT) {
    let mut cur = root_hwnd;
    loop {
        let mut client = screen_pt;
        let _ = unsafe { ScreenToClient(cur, &mut client) };
        let next = unsafe { ChildWindowFromPointEx(cur, client, CWP_SKIPINVISIBLE) };
        if next.0.is_null() || next == cur {
            return (cur, client);
        }
        cur = next;
    }
}

fn resolve_by_node_path(
    walker: &IUIAutomationTreeWalker,
    root: &IUIAutomationElement,
    raw_path: &str,
) -> Result<(IUIAutomationElement, String), PlatformError> {
    let trimmed = raw_path.trim();
    let mut parts = trimmed.split('.');
    let Some(first) = parts.next() else {
        return Err(PlatformError::Other("node_id 不能为空".into()));
    };
    if first != "0" {
        return Err(PlatformError::Other(format!(
            "node_id 必须以根节点 '0' 开头，实际为 '{trimmed}'"
        )));
    }
    let mut current = root.clone();
    let mut depth = 0u8;
    for seg in parts {
        depth = depth.saturating_add(1);
        if depth > AGENT_UI_TREE_MAX_DEPTH {
            return Err(PlatformError::Other(format!(
                "node_id 深度超过上限 {AGENT_UI_TREE_MAX_DEPTH}"
            )));
        }
        let target_idx: usize = seg
            .parse()
            .map_err(|_| PlatformError::Other(format!("node_id 包含非法索引段 '{seg}'")))?;
        let mut child_opt = unsafe { walker.GetFirstChildElement(&current) }.ok();
        let mut idx = 0usize;
        let found = loop {
            let Some(ch) = child_opt else {
                break None;
            };
            if idx == target_idx {
                break Some(ch);
            }
            if idx >= AGENT_UI_TREE_MAX_NODES {
                break None;
            }
            child_opt = unsafe { walker.GetNextSiblingElement(&ch) }.ok();
            idx += 1;
        };
        current = found.ok_or_else(|| {
            PlatformError::Other(format!("在控件树中未找到路径 node_id='{trimmed}'"))
        })?;
    }
    Ok((current, trimmed.to_owned()))
}

fn search_element_bfs(
    walker: &IUIAutomationTreeWalker,
    root: &IUIAutomationElement,
    pred: impl Fn(&IUIAutomationElement) -> bool,
) -> Option<(IUIAutomationElement, String)> {
    let mut visited = 0usize;
    let mut queue: VecDeque<(IUIAutomationElement, u8, String)> = VecDeque::new();
    queue.push_back((root.clone(), 0, "0".to_owned()));

    while let Some((elem, depth, path_id)) = queue.pop_front() {
        visited += 1;
        if pred(&elem) {
            return Some((elem, path_id));
        }
        if visited >= AGENT_UI_TREE_MAX_NODES || depth >= AGENT_UI_TREE_MAX_DEPTH {
            continue;
        }
        let mut cur_child = unsafe { walker.GetFirstChildElement(&elem) }.ok();
        let mut idx = 0usize;
        while let Some(child) = cur_child {
            if visited + queue.len() >= AGENT_UI_TREE_MAX_NODES {
                break;
            }
            let next = unsafe { walker.GetNextSiblingElement(&child) }.ok();
            queue.push_back((child, depth + 1, format!("{path_id}.{idx}")));
            idx += 1;
            cur_child = next;
        }
    }
    None
}

fn resolve_target(
    uia: &IUIAutomation,
    walker: &IUIAutomationTreeWalker,
    raw_hwnd: u64,
    selector: &UiSelector,
) -> Result<ResolvedTarget, PlatformError> {
    let root_hwnd = hwnd_from_u64(raw_hwnd)?;
    let root_elem = unsafe { uia.ElementFromHandle(root_hwnd) }
        .map_err(|e| PlatformError::Other(format!("ElementFromHandle 失败：{e}")))?;

    if let Some((cx, cy)) = selector.client_xy {
        let mut screen_pt = POINT { x: cx, y: cy };
        let _ = unsafe { ClientToScreen(root_hwnd, &mut screen_pt) };
        let (ctrl_hwnd, _) = deepest_child_at_screen(root_hwnd, screen_pt);
        let elem = unsafe { uia.ElementFromPoint(screen_pt) }.ok();
        let matched_name = elem
            .as_ref()
            .map(|e| extract_node_info(String::new(), e).name)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| read_window_title(ctrl_hwnd));
        return Ok(ResolvedTarget {
            root_hwnd,
            ctrl_hwnd,
            element: elem,
            matched_node_id: None,
            matched_name,
            screen_pt,
            used_explicit_xy: true,
        });
    }

    let (elem, node_id) = if let Some(path) = selector
        .node_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (e, id) = resolve_by_node_path(walker, &root_elem, path)?;
        (e, Some(id))
    } else if let Some(aid) = selector
        .automation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (e, id) = search_element_bfs(walker, &root_elem, |el| {
            unsafe { el.CurrentAutomationId() }
                .map(|b| bstr_to_string(&b) == aid)
                .unwrap_or(false)
        })
        .ok_or_else(|| PlatformError::Other(format!("未找到 AutomationId='{aid}' 的控件")))?;
        (e, Some(id))
    } else if let Some(sub) = selector
        .name_contains
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let needle = sub.to_lowercase();
        let (e, id) = search_element_bfs(walker, &root_elem, |el| {
            unsafe { el.CurrentName() }
                .map(|b| bstr_to_string(&b).to_lowercase().contains(&needle))
                .unwrap_or(false)
        })
        .ok_or_else(|| PlatformError::Other(format!("未找到名称包含 '{sub}' 的控件")))?;
        (e, Some(id))
    } else {
        (root_elem, Some("0".to_owned()))
    };

    let info = extract_node_info(node_id.clone().unwrap_or_default(), &elem);
    let screen_pt = element_center_screen(&elem, root_hwnd);
    let ctrl_hwnd = element_native_hwnd(&elem).unwrap_or_else(|| {
        let (child, _) = deepest_child_at_screen(root_hwnd, screen_pt);
        child
    });

    Ok(ResolvedTarget {
        root_hwnd,
        ctrl_hwnd,
        element: Some(elem),
        matched_node_id: node_id,
        matched_name: info.name,
        screen_pt,
        used_explicit_xy: false,
    })
}

fn pack_client_lparam(pt: POINT) -> LPARAM {
    let x = (pt.x as i16 as u16) as usize;
    let y = (pt.y as i16 as u16) as usize;
    LPARAM(((y << 16) | x) as isize)
}

fn screen_to_norm_65535(screen_pt: POINT) -> (u16, u16) {
    let Some(desk) = virtual_desktop_bounds() else {
        return (32767, 32767);
    };
    let w = (desk.width - 1).max(1) as i64;
    let h = (desk.height - 1).max(1) as i64;
    let nx = (((screen_pt.x - desk.x) as i64 * 65535) / w).clamp(0, 65535) as u16;
    let ny = (((screen_pt.y - desk.y) as i64 * 65535) / h).clamp(0, 65535) as u16;
    (nx, ny)
}

fn build_foreground_injector() -> SendInputInjector {
    let map = DisplayMap::default();
    if let Some(desk) = virtual_desktop_bounds() {
        map.set(desk, desk);
    }
    SendInputInjector::from_map(map)
}

#[derive(Clone, Copy)]
struct ParsedKey {
    vk: u16,
    extended: bool,
}

fn parse_single_key_token(token: &str) -> Result<ParsedKey, PlatformError> {
    let lower = token.trim().to_ascii_lowercase();
    let (vk, extended) = match lower.as_str() {
        "ctrl" | "control" | "lctrl" => (0x11, false),
        "rctrl" => (0x11, true),
        "alt" | "menu" | "lalt" => (0x12, false),
        "ralt" => (0x12, true),
        "shift" | "lshift" => (0x10, false),
        "rshift" => (0x10, false),
        "win" | "lwin" | "meta" | "super" => (0x5B, true),
        "rwin" => (0x5C, true),
        "enter" | "return" => (0x0D, false),
        "tab" => (0x09, false),
        "esc" | "escape" => (0x1B, false),
        "space" => (0x20, false),
        "backspace" | "bs" => (0x08, false),
        "delete" | "del" => (0x2E, true),
        "insert" | "ins" => (0x2D, true),
        "home" => (0x24, true),
        "end" => (0x23, true),
        "pageup" | "pgup" => (0x21, true),
        "pagedown" | "pgdn" => (0x22, true),
        "up" => (0x26, true),
        "down" => (0x28, true),
        "left" => (0x25, true),
        "right" => (0x27, true),
        "f1" => (0x70, false),
        "f2" => (0x71, false),
        "f3" => (0x72, false),
        "f4" => (0x73, false),
        "f5" => (0x74, false),
        "f6" => (0x75, false),
        "f7" => (0x76, false),
        "f8" => (0x77, false),
        "f9" => (0x78, false),
        "f10" => (0x79, false),
        "f11" => (0x7A, false),
        "f12" => (0x7B, false),
        s if s.len() == 1 => {
            let b = s.as_bytes()[0];
            if b.is_ascii_alphabetic() {
                (b.to_ascii_uppercase() as u16, false)
            } else if b.is_ascii_digit() {
                (b as u16, false)
            } else {
                return Err(PlatformError::Other(format!("不支持的按键符号：'{token}'")));
            }
        }
        _ => return Err(PlatformError::Other(format!("不支持的按键名称：'{token}'"))),
    };
    Ok(ParsedKey { vk, extended })
}

fn parse_key_combo(combo: &str) -> Result<Vec<ParsedKey>, PlatformError> {
    let mut keys = Vec::new();
    for part in combo.split('+').map(str::trim).filter(|s| !s.is_empty()) {
        keys.push(parse_single_key_token(part)?);
    }
    if keys.is_empty() {
        return Err(PlatformError::Other("按键组合不能为空".into()));
    }
    Ok(keys)
}

fn send_foreground_keys(keys: &[ParsedKey]) -> Result<(), PlatformError> {
    let mut inputs: Vec<INPUT> = Vec::with_capacity(keys.len() * 2);
    for k in keys {
        let scan = unsafe { MapVirtualKeyW(k.vk as u32, MAPVK_VK_TO_VSC) } as u16;
        let flags = if k.extended {
            KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY
        } else {
            KEYEVENTF_SCANCODE
        };
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: Default::default(),
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: YQ_INJECT_TAG,
                },
            },
        });
    }
    for k in keys.iter().rev() {
        let scan = unsafe { MapVirtualKeyW(k.vk as u32, MAPVK_VK_TO_VSC) } as u16;
        let flags = if k.extended {
            KEYEVENTF_SCANCODE | KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP
        } else {
            KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP
        };
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: Default::default(),
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: YQ_INJECT_TAG,
                },
            },
        });
    }
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        return Err(PlatformError::Other("SendInput 按键注入未完全送达".into()));
    }
    Ok(())
}

/// Executes a foreground or `--bg` background UI Automation operation.
pub fn perform_ui_action(req: &UiActionRequest) -> Result<UiActionResponse, PlatformError> {
    perform_ui_action_with_impersonation(req, None)
}

/// Executes a foreground or `--bg` background UI Automation operation,
/// optionally impersonating the logged-in console user (`console_session_id`)
/// inside the `yq-uia-worker` OS thread before `CoInitializeEx` and any
/// UIA/Win32 calls.
pub fn perform_ui_action_with_impersonation(
    req: &UiActionRequest,
    console_session_id: Option<u32>,
) -> Result<UiActionResponse, PlatformError> {
    let req_owned = req.clone();
    let impersonation = match console_session_id {
        Some(sid) => UiaImpersonation::ConsoleSession(sid),
        None => UiaImpersonation::None,
    };
    run_with_uia_impersonated(impersonation, move |uia, walker| {
        let resolved = resolve_target(uia, walker, req_owned.hwnd, &req_owned.selector)?;
        let resolved_hwnd = hwnd_to_u64(resolved.root_hwnd);

        let (method, detail) = match &req_owned.kind {
            UiActionKind::Invoke => {
                if let Some(ref elem) = resolved.element {
                    if let Ok(inv) = unsafe {
                        elem.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    } {
                        unsafe { inv.Invoke() }.map_err(|e| {
                            PlatformError::Other(format!("InvokePattern::Invoke 失败：{e}"))
                        })?;
                        (
                            "uia_invoke",
                            "已通过 IUIAutomationInvokePattern 触发控件".into(),
                        )
                    } else if let Ok(tog) = unsafe {
                        elem.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                    } {
                        unsafe { tog.Toggle() }.map_err(|e| {
                            PlatformError::Other(format!("TogglePattern::Toggle 失败：{e}"))
                        })?;
                        (
                            "uia_toggle",
                            "已通过 IUIAutomationTogglePattern 切换控件".into(),
                        )
                    } else {
                        unsafe {
                            PostMessageW(
                                Some(resolved.ctrl_hwnd),
                                BM_CLICK_MSG,
                                WPARAM(0),
                                LPARAM(0),
                            )
                        }
                        .map_err(|e| {
                            PlatformError::Other(format!("PostMessageW(BM_CLICK) 失败：{e}"))
                        })?;
                        (
                            "win32_bm_click",
                            "控件未暴露 InvokePattern，已投递 BM_CLICK".into(),
                        )
                    }
                } else {
                    return Err(PlatformError::Other(
                        "目标位置未命中可触发的 UIA 控件".into(),
                    ));
                }
            }
            UiActionKind::SetValue { value } => {
                let mut uia_ok = false;
                if let Some(ref elem) = resolved.element
                    && let Ok(pat) = unsafe {
                        elem.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    }
                {
                    let bstr_val = BSTR::from(value.as_str());
                    if unsafe { pat.SetValue(&bstr_val) }.is_ok() {
                        uia_ok = true;
                    }
                }
                if uia_ok {
                    (
                        "uia_value_pattern",
                        "已通过 IUIAutomationValuePattern 写入文本".into(),
                    )
                } else {
                    let wide = to_wide_nul(value);
                    let mut result_out = 0usize;
                    let lr = unsafe {
                        SendMessageTimeoutW(
                            resolved.ctrl_hwnd,
                            WM_SETTEXT,
                            WPARAM(0),
                            LPARAM(wide.as_ptr() as isize),
                            SMTO_ABORTIFHUNG,
                            2_000,
                            Some(&mut result_out),
                        )
                    };
                    if lr.0 == 0 {
                        return Err(PlatformError::Other(
                            "ValuePattern::SetValue 与 WM_SETTEXT 回退均失败".into(),
                        ));
                    }
                    (
                        "win32_wm_settext",
                        "已回退使用 SendMessageTimeoutW(WM_SETTEXT) 写入文本".into(),
                    )
                }
            }
            UiActionKind::Focus => {
                if !req_owned.background {
                    let _ = unsafe { SetForegroundWindow(resolved.root_hwnd) };
                }
                if let Some(ref elem) = resolved.element
                    && unsafe { elem.SetFocus() }.is_ok()
                {
                    ("uia_set_focus", "已通过 UIA SetFocus 聚焦控件".into())
                } else {
                    let _ = unsafe { SetFocus(Some(resolved.ctrl_hwnd)) };
                    ("win32_set_focus", "已向目标句柄请求焦点".into())
                }
            }
            UiActionKind::Click { button, double } => {
                if req_owned.background {
                    if *button == UiMouseButton::Left
                        && !*double
                        && !resolved.used_explicit_xy
                        && let Some(ref elem) = resolved.element
                        && let Ok(inv) = unsafe {
                            elem.GetCurrentPatternAs::<IUIAutomationInvokePattern>(
                                UIA_InvokePatternId,
                            )
                        }
                        && unsafe { inv.Invoke() }.is_ok()
                    {
                        (
                            "bg_uia_invoke",
                            "后台点击已通过 IUIAutomationInvokePattern 触发（零光标移动）".into(),
                        )
                    } else {
                        let (target_child, client_pt) =
                            deepest_child_at_screen(resolved.root_hwnd, resolved.screen_pt);
                        let lp = pack_client_lparam(client_pt);
                        let (down_msg, up_msg, dbl_msg, mk_flag) = match button {
                            UiMouseButton::Left => (
                                WM_LBUTTONDOWN,
                                WM_LBUTTONUP,
                                WM_LBUTTONDBLCLK,
                                MK_LBUTTON_FLAG,
                            ),
                            UiMouseButton::Right => (
                                WM_RBUTTONDOWN,
                                WM_RBUTTONUP,
                                WM_RBUTTONDOWN,
                                MK_RBUTTON_FLAG,
                            ),
                            UiMouseButton::Middle => (
                                WM_MBUTTONDOWN,
                                WM_MBUTTONUP,
                                WM_MBUTTONDOWN,
                                MK_MBUTTON_FLAG,
                            ),
                        };
                        unsafe {
                            PostMessageW(Some(target_child), down_msg, WPARAM(mk_flag), lp)
                                .map_err(|e| {
                                    PlatformError::Other(format!("PostMessageW 按下失败：{e}"))
                                })?;
                            PostMessageW(Some(target_child), up_msg, WPARAM(0), lp).map_err(
                                |e| PlatformError::Other(format!("PostMessageW 抬起失败：{e}")),
                            )?;
                            if *double {
                                let _ =
                                    PostMessageW(Some(target_child), dbl_msg, WPARAM(mk_flag), lp);
                                let _ = PostMessageW(Some(target_child), up_msg, WPARAM(0), lp);
                            }
                        }
                        (
                            "bg_post_message",
                            format!(
                                "后台已向 HWND {} 客户区 ({}, {}) 投递鼠标消息（零光标移动）",
                                hwnd_to_u64(target_child),
                                client_pt.x,
                                client_pt.y
                            ),
                        )
                    }
                } else {
                    let _ = unsafe { SetForegroundWindow(resolved.root_hwnd) };
                    let (nx, ny) = screen_to_norm_65535(resolved.screen_pt);
                    let mb = match button {
                        UiMouseButton::Left => MouseButton::Left,
                        UiMouseButton::Right => MouseButton::Right,
                        UiMouseButton::Middle => MouseButton::Middle,
                    };
                    let mut inj = build_foreground_injector();
                    let clicks = if *double { 2 } else { 1 };
                    for _ in 0..clicks {
                        inj.inject(&InputKind::MouseButton {
                            button: mb,
                            down: true,
                            x: nx,
                            y: ny,
                        })?;
                        inj.inject(&InputKind::MouseButton {
                            button: mb,
                            down: false,
                            x: nx,
                            y: ny,
                        })?;
                    }
                    ("fg_send_input", "前台已通过 SendInput 执行点击".into())
                }
            }
            UiActionKind::TypeText { text } => {
                if req_owned.background {
                    for unit in text.encode_utf16() {
                        unsafe {
                            PostMessageW(
                                Some(resolved.ctrl_hwnd),
                                WM_CHAR,
                                WPARAM(unit as usize),
                                LPARAM(1),
                            )
                        }
                        .map_err(|e| {
                            PlatformError::Other(format!("PostMessageW(WM_CHAR) 失败：{e}"))
                        })?;
                    }
                    (
                        "bg_wm_char",
                        format!(
                            "后台已向 HWND {} 投递 {} 个 UTF-16 字符",
                            hwnd_to_u64(resolved.ctrl_hwnd),
                            text.encode_utf16().count()
                        ),
                    )
                } else {
                    let _ = unsafe { SetForegroundWindow(resolved.root_hwnd) };
                    if let Some(ref elem) = resolved.element {
                        let _ = unsafe { elem.SetFocus() };
                    }
                    let mut inj = build_foreground_injector();
                    inj.inject(&InputKind::Text(text.clone()))?;
                    (
                        "fg_unicode_input",
                        "前台已通过 Unicode SendInput 输入文本".into(),
                    )
                }
            }
            UiActionKind::Key { key } => {
                let parsed = parse_key_combo(key)?;
                if req_owned.background {
                    for k in &parsed {
                        let scan = unsafe { MapVirtualKeyW(k.vk as u32, MAPVK_VK_TO_VSC) } as usize;
                        let ext_bit = if k.extended { 1usize << 24 } else { 0 };
                        let down_lp = LPARAM((1usize | (scan << 16) | ext_bit) as isize);
                        unsafe {
                            PostMessageW(
                                Some(resolved.ctrl_hwnd),
                                WM_KEYDOWN,
                                WPARAM(k.vk as usize),
                                down_lp,
                            )
                        }
                        .map_err(|e| {
                            PlatformError::Other(format!("PostMessageW(WM_KEYDOWN) 失败：{e}"))
                        })?;
                    }
                    for k in parsed.iter().rev() {
                        let scan = unsafe { MapVirtualKeyW(k.vk as u32, MAPVK_VK_TO_VSC) } as usize;
                        let ext_bit = if k.extended { 1usize << 24 } else { 0 };
                        let up_lp =
                            LPARAM((1usize | (scan << 16) | ext_bit | (3usize << 30)) as isize);
                        let _ = unsafe {
                            PostMessageW(
                                Some(resolved.ctrl_hwnd),
                                WM_KEYUP,
                                WPARAM(k.vk as usize),
                                up_lp,
                            )
                        };
                    }
                    (
                        "bg_wm_key",
                        format!(
                            "后台已向 HWND {} 投递按键 '{key}'",
                            hwnd_to_u64(resolved.ctrl_hwnd)
                        ),
                    )
                } else {
                    let _ = unsafe { SetForegroundWindow(resolved.root_hwnd) };
                    if let Some(ref elem) = resolved.element {
                        let _ = unsafe { elem.SetFocus() };
                    }
                    send_foreground_keys(&parsed)?;
                    ("fg_send_input_key", format!("前台已发送按键组合 '{key}'"))
                }
            }
            UiActionKind::Scroll { dx, dy } => {
                if req_owned.background {
                    let lp = pack_client_lparam(resolved.screen_pt);
                    if *dy != 0 {
                        let delta = ((*dy).clamp(-100, 100) * 120) as i16 as u16 as usize;
                        unsafe {
                            PostMessageW(
                                Some(resolved.ctrl_hwnd),
                                WM_MOUSEWHEEL,
                                WPARAM(delta << 16),
                                lp,
                            )
                        }
                        .map_err(|e| {
                            PlatformError::Other(format!("PostMessageW(WM_MOUSEWHEEL) 失败：{e}"))
                        })?;
                    }
                    if *dx != 0 {
                        let delta = ((*dx).clamp(-100, 100) * 120) as i16 as u16 as usize;
                        unsafe {
                            PostMessageW(
                                Some(resolved.ctrl_hwnd),
                                WM_MOUSEHWHEEL,
                                WPARAM(delta << 16),
                                lp,
                            )
                        }
                        .map_err(|e| {
                            PlatformError::Other(format!("PostMessageW(WM_MOUSEHWHEEL) 失败：{e}"))
                        })?;
                    }
                    ("bg_wm_wheel", "后台已投递滚轮消息".into())
                } else {
                    let (nx, ny) = screen_to_norm_65535(resolved.screen_pt);
                    let mut inj = build_foreground_injector();
                    inj.inject(&InputKind::Wheel {
                        dx: ((*dx).clamp(-100, 100) * 120) as i16,
                        dy: ((*dy).clamp(-100, 100) * 120) as i16,
                        x: nx,
                        y: ny,
                    })?;
                    ("fg_send_input_wheel", "前台已发送滚轮事件".into())
                }
            }
        };

        Ok(UiActionResponse {
            hwnd: resolved_hwnd,
            matched_node_id: resolved.matched_node_id,
            matched_name: resolved.matched_name,
            method: method.to_owned(),
            detail,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::decode_png_to_rgba;
    use crate::ui_automation::{capture_screenshot, inspect_ui_tree, list_top_windows};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;
    use windows::Win32::Foundation::{ERROR_CLASS_ALREADY_EXISTS, GetLastError, LRESULT};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
        GetMessageW, GetWindowTextW, HMENU, MSG, PostQuitMessage, RegisterClassW,
        SW_SHOWNOACTIVATE, ShowWindow, TranslateMessage, WM_CLOSE, WM_COMMAND, WM_DESTROY,
        WNDCLASSW, WS_CHILD, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };
    use windows::core::{PCWSTR, w};
    use yq_core::protocol::ScreenshotTarget;

    const BTN_ID: usize = 1001;
    const EDIT_ID: usize = 1002;
    static TEST_BTN_CLICKS: AtomicU32 = AtomicU32::new(0);

    unsafe extern "system" fn test_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                let notif = (wparam.0 >> 16) & 0xFFFF;
                // BN_CLICKED == 0
                if id == BTN_ID && notif == 0 {
                    TEST_BTN_CLICKS.fetch_add(1, Ordering::SeqCst);
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = unsafe { DestroyWindow(hwnd) };
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    struct OffscreenTestWindow {
        hwnd_u64: u64,
        edit_hwnd_u64: u64,
        title: String,
        join: Option<std::thread::JoinHandle<()>>,
    }

    impl OffscreenTestWindow {
        fn spawn() -> Self {
            let title = format!("YQdesk_UIA_Offscreen_Test_{}", std::process::id());
            let title_clone = title.clone();
            let (tx, rx) = mpsc::channel();

            let join = std::thread::Builder::new()
                .name("yq-uia-test-win".into())
                .spawn(move || unsafe {
                    let hinst = GetModuleHandleW(None).unwrap_or_default();
                    let cls_name = w!("YQdeskUiaOffscreenTestClass");
                    let wc = WNDCLASSW {
                        lpfnWndProc: Some(test_wnd_proc),
                        hInstance: hinst.into(),
                        lpszClassName: cls_name,
                        ..Default::default()
                    };
                    if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                        panic!("RegisterClassW failed");
                    }

                    let wide_title = to_wide_nul(&title_clone);
                    // Off-screen (-15000, -15000) with WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
                    // so it never steals user focus, never flashes on physical monitors,
                    // and never appears in the taskbar.
                    let hwnd = CreateWindowExW(
                        WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                        cls_name,
                        PCWSTR(wide_title.as_ptr()),
                        WS_OVERLAPPEDWINDOW,
                        -15_000,
                        -15_000,
                        320,
                        220,
                        None,
                        None,
                        Some(hinst.into()),
                        None,
                    )
                    .expect("CreateWindowExW root");

                    let btn = CreateWindowExW(
                        Default::default(),
                        w!("BUTTON"),
                        w!("确认提交"),
                        WS_CHILD | WS_VISIBLE,
                        20,
                        20,
                        120,
                        36,
                        Some(hwnd),
                        Some(HMENU(BTN_ID as *mut _)),
                        Some(hinst.into()),
                        None,
                    )
                    .expect("CreateWindowExW button");
                    let _ = btn;

                    let edit = CreateWindowExW(
                        Default::default(),
                        w!("EDIT"),
                        w!("初始内容"),
                        WS_CHILD | WS_VISIBLE,
                        20,
                        80,
                        200,
                        32,
                        Some(hwnd),
                        Some(HMENU(EDIT_ID as *mut _)),
                        Some(hinst.into()),
                        None,
                    )
                    .expect("CreateWindowExW edit");

                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    tx.send((hwnd_to_u64(hwnd), hwnd_to_u64(edit))).unwrap();

                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                })
                .unwrap();

            let (hwnd_u64, edit_hwnd_u64) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            Self {
                hwnd_u64,
                edit_hwnd_u64,
                title,
                join: Some(join),
            }
        }

        fn read_edit_text(&self) -> String {
            let edit = HWND(self.edit_hwnd_u64 as usize as *mut _);
            let mut buf = [0u16; 256];
            let len = unsafe { GetWindowTextW(edit, &mut buf) };
            if len <= 0 {
                String::new()
            } else {
                String::from_utf16_lossy(&buf[..(len as usize)])
            }
        }
    }

    impl Drop for OffscreenTestWindow {
        fn drop(&mut self) {
            let hwnd = HWND(self.hwnd_u64 as usize as *mut _);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            if let Some(j) = self.join.take() {
                let _ = j.join();
            }
        }
    }

    #[test]
    fn offscreen_win32_window_supports_list_screenshot_uia_tree_and_bg_actions() {
        TEST_BTN_CLICKS.store(0, Ordering::SeqCst);
        let win = OffscreenTestWindow::spawn();

        // 1. `list_top_windows` enumerates our visible off-screen window and process name.
        let listed = list_top_windows(Some(&win.title)).expect("list_top_windows");
        let entry = listed
            .windows
            .iter()
            .find(|w| w.hwnd == win.hwnd_u64)
            .expect("off-screen test window must appear in list_top_windows");
        assert_eq!(entry.title, win.title);
        assert!(!entry.process.is_empty());
        assert!(entry.width >= 200 && entry.height >= 150);

        // 2. `capture_screenshot` captures the window via `PrintWindow` into an opaque PNG.
        let shot = capture_screenshot(&ScreenshotTarget::Window { hwnd: win.hwnd_u64 })
            .expect("capture_screenshot(Window)");
        assert!(shot.width >= 200 && shot.height >= 150);
        assert!(!shot.png.is_empty());
        let (dw, dh, rgba) = decode_png_to_rgba(&shot.png).expect("valid PNG bytes");
        assert_eq!((dw, dh), (shot.width, shot.height));
        assert!(
            rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 255),
            "GDI 32bpp zero-alpha must be promoted to opaque 255"
        );

        // 3. `inspect_ui_tree` inspects the COM UIA tree (`Button` + `Edit`).
        let tree = inspect_ui_tree(win.hwnd_u64, 5).expect("inspect_ui_tree");
        assert_eq!(tree.hwnd, win.hwnd_u64);
        assert!(!tree.nodes.is_empty());
        let btn_node = tree
            .nodes
            .iter()
            .find(|n| n.control_type == "Button" && n.name.contains("确认提交"))
            .expect("UIA tree must contain Button '确认提交'");
        let edit_node = tree
            .nodes
            .iter()
            .find(|n| n.control_type == "Edit")
            .expect("UIA tree must contain Edit control");

        // Record cursor position to confirm `--bg` actions do not move physical cursor.
        let mut cursor_before = POINT::default();
        let _ = unsafe { GetCursorPos(&mut cursor_before) };

        // 4. `--bg` SetValue updates the Edit control text.
        let set_res = perform_ui_action(&UiActionRequest {
            hwnd: win.hwnd_u64,
            selector: UiSelector {
                node_id: Some(edit_node.node_id.clone()),
                ..Default::default()
            },
            kind: UiActionKind::SetValue {
                value: "后台自动填入_V4".into(),
            },
            background: true,
        })
        .expect("perform_ui_action(SetValue --bg)");
        assert_eq!(set_res.hwnd, win.hwnd_u64);
        assert_eq!(win.read_edit_text(), "后台自动填入_V4");

        // 5. `--bg` Click / Invoke triggers the button (`BN_CLICKED`) without moving cursor.
        let click_res = perform_ui_action(&UiActionRequest {
            hwnd: win.hwnd_u64,
            selector: UiSelector {
                name_contains: Some("确认提交".into()),
                ..Default::default()
            },
            kind: UiActionKind::Click {
                button: UiMouseButton::Left,
                double: false,
            },
            background: true,
        })
        .expect("perform_ui_action(Click --bg)");
        assert!(click_res.method.starts_with("bg_"));

        // Also test `--bg` explicit client `(x, y)` `PostMessageW` click on the button.
        let _ = perform_ui_action(&UiActionRequest {
            hwnd: win.hwnd_u64,
            selector: UiSelector {
                client_xy: Some((50, 35)),
                ..Default::default()
            },
            kind: UiActionKind::Click {
                button: UiMouseButton::Left,
                double: false,
            },
            background: true,
        })
        .expect("perform_ui_action(Click --xy --bg)");

        // Allow Win32 message thread a brief moment to process posted click messages.
        let _ = Arc::new(btn_node.node_id.clone());
        for _ in 0..20 {
            if TEST_BTN_CLICKS.load(Ordering::SeqCst) >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            TEST_BTN_CLICKS.load(Ordering::SeqCst) >= 2,
            "expected >= 2 background button clicks, got {}",
            TEST_BTN_CLICKS.load(Ordering::SeqCst)
        );

        let mut cursor_after = POINT::default();
        let _ = unsafe { GetCursorPos(&mut cursor_after) };
        assert_eq!(
            (cursor_before.x, cursor_before.y),
            (cursor_after.x, cursor_after.y),
            "--bg UIA actions must not move physical cursor"
        );
    }
}
