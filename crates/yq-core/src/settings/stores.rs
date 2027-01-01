//! The four stores over [`write_replaced`](super::write_replaced): one type
//! per JSON file, each doing read → modify → serialize → write. The methods
//! that need a clock (trust stamps, pruning before persistence) read the
//! wall clock here — this module is the persistence layer; the pure modules
//! take time as a parameter instead.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use iroh::EndpointId;
use serde::{Deserialize, Serialize};

use super::file::{json_bytes, read_json};
use super::{SettingsError, write_replaced};
use crate::auth::{FailureEntry, PasswordRecord, RateLimitConfig, id_json};

const SETTINGS_FILE: &str = "settings.json";
const PASSWORD_FILE: &str = "password.json";
const TRUSTED_DEVICES_FILE: &str = "trusted_devices.json";
const AUTH_STATE_FILE: &str = "auth_state.json";
const ACCOUNT_SESSION_FILE: &str = "account.json";
const ACCOUNT_PEERS_FILE: &str = "account_peers.json";

/// Most failure entries the persisted authorization state may hold (ruling
/// R-2A-12): beyond this, expired entries go first, then the oldest.
const AUTH_STATE_MAX_ENTRIES: usize = 1024;

/// The wall clock in UNIX milliseconds: trust stamps and the persisted
/// limiter table are pruned against it.
fn unix_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// When the temporary verification code is replaced (plan Task 9 rotates,
/// Task 11 configures). The default is `AfterSession`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub enum CodeRefresh {
    Never,
    Daily,
    #[default]
    AfterSession,
}

/// Most recently connected devices persisted in `settings.json`.
pub const MAX_RECENT_DEVICES: usize = 6;

/// Maximum tags per device persisted in `settings.json`.
pub const MAX_DEVICE_TAGS: usize = 6;

/// Maximum Unicode scalar values per single device tag.
pub const MAX_DEVICE_TAG_CHARS: usize = 16;

/// Maximum Unicode scalar values for a cached hardware health summary.
pub const MAX_HEALTH_SUMMARY_CHARS: usize = 160;

/// One recently connected remote partner device persisted in `settings.json`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct RecentDevice {
    pub id: String,
    pub name: String,
    pub platform: String,
    pub last_connected_unix_ms: u64,
}

/// One Wake-on-LAN binding persisted in `settings.json`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct WolBinding {
    pub mac: String,
    #[serde(default)]
    pub broadcast: String,
    #[serde(default)]
    pub name: String,
}

fn default_localhost() -> String {
    "127.0.0.1".to_owned()
}

/// One virtual key/button binding inside a [`KeymapPreset`].
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct KeymapBinding {
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub scan: u16,
    #[serde(default)]
    pub extended: bool,
    #[serde(default)]
    pub mouse_button: String,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    #[serde(default)]
    pub size: f32,
}

/// Saved cloud/local keymap overlay preset persisted in `settings.json`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct KeymapPreset {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default)]
    pub bindings: Vec<KeymapBinding>,
}

/// One recorded keyboard step inside a [`ShortcutMacro`].
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct MacroStep {
    pub scan: u16,
    #[serde(default)]
    pub extended: bool,
    #[serde(default)]
    pub down: bool,
    #[serde(default)]
    pub delay_ms: u32,
    #[serde(default)]
    pub label: String,
}

/// Saved shortcut macro persisted in `settings.json`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct ShortcutMacro {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub steps: Vec<MacroStep>,
}

/// Saved TCP-over-QUIC port-forwarding rule persisted in `settings.json`.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedPortForwardRule {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub local_port: u16,
    #[serde(default = "default_localhost")]
    pub remote_host: String,
    pub remote_port: u16,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// serde 默认的布尔 `true` 开关（如 `overlay_show`）。
fn default_true() -> bool {
    true
}

/// serde 默认的验证方式开关（Task 11 的 auth_mode；[`SettingsFile::default`]
/// 同值）：旧 settings.json 里没有这些字段——读出来按今天的装配行为（挑
/// 战档与弹窗档都开、双重验证关），不是把老用户锁在门外。
fn default_auth_on() -> bool {
    true
}

// Only pre-consent versions wrote a settings file without this field.
// A new or unfinished profile always serializes an explicit null instead.
fn legacy_allow_remote() -> Option<bool> {
    Some(true)
}

/// `settings.json`: the network registration and this machine's identity.
/// The defaults honour ruling R-2A-2 — a fresh install has no server
/// address (ticket and LAN operation work without one).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SettingsFile {
    /// "" = not configured.
    pub server_url: String,
    /// The self-hosted server's registration code, stored beside
    /// `server_url` (ruling R-2A-4). A low-value secret whose plaintext is
    /// acceptable here: the worst a leak can do is register another device
    /// into this private server, and the code is exactly what guards that.
    pub registration_code: String,
    /// "" = use the host name.
    pub device_alias: String,
    /// The 9-digit short id, cached once registration succeeded.
    pub short_id: Option<String>,
    pub lan_discovery: bool,
    /// The GUI's inbound-access choice. None defers registration and access
    /// until setup is complete. The system service uses its own owner policy.
    #[serde(default = "legacy_allow_remote")]
    pub allow_remote: Option<bool>,
    /// 验证码连接（auth_mode，Task 11）：临时验证码/访问密码的挑战档。
    #[serde(default = "default_auth_on")]
    pub auth_code: bool,
    /// 免密连接（auth_mode）：可信名单没接住时弹窗问人。
    #[serde(default = "default_auth_on")]
    pub auth_prompt: bool,
    /// 双重验证（auth_mode）：挑战过后再弹窗，同意才 `Welcome`。
    #[serde(default)]
    pub auth_dual: bool,
    /// Recently connected partner devices (newest first, capped at [`MAX_RECENT_DEVICES`]).
    #[serde(default)]
    pub recent_devices: Vec<RecentDevice>,
    /// Whether the controlled-side top overlay bar remains visible after the
    /// mandatory 3-second intro banner.
    #[serde(default = "default_true")]
    pub overlay_show: bool,
    /// Last user-dragged position of the controlled-side overlay bar.
    #[serde(default)]
    pub overlay_pos: Option<crate::overlay::SavedOverlayPos>,
    /// Whether incoming controllers with `permission::CONTROL` may open a
    /// remote terminal session.
    #[serde(default = "default_true")]
    pub allow_terminal: bool,
    /// Saved Wake-on-LAN MAC bindings keyed by normalized device id.
    #[serde(default)]
    pub wol_bindings: BTreeMap<String, WolBinding>,
    /// Saved cloud/local keymap overlay presets.
    #[serde(default)]
    pub keymap_presets: Vec<KeymapPreset>,
    /// Active keymap preset id (`""` = none).
    #[serde(default)]
    pub active_keymap_id: String,
    /// Saved shortcut macros.
    #[serde(default)]
    pub shortcut_macros: Vec<ShortcutMacro>,
    /// Saved TCP-over-QUIC port-forwarding rules.
    #[serde(default)]
    pub port_forwards: Vec<SavedPortForwardRule>,
    /// Whether bound devices on the same account are automatically trusted for
    /// passwordless control (default `true`).
    #[serde(default = "default_true")]
    pub account_auto_trust: bool,
    /// Single-machine override: when `true`, even same-account peers must
    /// authenticate with this machine's access password / code (default `false`).
    #[serde(default)]
    pub account_require_password: bool,
    /// Request local confirmation for a verified same-account connection.
    /// Missing on older installs, which inherit the previous `auth_dual` choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_prompt_only: Option<bool>,
    /// Per-device grouping tags keyed by normalized device id (up to 6 non-empty
    /// deduplicated tags per device, each `<= 16` chars).
    #[serde(default)]
    pub device_tags: BTreeMap<String, Vec<String>>,
    /// Per-device cached hardware health summary keyed by normalized device id (`<= 160` chars).
    #[serde(default)]
    pub device_health_cache: BTreeMap<String, String>,
    /// Opt-in: bind QUIC sockets directly to a hardware-backed physical IPv4
    /// interface to bypass local proxy TUN/VPN default routes (Clash / Mihomo /
    /// Surge / Sing-box). Defaults to `false`.
    #[serde(default)]
    pub direct_physical_nic: bool,
    /// Dual-mode connection routing strategy:
    /// `"auto"` (default: use GNB when running, else standard),
    /// `"standard"` (strictly skip GNB direct dial & hot-upgrade),
    /// `"gnb_first"` (always prioritize GNB zero-relay direct + relay->GNB hot-upgrade).
    #[serde(default = "default_network_route_mode")]
    pub network_route_mode: String,
    /// Persisted UI theme mode: `"dark" | "light" | "system"` (default `"dark"`).
    #[serde(default)]
    pub theme_mode: String,
    /// Persisted default stream color mode: `"yuv420" | "yuv444"`.
    #[serde(default)]
    pub default_color_mode: String,
    /// Persisted default stream target FPS (`60 | 120 | 144`, `0` = `60`).
    #[serde(default)]
    pub default_target_fps: u16,
    /// Persisted auto-enable XInput gamepad pass-through on session start.
    #[serde(default)]
    pub default_gamepad_auto_enable: bool,
    /// Opt-in sender experiments for new local desktop sessions.
    #[serde(default)]
    pub prioritize_motion: bool,
    #[serde(default)]
    pub adaptive_text: bool,
}

