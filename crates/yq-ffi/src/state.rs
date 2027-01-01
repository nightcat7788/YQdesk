//! Shared application state snapshots and JSON payloads matching the frozen
//! Phase 1 C-ABI contract (`.agents/specs/20261224-flutter-multiplatform-phase1.md`).

use std::borrow::Cow;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use yq_core::discovery;
use yq_core::protocol::{DisplayEntry, FileEntry};
use yq_core::settings::CodeRefresh;
use yq_core::transport::controller::ConnectError;

/// Unsolicited exit notification, distinct from a reply to SetPrivacyMode.
pub(crate) const LOCAL_EXIT_PRIVACY_REASON: &str = "被控端按 Ctrl+Alt+P 退出了隐私屏";

/// Top-level JSON snapshot returned by `yq_ffi_get_state_json`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppStateSnapshot {
    pub device_name: String,
    pub local_lan_ip: String,
    pub device_id: String,
    pub device_code: String,
    pub device_health: String,
    pub allow_remote: bool,
    pub needs_access_setup: bool,
    pub being_controlled: bool,
    pub controlled_session: Option<ControlledSessionSnapshot>,
    pub controlled_transfers: Vec<TransferItemSnapshot>,
    pub ticket: String,
    pub auth_summary: String,
    pub footer_status: String,
    pub footer_online: bool,
    pub assist_hint: String,
    pub server_url: String,
    pub registration_code: String,
    pub lan_discovery: bool,
    pub direct_physical_nic: bool,
    /// `"auto" | "standard" | "gnb_first"`.
    pub network_route_mode: String,
    pub lan_scanning: bool,
    pub lan_devices: Vec<LanDeviceSnapshot>,
    pub discovery_status: String,
    pub network_status: String,
    pub network_status_kind: String,
    pub machine_alias: String,
    pub alias_status: String,
    pub overlay_show: bool,
    #[serde(default)]
    pub theme_mode: String,
    #[serde(default)]
    pub default_color_mode: String,
    #[serde(default)]
    pub default_target_fps: u16,
    #[serde(default)]
    pub default_gamepad_auto_enable: bool,
    pub prioritize_motion: bool,
    pub adaptive_text: bool,
    pub security: SecuritySnapshot,
    pub account: AccountSnapshot,
    pub devices: Vec<DeviceSnapshot>,
    pub recent_devices: Vec<RecentDeviceSnapshot>,
    pub wol_targets: Vec<WolTargetSnapshot>,
    pub prompt: Option<PromptSnapshot>,
    pub session: SessionSnapshot,
    pub service: ServiceSnapshot,
    pub vdd: VddSnapshot,
    pub share: ShareLinkSnapshot,
    pub port_forwards: Vec<PortForwardRuleSnapshot>,
    pub keymap_presets: Vec<KeymapPresetSnapshot>,
    pub active_keymap_id: String,
    pub shortcut_macros: Vec<ShortcutMacroSnapshot>,
    pub doctor: NetworkDoctorSnapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) connection_trace: Option<crate::connection_trace::ConnectionTrace>,
    pub ai_skill: AiSkillSnapshot,
    pub gnb: GnbSnapshot,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ControlledSessionSnapshot {
    pub peer_label: String,
    pub started_at_ms: u64,
    pub read_only: bool,
    pub same_account: bool,
}

