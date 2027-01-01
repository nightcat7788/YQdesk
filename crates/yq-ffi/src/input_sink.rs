//! Low-latency live input channel (`LiveInputSink`), key remapping, and
//! shortcut resolution shared across the FFI C-ABI and `ControllerHost`.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};

use yq_core::clock::monotonic_ns;
use yq_core::gamepad::{GamepadSnapshot, MAX_GAMEPADS};
use yq_core::panel::shortcut_by_id;
use yq_core::protocol::{InputEvent, InputKind, MouseButton};
use yq_core::transport::controller::InputSender;

const TEXT_CHUNK_BYTES: usize = 1024;

/// Lock-free / minimal-lock live input channel for high-frequency pointer,
/// keyboard, and gamepad C-ABI functions.
pub struct LiveInputSink {
    sender: Mutex<Option<InputSender>>,
    seq: AtomicU32,
    mac_key_swap: AtomicBool,
    #[cfg(any(windows, target_os = "macos"))]
    waiting_for_frame: AtomicBool,
}

impl Default for LiveInputSink {
    fn default() -> Self {
        Self {
            sender: Mutex::new(None),
            seq: AtomicU32::new(1),
            mac_key_swap: AtomicBool::new(false),
            #[cfg(any(windows, target_os = "macos"))]
            waiting_for_frame: AtomicBool::new(false),
        }
    }
}

/// Remaps PC AT Set-1 Ctrl (`0x1D`, `extended: false|true`) <-> Win/Cmd
/// (`0x5B`/`0x5C`, `extended: true`) when Mac key swap is enabled.
pub(crate) fn remap_mac_key(scancode: u16, extended: bool, swap: bool) -> (u16, bool) {
    if !swap {
        return (scancode, extended);
    }
    match (scancode, extended) {
        (0x1D, false) => (0x5B, true),
        (0x1D, true) => (0x5C, true),
        (0x5B, true) => (0x1D, false),
        (0x5C, true) => (0x1D, true),
        other => other,
    }
}

impl LiveInputSink {
    /// A desktop pipeline can go away while the transport remains connected.
    /// Release held input even if Flutter is still displaying its previous poll.
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn wait_for_frame(&self, waiting: bool) {
        if !self.waiting_for_frame.swap(waiting, Ordering::AcqRel) && waiting {
            self.release_all();
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn accepts(&self, kind: &InputKind) -> bool {
        #[cfg(target_os = "macos")]
        let has_frame = crate::mac_controller::frame_metrics().0 != 0;
        #[cfg(windows)]
        let has_frame = true;
        (has_frame && !self.waiting_for_frame.load(Ordering::Acquire))
            || matches!(
                kind,
                InputKind::ReleaseAll
                    | InputKind::KeyUp { .. }
                    | InputKind::MouseButton { down: false, .. }
                    | InputKind::PointerMode { relative: false }
            )
    }

    pub fn set(&self, sender: Option<InputSender>) {
        *self.sender.lock().unwrap_or_else(PoisonError::into_inner) = sender;
    }

    pub fn send_kind(&self, kind: InputKind) {
        let guard = self.sender.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = self.enqueue(guard.as_ref(), kind);
    }

    fn enqueue(&self, sender: Option<&InputSender>, kind: InputKind) -> Result<(), &'static str> {
        #[cfg(any(windows, target_os = "macos"))]
        if !self.accepts(&kind) {
            return Err("请等待远端画面就绪后再输入");
        }
        let sender = sender.ok_or("远端输入尚未连接")?;
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        let event = InputEvent {
            seq,
            t_ns: monotonic_ns(),
            kind,
        };
        sender
            .send(event)
            .map_err(|_| "输入连接已断开，请核对远端已输入的内容")
    }

    pub fn mouse_move(&self, nx: f32, ny: f32) {
        self.send_kind(InputKind::MouseMove {
            x: norm_coord(nx),
            y: norm_coord(ny),
        });
    }

    pub fn mouse_rel(&self, dx: i32, dy: i32) {
        self.send_kind(InputKind::MouseRel {
            dx: dx.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
            dy: dy.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
        });
    }

    pub fn mouse_button(&self, button: u8, down: bool, nx: f32, ny: f32) {
        let Some(btn) = map_mouse_button(button) else {
            return;
        };
        self.send_kind(InputKind::MouseButton {
            button: btn,
            down,
            x: norm_coord(nx),
            y: norm_coord(ny),
        });
    }

    pub fn wheel(&self, dx_120: i32, dy_120: i32, nx: f32, ny: f32) {
        self.send_kind(InputKind::Wheel {
            dx: dx_120.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
            dy: dy_120.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
            x: norm_coord(nx),
            y: norm_coord(ny),
        });
    }

    pub fn set_mac_key_swap(&self, enabled: bool) {
        let prev = self.mac_key_swap.swap(enabled, Ordering::AcqRel);
        if prev != enabled {
            self.release_all();
        }
    }

    pub fn send_raw_key(&self, scancode: u16, extended: bool, down: bool) {
        if down {
            self.send_kind(InputKind::KeyDown {
                scan: scancode,
                extended,
            });
        } else {
            self.send_kind(InputKind::KeyUp {
                scan: scancode,
                extended,
            });
        }
    }

    pub fn key(&self, scancode: u16, extended: bool, down: bool) {
        let (scan, ext) = remap_mac_key(
            scancode,
            extended,
            self.mac_key_swap.load(Ordering::Acquire),
        );
        self.send_raw_key(scan, ext, down);
    }

    pub fn gamepad(&self, snap: GamepadSnapshot) {
        if snap.pad_index >= MAX_GAMEPADS {
            return;
        }
        self.send_kind(snap.to_input());
    }

    pub fn release_all(&self) {
        self.send_kind(InputKind::ReleaseAll);
    }

    pub fn set_relative_mouse(&self, relative: bool) {
        self.send_kind(InputKind::PointerMode { relative });
    }

    pub fn send_text(&self, text: &str) -> Result<(), &'static str> {
        // Never deliver the rest of a long commit to a replacement session.
        let guard = self.sender.lock().unwrap_or_else(PoisonError::into_inner);
        for_each_text_chunk(text, |chunk| {
            self.enqueue(guard.as_ref(), InputKind::Text(chunk))
        })
    }