pub const ROUTE_MODE_AUTO: &str = "auto";
pub const ROUTE_MODE_STANDARD: &str = "standard";
pub const ROUTE_MODE_GNB_FIRST: &str = "gnb_first";

fn default_network_route_mode() -> String {
    ROUTE_MODE_AUTO.to_owned()
}

/// Normalizes any user or persisted routing strategy into one of the three
/// canonical values (`"auto"`, `"standard"`, `"gnb_first"`).
pub fn normalize_network_route_mode(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "standard" | "std" | "no_gnb" => ROUTE_MODE_STANDARD,
        "gnb_first" | "gnb" | "overlay" => ROUTE_MODE_GNB_FIRST,
        _ => ROUTE_MODE_AUTO,
    }
}

impl Default for SettingsFile {
    fn default() -> Self {
        Self {
            server_url: String::new(),
            registration_code: String::new(),
            device_alias: String::new(),
            short_id: None,
            lan_discovery: true,
            allow_remote: None,
            auth_code: true,
            auth_prompt: true,
            auth_dual: false,
            recent_devices: Vec::new(),
            overlay_show: true,
            overlay_pos: None,
            allow_terminal: true,
            wol_bindings: BTreeMap::new(),
            keymap_presets: Vec::new(),
            active_keymap_id: String::new(),
            shortcut_macros: Vec::new(),
            port_forwards: Vec::new(),
            account_auto_trust: true,
            account_require_password: false,
            account_prompt_only: None,
            device_tags: BTreeMap::new(),
            device_health_cache: BTreeMap::new(),
            direct_physical_nic: false,
            network_route_mode: default_network_route_mode(),
            theme_mode: String::new(),
            default_color_mode: String::new(),
            default_target_fps: 60,
            default_gamepad_auto_enable: false,
            prioritize_motion: false,
            adaptive_text: false,
        }
    }
}

impl SettingsFile {
    /// Records a recently connected device at the front of `recent_devices`,
    /// deduplicating by normalized `id` and capping the list at
    /// [`MAX_RECENT_DEVICES`] (6). Empty IDs are ignored.
    pub fn record_recent(&mut self, mut device: RecentDevice) {
        let canonical = normalize_device_id(&device.id);
        if canonical.is_empty() {
            return;
        }
        device.id = canonical.clone();
        self.recent_devices
            .retain(|existing| normalize_device_id(&existing.id) != canonical);
        self.recent_devices.insert(0, device);
        self.recent_devices.truncate(MAX_RECENT_DEVICES);
    }

    /// Sanitizes and stores `tags` for `id`, removing the entry when empty.
    pub fn set_device_tags<I, S>(&mut self, id: &str, tags: I) -> Vec<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let key = normalize_device_id(id);
        if key.is_empty() {
            return Vec::new();
        }
        let cleaned = sanitize_device_tags(tags);
        if cleaned.is_empty() {
            self.device_tags.remove(&key);
            self.device_tags.remove(id.trim());
        } else {
            self.device_tags.insert(key, cleaned.clone());
        }
        cleaned
    }

    /// Sanitizes and caches a hardware health `summary` (`<= 160` chars) for `id`.
    pub fn cache_device_health(&mut self, id: &str, summary: &str) -> String {
        let key = normalize_device_id(id);
        let cleaned = sanitize_health_summary(summary);
        if !key.is_empty() && !cleaned.is_empty() {
            self.device_health_cache.insert(key, cleaned.clone());
        }
        cleaned
    }
}

/// Normalizes a device identifier: 9-digit short IDs with spaces (including
/// Unicode thin/non-breaking spaces) or hyphens collapse to 9 contiguous
/// digits; other identifiers are trimmed.
pub fn normalize_device_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(digits) = parse_standalone_nine_digits(trimmed) {
        return digits;
    }
    let stripped: String = trimmed
        .chars()
        .filter(|&c| !matches!(c, ' ' | '\t' | '-' | '\u{2009}' | '\u{00A0}'))
        .collect();
    if stripped.len() == 9 && stripped.bytes().all(|b| b.is_ascii_digit()) {
        return stripped;
    }
    trimmed.to_string()
}

/// Cleans a list of raw device tags: trims whitespace/control characters,
/// drops empty strings, truncates each tag to [`MAX_DEVICE_TAG_CHARS`] (16)
/// chars, deduplicates preserving first-seen order, and caps at
/// [`MAX_DEVICE_TAGS`] (6).
pub fn sanitize_device_tags<I, S>(tags: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut out: Vec<String> = Vec::with_capacity(MAX_DEVICE_TAGS);
    for raw in tags {
        if out.len() >= MAX_DEVICE_TAGS {
            break;
        }
        let cleaned: String = raw
            .as_ref()
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let truncated: String = cleaned
            .trim()
            .chars()
            .take(MAX_DEVICE_TAG_CHARS)
            .collect::<String>()
            .trim()
            .to_owned();
        if truncated.is_empty() || out.contains(&truncated) {
            continue;
        }
        out.push(truncated);
    }
    out
}

/// Cleans and truncates a hardware health summary to at most
/// [`MAX_HEALTH_SUMMARY_CHARS`] (160) chars on a single line.
pub fn sanitize_health_summary(raw: &str) -> String {
    crate::protocol::clamp_health_summary(raw)
}

/// Parses pasted clipboard or share text into `(target_id, optional_code)`.
///
/// Recognizes:
/// - `YQ1.<base64>` connection tickets (standalone or embedded in prose)
/// - 9-digit short IDs with optional spaces or hyphens (`123 456 789`, `123456789`, `123-456-789`)
/// - Chinese and English share blocks such as:
///   - `本设备ID：123 456 789\n本设备验证码：ABCD1234`
///   - `ID：123 456 789，验证码：ABCD1234`
///   - `Device ID: 123 456 789, Code: ABCD1234`
pub fn parse_share_text(raw: &str) -> Option<(String, Option<String>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    // 1. Connection ticket (`YQ1.<base64url>`).
    if let Some(ticket) = extract_ticket_token(trimmed) {
        return Some((ticket, None));
    }

    // 2. Plain 9-digit ID (spaced, hyphenated, or contiguous).
    if let Some(digits) = parse_standalone_nine_digits(trimmed) {
        return Some((digits, None));
    }

    // 3. Structured Chinese / English share text.
    // ASCII lowercasing preserves UTF-8 byte offsets 1:1, allowing us to match
    // labels in `lower` while slicing case-sensitive codes directly from `trimmed`.
    let lower = trimmed.to_ascii_lowercase();

    let id_labels = [
        "本设备id",
        "设备id",
        "伙伴id",
        "device id",
        "partner id",
        "识别码",
        "id",
    ];
    let code_labels = [
        "本设备验证码",
        "临时验证码",
        "访问密码",
        "验证码",
        "密码",
        "verification code",
        "access code",
        "password",
        "code",
        "pass",
        "pin",
    ];

    let code_match = find_labeled_value(trimmed, &lower, &code_labels, |value| {
        extract_code_value(value, &id_labels)
    });
    let code = code_match.as_ref().map(|(_, value)| value.clone());

    let id = find_labeled_value(trimmed, &lower, &id_labels, extract_leading_nine_digits)
        .map(|(_, digits)| digits)
        .or_else(|| {
            // If a code label was present without an explicit ID label (e.g.
            // "123 456 789\n验证码：ABCD1234"), search before the code label.
            let (code_label_pos, _) = code_match.as_ref()?;
            find_embedded_nine_digits(&trimmed[..*code_label_pos])
        })?;

    Some((id, code))
}

