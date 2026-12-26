//! Wire types and bounded chunking helpers for `FEATURE_AGENT_CONTROL`
//! (`ControlMessage::AgentRequest` / `ControlMessage::AgentResponseChunk`).
//!
//! `CONTROL_MAX_LEN` remains frozen at `64 KiB`; large payloads (screenshots up
//! to `8 MiB`, `Exec` stdout/stderr up to `2 MiB`, `UiTree` JSON) are split into
//! `<= 32 KiB` chunks and reassembled with streaming `64 KiB` growth steps on
//! the controller side.

use serde::{Deserialize, Serialize};

use super::control::ControlMessage;

/// Maximum payload bytes carried in a single [`ControlMessage::AgentResponseChunk`] (`32 KiB`).
pub const AGENT_CHUNK_MAX_BYTES: usize = 32 * 1024;

/// Hard upper bound on a reassembled [`AgentResponse`] wire payload (`8 MiB`).
pub const AGENT_MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

/// Maximum PNG byte size inside [`ScreenshotResponse`] (`8 MiB` minus 9-byte frame tag/dimensions).
pub const AGENT_MAX_SCREENSHOT_PNG_BYTES: usize = AGENT_MAX_RESPONSE_BYTES - 64;

/// Streaming buffer growth quantum used by the response reassembler (`64 KiB`)
/// so a forged `total_len = 8 MiB` header cannot force an upfront 8 MiB allocation.
pub const AGENT_STREAM_RESERVE_STEP: usize = 64 * 1024;

/// Minimum allowed `AgentOp::Exec` timeout in seconds.
pub const AGENT_EXEC_MIN_TIMEOUT_SECS: u32 = 1;

/// Maximum allowed `AgentOp::Exec` timeout in seconds.
pub const AGENT_EXEC_MAX_TIMEOUT_SECS: u32 = 300;

/// Default `AgentOp::Exec` timeout in seconds when unspecified or `0`.
pub const AGENT_EXEC_DEFAULT_TIMEOUT_SECS: u32 = 30;

/// Maximum UTF-8 bytes retained per stream / combined output for `AgentOp::Exec` (`2 MiB`).
pub const AGENT_EXEC_MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;

/// Hard upper bound on UI Automation tree traversal depth.
pub const AGENT_UI_TREE_MAX_DEPTH: u8 = 8;

/// Hard upper bound on UI Automation nodes returned in one `UiTreeResponse`.
pub const AGENT_UI_TREE_MAX_NODES: usize = 400;

const TAG_EXEC: u8 = 0x01;
const TAG_LIST_WINDOWS: u8 = 0x02;
const TAG_SCREENSHOT: u8 = 0x03;
const TAG_UI_TREE: u8 = 0x04;
const TAG_UI_ACTION: u8 = 0x05;

/// Target surface for [`AgentOp::Screenshot`].
/// Append-only: never renumber existing variants.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScreenshotTarget {
    /// Primary desktop display.
    Primary,
    /// Specific display monitor by 0-based index.
    Monitor { index: u8 },
    /// Specific top-level or child Win32 `HWND` (`PrintWindow` with `BitBlt` fallback).
    Window { hwnd: u64 },
    /// Virtual-desktop screen rectangle in physical pixels.
    Region {
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    },
}

/// Mouse button for [`UiActionKind::Click`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UiMouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

/// Control locator within a target `hwnd` for [`UiActionRequest`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiSelector {
    /// Tree path index produced by `UiTree` (e.g. `"0.2.1"`).
    pub node_id: Option<String>,
    /// Exact `AutomationId` match.
    pub automation_id: Option<String>,
    /// Case-insensitive substring match on the element's `Name`.
    pub name_contains: Option<String>,
    /// Client-area pixel coordinates `(x, y)` relative to `hwnd`.
    pub client_xy: Option<(i32, i32)>,
}

/// UI Automation operation kind for [`UiActionRequest`].
/// Append-only: never renumber existing variants.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiActionKind {
    Invoke,
    SetValue { value: String },
    Focus,
    Click { button: UiMouseButton, double: bool },
    TypeText { text: String },
    Key { key: String },
    Scroll { dx: i32, dy: i32 },
}

impl UiActionKind {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Invoke => "invoke",
            Self::SetValue { .. } => "set_value",
            Self::Focus => "focus",
            Self::Click { .. } => "click",
            Self::TypeText { .. } => "type_text",
            Self::Key { .. } => "key",
            Self::Scroll { .. } => "scroll",
        }
    }
}

/// Parameters for [`AgentOp::UiAction`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiActionRequest {
    /// Target window handle (`0` targets the current foreground window).
    pub hwnd: u64,
    pub selector: UiSelector,
    pub kind: UiActionKind,
    /// When `true` (`--bg`), prefers UIA patterns or direct `PostMessageW` /
    /// `SendMessageTimeoutW` without moving the physical cursor or stealing focus.
    pub background: bool,
}