    pub fn send_shortcut(&self, combo: &str) -> Result<(), String> {
        let keys =
            resolve_shortcut_keys(combo).ok_or_else(|| format!("未知的系统快捷键组合：{combo}"))?;
        for &(scan, extended) in keys {
            self.send_raw_key(scan, extended, true);
        }
        for &(scan, extended) in keys.iter().rev() {
            self.send_raw_key(scan, extended, false);
        }
        Ok(())
    }
}

fn for_each_text_chunk(
    text: &str,
    mut send: impl FnMut(String) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let cleaned: String = text.chars().filter(|&c| c != '\0').collect();
    let mut rest = cleaned.as_str();
    while !rest.is_empty() {
        let mut end = TEXT_CHUNK_BYTES.min(rest.len());
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        // The receiver interprets each packet separately. Keep a Windows
        // newline together so it cannot turn into two Enter presses.
        if rest[..end].ends_with('\r') && rest[end..].starts_with('\n') {
            end -= 1;
        }
        send(rest[..end].to_owned())?;
        rest = &rest[end..];
    }
    Ok(())
}

pub fn norm_coord(v: f32) -> u16 {
    if !v.is_finite() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 65535.0).round() as u16
}

pub fn map_mouse_button(button: u8) -> Option<MouseButton> {
    match button {
        1 => Some(MouseButton::Left),
        2 => Some(MouseButton::Right),
        3 => Some(MouseButton::Middle),
        4 => Some(MouseButton::X1),
        5 => Some(MouseButton::X2),
        _ => None,
    }
}

/// Resolves both the Phase 1 spec shortcut IDs (`ctrl_alt_del`, `win_d`,
/// `win_l`, `alt_tab`, `alt_f4`, `task_mgr`) and `yq_core::panel` IDs.
pub fn resolve_shortcut_keys(combo: &str) -> Option<&'static [(u16, bool)]> {
    match combo {
        "ctrl_alt_del" | "ctrl-alt-del" => Some(&[(0x1D, false), (0x38, false), (0x53, true)]),
        "win_d" | "win-d" => Some(&[(0x5B, true), (0x20, false)]),
        "win_l" | "win-l" => Some(&[(0x5B, true), (0x26, false)]),
        "alt_tab" | "alt-tab" => Some(&[(0x38, false), (0x0F, false)]),
        "alt_f4" | "alt-f4" => Some(&[(0x38, false), (0x3E, false)]),
        "task_mgr" | "ctrl_shift_esc" | "ctrl-shift-esc" => {
            Some(&[(0x1D, false), (0x2A, false), (0x01, false)])
        }
        other => shortcut_by_id(other).map(|c| c.keys),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_chunks(text: &str) {
        let mut chunks = Vec::new();
        for_each_text_chunk(text, |part| {
            chunks.push(part);
            Ok(())
        })
        .unwrap();
        let cleaned = text.replace('\0', "");
        assert_eq!(chunks.concat(), cleaned);
        assert!(
            chunks
                .iter()
                .all(|s| (1..=TEXT_CHUNK_BYTES).contains(&s.len()))
        );
        assert!(
            chunks
                .windows(2)
                .all(|pair| { !(pair[0].ends_with('\r') && pair[1].starts_with('\n')) }),
            "split CRLF in {} byte submission",
            cleaned.len()
        );

        #[cfg(windows)]
        {
            use yq_platform_windows::input_guard::{TextSegment, split_text_for_injection};
            let mut injected = String::new();
            for part in chunks {
                for segment in split_text_for_injection(&part) {
                    match segment {
                        TextSegment::Text(s) => injected.push_str(s),
                        TextSegment::Newline => injected.push('\n'),
                    }
                }
            }
            assert_eq!(injected, cleaned.replace("\r\n", "\n").replace('\r', "\n"));
        }
    }

    #[test]
    fn text_delivery_stops_on_first_error() {
        let sink = LiveInputSink::default();
        assert!(sink.send_text("你好").is_err());
        #[cfg(any(windows, target_os = "macos"))]
        {
            sink.wait_for_frame(true);
            assert_eq!(sink.send_text("你好"), Err("请等待远端画面就绪后再输入"));
        }
        let mut calls = 0;
        let result = for_each_text_chunk(&"中".repeat(1024), |_| {
            calls += 1;
            if calls == 2 { Err("closed") } else { Ok(()) }
        });
        assert_eq!(result, Err("closed"));
        assert_eq!(calls, 2);
    }

    #[test]
    fn text_chunks_preserve_chinese_and_windows_newlines() {
        for n in [340, 341, 342] {
            check_chunks(&format!("{}\r\n𠮷，下一行", "中".repeat(n)));
        }
        for n in 0..=4096 {
            check_chunks(&format!("{}\r\0\n\r\n𠮷🚀\n汉字\r", "a".repeat(n)));
        }
        for text in ["", "\0", "\r", "\n", "\r\n", "拼音选词"] {
            check_chunks(text);
        }
    }
}