fn extract_ticket_token(text: &str) -> Option<String> {
    let prefix = crate::ticket::TICKET_PREFIX;
    let start = text.find(prefix)?;
    let rest = &text[start + prefix.len()..];
    let body_len = rest
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'='))
        .count();
    if body_len == 0 {
        return None;
    }
    Some(text[start..start + prefix.len() + body_len].to_string())
}

fn parse_standalone_nine_digits(text: &str) -> Option<String> {
    let trimmed = text.trim_matches([' ', '\t']);
    if trimmed.starts_with('-') || trimmed.ends_with('-') {
        return None;
    }
    let mut digits = String::with_capacity(9);
    for ch in trimmed.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
            if digits.len() > 9 {
                return None;
            }
        } else if ch == ' ' || ch == '\t' || ch == '-' {
            continue;
        } else {
            return None;
        }
    }
    (digits.len() == 9).then_some(digits)
}

fn is_ascii_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn label_requires_colon(label: &str) -> bool {
    matches!(label, "id" | "code" | "pass" | "pin")
}

/// Finds the earliest matching label in `lower` followed by an accepted
/// separator whose value passes `extract`, returning `(label_start_byte, value)`.
fn find_labeled_value<'a, T>(
    original: &'a str,
    lower: &str,
    labels: &[&str],
    extract: impl Fn(&'a str) -> Option<T>,
) -> Option<(usize, T)> {
    let bytes = lower.as_bytes();
    let mut best: Option<(usize, usize, T)> = None;

    for &label in labels {
        let require_colon = label_requires_colon(label);
        let mut search_from = 0;
        while let Some(rel) = lower[search_from..].find(label) {
            let start = search_from + rel;
            let end = start + label.len();
            search_from = end;

            // Prevent ASCII labels like "id" or "pin" from matching inside
            // words or snake_case identifiers (`user_id`, `error_code`).
            let label_starts_ascii = label
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic);
            let label_ends_ascii = label.as_bytes().last().is_some_and(u8::is_ascii_alphabetic);
            if label_starts_ascii && start > 0 && is_ascii_word_byte(bytes[start - 1]) {
                continue;
            }
            if label_ends_ascii && end < bytes.len() && is_ascii_word_byte(bytes[end]) {
                continue;
            }

            let after = &original[end..];
            let Some(val_offset) = skip_label_separator(after, require_colon) else {
                continue;
            };
            let value_slice = &after[val_offset..];
            let Some(extracted) = extract(value_slice) else {
                continue;
            };
            let replace = match &best {
                None => true,
                Some((best_start, best_len, _)) => {
                    start < *best_start || (start == *best_start && label.len() > *best_len)
                }
            };
            if replace {
                best = Some((start, label.len(), extracted));
            }
            break;
        }
    }

    best.map(|(start, _, value)| (start, value))
}

/// Skips horizontal spaces and an optional `:` / `：` separator after a label.
/// When `require_colon` is `true`, a colon separator is mandatory; otherwise
/// either a colon or at least one horizontal whitespace char is accepted.
fn skip_label_separator(s: &str, require_colon: bool) -> Option<usize> {
    let mut idx = 0;
    let mut saw_space = false;
    for ch in s.chars() {
        if ch == ' ' || ch == '\t' {
            idx += ch.len_utf8();
            saw_space = true;
        } else if ch == ':' || ch == '：' {
            idx += ch.len_utf8();
            // Skip any spaces immediately following the colon.
            for ws in s[idx..].chars() {
                if ws == ' ' || ws == '\t' {
                    idx += ws.len_utf8();
                } else {
                    break;
                }
            }
            return Some(idx);
        } else {
            break;
        }
    }
    (!require_colon && saw_space).then_some(idx)
}

/// Reads a standalone 9-digit ID (with optional spaces or `-` inside) from the
/// start of `s`, rejecting 10+ digit numbers, hyphenated 12-digit numbers,
/// dotted IP-like numbers, and timestamps (`[2026-12-23 1:30:00]`).
fn extract_leading_nine_digits(s: &str) -> Option<String> {
    let mut digits = String::with_capacity(9);
    let mut chars = s.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_ascii_digit() {
            digits.push(ch);
            chars.next();
            if digits.len() == 9 {
                break;
            }
        } else if (ch == ' ' || ch == '\t' || ch == '-') && !digits.is_empty() {
            chars.next();
        } else {
            return None;
        }
    }
    if digits.len() != 9 {
        return None;
    }
    // Reject if skipping horizontal spaces / `-` immediately encounters an
    // ASCII digit, `.`, or `:`.
    while let Some(&next) = chars.peek() {
        if next == ' ' || next == '\t' || next == '-' {
            chars.next();
        } else {
            if next.is_ascii_digit() || next == '.' || next == ':' {
                return None;
            }
            break;
        }
    }
    Some(digits)
}

/// Returns `true` when `prefix` ends inside a numeric sequence, dotted IP,
/// timestamp, or hyphen/space-grouped longer digit run (e.g. `123-456-789-012`).
fn has_numeric_left_context(prefix: &str) -> bool {
    let bytes = prefix.as_bytes();
    let Some(&last) = bytes.last() else {
        return false;
    };
    if last.is_ascii_digit() || last == b'.' || last == b':' {
        return true;
    }
    let trimmed = prefix.trim_end_matches([' ', '\t', '-']);
    trimmed.as_bytes().last().is_some_and(u8::is_ascii_digit)
}

/// Scans `s` for an embedded standalone 9-digit ID.
fn find_embedded_nine_digits(s: &str) -> Option<String> {
    for (idx, ch) in s.char_indices() {
        if !ch.is_ascii_digit() {
            continue;
        }
        if idx > 0 && has_numeric_left_context(&s[..idx]) {
            continue;
        }
        if let Some(digits) = extract_leading_nine_digits(&s[idx..]) {
            return Some(digits);
        }
    }
    None
}

/// Extracts a labeled verification code / fixed password value up to the end
/// of the line (stopping before any subsequent ID label on the same line),
/// preserving internal spaces and punctuation.
fn extract_code_value(s: &str, id_labels: &[&str]) -> Option<String> {
    let line = s.split(['\r', '\n']).next().unwrap_or(s);
    let line_lower = line.to_ascii_lowercase();
    let raw = if let Some((id_pos, _)) =
        find_labeled_value(line, &line_lower, id_labels, extract_leading_nine_digits)
    {
        let before = line[..id_pos].trim_end();
        before
            .strip_suffix([',', '，', ';', '；', '、', '|'])
            .unwrap_or(before)
            .trim()
    } else {
        line.trim()
    };
    (!raw.is_empty()).then(|| raw.to_string())
}

/// The store over `settings.json`; a missing file reads as
/// [`SettingsFile::default`].
pub struct SettingsStore {
    path: PathBuf,
}

impl SettingsStore {
    /// Opens the store over `dir`, creating the directory when missing.
    pub fn open(dir: &Path) -> Result<Self, SettingsError> {
        std::fs::create_dir_all(dir)?;
        Ok(Self {
            path: dir.join(SETTINGS_FILE),
        })
    }

    pub fn load(&self) -> Result<SettingsFile, SettingsError> {
        Ok(read_json(&self.path)?.unwrap_or_default())
    }

    pub fn save(&self, s: &SettingsFile) -> Result<(), SettingsError> {
        write_replaced(&self.path, &json_bytes(s)?)
    }