/// Remote AI Agent / CLI request payload carried in [`ControlMessage::AgentRequest`].
/// Append-only: never renumber existing variants.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentOp {
    /// Execute a non-interactive command with bounded timeout (`1..=300s`) and
    /// `<= 2 MiB` UTF-8 output capture. Gated on `settings.allow_terminal`.
    Exec {
        command: String,
        timeout_secs: u32,
        cwd: Option<String>,
    },
    /// Enumerate visible titled top-level windows (optionally filtered by substring).
    ListWindows { filter: Option<String> },
    /// Capture a PNG screenshot (`<= 8 MiB`) of a monitor, `hwnd`, or region.
    Screenshot { target: ScreenshotTarget },
    /// Inspect the UI Automation control tree of `hwnd` (`max_depth <= 8`, `nodes <= 400`).
    UiTree { hwnd: u64, max_depth: u8 },
    /// Perform a foreground or `--bg` background UI Automation action.
    UiAction(Box<UiActionRequest>),
}

impl AgentOp {
    /// Short operation tag used in audit records and status summaries.
    pub fn op_name(&self) -> &'static str {
        match self {
            Self::Exec { .. } => "exec",
            Self::ListWindows { .. } => "list_windows",
            Self::Screenshot { .. } => "screenshot",
            Self::UiTree { .. } => "ui_tree",
            Self::UiAction(_) => "ui_action",
        }
    }
}

/// Structured result of [`AgentOp::Exec`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecResponse {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    pub truncated: bool,
    pub duration_ms: u64,
}

/// Metadata for one top-level window returned by [`AgentOp::ListWindows`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentWindowInfo {
    pub hwnd: u64,
    pub title: String,
    pub process: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub minimized: bool,
    pub focused: bool,
}

/// Structured result of [`AgentOp::ListWindows`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListWindowsResponse {
    pub windows: Vec<AgentWindowInfo>,
}

/// Structured result of [`AgentOp::Screenshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotResponse {
    pub width: u32,
    pub height: u32,
    pub png: Vec<u8>,
}

/// Bounding rectangle in screen pixels for a UI Automation element.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Metadata for one UI Automation element returned by [`AgentOp::UiTree`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiNodeInfo {
    pub node_id: String,
    pub control_type: String,
    pub name: String,
    pub automation_id: String,
    pub class_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    pub bounds: UiRect,
    pub enabled: bool,
}

/// Structured result of [`AgentOp::UiTree`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiTreeResponse {
    pub hwnd: u64,
    pub window_title: String,
    pub truncated: bool,
    pub nodes: Vec<UiNodeInfo>,
}

/// Structured result of [`AgentOp::UiAction`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiActionResponse {
    pub hwnd: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_node_id: Option<String>,
    pub matched_name: String,
    pub method: String,
    pub detail: String,
}

/// Decoded response payload reassembled from [`ControlMessage::AgentResponseChunk`] frames.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentResponse {
    Exec(ExecResponse),
    ListWindows(ListWindowsResponse),
    Screenshot(ScreenshotResponse),
    UiTree(UiTreeResponse),
    UiAction(UiActionResponse),
}

/// Encodes an [`AgentResponse`] into a bounded byte buffer (`<= 8 MiB`).
///
/// Uses a 1-byte tag followed by compact JSON for metadata responses and raw
/// `[u32 width][u32 height][raw PNG bytes]` for `Screenshot` so 8 MiB images
/// incur zero Base64 bloat and zero lying-length bincode vector prefixes.
pub fn encode_agent_response(resp: &AgentResponse) -> Result<Vec<u8>, String> {
    let out = match resp {
        AgentResponse::Exec(v) => encode_json_tagged(TAG_EXEC, v)?,
        AgentResponse::ListWindows(v) => encode_json_tagged(TAG_LIST_WINDOWS, v)?,
        AgentResponse::Screenshot(s) => {
            if s.png.len() > AGENT_MAX_SCREENSHOT_PNG_BYTES {
                return Err(format!(
                    "截屏 PNG 大小 ({} B) 超出 8 MiB 传输上限",
                    s.png.len()
                ));
            }
            let mut buf = Vec::with_capacity(9 + s.png.len());
            buf.push(TAG_SCREENSHOT);
            buf.extend_from_slice(&s.width.to_le_bytes());
            buf.extend_from_slice(&s.height.to_le_bytes());
            buf.extend_from_slice(&s.png);
            buf
        }
        AgentResponse::UiTree(v) => encode_json_tagged(TAG_UI_TREE, v)?,
        AgentResponse::UiAction(v) => encode_json_tagged(TAG_UI_ACTION, v)?,
    };
    if out.len() > AGENT_MAX_RESPONSE_BYTES {
        return Err(format!("响应载荷 ({} B) 超出 8 MiB 上限", out.len()));
    }
    Ok(out)
}

fn encode_json_tagged<T: Serialize>(tag: u8, value: &T) -> Result<Vec<u8>, String> {
    let json = serde_json::to_vec(value).map_err(|e| format!("序列化 Agent 响应失败：{e}"))?;
    let mut out = Vec::with_capacity(1 + json.len());
    out.push(tag);
    out.extend_from_slice(&json);
    Ok(out)
}