impl AppStateSnapshot {
    pub(crate) fn clear_controlled(&mut self) {
        self.being_controlled = false;
        self.controlled_session = None;
        self.controlled_transfers.clear();
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GnbPeerSnapshot {
    pub node_id: u64,
    pub label: String,
    pub virtual_ip: String,
    pub direct: bool,
    pub latency_ms: u32,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GnbSnapshot {
    pub supported: bool,
    pub binary_found: bool,
    pub wintun_found: bool,
    pub enabled: bool,
    pub running: bool,
    pub busy: bool,
    pub service_managed: bool,
    pub mode: String,
    pub room_id: String,
    pub passcode_set: bool,
    pub custom_conf_dir: String,
    pub index_addr: String,
    pub local_node_id: u64,
    pub virtual_ip: String,
    pub direct_peer_count: u32,
    pub status_message: String,
    pub status_kind: String,
    pub peers: Vec<GnbPeerSnapshot>,
    // Share the private address bindings with exactly this runtime snapshot.
    // They must never leak through the public Flutter/JSON contract.
    #[serde(skip)]
    pub lease_peers: std::sync::Arc<[yq_core::gnb::GnbMeshPeer]>,
    /// Changes synchronously on resets, even when the new mesh reuses IPs.
    #[serde(default)]
    pub generation: u64,
}

impl Default for GnbSnapshot {
    fn default() -> Self {
        Self {
            supported: cfg!(any(windows, target_os = "macos")),
            binary_found: false,
            wintun_found: false,
            enabled: false,
            running: false,
            busy: false,
            service_managed: false,
            mode: "account".to_owned(),
            room_id: String::new(),
            passcode_set: false,
            custom_conf_dir: String::new(),
            index_addr: yq_core::gnb::DEFAULT_GNB_INDEX_ADDR.to_owned(),
            local_node_id: 0,
            virtual_ip: String::new(),
            direct_peer_count: 0,
            status_message: String::new(),
            status_kind: "none".to_owned(),
            peers: Vec::new(),
            lease_peers: Default::default(),
            generation: 0,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiSkillSnapshot {
    pub cli_found: bool,
    pub cli_path: String,
    pub installed_targets: Vec<String>,
    pub busy: bool,
    pub status_message: String,
    pub status_kind: String,
    pub last_audit_summary: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorItemSnapshot {
    pub id: String,
    pub label: String,
    pub status: String,
    pub latency_ms: u32,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkDoctorSnapshot {
    pub running: bool,
    pub grade: String,
    pub summary: String,
    pub advice: String,
    pub checked_unix_ms: u64,
    pub items: Vec<DoctorItemSnapshot>,
    #[serde(default)]
    pub tun_detected: bool,
    #[serde(default)]
    pub tun_summary: String,
    #[serde(default)]
    pub proxy_rules_snippet: String,
    #[serde(default)]
    pub router_ai_prompt: String,
}

fn default_localhost() -> String {
    "127.0.0.1".to_owned()
}

fn default_true() -> bool {
    true
}

fn default_binding_kind() -> String {
    "key".to_owned()
}

fn default_category() -> String {
    "自定义".to_owned()
}

fn default_half() -> f32 {
    0.5
}

fn default_binding_size() -> f32 {
    52.0
}

fn default_delay_ms() -> u32 {
    20
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortForwardRuleSnapshot {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub local_port: u16,
    #[serde(default)]
    pub bound_port: u16,
    #[serde(default = "default_localhost")]
    pub remote_host: String,
    #[serde(default)]
    pub remote_port: u16,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub active_conns: u32,
    #[serde(default)]
    pub tx_bytes: u64,
    #[serde(default)]
    pub rx_bytes: u64,
    #[serde(default)]
    pub error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeymapBindingSnapshot {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default = "default_binding_kind")]
    pub kind: String,
    #[serde(default, alias = "scan")]
    pub scancode: u16,
    #[serde(default)]
    pub extended: bool,
    #[serde(default)]
    pub mouse_button: u8,
    #[serde(default = "default_half")]
    pub x: f32,
    #[serde(default = "default_half")]
    pub y: f32,
    #[serde(default = "default_binding_size")]
    pub size: f32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeymapPresetSnapshot {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_category")]
    pub category: String,
    #[serde(default, alias = "isBuiltin")]
    pub builtin: bool,
    #[serde(default, alias = "items")]
    pub bindings: Vec<KeymapBindingSnapshot>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MacroStepSnapshot {
    #[serde(default, alias = "scan")]
    pub scancode: u16,
    #[serde(default)]
    pub extended: bool,
    #[serde(default = "default_true")]
    pub down: bool,
    #[serde(default = "default_delay_ms")]
    pub delay_ms: u32,
    #[serde(default)]
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutMacroSnapshot {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub steps: Vec<MacroStepSnapshot>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceSnapshot {
    pub supported: bool,
    pub installed: bool,
    pub running: bool,
    pub busy: bool,
    /// `"not_installed" | "stopped" | "starting" | "running" | "stopping" | "unsupported"`.
    pub state: String,
    pub active_desktop: String,
    pub console_session_id: u32,
    pub binary_found: bool,
    pub account_username: String,
    pub account_bound: bool,
    pub status_message: String,
    /// `"none" | "info" | "ok" | "error"`.
    pub status_kind: String,
}

impl Default for ServiceSnapshot {
    fn default() -> Self {
        #[cfg(windows)]
        let (supported, state) = (true, "not_installed".to_owned());
        #[cfg(not(windows))]
        let (supported, state) = (false, "unsupported".to_owned());
        Self {
            supported,
            installed: false,
            running: false,
            busy: false,
            state,
            active_desktop: String::new(),
            console_session_id: 0,
            binary_found: false,
            account_username: String::new(),
            account_bound: false,
            status_message: String::new(),
            status_kind: "none".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareLinkSnapshot {
    pub active: bool,
    pub busy: bool,
    pub share_id: String,
    pub share_url: String,
    pub expires_unix_ms: u64,
    pub status_message: String,
    /// `"none" | "info" | "ok" | "error"`.
    pub status_kind: String,
}

impl Default for ShareLinkSnapshot {
    fn default() -> Self {
        Self {
            active: false,
            busy: false,
            share_id: String::new(),
            share_url: String::new(),
            expires_unix_ms: 0,
            status_message: String::new(),
            status_kind: "none".to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VddSnapshot {
    pub supported: bool,
    pub installed: bool,
    #[serde(default)]
    pub ready: bool,
    #[serde(default)]
    pub busy: bool,
    pub backend: String,
    pub status_message: String,
}

impl Default for VddSnapshot {
    fn default() -> Self {
        #[cfg(windows)]
        {
            Self {
                supported: true,
                installed: false,
                ready: false,
                busy: false,
                backend: String::new(),
                status_message: "尚未检测虚拟显示器驱动".to_owned(),
            }
        }
        #[cfg(not(windows))]
        {
            Self {
                supported: false,
                installed: false,
                ready: false,
                busy: false,
                backend: String::new(),
                status_message: "当前平台暂不支持 Windows 虚拟显示器驱动".to_owned(),
            }
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountSnapshot {
    pub logged_in: bool,
    pub username: String,
    pub this_device_bound: bool,
    pub auto_trust_peers: bool,
    pub require_password: bool,
    pub peer_count: usize,
    pub busy: bool,
    pub status_message: String,
    /// `"none" | "info" | "ok" | "error"`.
    pub status_kind: String,
}

impl Default for AccountSnapshot {
    fn default() -> Self {
        Self {
            logged_in: false,
            username: String::new(),
            this_device_bound: false,
            auto_trust_peers: true,
            require_password: false,
            peer_count: 0,
            busy: false,
            status_message: String::new(),
            status_kind: "none".to_owned(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecuritySnapshot {
    pub auth_code: bool,
    pub auth_prompt: bool,
    pub auth_dual: bool,
    /// `0` = Never, `1` = Daily, `2` = AfterSession.
    pub refresh_mode: u8,
    pub allow_terminal: bool,
    pub account_auto_trust: bool,
    pub account_require_password: bool,
    pub account_prompt_only: bool,
    pub password_status: String,
    pub trusted_devices: Vec<TrustedDeviceSnapshot>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustedDeviceSnapshot {
    pub key: String,
    pub name: String,
    pub permission: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LanDeviceSnapshot {
    pub id: String,
    pub endpoint_id: String,
    pub short_id: String,
    pub name: String,
    pub platform: String,
    pub lan_addr: String,
    pub ip: String,
    pub account_bound: bool,
    pub last_seen_unix_ms: u64,
    #[serde(default)]
    pub gnb_ip: String,
    #[serde(default)]
    pub gnb_direct: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceSnapshot {
    pub id: String,
    pub name: String,
    pub alias: String,
    pub hostname: String,
    pub platform: String,
    pub online: bool,
    pub controlled: bool,
    pub is_self: bool,
    pub account_bound: bool,
    pub last_seen_unix_ms: u64,
    pub mac: String,
    pub broadcast: String,
    pub is_lan: bool,
    pub lan_addr: String,
    pub lan_target: String,
    pub tags: Vec<String>,
    pub health_summary: String,
    #[serde(default)]
    pub gnb_ip: String,
    #[serde(default)]
    pub gnb_direct: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentDeviceSnapshot {
    pub id: String,
    pub display_id: String,
    pub name: String,
    pub platform: String,
    pub online: bool,
    pub mac: String,
    pub broadcast: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WolTargetSnapshot {
    pub id: String,
    pub name: String,
    pub mac: String,
    pub broadcast: String,
    pub online: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PromptSnapshot {
    pub request_id: String,
    pub text: String,
    pub trust_offered: bool,
}

/// Local receipt, not a correlated response to a particular request.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayReport {
    pub seq: u64,
    /// Only a numbered follow request can set these. Legacy/manual reports
    /// never acknowledge an automatic resize, even at the same resolution.
    pub request_id: u64,
    pub accepted: bool,
    pub display_id: Option<u8>,
    pub width: u16,
    pub height: u16,
    pub message: String,
}

/// A complete sample in each HUD patch. Omitted timings are unknown, not zero.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameStats {
    pub network_seq: u64,
    pub video_seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_ack_rtt_ns: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_echo_ns: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_submit_age_ns: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub submit_interval_p95_ns: Option<u64>,
    pub submit_interval_samples: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_to_recv_p50_ns: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decode_p50_ns: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub render_p50_ns: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub glass_to_glass_p50_ns: Option<u64>,
    pub capture_to_recv_samples: u32,
    pub decode_samples: u32,
    pub render_samples: u32,
    pub glass_to_glass_samples: u32,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSnapshot {
    /// `"idle" | "connecting" | "connected" | "reconnecting" | "error"`.
    pub phase: String,
    pub peer_label: String,
    pub notice: String,
    pub error: String,
    pub read_only: bool,
    pub signal: String,
    pub session_time: String,
    pub hud_telemetry: String,
    pub frame_stats: FrameStats,
    pub display_report: DisplayReport,
    pub hud_relay: bool,
    /// Selected path: `"lan" | "gnb" | "p2p" | "self_relay" | "public_relay" | "unknown"`.
    /// An empty string is retained for idle/legacy snapshots.
    pub hud_path_kind: String,
    /// `true` when session is currently on Relay but background probe verified
    /// peer's OpenGNB `10.199.x.y` direct path is now reachable.
    pub hud_gnb_upgrade_ready: bool,
    /// Remote peer's OpenGNB virtual IP (`10.199.x.y`) when known, shown on HUD.
    #[serde(default)]
    pub hud_peer_gnb_ip: String,
    /// Local host's OpenGNB virtual IP (`10.199.x.y`) when enabled/running, shown on HUD.
    #[serde(default)]
    pub hud_local_gnb_ip: String,
    pub width: u32,
    pub height: u32,
    pub frame_seq: u64,
    pub clipboard_on: bool,
    pub audio_on: bool,
    pub remote_muted: bool,
    pub relative_mouse: bool,
    pub rtt_ms: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    /// `"smooth" | "hd" | "original"`.
    pub quality_tier: String,
    pub quality_supported: bool,
    pub privacy_mode: bool,
    pub privacy_supported: bool,
    /// Nonempty only for a negotiated desktop control grant. Changes on reconnect.
    pub power_session_id: String,
    pub file_supported: bool,
    pub file_transfer: FileTransferSnapshot,
    pub headless_terminal: bool,
    pub headless_files: bool,
    /// `"pointer" | "direct"`.
    pub touch_mode: String,
    pub mac_key_swap: bool,
    pub terminal_supported: bool,
    pub terminal: TerminalSnapshot,
    pub displays: Vec<DisplaySnapshot>,
    pub pin_alert: Option<PinAlertSnapshot>,
    /// `"yuv420" | "yuv444"`.
    pub color_mode: String,
    pub color_supported: bool,
    /// `0 | 60 | 120 | 144`.
    pub target_fps: u16,
    pub high_fps_supported: bool,
    pub gamepad_enabled: bool,
    pub gamepad_supported: bool,
    /// `"" | "vigem" | "fallback"`.
    pub gamepad_backend: String,
    pub port_forward_supported: bool,
    pub clipboard_sync: ClipboardSyncSnapshot,
    /// `"default" | "text" | "pointer" | "wait" | "progress" | "crosshair" | "nwse" | "nesw" | "ew" | "ns" | "move" | "not_allowed" | "help" | "hidden"`.
    pub cursor_shape: String,
    pub remote_cursor_locked: bool,
    /// `"off" | "match" | "extend"`.
    pub virtual_display_mode: String,
    pub virtual_display_supported: bool,
    pub virtual_display_follow_supported: bool,
    pub remote_vdd_ready: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardSyncSnapshot {
    /// `"idle" | "confirm" | "virtual_ready" | "syncing" | "ready" | "error"`.
    pub phase: String,
    /// `"none" | "remote_to_local" | "local_to_remote"`.
    pub direction: String,
    /// `"none" | "files" | "image"`.
    pub kind: String,
    pub batch_id: u64,
    #[serde(default)]
    pub transfer_ids: Vec<String>,
    pub file_count: u32,
    pub done_count: u32,
    pub total_bytes: u64,
    pub transferred_bytes: u64,
    pub message: String,
    pub primary_path: String,
    #[serde(default)]
    pub can_pull_resumable: bool,
    #[serde(default)]
    pub truncated: bool,
}

impl Default for ClipboardSyncSnapshot {
    fn default() -> Self {
        Self {
            phase: "idle".to_owned(),
            direction: "none".to_owned(),
            kind: "none".to_owned(),
            batch_id: 0,
            transfer_ids: Vec::new(),
            file_count: 0,
            done_count: 0,
            total_bytes: 0,
            transferred_bytes: 0,
            message: String::new(),
            primary_path: String::new(),
            can_pull_resumable: false,
            truncated: false,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalSnapshot {
    /// `"closed" | "opening" | "open" | "exited" | "error"`.
    pub phase: String,
    pub term_id: u32,
    pub shell: String,
    // A HUD tick or directory refresh can fork the snapshot while a reader
    // serializes it. Copy the scrollback only when its text actually changes.
    #[serde(serialize_with = "str::serialize")]
    pub output: Arc<String>,
    pub output_seq: u64,
    pub exit_code: i32,
    pub error: String,
}

impl Default for TerminalSnapshot {
    fn default() -> Self {
        Self {
            phase: "closed".to_owned(),
            term_id: 0,
            shell: String::new(),
            output: Arc::default(),
            output_seq: 0,
            exit_code: 0,
            error: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileTransferSnapshot {
    pub receive_dir: String,
    pub local_path: String,
    pub local_can_back: bool,
    pub local_error: String,
    pub local_entries: DirectoryEntries,
    pub remote_path: String,
    pub remote_can_back: bool,
    pub remote_error: String,
    pub remote_loading: bool,
    pub remote_entries: DirectoryEntries,
    pub transfers: TransferRows,
}

/// A full state read can overlap many HUD/terminal updates. Share immutable
/// transfers like directory entries rather than cloning every path, status
/// and error string on unrelated writes. Idle clients allocate no list.
#[derive(Clone, Debug, Default)]
pub struct TransferRows(Option<Arc<Vec<TransferItemSnapshot>>>);

impl TransferRows {
    pub fn clear(&mut self) {
        self.0 = None;
    }

    fn replace(&mut self, rows: Vec<TransferItemSnapshot>) {
        if rows.is_empty() {
            self.clear();
        } else if let Some(current) = self.0.as_mut().and_then(Arc::get_mut) {
            *current = rows;
        } else {
            self.0 = Some(Arc::new(rows));
        }
    }
}

impl Deref for TransferRows {
    type Target = [TransferItemSnapshot];

    fn deref(&self) -> &Self::Target {
        self.0.as_deref().map_or(&[], Vec::as_slice)
    }
}

impl IntoIterator for TransferRows {
    type Item = TransferItemSnapshot;
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.0
            .map(Arc::unwrap_or_clone)
            .unwrap_or_default()
            .into_iter()
    }
}

impl Serialize for TransferRows {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.deref().serialize(serializer)
    }
}

/// An immutable listing can outlive many transfers and HUD updates. Keep
/// each file name and the common path prefix once, even across revisions.
#[derive(Clone, Debug, Default)]
pub struct DirectoryEntries {
    prefix: Arc<str>,
    rows: Arc<[FileEntry]>,
}

impl DirectoryEntries {
    pub fn new(base: &str, entries: Vec<FileEntry>) -> Self {
        if entries.is_empty() {
            return Self::default();
        }
        Self {
            prefix: crate::file_host::join_peer_path(base, "").into(),
            rows: entries.into(),
        }
    }
}

impl Deref for DirectoryEntries {
    type Target = [FileEntry];

    fn deref(&self) -> &Self::Target {
        &self.rows
    }
}

impl Serialize for DirectoryEntries {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // serde_json streams the two parts into the escaped JSON string
        // without allocating a concatenated path for each entry.
        struct PathParts<'a>(&'a str, &'a str);
        impl Serialize for PathParts<'_> {
            fn serialize<T: serde::Serializer>(&self, serializer: T) -> Result<T::Ok, T::Error> {
                serializer.collect_str(&format_args!("{}{}", self.0, self.1))
            }
        }

        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Row<'a> {
            name: &'a str,
            path: PathParts<'a>,
            is_dir: bool,
            size: u64,
            modified_ms: u64,
        }
        serializer.collect_seq(self.rows.iter().map(|entry| Row {
            name: &entry.name,
            path: PathParts(&self.prefix, &entry.name),
            is_dir: entry.is_dir,
            size: entry.size,
            modified_ms: entry.modified_ms,
        }))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferItemSnapshot {
    pub id: String,
    pub name: String,
    /// `"send" | "recv"`.
    pub direction: String,
    /// `"waiting" | "transferring" | "paused" | "done" | "failed"`.
    pub state: String,
    pub state_label: String,
    pub size: u64,
    pub done_bytes: u64,
    pub progress: f32,
    pub local_path: String,
    pub error: String,
    pub can_cancel: bool,
    pub can_open_folder: bool,
    pub can_pause: bool,
    pub can_resume: bool,
    pub can_retry: bool,
    pub is_folder: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplaySnapshot {
    pub id: u8,
    pub name: String,
    pub width: u16,
    pub height: u16,
    pub scale_permille: u16,
    pub primary: bool,
    pub active: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PinAlertSnapshot {
    pub peer_id: String,
    pub expected_key: String,
    pub actual_key: String,
}

impl Default for SessionSnapshot {
    fn default() -> Self {
        Self {
            phase: "idle".to_owned(),
            peer_label: String::new(),
            notice: String::new(),
            error: String::new(),
            read_only: false,
            signal: String::new(),
            session_time: "00:00:00".to_owned(),
            hud_telemetry: String::new(),
            frame_stats: FrameStats::default(),
            display_report: DisplayReport::default(),
            hud_relay: false,
            hud_path_kind: String::new(),
            hud_gnb_upgrade_ready: false,
            hud_peer_gnb_ip: String::new(),
            hud_local_gnb_ip: String::new(),
            width: 0,
            height: 0,
            frame_seq: 0,
            clipboard_on: false,
            audio_on: false,
            remote_muted: false,
            relative_mouse: false,
            rtt_ms: 0,
            fps: 0,
            bitrate_kbps: 0,
            quality_tier: "hd".to_owned(),
            quality_supported: false,
            privacy_mode: false,
            privacy_supported: false,
            power_session_id: String::new(),
            file_supported: false,
            file_transfer: FileTransferSnapshot::default(),
            headless_terminal: false,
            headless_files: false,
            touch_mode: "pointer".to_owned(),
            mac_key_swap: false,
            terminal_supported: false,
            terminal: TerminalSnapshot::default(),
            displays: Vec::new(),
            pin_alert: None,
            color_mode: "yuv420".to_owned(),
            color_supported: false,
            target_fps: 0,
            high_fps_supported: false,
            gamepad_enabled: false,
            gamepad_supported: false,
            gamepad_backend: String::new(),
            port_forward_supported: false,
            clipboard_sync: ClipboardSyncSnapshot::default(),
            cursor_shape: "default".to_owned(),
            remote_cursor_locked: false,
            virtual_display_mode: "off".to_owned(),
            virtual_display_supported: false,
            virtual_display_follow_supported: false,
            remote_vdd_ready: false,
        }
    }
}

impl Default for SecuritySnapshot {
    fn default() -> Self {
        Self {
            auth_code: true,
            auth_prompt: true,
            auth_dual: false,
            refresh_mode: refresh_to_mode(CodeRefresh::default()),
            allow_terminal: true,
            account_auto_trust: true,
            account_require_password: false,
            account_prompt_only: false,
            password_status: String::new(),
            trusted_devices: Vec::new(),
        }
    }
}

impl Default for AppStateSnapshot {
    fn default() -> Self {
        let host = local_host_name();
        let security = SecuritySnapshot::default();
        let auth_summary = format_auth_summary(
            security.auth_code,
            security.auth_prompt,
            security.auth_dual,
            mode_to_refresh(security.refresh_mode),
        );
        Self {
            device_name: host,
            local_lan_ip: String::new(),
            device_id: String::new(),
            device_code: String::new(),
            device_health: crate::service_ipc::collect_local_health(),
            allow_remote: false,
            needs_access_setup: false,
            being_controlled: false,
            controlled_session: None,
            controlled_transfers: Vec::new(),
            ticket: String::new(),
            auth_summary,
            footer_status: "未连接目录服务器".to_owned(),
            footer_online: false,
            assist_hint: String::new(),
            server_url: String::new(),
            registration_code: String::new(),
            lan_discovery: true,
            direct_physical_nic: false,
            network_route_mode: yq_core::settings::ROUTE_MODE_AUTO.to_owned(),
            lan_scanning: false,
            lan_devices: Vec::new(),
            discovery_status: String::new(),
            network_status: String::new(),
            network_status_kind: "info".to_owned(),
            machine_alias: String::new(),
            alias_status: String::new(),
            overlay_show: true,
            theme_mode: String::new(),
            default_color_mode: "yuv420".to_owned(),
            default_target_fps: 60,
            default_gamepad_auto_enable: false,
            prioritize_motion: false,
            adaptive_text: false,
            security,
            account: AccountSnapshot::default(),
            devices: Vec::new(),
            recent_devices: Vec::new(),
            wol_targets: Vec::new(),
            prompt: None,
            session: SessionSnapshot::default(),
            service: ServiceSnapshot::default(),
            vdd: VddSnapshot::default(),
            share: ShareLinkSnapshot::default(),
            port_forwards: Vec::new(),
            keymap_presets: Vec::new(),
            active_keymap_id: String::new(),
            shortcut_macros: Vec::new(),
            doctor: NetworkDoctorSnapshot::default(),
            connection_trace: None,
            ai_skill: AiSkillSnapshot::default(),
            gnb: GnbSnapshot::default(),
        }
    }
}

// Only fields written by the 5 Hz statistics tick are included here. A
// device list, file directory, permission or phase change forces a full read.
#[derive(Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct HudPatch<'a> {
    signal: Cow<'a, str>,
    session_time: Cow<'a, str>,
    hud_telemetry: Cow<'a, str>,
    frame_stats: FrameStats,
    hud_relay: bool,
    hud_path_kind: Cow<'a, str>,
    hud_gnb_upgrade_ready: bool,
    hud_peer_gnb_ip: Cow<'a, str>,
    hud_local_gnb_ip: Cow<'a, str>,
    width: u32,
    height: u32,
    frame_seq: u64,
    rtt_ms: u32,
    fps: u32,
    bitrate_kbps: u32,
    notice: Cow<'a, str>,
}

#[derive(Serialize)]
struct HudUpdate<'a> {
    hud: HudPatch<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transfers: Option<&'a [TransferItemSnapshot]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    terminal: Option<TerminalPatch<'a>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum UiFormat {
    Hud,
    Transfers,
    Terminal,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TerminalPatch<'a> {
    term_id: u32,
    base_seq: u64,
    output_seq: u64,
    drop_utf16: usize,
    append: &'a str,
}

// Only count bytes added since the last v3 read. The text itself lives once
// in the scrollback. An old reader or a completely overwritten tail resyncs.
#[derive(Default, Clone, Copy)]
struct TerminalCursor {
    base_revision: u64,
    base_seq: u64,
    last_append: u64,
    added_bytes: usize,
    drop_utf16: usize,
}

impl TerminalCursor {
    fn patch(self, last: u64, term: &TerminalSnapshot) -> Option<TerminalPatch<'_>> {
        if last != self.base_revision || term.output_seq <= self.base_seq {
            return None;
        }
        let start = term.output.len().checked_sub(self.added_bytes)?;
        Some(TerminalPatch {
            term_id: term.term_id,
            base_seq: self.base_seq,
            output_seq: term.output_seq,
            drop_utf16: self.drop_utf16,
            append: term.output.get(start..)?,
        })
    }
}

#[derive(Default)]
struct PublishedState {
    // Readers can serialize after unlocking. A writer copies only when a
    // reader still holds this particular generation.
    snapshot: Arc<AppStateSnapshot>,
    terminal: TerminalCursor,
}

impl<'a> HudPatch<'a> {
    fn capture<'s>(s: &'s SessionSnapshot, text: impl Fn(&'s str) -> Cow<'a, str>) -> Self {
        Self {
            signal: text(&s.signal),
            session_time: text(&s.session_time),
            hud_telemetry: text(&s.hud_telemetry),
            frame_stats: s.frame_stats,
            hud_relay: s.hud_relay,
            hud_path_kind: text(&s.hud_path_kind),
            hud_gnb_upgrade_ready: s.hud_gnb_upgrade_ready,
            hud_peer_gnb_ip: text(&s.hud_peer_gnb_ip),
            hud_local_gnb_ip: text(&s.hud_local_gnb_ip),
            width: s.width,
            height: s.height,
            frame_seq: s.frame_seq,
            rtt_ms: s.rtt_ms,
            fps: s.fps,
            bitrate_kbps: s.bitrate_kbps,
            notice: text(&s.notice),
        }
    }
}

/// Thread-safe holder for [`AppStateSnapshot`] with a monotonic revision
/// counter so [`AppState::snapshot_since`] can short-circuit unchanged polls
/// with zero clone or JSON allocation.
pub struct AppState {
    inner: Mutex<PublishedState>,
    revision: AtomicU64,
    last_full_revision: AtomicU64,
    last_transfers_revision: AtomicU64,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            inner: Mutex::new(PublishedState::default()),
            revision: AtomicU64::new(1),
            last_full_revision: AtomicU64::new(1),
            last_transfers_revision: AtomicU64::new(0),
        }
    }
}

/// Guard returned by [`AppState::lock`]: read-only [`Deref`] access leaves the
/// revision untouched, whereas any [`DerefMut`] mutation bumps `revision`
/// strictly before the underlying mutex unlocks.
pub struct AppStateGuard<'a> {
    guard: MutexGuard<'a, PublishedState>,
    revision: &'a AtomicU64,
    last_full_revision: &'a AtomicU64,
    mutated: bool,
}

impl Deref for AppStateGuard<'_> {
    type Target = AppStateSnapshot;

    fn deref(&self) -> &Self::Target {
        &self.guard.snapshot
    }
}

impl DerefMut for AppStateGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.mutated = true;
        Arc::make_mut(&mut self.guard.snapshot)
    }
}

impl Drop for AppStateGuard<'_> {
    fn drop(&mut self) {
        if self.mutated {
            let next = self.revision.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
            self.last_full_revision.store(next, Ordering::Release);
        }
    }
}

impl AppState {
    pub fn lock(&self) -> AppStateGuard<'_> {
        AppStateGuard {
            guard: self.inner.lock().unwrap_or_else(PoisonError::into_inner),
            revision: &self.revision,
            last_full_revision: &self.last_full_revision,
            mutated: false,
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn snapshot(&self) -> AppStateSnapshot {
        self.lock().clone()
    }

    /// Used by read-only diagnostics. Never hold the state lock during I/O.
    pub(crate) fn shared_snapshot(&self) -> Arc<AppStateSnapshot> {
        Arc::clone(&self.lock().guard.snapshot)
    }

    /// Returns `(current_revision, None)` when `last_revision != 0` matches the
    /// current revision, avoiding cloning or serializing unchanged state.
    pub fn snapshot_since(&self, last_revision: u64) -> (u64, Option<Arc<AppStateSnapshot>>) {
        if last_revision != 0 && self.revision() == last_revision {
            return (last_revision, None);
        }
        let guard = self.lock();
        (self.revision(), Some(Arc::clone(&guard.guard.snapshot)))
    }

    pub fn update(&self, f: impl FnOnce(&mut AppStateSnapshot)) {
        f(&mut self.lock());
    }

    /// Only for statistics fields covered by HudPatch. Non-HUD writes must
    /// use update() or the mutable guard so a delayed poll cannot miss them.
    pub(crate) fn update_hud(&self, f: impl FnOnce(&mut AppStateSnapshot)) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        // Compare exactly the fields we publish. Even a legacy client can
        // skip the full state when a statistics tick repeated its last sample.
        let before = HudPatch::capture(&guard.snapshot.session, |s| Cow::Owned(s.to_owned()));
        f(Arc::make_mut(&mut guard.snapshot));
        if before != HudPatch::capture(&guard.snapshot.session, Cow::Borrowed) {
            self.revision.fetch_add(1, Ordering::AcqRel);
        }
    }

    pub(crate) fn append_terminal(&self, id: u32, text: &str) {
        use crate::terminal_host::{TERMINAL_BUFFER_MAX_BYTES, append_terminal_output};
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let term = &guard.snapshot.session.terminal;
        if id == 0 || id != term.term_id || !matches!(term.phase.as_str(), "open" | "opening") {
            return;
        }
        let term = &mut Arc::make_mut(&mut guard.snapshot).session.terminal;
        let removed = append_terminal_output(
            Arc::make_mut(&mut term.output),
            text,
            TERMINAL_BUFFER_MAX_BYTES,
        );
        term.output_seq = term.output_seq.wrapping_add(1);
        let cursor = &mut guard.terminal;
        cursor.added_bytes = cursor.added_bytes.saturating_add(text.len());
        cursor.drop_utf16 = cursor.drop_utf16.saturating_add(removed);
        cursor.last_append = self.revision.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    }

    /// A periodic reconciliation with the same rows must not invalidate the UI.
    pub(crate) fn publish_transfers(&self, rows: Vec<TransferItemSnapshot>) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.snapshot.session.file_transfer.transfers.deref() == rows.as_slice() {
            return;
        }
        Arc::make_mut(&mut guard.snapshot)
            .session
            .file_transfer
            .transfers
            .replace(rows);
        let next = self.revision.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        self.last_transfers_revision.store(next, Ordering::Release);
    }

    pub(crate) fn ui_json_since(&self, last: u64) -> (u64, Option<String>) {
        self.poll_ui(last, UiFormat::Hud)
    }

    pub(crate) fn poll_ui(&self, last: u64, format: UiFormat) -> (u64, Option<String>) {
        if last != 0 && last == self.revision() {
            return (last, None);
        }
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let current = self.revision();
        let transfers_changed = last < self.last_transfers_revision.load(Ordering::Acquire);
        let cursor = guard.terminal;
        if format == UiFormat::Terminal {
            guard.terminal = TerminalCursor {
                base_revision: current,
                base_seq: guard.snapshot.session.terminal.output_seq,
                last_append: cursor.last_append,
                ..TerminalCursor::default()
            };
        }
        let can_patch = last != 0
            && last < current
            && last >= self.last_full_revision.load(Ordering::Acquire)
            && (!transfers_changed || format != UiFormat::Hud);
        let snapshot = Arc::clone(&guard.snapshot);
        drop(guard);
        let terminal_changed = last < cursor.last_append;
        let terminal = if terminal_changed && format == UiFormat::Terminal {
            cursor.patch(last, &snapshot.session.terminal)
        } else {
            None
        };
        if can_patch && (!terminal_changed || terminal.is_some()) {
            let update = HudUpdate {
                hud: HudPatch::capture(&snapshot.session, Cow::Borrowed),
                // A full row list (including []) lets a slow poll skip revisions.
                transfers: transfers_changed.then_some(&snapshot.session.file_transfer.transfers),
                terminal,
            };
            if let Ok(json) = serde_json::to_string(&update) {
                return (current, Some(json));
            }
        }
        (
            current,
            Some(serde_json::to_string(snapshot.as_ref()).unwrap_or_else(|_| "{}".into())),
        )
    }
}

/// Standard JSON response returned by `yq_ffi_dispatch_json`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DispatchResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl DispatchResponse {
    pub fn ok() -> Self {
        Self {
            ok: true,
            message: None,
        }
    }

    pub fn ok_msg(message: impl Into<String>) -> Self {
        Self {
            ok: true,
            message: Some(message.into()),
        }
    }

    pub fn err(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            message: Some(message.into()),
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self)
            .unwrap_or_else(|_| "{\"ok\":false,\"message\":\"serialize error\"}".to_owned())
    }
}

/// Specialized response for `parse_share_text`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShareTextResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_ticket: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Specialized response for `generate_password`.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratePasswordResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

pub fn refresh_to_mode(refresh: CodeRefresh) -> u8 {
    match refresh {
        CodeRefresh::Never => 0,
        CodeRefresh::Daily => 1,
        CodeRefresh::AfterSession => 2,
    }
}

pub fn mode_to_refresh(mode: u8) -> CodeRefresh {
    match mode {
        0 => CodeRefresh::Never,
        1 => CodeRefresh::Daily,
        _ => CodeRefresh::AfterSession,
    }
}

pub fn format_auth_summary(code: bool, prompt: bool, dual: bool, refresh: CodeRefresh) -> String {
    let mode = if dual {
        "双重验证"
    } else if code && prompt {
        "验证码 / 询问"
    } else if code {
        "验证码连接"
    } else if prompt {
        "免密询问"
    } else {
        "仅可信设备"
    };
    let refresh_label = match refresh {
        CodeRefresh::Never => "永不自动刷新",
        CodeRefresh::Daily => "每日刷新",
        CodeRefresh::AfterSession => "每次远控结束刷新",
    };
    format!("{mode} · {refresh_label}")
}

/// Formats a 9-digit short ID into 3-digit groups separated by thin spaces
/// (`U+2009`); leaves non-9-digit strings untouched.
pub fn group_thin_id(raw: &str) -> String {
    let digits = raw.len() == 9 && raw.bytes().all(|b| b.is_ascii_digit());
    if !digits {
        return raw.to_owned();
    }
    let bytes = raw.as_bytes();
    let mut grouped = String::with_capacity(raw.len() + 2 * '\u{2009}'.len_utf8());
    for (idx, chunk) in bytes.as_chunks::<3>().0.iter().enumerate() {
        if idx > 0 {
            grouped.push('\u{2009}');
        }
        grouped.push_str(std::str::from_utf8(chunk).unwrap_or(""));
    }
    grouped
}

/// Replaces Unicode thin/non-breaking spaces (`U+2009`, `U+00A0`) with ASCII
/// spaces so share text copied from Slint desktop parses cleanly through
/// `yq_core::settings::parse_share_text`.
pub fn normalize_share_whitespace(raw: &str) -> String {
    raw.chars()
        .map(|c| match c {
            '\u{2009}' | '\u{00A0}' => ' ',
            other => other,
        })
        .collect()
}

/// Strips spaces, thin spaces, and hyphens from a 9-digit short ID.
pub fn normalize_short_id(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped: String = trimmed
        .chars()
        .filter(|&c| !matches!(c, ' ' | '\t' | '-' | '\u{2009}' | '\u{00A0}'))
        .collect();
    if stripped.len() == 9 && stripped.bytes().all(|b| b.is_ascii_digit()) {
        stripped
    } else {
        trimmed.to_owned()
    }
}

fn non_empty_trimmed(raw: impl AsRef<str>) -> Option<String> {
    let trimmed = raw.as_ref().trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

fn default_platform_device_name(platform: &str) -> &'static str {
    match platform {
        "macos" | "macos-desktop" => "Mac",
        "windows" => "Windows-PC",
        "linux" => "Linux-PC",
        "android" => "Android",
        "ios" => "iOS",
        _ => "YQdesk-Device",
    }
}

pub fn local_host_name() -> String {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("/usr/sbin/scutil")
            .args(["--get", "ComputerName"])
            .output()
            && out.status.success()
            && let Some(name) = non_empty_trimmed(String::from_utf8_lossy(&out.stdout))
        {
            return name;
        }
        if let Ok(out) = std::process::Command::new("/bin/hostname")
            .arg("-s")
            .output()
            && out.status.success()
            && let Some(name) = non_empty_trimmed(String::from_utf8_lossy(&out.stdout))
        {
            return name;
        }
    }
    #[cfg(target_os = "linux")]
    {
        for path in ["/etc/hostname", "/proc/sys/kernel/hostname"] {
            if let Ok(raw) = std::fs::read_to_string(path)
                && let Some(name) = non_empty_trimmed(raw)
            {
                return name;
            }
        }
    }
    if let Ok(v) = std::env::var("COMPUTERNAME")
        && let Some(name) = non_empty_trimmed(v)
    {
        return name;
    }
    if let Ok(v) = std::env::var("HOSTNAME")
        && let Some(name) = non_empty_trimmed(v)
    {
        return name.trim_end_matches(".local").to_owned();
    }
    default_platform_device_name(current_platform()).to_owned()
}

/// Discovery and directory registration share a 16-byte platform field.
/// Distinguish desktop-capable builds from the earlier files/PTY-only Mac.
/// Authorization is negotiated separately for each connection.
pub fn current_platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos-desktop"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "android") {
        "android"
    } else if cfg!(target_os = "ios") {
        "ios"
    } else {
        "unknown"
    }
}

pub fn short_id(id: &iroh::EndpointId) -> String {
    let full = id.to_string();
    if full.len() >= 12 {
        format!("{}…{}", &full[..8], &full[full.len() - 4..])
    } else {
        full
    }
}

pub fn unix_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    Ticket,
    ShortId,
    LanDirect,
    LanAddress,
    Invalid,
}

pub fn classify_target(partner_id: &str) -> TargetKind {
    let trimmed = partner_id.trim();
    if trimmed.starts_with("YQ1.") {
        TargetKind::Ticket
    } else if let Some(rest) = trimmed.strip_prefix("lan:") {
        if discovery::id_from_txt(rest.trim()).is_some() {
            TargetKind::LanDirect
        } else {
            TargetKind::Invalid
        }
    } else {
        let normalized = normalize_short_id(trimmed);
        if normalized.len() == 9 && normalized.bytes().all(|b| b.is_ascii_digit()) {
            TargetKind::ShortId
        } else if !trimmed.is_empty()
            && (trimmed.contains('.') || discovery::is_ipv6_literal(trimmed))
        {
            TargetKind::LanAddress
        } else {
            TargetKind::Invalid
        }
    }
}

pub fn signal_for(rtt_ms: Option<f64>, lost_fraction: Option<f32>) -> &'static str {
    match (rtt_ms, lost_fraction) {
        (Some(rtt), Some(lost)) if rtt < 50.0 && lost < 0.01 => "good",
        (Some(rtt), Some(lost)) if rtt < 150.0 && lost < 0.05 => "fair",
        (Some(_), Some(_)) => "poor",
        _ => "",
    }
}

pub fn format_elapsed(start_ns: u64, now_ns: u64) -> String {
    let secs = now_ns.saturating_sub(start_ns) / 1_000_000_000;
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3600,
        (secs / 60) % 60,
        secs % 60
    )
}

pub fn friendly_connect_error(err: &ConnectError) -> String {
    match err {
        ConnectError::Expired => "连接票据已过期，请重新获取".to_owned(),
        ConnectError::Rejected(
            yq_core::protocol::RejectReason::Unauthorized
            | yq_core::protocol::RejectReason::BadToken,
        ) => "授权未通过，请核对凭据并确认对方允许连接".to_owned(),
        ConnectError::Rejected(yq_core::protocol::RejectReason::NoCommonCodec) => {
            "双方没有兼容的视频编解码器，请检查客户端和显卡驱动".to_owned()
        }
        ConnectError::Busy => "对方当前正忙或未开启允许远程协助".to_owned(),
        ConnectError::PasswordRequired => "对方需要验证码或访问密码，请填写后再试".to_owned(),
        ConnectError::AuthorizeTimeout => "对方长时间未响应授权请求".to_owned(),
        ConnectError::IdentityChanged { .. } => {
            "对方设备公钥已变更且未被信任，已中止连接".to_owned()
        }
        ConnectError::Timeout => "连接超时，请检查网络或服务器状态".to_owned(),
        ConnectError::Transport(reason)
            if reason.starts_with("未发现同一局域网") || reason.starts_with("局域网直连失败") =>
        {
            reason.clone()
        }
        other => format!("连接失败：{other}"),
    }
}

pub fn map_displays(entries: &[DisplayEntry], active_id: u8) -> Vec<DisplaySnapshot> {
    entries
        .iter()
        .enumerate()
        .map(|(idx, d)| {
            let id = d.info.display_id;
            let name = if d.name.trim().is_empty() {
                format!("显示屏 {}", u16::from(id) + 1)
            } else {
                d.name.clone()
            };
            DisplaySnapshot {
                id,
                name,
                width: d.info.width,
                height: d.info.height,
                scale_permille: d.scale_permille,
                primary: (d.x == 0 && d.y == 0) || idx == 0,
                active: id == active_id,
            }
        })
        .collect()
}

#[cfg(test)]
mod revision_tests {
    use super::*;
    use crate::terminal_host::{ControllerTerminalState, TERMINAL_BUFFER_MAX_BYTES};

    #[test]
    fn display_snapshot_keeps_each_monitors_dpi_and_physical_pixels() {
        let entries = [1000, 1500].map(|scale| {
            DisplayEntry::new(
                yq_core::protocol::DisplayInfo {
                    display_id: if scale == 1000 { 4 } else { 7 },
                    width: 3840,
                    height: 2160,
                },
                String::new(),
                if scale == 1000 { 0 } else { 3840 },
                0,
                60_000,
                scale,
            )
        });
        let displays = serde_json::to_value(map_displays(&entries, 7)).unwrap();
        assert_eq!(displays[0]["scalePermille"], 1000);
        assert_eq!(displays[1]["scalePermille"], 1500);
        assert_eq!(displays[1]["active"], true);
        assert_eq!(displays[1]["width"], 3840);
    }

    fn sample_entries(n: usize) -> Vec<FileEntry> {
        (0..n)
            .map(|i| FileEntry {
                name: format!("item-{i}.bin"),
                is_dir: false,
                size: 4096,
                modified_ms: 0,
            })
            .collect()
    }

    #[test]
    fn repeated_hud_samples_do_not_wake_legacy_or_patch_readers() {
        let state = AppState::default();
        let sample = |s: &mut AppStateSnapshot| {
            s.session.fps = 60;
            s.session.hud_telemetry = "60 fps".into();
            s.session.rtt_ms = 9;
        };
        state.update_hud(sample);
        let last = state.revision();
        for _ in 0..100 {
            state.update_hud(sample);
        }
        assert_eq!(last, state.revision());
        assert!(state.snapshot_since(last).1.is_none());
        assert!(state.poll_ui(last, UiFormat::Terminal).1.is_none());
        state.update_hud(|s| s.session.notice = "changed".into());
        assert!(state.ui_json_since(last).1.unwrap().contains("changed"));
    }

    #[test]
    fn snapshot_readers_share_storage_and_preserve_a_consistent_revision() {
        let state = AppState::default();
        state.update(|s| s.session.terminal.output = "x".repeat(TERMINAL_BUFFER_MAX_BYTES).into());
        let (first, snapshot) = state.snapshot_since(0);
        let snapshot = snapshot.unwrap();
        let second = state.snapshot_since(0).1.unwrap();
        assert!(Arc::ptr_eq(&snapshot, &second));
        assert_eq!(
            snapshot.session.terminal.output.as_ptr(),
            state.lock().session.terminal.output.as_ptr()
        );
        state.update_hud(|s| s.session.rtt_ms = 7);
        let next = state.snapshot_since(first).1.unwrap();
        assert_eq!(snapshot.session.rtt_ms, 0);
        assert_eq!(next.session.rtt_ms, 7);
        assert!(!Arc::ptr_eq(&snapshot, &next));
        assert!(Arc::ptr_eq(
            &snapshot.session.terminal.output,
            &next.session.terminal.output
        ));
    }

    #[test]
    fn directory_snapshot_preserves_exact_json_without_retaining_full_paths() {
        use yq_core::protocol::FILE_LIST_MAX_ENTRIES;

        // Model the previous allocation and wire format independently.
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct LegacyRow {
            name: String,
            path: String,
            is_dir: bool,
            size: u64,
            modified_ms: u64,
        }

        let long = format!("C:{}", r"\projects\2026".repeat(12));
        for base in ["", " / ", "/home/用户", r"C:\", r"\\server\share", &long] {
            let mut rows = sample_entries(FILE_LIST_MAX_ENTRIES);
            rows[0].is_dir = true;
            rows[0].name = "引号\"与换行\n🚀".into();
            rows[0].modified_ms = 1_234_567;
            let previous: Vec<_> = rows
                .iter()
                .map(|r| LegacyRow {
                    name: r.name.clone(),
                    path: crate::file_host::join_peer_path(base, &r.name),
                    is_dir: r.is_dir,
                    size: r.size,
                    modified_ms: r.modified_ms,
                })
                .collect();
            let listing = DirectoryEntries::new(base, rows);
            assert_eq!(
                serde_json::to_string(&listing).unwrap(),
                serde_json::to_string(&previous).unwrap()
            );
            if base == long {
                // Count row storage and text payloads. Exclude allocator
                // slack, container handles, Arc headers and the JSON buffer.
                let before = std::mem::size_of_val(previous.as_slice())
                    + previous
                        .iter()
                        .map(|r| r.name.len() + r.path.len())
                        .sum::<usize>();
                let after = std::mem::size_of_val(&*listing)
                    + listing.prefix.len()
                    + listing.iter().map(|r| r.name.len()).sum::<usize>();
                println!(
                    "directory rows {}, prefix {} bytes, row and text bytes {before} -> {after}",
                    listing.len(),
                    listing.prefix.len()
                );
                assert!(after < before / 2);
            }
        }
        assert_eq!(
            serde_json::to_string(&DirectoryEntries::default()).unwrap(),
            "[]"
        );
    }

    #[test]
    fn hud_revisions_share_large_buffers_until_the_content_changes_then_release_them() {
        let state = Arc::new(AppState::default());
        let mut terminal = ControllerTerminalState::new(state.clone());
        let id = terminal.begin_open();
        terminal.on_opened(id, "test".into());
        terminal.on_data(id, &vec![b'x'; TERMINAL_BUFFER_MAX_BYTES]);
        state.update(|s| {
            s.session.file_transfer.remote_entries =
                DirectoryEntries::new("/home/rem", sample_entries(224));
        });
        let initial = state.snapshot_since(0).1.unwrap();
        let rows = Arc::downgrade(&initial.session.file_transfer.remote_entries.rows);
        let text = Arc::downgrade(&initial.session.terminal.output);
        for tick in 1..=1000 {
            // Keep the preceding reader alive so each tick forks the outer state.
            let reader = state.snapshot_since(0).1.unwrap();
            state.update_hud(|s| s.session.frame_seq = tick);
            let current = state.lock();
            assert_ne!(reader.session.frame_seq, current.session.frame_seq);
            assert!(Arc::ptr_eq(
                &initial.session.file_transfer.remote_entries.rows,
                &current.session.file_transfer.remote_entries.rows
            ));
            assert!(Arc::ptr_eq(
                &initial.session.terminal.output,
                &current.session.terminal.output
            ));
        }
        terminal.on_data(id, b"y");
        assert!(state.lock().session.terminal.output.ends_with('y'));
        assert!(initial.session.terminal.output.ends_with('x'));
        state.update(|s| s.session.file_transfer.remote_entries = DirectoryEntries::default());
        assert_eq!(initial.session.file_transfer.remote_entries.len(), 224);
        drop(initial);
        assert!(rows.upgrade().is_none());
        assert!(text.upgrade().is_none());
    }

    #[test]
    fn terminal_delta_coalesces_utf8_chunks_and_falls_back_for_older_clients() {
        let state = Arc::new(AppState::default());
        let mut terminal = ControllerTerminalState::new(state.clone());
        let id = terminal.begin_open();
        terminal.on_opened(id, "test".into());
        let prefix = "🚀汉";
        let original = format!(
            "{prefix}{}",
            "x".repeat(TERMINAL_BUFFER_MAX_BYTES - prefix.len())
        );
        terminal.on_data(id, original.as_bytes());
        state.update(|s| {
            s.session.file_transfer.remote_entries =
                DirectoryEntries::new("D:/files", sample_entries(500));
        });
        let base = state.poll_ui(0, UiFormat::Terminal).0;
        let seq = state.lock().session.terminal.output_seq;
        terminal.on_data(id, b"a");
        state.update_hud(|s| s.session.rtt_ms = 9);
        terminal.on_data(id, "é".as_bytes());
        terminal.on_data(id, "中".as_bytes());
        let full = state.poll_ui(base, UiFormat::Transfers).1.unwrap();
        assert_eq!(full, state.ui_json_since(base).1.unwrap());
        let (next, delta) = state.poll_ui(base, UiFormat::Terminal);
        let delta = delta.unwrap();
        println!(
            "terminal update full bytes {}, patch bytes {}",
            full.len(),
            delta.len()
        );
        assert!(full.len() > TERMINAL_BUFFER_MAX_BYTES && delta.len() < 512);
        let json: serde_json::Value = serde_json::from_str(&delta).unwrap();
        assert_eq!(json["hud"]["rttMs"], 9);
        assert_eq!(
            json["terminal"],
            serde_json::json!({
                "termId": id, "baseSeq": seq, "outputSeq": seq + 3,
                "dropUtf16": 3, "append": "aé中"
            })
        );
        let full_value: serde_json::Value = serde_json::from_str(&full).unwrap();
        assert_eq!(
            full_value["session"]["terminal"]["output"],
            format!("{}aé中", &original[prefix.len()..])
        );
        assert!(state.poll_ui(next, UiFormat::Terminal).1.is_none());
        // Another v3 reader missed the last patch. Never apply the tail twice.
        assert_eq!(state.poll_ui(base, UiFormat::Terminal).1.unwrap(), full);
        state.update_hud(|s| s.session.rtt_ms = 10);
        let hud = state.poll_ui(next, UiFormat::Terminal).1.unwrap();
        assert!(!hud.contains("terminal") && hud.contains("rttMs"));
    }

    #[test]
    fn terminal_delta_resyncs_after_clear_permission_changes_and_overwrite() {
        let state = Arc::new(AppState::default());
        let mut terminal = ControllerTerminalState::new(state.clone());
        let id = terminal.begin_open();
        let mut last = state.poll_ui(0, UiFormat::Terminal).0;
        let mut expect_full = |expected: &str| {
            let (next, data) = state.poll_ui(last, UiFormat::Terminal);
            let json: serde_json::Value = serde_json::from_str(&data.unwrap()).unwrap();
            assert_eq!(json["session"]["terminal"]["output"], expected);
            assert_eq!(json["allowRemote"], false);
            last = next;
        };
        terminal.on_data(id, b"before");
        terminal.clear();
        terminal.on_data(id, b"after");
        expect_full("after");
        state.lock().allow_remote = false;
        terminal.on_data(id, b"!");
        expect_full("after!");
        let huge = "x".repeat(TERMINAL_BUFFER_MAX_BYTES);
        terminal.on_data(id, huge.as_bytes());
        terminal.on_data(id, b"y");
        expect_full(&format!("{}y", &huge[1..]));
    }

    #[test]
    fn transfer_patches_skip_idle_ticks_and_preserve_intervening_changes() {
        let state = AppState::default();
        state.update(|s| {
            s.session.terminal.output = "x".repeat(128 * 1024).into();
            s.session.file_transfer.remote_entries =
                DirectoryEntries::new("D:/files", sample_entries(500));
        });
        let base = state.revision();
        state.publish_transfers(vec![]);
        assert_eq!(base, state.revision());
        let rows = vec![TransferItemSnapshot {
            id: "01".repeat(16),
            name: "example.bin".into(),
            direction: "send".into(),
            state: "transferring".into(),
            state_label: "发送中".into(),
            size: 1024,
            done_bytes: 256,
            progress: 0.25,
            local_path: String::new(),
            error: String::new(),
            can_cancel: true,
            can_open_folder: false,
            can_pause: true,
            can_resume: false,
            can_retry: false,
            is_folder: false,
        }];
        state.update_hud(|s| s.session.fps = 60);
        state.publish_transfers(rows.clone());
        let held = state.snapshot_since(0).1.unwrap();
        let storage = held.session.file_transfer.transfers.as_ptr();
        let published = state.revision();
        state.publish_transfers(rows);
        assert!(state.poll_ui(published, UiFormat::Transfers).1.is_none());
        state.update_hud(|s| s.session.rtt_ms = 9);
        assert_eq!(
            storage,
            state.lock().session.file_transfer.transfers.as_ptr()
        );
        let (current, data) = state.poll_ui(base, UiFormat::Transfers);
        let data = data.unwrap();
        let v: serde_json::Value = serde_json::from_str(&data).unwrap();
        assert_eq!(v["hud"]["rttMs"], 9);
        assert_eq!(v["hud"]["fps"], 60);
        assert_eq!(v["transfers"][0]["doneBytes"], 256);
        assert!(data.len() < 1024);
        let full = state.ui_json_since(base).1.unwrap();
        let legacy: serde_json::Value = serde_json::from_str(&full).unwrap();
        assert_eq!(
            legacy["session"]["fileTransfer"]["transfers"],
            v["transfers"]
        );
        assert_eq!(
            legacy["session"]["fileTransfer"]["remoteEntries"]
                .as_array()
                .unwrap()
                .len(),
            500
        );
        println!(
            "transfer update full bytes {}, patch bytes {}",
            full.len(),
            data.len()
        );
        assert!(
            !state
                .poll_ui(published, UiFormat::Transfers)
                .1
                .unwrap()
                .contains("transfers")
        );
        state.publish_transfers(vec![]);
        assert!(state.lock().session.file_transfer.transfers.0.is_none());
        assert_eq!(held.session.file_transfer.transfers[0].name, "example.bin");
        assert!(
            state
                .poll_ui(current, UiFormat::Transfers)
                .1
                .unwrap()
                .contains(r#""transfers":[]"#)
        );
        state.lock().allow_remote = false;
        state.update_hud(|s| s.session.fps = 30);
        let full = state.poll_ui(current, UiFormat::Transfers).1.unwrap();
        assert!(full.contains(r#""allowRemote":false"#));
        assert!(full.contains(r#""fps":30"#));
        assert!(
            state
                .poll_ui(0, UiFormat::Transfers)
                .1
                .unwrap()
                .contains("deviceId")
        );
    }

    #[test]
    fn hud_patch_carries_independent_frame_times_and_clears_missing_values() {
        let state = AppState::default();
        state.update(|s| {
            s.session.display_report = DisplayReport {
                seq: 1,
                request_id: 17,
                accepted: true,
                display_id: Some(0),
                width: 2560,
                height: 1440,
                message: String::new(),
            };
            s.session.width = 1280;
            s.session.height = 720;
        });
        let (rev, full) = state.ui_json_since(0);
        let value: serde_json::Value = serde_json::from_str(&full.unwrap()).unwrap();
        assert_eq!(value["session"]["displayReport"]["displayId"], 0);
        assert_eq!(value["session"]["displayReport"]["requestId"], 17);
        assert_eq!(value["session"]["displayReport"]["accepted"], true);
        assert_eq!(value["session"]["displayReport"]["width"], 2560);
        assert_eq!(value["session"]["width"], 1280);
        state.update_hud(|s| {
            s.session.frame_stats = FrameStats {
                network_seq: 12,
                video_seq: 23,
                input_ack_rtt_ns: Some(24_500_000),
                last_submit_age_ns: Some(0),
                submit_interval_p95_ns: Some(18_000_000),
                submit_interval_samples: 32,
                decode_p50_ns: Some(40_000_000),
                decode_samples: 120,
                render_p50_ns: Some(0),
                render_samples: 2,
                ..FrameStats::default()
            };
        });
        let (rev, patch) = state.ui_json_since(rev);
        let value: serde_json::Value = serde_json::from_str(&patch.unwrap()).unwrap();
        let stats = &value["hud"]["frameStats"];
        assert_eq!(stats["inputAckRttNs"], 24_500_000);
        assert!(stats["inputEchoNs"].is_null());
        assert_eq!(stats["lastSubmitAgeNs"], 0);
        assert_eq!(stats["submitIntervalP95Ns"], 18_000_000);
        assert_eq!(stats["submitIntervalSamples"], 32);
        assert_eq!(stats["decodeP50Ns"], 40_000_000);
        assert_eq!(stats["decodeSamples"], 120);
        assert_eq!(stats["renderP50Ns"], 0);
        assert_eq!(stats["renderSamples"], 2);
        assert!(stats["captureToRecvP50Ns"].is_null());
        assert!(value["hud"].get("displayReport").is_none());
        state.update_hud(|s| s.session.frame_stats.network_seq += 1);
        let (rev, patch) = state.ui_json_since(rev);
        let value: serde_json::Value = serde_json::from_str(&patch.unwrap()).unwrap();
        assert_eq!(value["hud"]["frameStats"]["videoSeq"], 23);
        assert_eq!(value["hud"]["frameStats"]["networkSeq"], 13);
        state.update_hud(|s| s.session.frame_stats = FrameStats::default());
        let value: serde_json::Value =
            serde_json::from_str(&state.ui_json_since(rev).1.unwrap()).unwrap();
        assert!(value["hud"]["frameStats"]["decodeP50Ns"].is_null());
        assert!(value["hud"]["frameStats"]["inputAckRttNs"].is_null());
        assert!(value["hud"]["frameStats"]["lastSubmitAgeNs"].is_null());
        assert!(value["hud"]["frameStats"]["submitIntervalP95Ns"].is_null());
        assert_eq!(value["hud"]["frameStats"]["submitIntervalSamples"], 0);
        assert_eq!(value["hud"]["frameStats"]["videoSeq"], 0);
    }

    #[test]
    fn hud_updates_are_small_and_never_mask_an_intervening_full_update() {
        let state = AppState::default();
        state.update(|s| {
            s.session.phase = "connected".into();
            s.session.terminal.output = "x".repeat(128 * 1024).into();
        });
        let (base, full) = state.ui_json_since(0);
        let full_size = full.unwrap().len();
        assert!(state.ui_json_since(base).1.is_none());
        state.update_hud(|s| s.session.rtt_ms = 15);
        state.update_hud(|s| {
            s.session.hud_path_kind = "gnb".into();
            s.session.rtt_ms = 9;
        });
        let (rev, patch) = state.ui_json_since(base);
        let patch = patch.unwrap();
        let value: serde_json::Value = serde_json::from_str(&patch).unwrap();
        assert_eq!(value["hud"]["rttMs"], 9);
        assert_eq!(value["hud"]["hudPathKind"], "gnb");
        assert!(patch.len() < 512 && full_size > 128 * 1024);
        assert!(
            state
                .snapshot_since(base)
                .1
                .unwrap()
                .session
                .terminal
                .output
                .len()
                >= 128 * 1024
        );
        println!("full bytes {full_size}, hud bytes {}", patch.len());
        state.lock().allow_remote = false;
        state.update_hud(|s| s.session.rtt_ms = 22);
        let (r2, data) = state.ui_json_since(rev);
        let json: serde_json::Value = serde_json::from_str(&data.unwrap()).unwrap();
        assert_eq!(json["allowRemote"], false);
        assert_eq!(json["session"]["rttMs"], 22);
        state.update(|s| s.device_code.clear());
        assert!(state.ui_json_since(r2).1.unwrap().contains("deviceId"));
    }

    #[test]
    fn snapshot_since_short_circuits_unchanged_and_tracks_mutations() {
        let state = AppState::default();
        let (r1, snap1) = state.snapshot_since(0);
        assert!(r1 >= 1);
        assert!(snap1.is_some());

        // Read-only lock access does not advance revision.
        let _allow = state.lock().allow_remote;
        assert_eq!(state.revision(), r1);
        let (r_same, snap_none) = state.snapshot_since(r1);
        assert_eq!(r_same, r1);
        assert!(snap_none.is_none());

        // `update` advances revision and yields a fresh snapshot.
        state.update(|s| s.device_id = "123456789".to_owned());
        let (r2, snap2) = state.snapshot_since(r1);
        assert!(r2 > r1);
        assert_eq!(snap2.unwrap().device_id, "123456789");

        // Mutable `lock()` deref also advances revision on drop.
        {
            let mut guard = state.lock();
            guard.allow_remote = false;
        }
        let (r3, snap3) = state.snapshot_since(r2);
        assert!(r3 > r2);
        assert!(!snap3.unwrap().allow_remote);
    }
}