    /// Updates `allow_terminal` atomically on disk.
    pub fn set_allow_terminal(&self, allow: bool) -> Result<(), SettingsError> {
        let mut s = self.load()?;
        s.allow_terminal = allow;
        self.save(&s)
    }

    /// Inserts or updates a Wake-on-LAN binding keyed by normalized `id`.
    pub fn upsert_wol_binding(
        &self,
        id: &str,
        binding: WolBinding,
    ) -> Result<SettingsFile, SettingsError> {
        let mut s = self.load()?;
        let key = normalize_device_id(id);
        if !key.is_empty() {
            s.wol_bindings.insert(key, binding);
            self.save(&s)?;
        }
        Ok(s)
    }

    /// Removes a Wake-on-LAN binding keyed by normalized `id`.
    pub fn remove_wol_binding(&self, id: &str) -> Result<SettingsFile, SettingsError> {
        let mut s = self.load()?;
        let key = normalize_device_id(id);
        if s.wol_bindings.remove(&key).is_some() || s.wol_bindings.remove(id.trim()).is_some() {
            self.save(&s)?;
        }
        Ok(s)
    }

    /// Sanitizes and persists `tags` for `id`, returning the saved tag list.
    pub fn set_device_tags<I, S>(&self, id: &str, tags: I) -> Result<Vec<String>, SettingsError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut s = self.load()?;
        let cleaned = s.set_device_tags(id, tags);
        self.save(&s)?;
        Ok(cleaned)
    }

    /// Sanitizes and persists `summary` (`<= 160` chars) for `id` in `device_health_cache`.
    pub fn cache_device_health(&self, id: &str, summary: &str) -> Result<String, SettingsError> {
        let mut s = self.load()?;
        let cleaned = s.cache_device_health(id, summary);
        self.save(&s)?;
        Ok(cleaned)
    }
}

/// `password.json`: only the fixed access password's Argon2id record and
/// the code-refresh policy, whose single source of truth lives here. No
/// plaintext password and no temporary verification code ever reaches this
/// file — the temporary code lives only in memory (ruling R-2A-3, plan
/// Task 9).
#[derive(Serialize, Deserialize, Default)]
pub struct PasswordFile {
    /// The fixed access password's record; `None` = not set.
    pub fixed: Option<PasswordRecord>,
    /// Overrides the settings-level policy when set.
    pub refresh: Option<CodeRefresh>,
}

/// The store over `password.json`; a missing file reads as an empty
/// [`PasswordFile`].
pub struct PasswordStoreFile {
    path: PathBuf,
}

impl PasswordStoreFile {
    /// Opens the store over `dir`, creating the directory when missing.
    pub fn open(dir: &Path) -> Result<Self, SettingsError> {
        std::fs::create_dir_all(dir)?;
        Ok(Self {
            path: dir.join(PASSWORD_FILE),
        })
    }

    pub fn load(&self) -> Result<PasswordFile, SettingsError> {
        Ok(read_json(&self.path)?.unwrap_or_default())
    }

    pub fn save(&self, f: &PasswordFile) -> Result<(), SettingsError> {
        write_replaced(&self.path, &json_bytes(f)?)
    }
}

/// One trusted device: what it may do, the name it showed when granted, and
/// when. Keyed by the node id's JSON string — trust follows the node key,
/// never a short id (plan Review Focus 6).
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TrustedEntry {
    pub permission: u8,
    pub name: String,
    pub added_unix_ms: u64,
}

/// The store over `trusted_devices.json`: the persistent trust list in join
/// order; a missing file reads as an empty list.
pub struct TrustedDevices {
    path: PathBuf,
}

impl TrustedDevices {
    /// Opens the store over `dir`, creating the directory when missing.
    pub fn open(dir: &Path) -> Result<Self, SettingsError> {
        std::fs::create_dir_all(dir)?;
        Ok(Self {
            path: dir.join(TRUSTED_DEVICES_FILE),
        })
    }

    /// The list as `(node id JSON string, entry)` pairs, in join order.
    pub fn list(&self) -> Result<Vec<(String, TrustedEntry)>, SettingsError> {
        Ok(read_json::<Vec<(String, TrustedEntry)>>(&self.path)?.unwrap_or_default())
    }

    /// Grants `permission` to `node`, replacing an earlier entry for the
    /// same node in place (the join order is kept).
    pub fn grant(
        &self,
        node: &EndpointId,
        permission: u8,
        name: &str,
    ) -> Result<(), SettingsError> {
        let mut devices = self.list()?;
        let key = id_json(node);
        let entry = TrustedEntry {
            permission,
            name: name.to_string(),
            added_unix_ms: unix_ms_now(),
        };
        match devices.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = entry,
            None => devices.push((key, entry)),
        }
        self.write(&devices)
    }

    /// Removes every entry for `node_json`. Removing an absent node is fine
    /// and rewrites nothing.
    pub fn revoke(&self, node_json: &str) -> Result<(), SettingsError> {
        let mut devices = self.list()?;
        let before = devices.len();
        devices.retain(|(k, _)| k != node_json);
        if devices.len() != before {
            self.write(&devices)?;
        }
        Ok(())
    }

    /// The permission `node` holds, or `None` = not trusted.
    pub fn permission_of(&self, node: &EndpointId) -> Result<Option<u8>, SettingsError> {
        let key = id_json(node);
        Ok(self
            .list()?
            .into_iter()
            .find(|(k, _)| *k == key)
            .map(|(_, entry)| entry.permission))
    }

    fn write(&self, devices: &[(String, TrustedEntry)]) -> Result<(), SettingsError> {
        write_replaced(&self.path, &json_bytes(&devices)?)
    }
}

/// The store over `auth_state.json`: the rate limiter's failure table,
/// persisted so a lockout survives a restart (plan Review Focus 1 —
/// reconnecting or restarting must not hand an attacker a fresh counter).
/// A missing file reads as empty.
pub struct AuthStateFile {
    path: PathBuf,
}

impl AuthStateFile {
    /// Opens the store over `dir`, creating the directory when missing.
    pub fn open(dir: &Path) -> Result<Self, SettingsError> {
        std::fs::create_dir_all(dir)?;
        Ok(Self {
            path: dir.join(AUTH_STATE_FILE),
        })
    }

    /// The failure table; a missing file reads as empty.
    pub fn load(&self) -> Result<BTreeMap<String, FailureEntry>, SettingsError> {
        Ok(read_json(&self.path)?.unwrap_or_default())
    }

    /// Persists the table, pruned and bounded first (ruling R-2A-12), with
    /// the default limiter's window. A caller whose limiter runs a custom
    /// configuration must use [`AuthStateFile::save_with_config`] with
    /// [`RateLimiterState::config`] instead (ruling R-2A-13): pruning a
    /// longer window by the default's 10 minutes would silently drop a
    /// partial failure count that would still escalate into a lockout.
    pub fn save(&self, entries: &BTreeMap<String, FailureEntry>) -> Result<(), SettingsError> {
        self.save_with_config(entries, RateLimitConfig::default())
    }

    /// [`AuthStateFile::save`] with the limiter's own configuration (ruling
    /// R-2A-13): the pruning keeps an entry while its lockout is live or its
    /// failure window — measured against *this* config — is still open, then
    /// bounds at [`AUTH_STATE_MAX_ENTRIES`] entries, expired-window ones
    /// first. A live lockout is never pruned whatever the window is.
    pub fn save_with_config(
        &self,
        entries: &BTreeMap<String, FailureEntry>,
        config: RateLimitConfig,
    ) -> Result<(), SettingsError> {
        let now = unix_ms_now();
        let window_ms = config.window.as_millis() as u64;
        let mut kept: BTreeMap<String, FailureEntry> = entries
            .iter()
            .filter(|(_, entry)| {
                // Keep entries that can still gate a check: an active
                // lockout, or an open failure window.
                now < entry.locked_until_unix_ms
                    || now.saturating_sub(entry.first_unix_ms) < window_ms
            })
            .map(|(key, entry)| (key.clone(), entry.clone()))
            .collect();
        if kept.len() > AUTH_STATE_MAX_ENTRIES {
            // Never let unlocked entries evict a live lockout: sort unlocked
            // entries before locked ones (`is_locked == false < true`), then
            // for locked entries evict the shortest lockout (`locked_until_unix_ms`
            // ascending, tie-breaking by oldest `first_unix_ms`), and for
            // unlocked entries evict oldest `first_unix_ms` first.
            let mut by_priority: Vec<(bool, u64, u64, String)> = kept
                .iter()
                .map(|(key, entry)| {
                    let is_locked = now < entry.locked_until_unix_ms;
                    let primary = if is_locked {
                        entry.locked_until_unix_ms
                    } else {
                        entry.first_unix_ms
                    };
                    (is_locked, primary, entry.first_unix_ms, key.clone())
                })
                .collect();
            by_priority.sort_unstable();
            by_priority.truncate(kept.len() - AUTH_STATE_MAX_ENTRIES);
            for (_, _, _, key) in by_priority {
                kept.remove(&key);
            }
        }
        write_replaced(&self.path, &json_bytes(&kept)?)
    }
}