/// Decodes a reassembled `ok == true` byte buffer into an [`AgentResponse`].
pub fn decode_agent_response(bytes: &[u8]) -> Result<AgentResponse, String> {
    if bytes.len() > AGENT_MAX_RESPONSE_BYTES {
        return Err("Agent 响应超出 8 MiB 上限".to_owned());
    }
    let Some((&tag, body)) = bytes.split_first() else {
        return Err("Agent 响应载荷为空".to_owned());
    };
    match tag {
        TAG_EXEC => serde_json::from_slice::<ExecResponse>(body)
            .map(AgentResponse::Exec)
            .map_err(|e| format!("解析 ExecResponse 失败：{e}")),
        TAG_LIST_WINDOWS => serde_json::from_slice::<ListWindowsResponse>(body)
            .map(AgentResponse::ListWindows)
            .map_err(|e| format!("解析 ListWindowsResponse 失败：{e}")),
        TAG_SCREENSHOT => {
            if body.len() < 8 {
                return Err("ScreenshotResponse 头部长度不足".to_owned());
            }
            let width = u32::from_le_bytes([body[0], body[1], body[2], body[3]]);
            let height = u32::from_le_bytes([body[4], body[5], body[6], body[7]]);
            let png = body[8..].to_vec();
            Ok(AgentResponse::Screenshot(ScreenshotResponse {
                width,
                height,
                png,
            }))
        }
        TAG_UI_TREE => serde_json::from_slice::<UiTreeResponse>(body)
            .map(AgentResponse::UiTree)
            .map_err(|e| format!("解析 UiTreeResponse 失败：{e}")),
        TAG_UI_ACTION => serde_json::from_slice::<UiActionResponse>(body)
            .map(AgentResponse::UiAction)
            .map_err(|e| format!("解析 UiActionResponse 失败：{e}")),
        other => Err(format!("未知的 Agent 响应类型标签：0x{other:02x}")),
    }
}

/// Splits `full` (`<= 8 MiB`) into ordered [`ControlMessage::AgentResponseChunk`]
/// frames where every chunk carries at most [`AGENT_CHUNK_MAX_BYTES`] (`32 KiB`),
/// fitting comfortably within `CONTROL_MAX_LEN = 64 KiB`.
pub fn chunk_agent_payload(
    request_id: u64,
    ok: bool,
    full: &[u8],
) -> Result<Vec<ControlMessage>, String> {
    if full.len() > AGENT_MAX_RESPONSE_BYTES {
        return Err(format!(
            "Agent 响应载荷 ({} B) 超过 {} B 上限",
            full.len(),
            AGENT_MAX_RESPONSE_BYTES
        ));
    }
    let total_len = full.len() as u32;
    if full.is_empty() {
        return Ok(vec![ControlMessage::AgentResponseChunk {
            request_id,
            ok,
            offset: 0,
            total_len: 0,
            eof: true,
            payload: Vec::new(),
        }]);
    }

    let chunk_count = full.len().div_ceil(AGENT_CHUNK_MAX_BYTES);
    let mut out = Vec::with_capacity(chunk_count);
    let mut offset = 0usize;
    for (idx, slice) in full.chunks(AGENT_CHUNK_MAX_BYTES).enumerate() {
        let eof = idx + 1 == chunk_count;
        out.push(ControlMessage::AgentResponseChunk {
            request_id,
            ok,
            offset: offset as u32,
            total_len,
            eof,
            payload: slice.to_vec(),
        });
        offset += slice.len();
    }
    Ok(out)
}

/// Truncates `raw` to at most `max_bytes` UTF-8 bytes without splitting any
/// multi-byte Unicode scalar value, returning `(truncated_string, was_truncated)`.
pub fn truncate_utf8_on_char_boundary(raw: &str, max_bytes: usize) -> (String, bool) {
    if raw.len() <= max_bytes {
        return (raw.to_owned(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    (raw[..end].to_owned(), true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::control::{CONTROL_MAX_LEN, encode_control};

    #[test]
    fn chunk_agent_payload_keeps_every_control_frame_within_64_kib() {
        let big = vec![0x5Au8; 200 * 1024 + 137];
        let chunks = chunk_agent_payload(42, true, &big).expect("200 KiB chunks cleanly");
        assert_eq!(chunks.len(), 7);
        for msg in &chunks {
            let encoded = encode_control(msg).expect("chunk encodes");
            assert!(
                encoded.len() - 4 <= CONTROL_MAX_LEN,
                "encoded control body {} exceeded CONTROL_MAX_LEN {}",
                encoded.len() - 4,
                CONTROL_MAX_LEN
            );
        }
    }

    #[test]
    fn truncate_utf8_on_char_boundary_never_splits_multibyte_codepoints() {
        let s = "你好世界🌐远程操控";
        for cap in 0..=s.len() + 2 {
            let (cut, was_cut) = truncate_utf8_on_char_boundary(s, cap);
            assert!(cut.len() <= cap);
            assert_eq!(was_cut, cap < s.len());
            assert!(s.starts_with(&cut));
        }
    }
}
