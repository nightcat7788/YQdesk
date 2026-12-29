//! Shared application state snapshots and JSON payloads matching the frozen
//! Phase 1 C-ABI contract (`.agents/specs/20261224-flutter-multiplatform-phase1.md`).

use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use yq_core::discovery;
use yq_core::protocol::DisplayEntry;
use yq_core::settings::CodeRefresh;
use yq_core::transport::controller::ConnectError;

/// Unsolicited exit notification, distinct from a reply to SetPrivacyMode.
pub(crate) const LOCAL_EXIT_PRIVACY_REASON: &str = "被控端按 Ctrl+Alt+P 退出了隐私屏";

/// Top-level JSON snapshot returned by `yq_ffi_get_state_json`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppStateSnapshot {
    pub device_name: String,
    pub device_id: String,
    pub device_code: String,
    pub device_health: String,
    pub allow_remote: bool,
    pub needs_access_setup: bool,
    pub being_controlled: bool,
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
    pub ai_skill: AiSkillSnapshot,
    pub gnb: GnbSnapshot,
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
            supported: cfg!(windows),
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

#[derive(Clone, Debug, Serialize)]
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

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptSnapshot {
    pub text: String,
    pub trust_offered: bool,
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
    pub output: String,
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
            output: String::new(),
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
    pub local_entries: Vec<FileEntrySnapshot>,
    pub remote_path: String,
    pub remote_can_back: bool,
    pub remote_error: String,
    pub remote_loading: bool,
    pub remote_entries: Vec<FileEntrySnapshot>,
    pub transfers: Vec<TransferItemSnapshot>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntrySnapshot {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_ms: u64,
}

#[derive(Clone, Debug, Serialize)]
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
            device_id: String::new(),
            device_code: String::new(),
            device_health: crate::service_ipc::collect_local_health(),
            allow_remote: false,
            needs_access_setup: false,
            being_controlled: false,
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
            ai_skill: AiSkillSnapshot::default(),
            gnb: GnbSnapshot::default(),
        }
    }
}

/// Thread-safe holder for [`AppStateSnapshot`] with a monotonic revision
/// counter so [`AppState::snapshot_since`] can short-circuit unchanged polls
/// with zero clone or JSON allocation.
pub struct AppState {
    inner: Mutex<AppStateSnapshot>,
    revision: AtomicU64,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            inner: Mutex::new(AppStateSnapshot::default()),
            revision: AtomicU64::new(1),
        }
    }
}

/// Guard returned by [`AppState::lock`]: read-only [`Deref`] access leaves the
/// revision untouched, whereas any [`DerefMut`] mutation bumps `revision`
/// strictly before the underlying mutex unlocks.
pub struct AppStateGuard<'a> {
    guard: MutexGuard<'a, AppStateSnapshot>,
    revision: &'a AtomicU64,
    mutated: bool,
}

impl Deref for AppStateGuard<'_> {
    type Target = AppStateSnapshot;

    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl DerefMut for AppStateGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.mutated = true;
        &mut self.guard
    }
}

impl Drop for AppStateGuard<'_> {
    fn drop(&mut self) {
        if self.mutated {
            self.revision.fetch_add(1, Ordering::AcqRel);
        }
    }
}

impl AppState {
    pub fn lock(&self) -> AppStateGuard<'_> {
        AppStateGuard {
            guard: self.inner.lock().unwrap_or_else(PoisonError::into_inner),
            revision: &self.revision,
            mutated: false,
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn snapshot(&self) -> AppStateSnapshot {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.clone()
    }

    /// Returns `(current_revision, None)` when `last_revision != 0` matches the
    /// current revision, avoiding cloning or serializing unchanged state.
    pub fn snapshot_since(&self, last_revision: u64) -> (u64, Option<AppStateSnapshot>) {
        let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let cur = self.revision.load(Ordering::Acquire);
        if last_revision != 0 && cur == last_revision {
            (cur, None)
        } else {
            (cur, Some(guard.clone()))
        }
    }

    pub fn update(&self, f: impl FnOnce(&mut AppStateSnapshot)) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut guard);
        self.revision.fetch_add(1, Ordering::AcqRel);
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
        "macos" => "Mac",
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

pub fn current_platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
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
        ConnectError::Busy => "对方当前正忙或未开启允许远程协助".to_owned(),
        ConnectError::PasswordRequired => "对方需要验证码或访问密码，请填写后再试".to_owned(),
        ConnectError::AuthorizeTimeout => "对方长时间未响应授权请求".to_owned(),
        ConnectError::IdentityChanged { .. } => {
            "对方设备公钥已变更且未被信任，已中止连接".to_owned()
        }
        ConnectError::Timeout => "连接超时，请检查网络或服务器状态".to_owned(),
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
                primary: (d.x == 0 && d.y == 0) || idx == 0,
                active: id == active_id,
            }
        })
        .collect()
}

#[cfg(test)]
mod revision_tests {
    use super::*;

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