/// `account.json`: persisted account session on the client or service private
/// directory. Never derives `Debug` so `session_token` is never logged.
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct AccountSessionFile {
    #[serde(default)]
    pub server_url: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub session_token: String,
    #[serde(default)]
    pub expires_unix_ms: u64,
    #[serde(default)]
    pub device_bound: bool,
}

impl std::fmt::Debug for AccountSessionFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountSessionFile")
            .field("server_url", &self.server_url)
            .field("username", &self.username)
            .field("session_token", &"<redacted>")
            .field("expires_unix_ms", &self.expires_unix_ms)
            .field("device_bound", &self.device_bound)
            .finish()
    }
}

impl AccountSessionFile {
    pub fn is_logged_in(&self) -> bool {
        !self.username.trim().is_empty() && !self.session_token.trim().is_empty()
    }
}

/// The store over `account.json`.
pub struct AccountSessionStore {
    path: PathBuf,
}

impl AccountSessionStore {
    pub fn open(dir: &Path) -> Result<Self, SettingsError> {
        std::fs::create_dir_all(dir)?;
        Ok(Self {
            path: dir.join(ACCOUNT_SESSION_FILE),
        })
    }

    pub fn load(&self) -> Result<AccountSessionFile, SettingsError> {
        Ok(read_json(&self.path)?.unwrap_or_default())
    }

    pub fn save(&self, file: &AccountSessionFile) -> Result<(), SettingsError> {
        write_replaced(&self.path, &json_bytes(file)?)
    }

    /// Writes an empty logged-out session file atomically so downstream sync
    /// (such as `yq-service sync`) overwrites any stale session in `private\`.
    pub fn clear(&self) -> Result<(), SettingsError> {
        self.save(&AccountSessionFile::default())
    }
}

/// `account_peers.json`: Ed25519 `EndpointId` strings of same-account bound
/// peers trusted for passwordless control when this device is bound and
/// auto-trust is enabled.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountPeersFile {
    #[serde(default)]
    pub server_url: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub this_device_bound: bool,
    #[serde(default)]
    pub updated_unix_ms: u64,
    #[serde(default)]
    pub peer_endpoint_ids: Vec<String>,
}

impl AccountPeersFile {
    pub fn contains_peer(&self, remote: &EndpointId) -> bool {
        if !self.this_device_bound {
            return false;
        }
        let target = remote.to_string();
        self.peer_endpoint_ids.iter().any(|id| id == &target)
    }
}

/// The store over `account_peers.json`.
pub struct AccountPeersStore {
    path: PathBuf,
}

impl AccountPeersStore {
    pub fn open(dir: &Path) -> Result<Self, SettingsError> {
        std::fs::create_dir_all(dir)?;
        Ok(Self {
            path: dir.join(ACCOUNT_PEERS_FILE),
        })
    }

    pub fn load(&self) -> Result<AccountPeersFile, SettingsError> {
        Ok(read_json(&self.path)?.unwrap_or_default())
    }

    pub fn save(&self, file: &AccountPeersFile) -> Result<(), SettingsError> {
        write_replaced(&self.path, &json_bytes(file)?)
    }

    /// Clears all same-account peer trust atomically on disk.
    pub fn clear(&self) -> Result<(), SettingsError> {
        self.save(&AccountPeersFile::default())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use iroh::EndpointId;
    use tempfile::tempdir;

    use super::*;
    use crate::auth::{FailureEntry, PasswordRecord, RateLimitConfig, RateLimiterState};
    use crate::settings::SettingsError;

    /// A deterministic node id for tests.
    fn test_id(byte: u8) -> EndpointId {
        iroh::SecretKey::from([byte; 32]).public()
    }

    /// The test's own wall-clock reading; the stores read the same clock.
    fn now_unix_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    }

    #[test]
    fn round_trip_for_every_store() -> Result<(), SettingsError> {
        let dir = tempdir().unwrap();

        // settings.json — every field set, saved, and read back equal.
        let settings = SettingsStore::open(dir.path())?;
        let file = SettingsFile {
            server_url: "https://dir.example.com".to_string(),
            registration_code: "reg-code-7".to_string(),
            device_alias: "desk-one".to_string(),
            short_id: Some("293874622".to_string()),
            lan_discovery: false,
            allow_remote: Some(false),
            auth_code: false,
            auth_prompt: true,
            auth_dual: true,
            recent_devices: vec![RecentDevice {
                id: "123456789".to_string(),
                name: "studio-pc".to_string(),
                platform: "windows".to_string(),
                last_connected_unix_ms: 1_700_000_000_000,
            }],
            overlay_show: false,
            overlay_pos: Some(crate::overlay::SavedOverlayPos {
                cx: 1712,
                y: 4,
                side: crate::overlay::OverlaySide::Center,
                display: crate::overlay::Rect {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1040,
                },
            }),
            allow_terminal: false,
            wol_bindings: BTreeMap::from([(
                "123456789".to_string(),
                WolBinding {
                    mac: "AA:BB:CC:DD:EE:FF".to_string(),
                    broadcast: "192.168.1.255".to_string(),
                    name: "studio-pc".to_string(),
                },
            )]),
            keymap_presets: vec![KeymapPreset {
                id: "fps-1".to_string(),
                name: "FPS 射击".to_string(),
                category: "fps".to_string(),
                builtin: false,
                bindings: vec![KeymapBinding {
                    id: "b1".to_string(),
                    label: "W".to_string(),
                    kind: "key".to_string(),
                    scan: 0x11,
                    extended: false,
                    mouse_button: String::new(),
                    x: 0.2,
                    y: 0.7,
                    size: 48.0,
                }],
            }],
            active_keymap_id: "fps-1".to_string(),
            shortcut_macros: vec![ShortcutMacro {
                id: "m1".to_string(),
                name: "TaskMgr".to_string(),
                steps: vec![MacroStep {
                    scan: 0x1D,
                    extended: false,
                    down: true,
                    delay_ms: 0,
                    label: "Ctrl".to_string(),
                }],
            }],
            port_forwards: vec![SavedPortForwardRule {
                id: "pf1".to_string(),
                name: "Web".to_string(),
                local_port: 18080,
                remote_host: "127.0.0.1".to_string(),
                remote_port: 8080,
                enabled: true,
            }],
            account_auto_trust: false,
            account_require_password: true,
            account_prompt_only: Some(false),
            device_tags: BTreeMap::from([(
                "123456789".to_string(),
                vec!["公司".to_string(), "服务器".to_string()],
            )]),
            device_health_cache: BTreeMap::from([(
                "123456789".to_string(),
                "16核 · 内存 12/32 GB · 磁盘余 240 GB · 运行 2天".to_string(),
            )]),
            direct_physical_nic: true,
            network_route_mode: ROUTE_MODE_GNB_FIRST.to_string(),
            theme_mode: "light".to_string(),
            default_color_mode: "yuv444".to_string(),
            default_target_fps: 120,
            default_gamepad_auto_enable: true,
            prioritize_motion: true,
            adaptive_text: true,
        };
        settings.save(&file)?;
        assert_eq!(settings.load()?, file);

        // password.json — the record round-trips. It is compared by its
        // public salt and by re-verifying the password, never with `==`:
        // the derive on `PasswordRecord` is not constant-time (Task 2
        // review rule), and a test must not lean on it either.
        let passwords = PasswordStoreFile::open(dir.path())?;
        let record = PasswordRecord::new("a-strong-generated-pass").unwrap();
        let salt = record.salt;
        let stored = PasswordFile {
            fixed: Some(record),
            refresh: Some(CodeRefresh::Daily),
        };
        passwords.save(&stored)?;
        let loaded = passwords.load()?;
        let fixed = loaded.fixed.as_ref().expect("record must survive");
        assert_eq!(fixed.salt, salt);
        assert!(fixed.verify("a-strong-generated-pass"));
        assert_eq!(loaded.refresh, Some(CodeRefresh::Daily));

        // trusted_devices.json — a grant survives a fresh handle over the
        // same directory.
        let trusted = TrustedDevices::open(dir.path())?;
        let node = test_id(11);
        trusted.grant(&node, 3, "laptop")?;
        let list = TrustedDevices::open(dir.path())?.list()?;
        assert_eq!(list.len(), 1);
        let (key, entry) = &list[0];
        assert_eq!(key, &crate::auth::id_json(&node));
        assert_eq!(entry.permission, 3);
        assert_eq!(entry.name, "laptop");
        assert_eq!(trusted.permission_of(&node)?, Some(3));

        // auth_state.json — the failure table round-trips field by field.
        // The entry is live (locked into the future, inside its window):
        // a past-looking one would be pruned before serialization, as
        // ruling R-2A-12 demands.
        let auth = AuthStateFile::open(dir.path())?;
        let now = now_unix_ms();
        let mut entries = BTreeMap::new();
        entries.insert(
            "peer-a".to_string(),
            FailureEntry {
                count: 4,
                first_unix_ms: now,
                locked_until_unix_ms: now + 60_000,
            },
        );
        auth.save(&entries)?;
        assert_eq!(auth.load()?, entries);

        // The atomic write leaves no temporary file behind.
        let leftovers: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temporary files left behind: {leftovers:?}"
        );
        Ok(())
    }

    #[test]
    fn a_missing_file_means_defaults() -> Result<(), SettingsError> {
        let dir = tempdir().unwrap();
        assert_eq!(
            SettingsStore::open(dir.path())?.load()?,
            SettingsFile::default()
        );
        let empty = PasswordStoreFile::open(dir.path())?.load()?;
        assert!(empty.fixed.is_none());
        assert!(empty.refresh.is_none());
        assert!(TrustedDevices::open(dir.path())?.list()?.is_empty());
        assert!(AuthStateFile::open(dir.path())?.load()?.is_empty());
        Ok(())
    }

    #[test]
    fn a_corrupt_file_is_reported() -> Result<(), SettingsError> {
        let dir = tempdir().unwrap();
        // Open every store once so the directory exists, then write garbage
        // over each file: every load must report `Corrupt` — never a panic,
        // never silently-flattened data.
        SettingsStore::open(dir.path())?;
        PasswordStoreFile::open(dir.path())?;
        TrustedDevices::open(dir.path())?;
        AuthStateFile::open(dir.path())?;
        let garbage = b"\x00\x01 not json at all {";
        for name in [
            "settings.json",
            "password.json",
            "trusted_devices.json",
            "auth_state.json",
        ] {
            std::fs::write(dir.path().join(name), garbage).unwrap();
        }
        assert!(matches!(
            SettingsStore::open(dir.path())?.load(),
            Err(SettingsError::Corrupt(_))
        ));
        assert!(matches!(
            PasswordStoreFile::open(dir.path())?.load(),
            Err(SettingsError::Corrupt(_))
        ));
        assert!(matches!(
            TrustedDevices::open(dir.path())?.list(),
            Err(SettingsError::Corrupt(_))
        ));
        assert!(matches!(
            AuthStateFile::open(dir.path())?.load(),
            Err(SettingsError::Corrupt(_))
        ));
        Ok(())
    }

    #[test]
    fn grant_then_revoke_updates_the_list() -> Result<(), SettingsError> {
        let dir = tempdir().unwrap();
        let trusted = TrustedDevices::open(dir.path())?;
        let a = test_id(1);
        let b = test_id(2);
        trusted.grant(&a, 2, "first")?;
        trusted.grant(&b, 3, "second")?;
        assert_eq!(trusted.list()?.len(), 2);
        assert_eq!(trusted.permission_of(&a)?, Some(2));

        // A re-grant replaces the entry in place: still two, join order kept.
        trusted.grant(&a, 3, "first")?;
        let list = trusted.list()?;
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].0, crate::auth::id_json(&a));
        assert_eq!(list[0].1.permission, 3);
        assert_eq!(list[0].1.name, "first");
        assert_eq!(list[1].1.name, "second");

        let a_json = crate::auth::id_json(&a);
        trusted.revoke(&a_json)?;
        let list = trusted.list()?;
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].1.name, "second");
        assert_eq!(trusted.permission_of(&a)?, None);

        // Revoking an absent node is fine and leaves the rest alone.
        trusted.revoke(&a_json)?;
        assert_eq!(trusted.list()?.len(), 1);
        Ok(())
    }

    /// Plan Review Focus 1: a lockout persisted by one process still gates
    /// the same peer after a reload — reconnecting or restarting must not
    /// hand an attacker a fresh counter.
    #[test]
    fn a_locked_state_survives_a_reload() -> Result<(), SettingsError> {
        let dir = tempdir().unwrap();
        let auth = AuthStateFile::open(dir.path())?;
        // Real wall-clock time: the store prunes entries whose window is
        // dead against the same clock, so the fake timestamps of a pure
        // unit test would be pruned as long expired before serialization.
        let now = now_unix_ms();
        let mut limiter = RateLimiterState::new(RateLimitConfig::default());
        for i in 0..5u64 {
            limiter.record_failure("peer-a", now + i);
        }
        auth.save(&limiter.snapshot())?;

        // A fresh process restores the table from disk: the same peer is
        // still locked well before the lockout's end (locked until
        // now + 30_004).
        let restored = RateLimiterState::restore(auth.load()?, RateLimitConfig::default());
        assert_eq!(restored.check("peer-a", now + 1_000), Err(29_004));
        // A stranger never had an entry.
        assert_eq!(restored.check("peer-b", now + 1_000), Ok(()));
        Ok(())
    }

    /// Ruling R-2A-12: an entry whose lockout expired and whose failure
    /// window closed is dropped before the state is serialized.
    #[test]
    fn an_expired_entry_is_pruned_before_the_state_is_persisted() -> Result<(), SettingsError> {
        let dir = tempdir().unwrap();
        let auth = AuthStateFile::open(dir.path())?;
        let now = now_unix_ms();
        let mut entries = BTreeMap::new();
        // Long dead: window (10 min) and lockout are both in the past.
        entries.insert(
            "dead".to_string(),
            FailureEntry {
                count: 5,
                first_unix_ms: now - 700_000,
                locked_until_unix_ms: now - 1,
            },
        );
        // Alive: locked into the future, inside its window.
        entries.insert(
            "live".to_string(),
            FailureEntry {
                count: 5,
                first_unix_ms: now,
                locked_until_unix_ms: now + 30_000,
            },
        );
        auth.save(&entries)?;
        let loaded = auth.load()?;
        assert!(!loaded.contains_key("dead"), "the dead entry was persisted");
        assert!(loaded.contains_key("live"), "the live entry was pruned");
        Ok(())
    }

    /// Ruling R-2A-13 (Task 3's review S1): the save prunes with the
    /// limiter's own configuration. With a window longer than the default's
    /// 10 minutes, a partial failure count whose window is still open under
    /// the real config must survive save → load — and still escalate into a
    /// lockout on the next failures. A live lockout survives either way
    /// (the retention keeps an unexpired `locked_until` regardless of the
    /// window); the default-window save is what would lose the count.
    #[test]
    fn a_custom_longer_window_keeps_the_partial_count_across_a_save() -> Result<(), SettingsError> {
        let dir = tempdir().unwrap();
        let auth = AuthStateFile::open(dir.path())?;
        // Real wall-clock time: the store prunes against the same clock.
        let now = now_unix_ms();
        // The custom assembly: the same attempts and lockouts, a 20-minute
        // window (twice the default's).
        let custom = RateLimitConfig {
            window: Duration::from_secs(20 * 60),
            ..RateLimitConfig::default()
        };
        let mut limiter = RateLimiterState::new(custom);
        // Three failures 11 minutes ago: outside the default window (which
        // would prune the count away), inside the custom one.
        let first = now - 11 * 60_000;
        for i in 0..3u64 {
            limiter.record_failure("attacker", first + i);
        }
        // A live lockout: the fifth failure of another peer, still locked.
        let locked_at = now - 1_000;
        for i in 0..5u64 {
            limiter.record_failure("locker", locked_at + i);
        }
        let snapshot = limiter.snapshot();
        assert_eq!(snapshot["attacker"].count, 3);
        assert_eq!(snapshot["locker"].locked_until_unix_ms, locked_at + 30_004);

        // Saved with the limiter's own configuration: both entries survive.
        auth.save_with_config(&snapshot, limiter.config())?;
        let loaded = auth.load()?;
        assert_eq!(
            loaded.get("attacker").map(|entry| entry.count),
            Some(3),
            "the partial count inside the custom window was pruned"
        );
        assert!(loaded.contains_key("locker"), "the live lockout was pruned");

        // The count still escalates after the round trip: the next two
        // failures reach the custom limiter's fifth and lock.
        let mut restored = RateLimiterState::restore(loaded, custom);
        assert_eq!(restored.record_failure("attacker", now), 0);
        assert_eq!(restored.record_failure("attacker", now + 1), 30_000);

        // The default-window save drops the same partial count (its window
        // closed 11 minutes ago against the default's 10) while keeping the
        // live lockout — the distinction the custom save exists for.
        let default_dir = tempdir().unwrap();
        let default_auth = AuthStateFile::open(default_dir.path())?;
        default_auth.save(&snapshot)?;
        let default_loaded = default_auth.load()?;
        assert!(
            !default_loaded.contains_key("attacker"),
            "the default-window save must prune the closed-window count"
        );
        assert!(default_loaded.contains_key("locker"));
        Ok(())
    }

    /// Ruling R-2A-12: the persisted state never exceeds 1024 entries; when
    /// the bound bites, the oldest live entries go first.
    #[test]
    fn the_persisted_state_never_exceeds_the_bound() -> Result<(), SettingsError> {
        let dir = tempdir().unwrap();
        let auth = AuthStateFile::open(dir.path())?;
        let now = now_unix_ms();
        let mut entries = BTreeMap::new();
        for i in 0..1_074u64 {
            entries.insert(
                format!("peer-{i:04}"),
                FailureEntry {
                    count: 5,
                    first_unix_ms: now + i, // peer-0000 is the oldest
                    locked_until_unix_ms: now + 60_000, // every one still live
                },
            );
        }
        auth.save(&entries)?;
        let loaded = auth.load()?;
        assert_eq!(loaded.len(), 1_024);
        // The fifty oldest went; the rest stayed.
        assert!(!loaded.contains_key("peer-0000"));
        assert!(!loaded.contains_key("peer-0049"));
        assert!(loaded.contains_key("peer-0050"));
        assert!(loaded.contains_key("peer-1073"));
        Ok(())
    }

    /// Ruling R-2A-12's order: expired entries are dropped first, so a
    /// table whose overhang is only dead entries loses none of the live
    /// ones.
    #[test]
    fn expired_entries_go_before_the_oldest_live_one() -> Result<(), SettingsError> {
        let dir = tempdir().unwrap();
        let auth = AuthStateFile::open(dir.path())?;
        let now = now_unix_ms();
        let mut entries = BTreeMap::new();
        for i in 0..10u64 {
            entries.insert(
                format!("dead-{i:02}"),
                FailureEntry {
                    count: 5,
                    first_unix_ms: now - 700_000,
                    locked_until_unix_ms: now - 1,
                },
            );
        }
        for i in 0..1_020u64 {
            entries.insert(
                format!("live-{i:04}"),
                FailureEntry {
                    count: 5,
                    first_unix_ms: now + i,
                    locked_until_unix_ms: now + 60_000,
                },
            );
        }
        assert_eq!(entries.len(), 1_030);
        auth.save(&entries)?;
        let loaded = auth.load()?;
        assert_eq!(loaded.len(), 1_020);
        assert!(loaded.keys().all(|key| key.starts_with("live-")));
        Ok(())
    }

    #[test]
    fn a_live_lockout_survives_an_unlocked_flood() -> Result<(), SettingsError> {
        let dir = tempdir().unwrap();
        let auth = AuthStateFile::open(dir.path())?;
        let now = now_unix_ms();
        let mut entries = BTreeMap::new();
        entries.insert(
            "locked-attacker".into(),
            FailureEntry {
                count: 5,
                first_unix_ms: now.saturating_sub(50_000),
                locked_until_unix_ms: now + 300_000,
            },
        );
        for i in 0..(AUTH_STATE_MAX_ENTRIES as u64 + 20) {
            entries.insert(
                format!("flood-{i:04}"),
                FailureEntry {
                    count: 1,
                    first_unix_ms: now.saturating_sub(1_000) + i,
                    locked_until_unix_ms: 0,
                },
            );
        }
        auth.save(&entries)?;
        let loaded = auth.load()?;
        assert!(
            loaded.contains_key("locked-attacker"),
            "an active lockout must never be evicted by newer unlocked entries"
        );
        Ok(())
    }

    #[test]
    fn legacy_settings_json_defaults_new_fields() -> Result<(), SettingsError> {
        let dir = tempdir().unwrap();
        let legacy_json = r#"{
            "server_url": "https://dir.example.com",
            "registration_code": "reg",
            "device_alias": "old-pc",
            "short_id": "293874622",
            "lan_discovery": true
        }"#;
        std::fs::write(dir.path().join("settings.json"), legacy_json).unwrap();
        let loaded = SettingsStore::open(dir.path())?.load()?;
        assert_eq!(loaded.allow_remote, Some(true));
        assert!(loaded.recent_devices.is_empty());
        assert!(loaded.overlay_show);
        assert_eq!(loaded.overlay_pos, None);
        assert!(loaded.auth_code);
        assert!(loaded.auth_prompt);
        assert!(!loaded.auth_dual);
        assert_eq!(loaded.account_prompt_only, None);
        Ok(())
    }

    #[test]
    fn record_recent_dedups_orders_newest_first_and_caps_at_six() {
        let mut settings = SettingsFile::default();
        for i in 1..=8u64 {
            settings.record_recent(RecentDevice {
                id: format!("100 000 00{i}"),
                name: format!("PC-{i}"),
                platform: "windows".into(),
                last_connected_unix_ms: i * 1_000,
            });
        }
        assert_eq!(settings.recent_devices.len(), MAX_RECENT_DEVICES);
        assert_eq!(settings.recent_devices[0].id, "100000008");
        assert_eq!(settings.recent_devices[5].id, "100000003");

        // Reconnecting an older device promotes it to index 0 without duplicating.
        settings.record_recent(RecentDevice {
            id: "100000005".into(),
            name: "PC-5-renamed".into(),
            platform: "windows".into(),
            last_connected_unix_ms: 99_000,
        });
        assert_eq!(settings.recent_devices.len(), MAX_RECENT_DEVICES);
        assert_eq!(settings.recent_devices[0].id, "100000005");
        assert_eq!(settings.recent_devices[0].name, "PC-5-renamed");
        assert_eq!(
            settings
                .recent_devices
                .iter()
                .filter(|d| d.id == "100000005")
                .count(),
            1
        );

        // Blank IDs are ignored.
        settings.record_recent(RecentDevice {
            id: "   ".into(),
            name: "blank".into(),
            platform: "windows".into(),
            last_connected_unix_ms: 100_000,
        });
        assert_eq!(settings.recent_devices.len(), MAX_RECENT_DEVICES);
    }

    #[test]
    fn parse_share_text_handles_tickets_ids_and_share_blocks() {
        // Tickets (standalone and embedded).
        assert_eq!(
            parse_share_text("  YQ1.abcDEF_123-456  "),
            Some(("YQ1.abcDEF_123-456".into(), None))
        );
        assert_eq!(
            parse_share_text("连接票据：YQ1.xyz789_01\n有效期10分钟"),
            Some(("YQ1.xyz789_01".into(), None))
        );

        // Standalone 9-digit IDs.
        assert_eq!(
            parse_share_text("123456789"),
            Some(("123456789".into(), None))
        );
        assert_eq!(
            parse_share_text("123 456 789"),
            Some(("123456789".into(), None))
        );
        assert_eq!(
            parse_share_text("123-456-789"),
            Some(("123456789".into(), None))
        );

        // Chinese multiline and inline share blocks.
        assert_eq!(
            parse_share_text("本设备ID：123 456 789\n本设备验证码：ABCD1234"),
            Some(("123456789".into(), Some("ABCD1234".into())))
        );
        assert_eq!(
            parse_share_text("ID：987 654 321，验证码：Xy98Zk12"),
            Some(("987654321".into(), Some("Xy98Zk12".into())))
        );
        assert_eq!(
            parse_share_text("验证码：Pass1234，本设备ID：111 222 333"),
            Some(("111222333".into(), Some("Pass1234".into())))
        );
        assert_eq!(
            parse_share_text("本设备ID：123 456 789\n本设备验证码："),
            Some(("123456789".into(), None))
        );

        // English share blocks.
        assert_eq!(
            parse_share_text("Device ID: 123 456 789\nCode: aB34cD56"),
            Some(("123456789".into(), Some("aB34cD56".into())))
        );
        assert_eq!(
            parse_share_text("ID: 555-666-777, Password: MySecret!"),
            Some(("555666777".into(), Some("MySecret!".into())))
        );

        // Unlabeled ID followed by labeled code.
        assert_eq!(
            parse_share_text("123 456 789\n验证码：QWER5678"),
            Some(("123456789".into(), Some("QWER5678".into())))
        );

        // Rejects non-matching inputs.
        assert_eq!(parse_share_text(""), None);
        assert_eq!(parse_share_text("hello world"), None);
        assert_eq!(parse_share_text("12345"), None);
        assert_eq!(parse_share_text("1234567890"), None);
        assert_eq!(parse_share_text("192.168.1.10"), None);
        assert_eq!(parse_share_text("YQ1."), None);

        // Hardened regressions: timestamps, 12-digit hyphenated runs,
        // multiline/leading/trailing-hyphen standalone IDs, snake_case labels,
        // short English words without colons, continuing scan on bad candidate,
        // and fixed passwords containing spaces & punctuation.
        assert_eq!(
            parse_share_text("[2026-12-23 1:30:00] error code: 500"),
            None
        );
        assert_eq!(parse_share_text("123-456-789-012"), None);
        assert_eq!(parse_share_text("123-456-789-012\nCode: 500"), None);
        assert_eq!(parse_share_text("-123-456-789"), None);
        assert_eq!(parse_share_text("123-456-789-"), None);
        assert_eq!(parse_share_text("123\n456\n789"), None);
        assert_eq!(parse_share_text("123 456\r\n789"), None);
        assert_eq!(parse_share_text("user_id: 123 456 789"), None);
        assert_eq!(parse_share_text("id 123 456 789"), None);
        assert_eq!(
            parse_share_text("ID: invalid-value\nID: 123 456 789\nCode:   \nCode: ABCD1234"),
            Some(("123456789".into(), Some("ABCD1234".into())))
        );
        assert_eq!(
            parse_share_text("本设备ID：123 456 789\n访问密码：my pass, with ! & spaces"),
            Some(("123456789".into(), Some("my pass, with ! & spaces".into())))
        );
        assert_eq!(
            parse_share_text("Password: my pass 123, Device ID: 123 456 789"),
            Some(("123456789".into(), Some("my pass 123".into())))
        );
    }

    #[test]
    fn trimming_over_cap_locked_entries_evicts_shortest_lockout_first() -> Result<(), SettingsError>
    {
        let dir = tempdir().unwrap();
        let auth = AuthStateFile::open(dir.path())?;
        let now = now_unix_ms();
        let mut entries = BTreeMap::new();
        // Oldest first_unix_ms, but longest lockout: must survive trimming.
        entries.insert(
            "long-lockout".into(),
            FailureEntry {
                count: 5,
                first_unix_ms: now.saturating_sub(100_000),
                locked_until_unix_ms: now + 600_000,
            },
        );
        for i in 0..(AUTH_STATE_MAX_ENTRIES as u64 + 5) {
            entries.insert(
                format!("short-{i:04}"),
                FailureEntry {
                    count: 5,
                    first_unix_ms: now + i,
                    locked_until_unix_ms: now + 30_000 + i,
                },
            );
        }
        auth.save(&entries)?;
        let loaded = auth.load()?;
        assert_eq!(loaded.len(), AUTH_STATE_MAX_ENTRIES);
        assert!(
            loaded.contains_key("long-lockout"),
            "longer lockout must survive when shorter lockouts are trimmed"
        );
        assert!(
            !loaded.contains_key("short-0000"),
            "shortest lockout must be evicted first"
        );
        Ok(())
    }

    #[test]
    fn terminal_and_wol_settings_helpers_and_legacy_defaults() -> Result<(), SettingsError> {
        let dir = tempdir().unwrap();
        // Legacy JSON lacking allow_terminal and wol_bindings defaults safely.
        std::fs::write(
            dir.path().join(SETTINGS_FILE),
            r#"{"server_url":"","registration_code":"","device_alias":"","short_id":null,"lan_discovery":true}"#,
        )?;
        let store = SettingsStore::open(dir.path())?;
        let loaded = store.load()?;
        assert!(loaded.allow_terminal);
        assert!(loaded.wol_bindings.is_empty());

        store.set_allow_terminal(false)?;
        assert!(!store.load()?.allow_terminal);

        let after_bind = store.upsert_wol_binding(
            "123 456 789",
            WolBinding {
                mac: "AA:BB:CC:DD:EE:FF".into(),
                broadcast: "192.168.1.255".into(),
                name: "Desk".into(),
            },
        )?;
        assert_eq!(after_bind.wol_bindings.len(), 1);
        assert!(after_bind.wol_bindings.contains_key("123456789"));

        let after_unbind = store.remove_wol_binding("123-456-789")?;
        assert!(after_unbind.wol_bindings.is_empty());
        assert!(after_unbind.keymap_presets.is_empty());
        assert!(after_unbind.active_keymap_id.is_empty());
        assert!(after_unbind.shortcut_macros.is_empty());
        assert!(after_unbind.port_forwards.is_empty());
        assert!(loaded.account_auto_trust);
        assert!(!loaded.account_require_password);
        Ok(())
    }

    #[test]
    fn account_session_and_peers_stores_roundtrip_and_clear() -> Result<(), SettingsError> {
        let dir = tempdir().unwrap();
        let sess_store = AccountSessionStore::open(dir.path())?;
        assert!(!sess_store.load()?.is_logged_in());

        let sess = AccountSessionFile {
            server_url: "http://127.0.0.1:8710".into(),
            username: "alice".into(),
            session_token: "super-secret-token-value".into(),
            expires_unix_ms: 9_999_999,
            device_bound: true,
        };
        assert!(!format!("{sess:?}").contains("super-secret-token-value"));
        sess_store.save(&sess)?;
        assert_eq!(sess_store.load()?, sess);
        sess_store.clear()?;
        assert!(!sess_store.load()?.is_logged_in());

        let peer = iroh::SecretKey::generate().public();
        let peers_store = AccountPeersStore::open(dir.path())?;
        let peers = AccountPeersFile {
            server_url: "http://127.0.0.1:8710".into(),
            username: "alice".into(),
            this_device_bound: true,
            updated_unix_ms: 1234,
            peer_endpoint_ids: vec![peer.to_string()],
        };
        peers_store.save(&peers)?;
        let loaded_peers = peers_store.load()?;
        assert!(loaded_peers.contains_peer(&peer));
        peers_store.clear()?;
        assert!(!peers_store.load()?.contains_peer(&peer));
        Ok(())
    }
}
