//! Phase 2B GUI ↔ `YQdeskService` UAC-free control channel (`owner_control.json`),
//! reparse-point guards, service-agent lock-screen / user-profile / private-path
//! security enforcement, and local/remote hardware health + device tag state sync.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use yq_core::settings::{
    AccountPeersStore, AccountSessionStore, SettingsStore, normalize_device_id,
    sanitize_health_summary,
};

use crate::auth_store::{lock_settings_rmw, save_overlay_show};
use crate::controlled_host::{ControlledBridge, PromptAnswer};
use crate::service_host::{
    program_data_root, service_gnb_dir, service_private_dir, write_preserving_dacl,
};
use crate::state::{AppState, DeviceSnapshot, unix_ms_now};

/// Polling cadence in `run_headless_service_agent_async` for `owner_control.json`
/// (`<= 500ms` SLA required by Phase 2B contract).
pub const OWNER_CONTROL_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Mandatory refusal string when `yq-service --agent` is on the `Winlogon`
/// secure/lock desktop or no interactive user is logged into the console session.
pub const SERVICE_LOCKED_REFUSAL_MSG: &str =
    "当前处于 Windows 锁屏或未登录状态，已保护锁定终端与文件访问，请先在桌面登录";

/// Refusal string when a remote peer attempts to browse, pull, or mkdir inside
/// `%ProgramData%\YQdesk\private` (or pull an ancestor directory containing it).
pub const SERVICE_PRIVATE_PATH_REFUSAL_MSG: &str = "已拦截访问系统服务受保护私密目录";

/// Refusal string when a remote peer in Windows `SYSTEM` service mode attempts
/// to escape outside the logged-in interactive user's profile directory.
pub const SERVICE_PROFILE_BOUNDARY_REFUSAL_MSG: &str = "服务态仅允许访问当前登录用户主目录内的文件";

static OWNER_CONTROL_RMW_LOCK: Mutex<()> = Mutex::new(());

/// Validated GNB launch specification written by the desktop owner into
/// `%ProgramData%\YQdesk\owner_control.json` (protected by `<OwnerSID>` R/W DACL).
///
/// Security invariant: carries ZERO executable or `-b` control-block file paths!
/// `yq-service` strictly resolves `gnb.exe` next to its own binary and hard-locks
/// `-b` to `%ProgramData%\YQdesk\gnb\gnb.map`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnerGnbSpec {
    /// Non-secret request id, echoed by the service in its status snapshot.
    #[serde(default)]
    pub configuration_id: u64,
    pub enabled: bool,
    #[serde(default)]
    pub mode: String,
    #[serde(default, alias = "node_id")]
    pub node_id: u64,
    #[serde(default, alias = "virtual_ip")]
    pub virtual_ip: String,
    #[serde(default, alias = "index_addr")]
    pub index_addr: String,
    #[serde(default, alias = "node_route")]
    pub node_route: String,
    #[serde(default)]
    pub passcode: String,
    #[serde(default, alias = "listen_port")]
    pub listen_port: u16,
    #[serde(default, alias = "custom_conf_dir")]
    pub custom_conf_dir: String,
}

fn default_true() -> bool {
    true
}

/// Zero-UAC same-account login & bound peer trust payload synced from the
/// desktop owner's GUI into `%ProgramData%\YQdesk\owner_control.json`
/// (protected by explicit `<OwnerSID>` R/W DACL).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnerAccountSync {
    pub seq: u64,
    #[serde(default, alias = "server_url")]
    pub server_url: String,
    #[serde(default, alias = "registration_code")]
    pub registration_code: String,
    #[serde(default)]
    pub username: String,
    #[serde(default, alias = "session_token")]
    pub session_token: String,
    #[serde(default, alias = "expires_unix_ms")]
    pub expires_unix_ms: u64,
    #[serde(default, alias = "this_device_bound")]
    pub this_device_bound: bool,
    #[serde(default = "default_true", alias = "account_auto_trust")]
    pub account_auto_trust: bool,
    #[serde(default, alias = "account_require_password")]
    pub account_require_password: bool,
    #[serde(
        default,
        alias = "account_prompt_only",
        skip_serializing_if = "Option::is_none"
    )]
    pub account_prompt_only: Option<bool>,
    #[serde(default, alias = "auth_dual")]
    pub auth_dual: bool,
    #[serde(default, alias = "peer_endpoint_ids")]
    pub peer_endpoint_ids: Vec<String>,
}

impl OwnerAccountSync {
    fn same_payload(&self, other: &Self) -> bool {
        self.server_url == other.server_url
            && self.registration_code == other.registration_code
            && self.username == other.username
            && self.session_token == other.session_token
            && self.expires_unix_ms == other.expires_unix_ms
            && self.this_device_bound == other.this_device_bound
            && self.account_auto_trust == other.account_auto_trust
            && self.account_require_password == other.account_require_password
            && self.account_prompt_only == other.account_prompt_only
            && self.auth_dual == other.auth_dual
            && self.peer_endpoint_ids == other.peer_endpoint_ids
    }
}

/// Owner-writable control channel persisted at
/// `%ProgramData%\YQdesk\owner_control.json` with explicit `<OwnerSID>` R/W DACL.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnerControlFile {
    #[serde(default, alias = "allow_remote")]
    pub allow_remote: Option<bool>,
    #[serde(default, alias = "overlay_show")]
    pub overlay_show: Option<bool>,
    #[serde(default, alias = "disconnect_seq")]
    pub disconnect_seq: u64,
    #[serde(default, alias = "logout_seq")]
    pub logout_seq: u64,
    #[serde(default)]
    pub gnb: Option<OwnerGnbSpec>,
    // The agent needs the public endpoint-to-IP bindings for inbound path
    // verification. Keep them in the owner-only channel, never in status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) gnb_bindings: Option<OwnerGnbBindings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_route_mode: Option<String>,
    #[serde(default, alias = "account_sync")]
    pub account_sync: Option<OwnerAccountSync>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) prompt_reply: Option<OwnerPromptReply>,
    #[serde(default, alias = "updated_unix_ms")]
    pub updated_unix_ms: u64,
}

/// An explicit, one-shot answer. The agent never accepts persistent trust over IPC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OwnerPromptReply {
    pub request_id: String,
    pub answer: PromptAnswer,
    answered_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OwnerGnbBindings {
    pub configuration_id: u64,
    pub expires_unix_ms: u64,
    pub peers: Vec<yq_core::gnb::GnbMeshPeer>,
}

pub fn owner_control_path(root: &Path) -> PathBuf {
    root.join("owner_control.json")
}

/// Checks `symlink_metadata` on `path` (without following links) and rejects
/// symlinks or NTFS reparse points (`FILE_ATTRIBUTE_REPARSE_POINT = 0x0400`).
/// A non-existent path returns `Ok(())`.
pub fn ensure_not_reparse_point(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(md) => {
            if is_metadata_reparse_or_symlink(&md) {
                Err(format!(
                    "检测到重解析点或符号链接，已拒绝访问：{}",
                    path.display()
                ))
            } else {
                Ok(())
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("读取 {} 元数据失败：{e}", path.display())),
    }
}

/// Recursively verifies `root` and up to 512 existing descendants contain zero
/// NTFS junctions / symlinks before applying inherited SDDL DACLs.
pub fn ensure_tree_no_reparse_points(root: &Path) -> Result<(), String> {
    ensure_not_reparse_point(root)?;
    let md = match std::fs::symlink_metadata(root) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("读取 {} 元数据失败：{e}", root.display())),
    };
    if !md.is_dir() {
        return Ok(());
    }
    let mut stack = vec![root.to_path_buf()];
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        let entries =
            std::fs::read_dir(&dir).map_err(|e| format!("扫描目录 {} 失败：{e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("读取目录项失败：{e}"))?;
            let child = entry.path();
            ensure_not_reparse_point(&child)?;
            visited += 1;
            if visited > 512 {
                return Err(format!("目录 {} 条目过多，中止赋权扫描", root.display()));
            }
            if let Ok(child_md) = std::fs::symlink_metadata(&child)
                && child_md.is_dir()
            {
                stack.push(child);
            }
        }
    }
    Ok(())
}

fn is_metadata_reparse_or_symlink(md: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        md.file_type().is_symlink() || (md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        md.file_type().is_symlink()
    }
}

/// Hard cap for cross-process IPC JSON reads (`owner_control.json`,
/// `service_status.json`, `owner_code.json`, `gnb_status.json`).
pub(crate) const MAX_IPC_JSON_BYTES: u64 = 256 * 1024;

/// Reads `%ProgramData%\YQdesk\owner_control.json` under an OS shared file lock
/// with a strict byte cap so concurrent in-place writes never cause torn reads.
pub fn read_owner_control(root: &Path) -> Option<OwnerControlFile> {
    ensure_not_reparse_point(root).ok()?;
    let path = owner_control_path(root);
    ensure_not_reparse_point(&path).ok()?;
    let file = std::fs::File::open(&path).ok()?;
    let _ = file.lock_shared();
    let mut buf = Vec::new();
    file.take(MAX_IPC_JSON_BYTES + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() as u64 > MAX_IPC_JSON_BYTES {
        return None;
    }
    serde_json::from_slice(&buf).ok()
}

/// Writes `owner_control.json` in-place via [`write_preserving_dacl`] so the
/// explicit `<OwnerSID>` read/write DACL is preserved across updates.
pub fn write_owner_control(root: &Path, ctrl: &OwnerControlFile) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(ctrl)
        .map_err(|e| format!("序列化 owner_control.json 失败：{e}"))?;
    write_preserving_dacl(&owner_control_path(root), &json)
}

/// Atomically reads, mutates, stamps `updated_unix_ms`, and writes
/// `owner_control.json` in-place under a cross-process exclusive OS file lock,
/// preserving its DACL and refusing to wipe existing corrupted/unreadable state.
pub fn update_owner_control(
    root: &Path,
    mutate: impl FnOnce(&mut OwnerControlFile),
) -> Result<OwnerControlFile, String> {
    update_owner_control_checked(root, true, |control| {
        mutate(control);
        Ok(())
    })
}

fn update_owner_control_checked(
    root: &Path,
    create: bool,
    mutate: impl FnOnce(&mut OwnerControlFile) -> Result<(), String>,
) -> Result<OwnerControlFile, String> {
    let _guard = OWNER_CONTROL_RMW_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    ensure_not_reparse_point(root)?;
    let path = owner_control_path(root);
    ensure_not_reparse_point(&path)?;

    let (mut file, created) = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
    {
        Ok(f) => (f, false),
        Err(e) if create && e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|err| format!("无法创建目录 {}：{err}", parent.display()))?;
                ensure_not_reparse_point(parent)?;
            }
            let f = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
                .map_err(|err| format!("无法打开 {}：{err}", path.display()))?;
            (f, true)
        }
        Err(e) => return Err(format!("无法打开 {}：{e}", path.display())),
    };
    file.lock()
        .map_err(|e| format!("锁定 owner_control.json 失败：{e}"))?;

    let mut buf = Vec::new();
    (&file)
        .take(MAX_IPC_JSON_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("读取 owner_control.json 失败：{e}"))?;
    if buf.len() as u64 > MAX_IPC_JSON_BYTES {
        return Err("owner_control.json 体积超过安全上限".to_owned());
    }
    let mut current = if buf.is_empty() || (created && buf.iter().all(|b| b.is_ascii_whitespace()))
    {
        OwnerControlFile::default()
    } else {
        serde_json::from_slice::<OwnerControlFile>(&buf)
            .map_err(|e| format!("解析 owner_control.json 失败，已中止更新以防覆写原配置：{e}"))?
    };

    mutate(&mut current)?;
    current.updated_unix_ms = unix_ms_now();
    let json = serde_json::to_vec_pretty(&current)
        .map_err(|e| format!("序列化 owner_control.json 失败：{e}"))?;
    if json.len() as u64 > MAX_IPC_JSON_BYTES {
        return Err("owner_control.json 体积超过安全上限".to_owned());
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("重置 owner_control.json 偏移失败：{e}"))?;
    file.set_len(0)
        .map_err(|e| format!("截断 owner_control.json 失败：{e}"))?;
    file.write_all(&json)
        .map_err(|e| format!("写入 owner_control.json 失败：{e}"))?;
    file.flush()
        .map_err(|e| format!("刷新 owner_control.json 失败：{e}"))?;
    Ok(current)
}

pub(crate) fn record_owner_prompt_reply(
    root: &Path,
    request_id: &str,
    answer: PromptAnswer,
) -> Result<(), String> {
    // A prompt may only use the pre-existing installer-protected owner channel.
    update_owner_control_checked(root, false, |control| {
        if request_id.trim().is_empty()
            || control.allow_remote == Some(false)
            || control
                .prompt_reply
                .as_ref()
                .is_some_and(|r| r.request_id == request_id)
        {
            return Err("远程连接请求已失效或已答复".to_owned());
        }
        control.prompt_reply = Some(OwnerPromptReply {
            request_id: request_id.to_owned(),
            answer,
            answered_unix_ms: unix_ms_now(),
        });
        Ok(())
    })?;
    Ok(())
}

/// Consume under the same file lock used by GUI writers. A concurrent replacement
/// belongs to a different poll and must not be erased or applied here.
pub(crate) fn consume_owner_prompt_reply(
    root: &Path,
    reply: &OwnerPromptReply,
    published_id: Option<&str>,
    controlled: &ControlledBridge,
) -> Result<(), String> {
    let current = update_owner_control_checked(root, false, |control| {
        if control.prompt_reply.as_ref() != Some(reply) {
            return Err("远程连接请求已更新".to_owned());
        }
        control.prompt_reply = None;
        Ok(())
    })?;
    if current.allow_remote == Some(false)
        || reply.request_id.trim().is_empty()
        || Some(reply.request_id.as_str()) != published_id
        || unix_ms_now()
            .checked_sub(reply.answered_unix_ms)
            .is_none_or(|age| age > crate::service_host::STATUS_FRESHNESS_MS)
    {
        return Err("远程连接请求已失效".to_owned());
    }
    // The active host also checks its pending request ID and consumes a oneshot.
    controlled.answer_prompt(&reply.request_id, reply.answer, false)
}

pub fn record_owner_allow_remote(root: &Path, allow: bool) -> Result<OwnerControlFile, String> {
    update_owner_control(root, |c| {
        c.allow_remote = Some(allow);
        if !allow {
            c.prompt_reply = None;
        }
    })
}

pub fn record_owner_overlay_show(root: &Path, show: bool) -> Result<OwnerControlFile, String> {
    update_owner_control(root, |c| c.overlay_show = Some(show))
}

pub fn record_owner_disconnect(root: &Path) -> Result<OwnerControlFile, String> {
    update_owner_control(root, |c| {
        c.disconnect_seq = c.disconnect_seq.saturating_add(1);
        c.prompt_reply = None;
    })
}

pub fn record_owner_logout(root: &Path) -> Result<OwnerControlFile, String> {
    update_owner_control(root, |c| {
        c.logout_seq = c.logout_seq.saturating_add(1);
        c.account_sync = None;
        c.prompt_reply = None;
        if c.gnb.as_ref().is_some_and(|spec| spec.mode == "account") {
            c.gnb_bindings = None;
        }
    })
}

pub fn record_owner_gnb_spec(
    root: &Path,
    spec: Option<OwnerGnbSpec>,
) -> Result<OwnerControlFile, String> {
    update_owner_control(root, |c| {
        c.gnb = spec;
        c.gnb_bindings = None;
    })
}

pub(crate) fn invalidate_owner_gnb_bindings(root: &Path) {
    if read_owner_control(root).is_some_and(|c| c.gnb_bindings.is_some()) {
        let _ = update_owner_control(root, |c| c.gnb_bindings = None);
    }
}

/// Publish the launch request and the corresponding lease as one ACL-
/// preserving write. A peer-only refresh must not restart gnb.exe.
pub(crate) fn record_owner_gnb_lease(
    root: &Path,
    spec: &OwnerGnbSpec,
    bindings: Option<OwnerGnbBindings>,
) -> Result<(), String> {
    update_owner_control(root, |c| {
        c.gnb = Some(spec.clone());
        c.gnb_bindings = bindings;
    })?;
    Ok(())
}

/// Syncs the desktop owner's logged-in account session, same-account bound peer
/// Ed25519 keys, and server/auto-trust settings into `owner_control.json`
/// without UAC whenever `owner_control.json` already exists in `status_root`.
pub fn sync_owner_account_from_user_dir(user_data_dir: &Path, status_root: &Path) {
    if ensure_not_reparse_point(status_root).is_err() {
        return;
    }
    let ctrl_path = owner_control_path(status_root);
    if ensure_not_reparse_point(&ctrl_path).is_err() || !ctrl_path.is_file() {
        return;
    }
    let private_dir = service_private_dir(status_root);
    if user_data_dir == private_dir {
        return;
    }

    let settings = SettingsStore::open(user_data_dir)
        .and_then(|s| s.load())
        .unwrap_or_default();
    let session = AccountSessionStore::open(user_data_dir)
        .and_then(|s| s.load())
        .unwrap_or_default();
    let peers = AccountPeersStore::open(user_data_dir)
        .and_then(|s| s.load())
        .unwrap_or_default();

    let logged_in = session.is_logged_in();
    let this_device_bound = logged_in && (session.device_bound || peers.this_device_bound);
    let mut peer_ids = if this_device_bound {
        peers.peer_endpoint_ids
    } else {
        Vec::new()
    };
    peer_ids.sort();
    peer_ids.dedup();

    let effective_url = if logged_in && !session.server_url.trim().is_empty() {
        session.server_url.trim().to_owned()
    } else {
        settings.server_url.trim().to_owned()
    };
    let effective_reg =
        crate::auth_store::effective_registration_code(&effective_url, &settings.registration_code);

    let mut candidate = OwnerAccountSync {
        seq: 0,
        server_url: effective_url,
        registration_code: effective_reg,
        username: if logged_in {
            session.username
        } else {
            String::new()
        },
        session_token: if logged_in {
            session.session_token
        } else {
            String::new()
        },
        expires_unix_ms: if logged_in {
            session.expires_unix_ms
        } else {
            0
        },
        this_device_bound,
        account_auto_trust: settings.account_auto_trust,
        account_require_password: settings.account_require_password,
        account_prompt_only: settings.account_prompt_only,
        auth_dual: settings.auth_dual,
        peer_endpoint_ids: peer_ids,
    };

    let _guard = OWNER_CONTROL_RMW_LOCK
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let mut current = read_owner_control(status_root).unwrap_or_default();
    let mode = yq_core::settings::normalize_network_route_mode(&settings.network_route_mode);
    let now_ms = unix_ms_now();
    let previous = current.account_sync.as_ref();
    if previous.is_some_and(|existing| existing.same_payload(&candidate)) {
        if current.network_route_mode.as_deref() == Some(mode) {
            return;
        }
    } else {
        if previous.is_none_or(|old| {
            old.server_url != candidate.server_url
                || (current
                    .gnb
                    .as_ref()
                    .is_some_and(|spec| spec.mode == "account")
                    && (old.username != candidate.username
                        || old.session_token != candidate.session_token))
        }) {
            current.gnb_bindings = None;
        }
        let prev_seq = previous.map_or(0, |a| a.seq);
        candidate.seq = now_ms.max(prev_seq.saturating_add(1)).max(1);
        current.account_sync = Some(candidate);
    }
    current.network_route_mode = Some(mode.to_owned());
    current.updated_unix_ms = now_ms;
    let _ = write_owner_control(status_root, &current);
}

/// Edge-triggered actions computed by [`OwnerControlTracker::diff`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OwnerControlActions {
    pub set_allow_remote: Option<bool>,
    pub set_overlay_show: Option<bool>,
    pub disconnect: bool,
    pub logout: bool,
    pub account_sync: Option<OwnerAccountSync>,
}

impl OwnerControlActions {
    pub fn any(&self) -> bool {
        self.set_allow_remote.is_some()
            || self.set_overlay_show.is_some()
            || self.disconnect
            || self.logout
            || self.account_sync.is_some()
    }
}

/// Tracks the last applied `owner_control.json` state inside `yq-service --agent`.
#[derive(Clone, Debug)]
pub struct OwnerControlTracker {
    last_allow_remote: Option<bool>,
    last_overlay_show: Option<bool>,
    last_disconnect_seq: u64,
    last_logout_seq: u64,
    last_account_sync_seq: u64,
}

impl OwnerControlTracker {
    pub fn from_initial(
        initial: Option<&OwnerControlFile>,
        current_allow_remote: bool,
        current_overlay_show: bool,
    ) -> Self {
        Self {
            last_allow_remote: Some(current_allow_remote),
            last_overlay_show: Some(current_overlay_show),
            last_disconnect_seq: initial.map_or(0, |c| c.disconnect_seq),
            last_logout_seq: initial.map_or(0, |c| c.logout_seq),
            // Start at 0 so any pre-existing `account_sync` written by GUI
            // before `--agent` launched is applied immediately on the first poll.
            last_account_sync_seq: 0,
        }
    }

    pub fn diff(&mut self, incoming: &OwnerControlFile) -> OwnerControlActions {
        let mut out = OwnerControlActions::default();
        if let Some(allow) = incoming.allow_remote
            && self.last_allow_remote != Some(allow)
        {
            self.last_allow_remote = Some(allow);
            out.set_allow_remote = Some(allow);
        }
        if let Some(show) = incoming.overlay_show
            && self.last_overlay_show != Some(show)
        {
            self.last_overlay_show = Some(show);
            out.set_overlay_show = Some(show);
        }
        if incoming.disconnect_seq > self.last_disconnect_seq {
            self.last_disconnect_seq = incoming.disconnect_seq;
            out.disconnect = true;
        }
        if incoming.logout_seq > self.last_logout_seq {
            self.last_logout_seq = incoming.logout_seq;
            out.logout = true;
        }
        if let Some(ref sync) = incoming.account_sync
            && sync.seq > self.last_account_sync_seq
        {
            self.last_account_sync_seq = sync.seq;
            out.account_sync = Some(sync.clone());
        }
        out
    }
}

/// Applies diffed [`OwnerControlActions`] to the live service agent's
/// `ControlledBridge`, `AppState`, and `private\` account/settings files.
pub fn apply_owner_control_actions(
    actions: &OwnerControlActions,
    private_dir: &Path,
    state: &Arc<AppState>,
    controlled: &ControlledBridge,
) {
    if let Some(allow) = actions.set_allow_remote {
        controlled.set_allow_remote(allow);
        if !allow {
            controlled.request_disconnect();
        }
        state.update(|s| {
            s.allow_remote = allow;
            if !allow {
                s.being_controlled = false;
            }
        });
    }
    if actions.disconnect {
        controlled.request_disconnect();
        state.update(|s| s.being_controlled = false);
    }
    if let Some(show) = actions.set_overlay_show {
        let _ = controlled.set_overlay_show(show);
        let _ = save_overlay_show(private_dir, show);
        state.update(|s| s.overlay_show = show);
    }
    if actions.logout {
        if let Ok(store) = AccountSessionStore::open(private_dir) {
            let _ = store.clear();
        }
        if let Ok(peers) = AccountPeersStore::open(private_dir) {
            let _ = peers.clear();
        }
        state.update(|s| {
            s.account.logged_in = false;
            s.account.username.clear();
            s.account.this_device_bound = false;
            s.account.peer_count = 0;
        });
        controlled.reload_presence();
    }
    if let Some(ref sync) = actions.account_sync {
        let account_prompt_only = sync.account_prompt_only.unwrap_or(sync.auth_dual);
        {
            let _rmw = lock_settings_rmw();
            if let Ok(store) = SettingsStore::open(private_dir) {
                let mut settings = store.load().unwrap_or_default();
                let mut changed = false;
                if !sync.server_url.trim().is_empty() && settings.server_url != sync.server_url {
                    settings.server_url = sync.server_url.clone();
                    changed = true;
                }
                if !sync.registration_code.trim().is_empty()
                    && settings.registration_code != sync.registration_code
                {
                    settings.registration_code = sync.registration_code.clone();
                    changed = true;
                }
                if settings.account_auto_trust != sync.account_auto_trust {
                    settings.account_auto_trust = sync.account_auto_trust;
                    changed = true;
                }
                if settings.account_require_password != sync.account_require_password {
                    settings.account_require_password = sync.account_require_password;
                    changed = true;
                }
                if settings.account_prompt_only != Some(account_prompt_only) {
                    settings.account_prompt_only = Some(account_prompt_only);
                    changed = true;
                }
                if settings.auth_dual != sync.auth_dual {
                    settings.auth_dual = sync.auth_dual;
                    changed = true;
                }
                if changed {
                    let _ = store.save(&settings);
                }
            }
        }

        let logged_in = !sync.session_token.trim().is_empty() && !sync.username.trim().is_empty();
        if logged_in {
            if let Ok(store) = AccountSessionStore::open(private_dir) {
                let _ = store.save(&yq_core::settings::AccountSessionFile {
                    server_url: sync.server_url.clone(),
                    username: sync.username.clone(),
                    session_token: sync.session_token.clone(),
                    expires_unix_ms: sync.expires_unix_ms,
                    device_bound: sync.this_device_bound,
                });
            }
            if let Ok(peers_store) = AccountPeersStore::open(private_dir) {
                let next_peers = if sync.this_device_bound {
                    yq_core::settings::AccountPeersFile {
                        server_url: sync.server_url.clone(),
                        username: sync.username.clone(),
                        this_device_bound: true,
                        updated_unix_ms: unix_ms_now(),
                        peer_endpoint_ids: sync.peer_endpoint_ids.clone(),
                    }
                } else {
                    yq_core::settings::AccountPeersFile::default()
                };
                let _ = peers_store.save(&next_peers);
            }
        } else {
            if let Ok(store) = AccountSessionStore::open(private_dir) {
                let _ = store.clear();
            }
            if let Ok(peers) = AccountPeersStore::open(private_dir) {
                let _ = peers.clear();
            }
        }

        state.update(|s| {
            if !sync.server_url.trim().is_empty() {
                s.server_url = sync.server_url.clone();
            }
            if !sync.registration_code.trim().is_empty() {
                s.registration_code = sync.registration_code.clone();
            }
            s.security.auth_dual = sync.auth_dual;
            s.security.account_prompt_only = account_prompt_only;
        });
        crate::account_host::sync_account_state_from_disk(private_dir, state);
        controlled.reload_presence();
    }
}

// ===========================================================================
// Service-agent session security context (lock-screen gate + private dir block)
// ===========================================================================

#[cfg(test)]
type FakeProfileProbe = Arc<dyn Fn() -> Result<PathBuf, String> + Send + Sync>;

/// Runtime security context attached to controlled terminal & file hosts when
/// `is_service_agent == true`.
#[derive(Clone)]
pub struct ServiceAgentContext {
    pub console_session_id: u32,
    pub private_dir: PathBuf,
    #[cfg(test)]
    fake_probe: Option<FakeProfileProbe>,
}

impl ServiceAgentContext {
    pub fn new(console_session_id: u32, private_dir: PathBuf) -> Self {
        Self {
            console_session_id,
            private_dir,
            #[cfg(test)]
            fake_probe: None,
        }
    }

    #[cfg(test)]
    pub fn with_fake_probe(
        private_dir: PathBuf,
        probe: impl Fn() -> Result<PathBuf, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            console_session_id: 1,
            private_dir,
            fake_probe: Some(Arc::new(probe)),
        }
    }

    #[cfg(test)]
    pub fn has_fake_probe(&self) -> bool {
        self.fake_probe.is_some()
    }

    /// Resolves the logged-in desktop user's real profile directory, or returns
    /// `Err(SERVICE_LOCKED_REFUSAL_MSG)` when on `Winlogon` / not logged in.
    pub fn resolve_logged_in_user_profile(&self) -> Result<PathBuf, String> {
        #[cfg(test)]
        if let Some(ref probe) = self.fake_probe {
            return probe();
        }
        #[cfg(windows)]
        {
            yq_platform_windows::sysinfo::query_logged_in_console_user(self.console_session_id)
                .map(|u| u.profile_dir)
        }
        #[cfg(not(windows))]
        {
            Err(SERVICE_LOCKED_REFUSAL_MSG.to_owned())
        }
    }

    /// Alias for [`Self::resolve_logged_in_user_profile`] enforcing that the
    /// active console desktop is unlocked (`!= Winlogon`) and has a logged-in
    /// interactive desktop user.
    pub fn ensure_unlocked_user_desktop(&self) -> Result<PathBuf, String> {
        self.resolve_logged_in_user_profile()
    }

    /// Verifies that `<USERPROFILE>` -> `Downloads` -> `YQdesk` contains ZERO
    /// NTFS reparse points / symlinks along the entire chain, remains strictly
    /// inside `profile_dir`, and never touches `%ProgramData%\YQdesk\{private,gnb}`.
    /// Creates `Downloads\YQdesk` (under console-user impersonation when in
    /// real Windows service mode) and re-verifies no reparse points after creation.
    pub fn ensure_user_receive_dir_safe(&self, profile_dir: &Path) -> Result<PathBuf, String> {
        ensure_not_reparse_point(profile_dir)?;
        let downloads_dir = profile_dir.join("Downloads");
        ensure_not_reparse_point(&downloads_dir)?;
        let recv_dir = downloads_dir.join("YQdesk");
        ensure_not_reparse_point(&recv_dir)?;

        self.check_file_path_allowed(&recv_dir.to_string_lossy(), profile_dir, false)?;

        let create_dirs = || -> Result<(), String> {
            std::fs::create_dir_all(&recv_dir)
                .map_err(|e| format!("无法初始化登录用户文件接收目录：{e}"))
        };

        #[cfg(windows)]
        {
            let use_impersonation = {
                #[cfg(test)]
                {
                    !self.has_fake_probe()
                }
                #[cfg(not(test))]
                {
                    true
                }
            };
            if use_impersonation {
                let _imp = yq_platform_windows::sysinfo::ConsoleUserImpersonationGuard::enter(
                    self.console_session_id,
                )?;
                create_dirs()?;
            } else {
                create_dirs()?;
            }
        }
        #[cfg(not(windows))]
        {
            create_dirs()?;
        }

        // Re-verify the entire chain after creation to close TOCTOU windows.
        ensure_not_reparse_point(profile_dir)?;
        ensure_not_reparse_point(&downloads_dir)?;
        ensure_not_reparse_point(&recv_dir)?;

        let prof_comps = normalize_comparable_components(profile_dir);
        let recv_comps = normalize_comparable_components(&recv_dir);
        if prof_comps.is_empty()
            || recv_comps.len() < prof_comps.len()
            || !recv_comps.starts_with(&prof_comps)
        {
            return Err(SERVICE_PROFILE_BOUNDARY_REFUSAL_MSG.to_owned());
        }
        self.check_file_path_allowed(&recv_dir.to_string_lossy(), profile_dir, false)?;
        Ok(recv_dir)
    }

    /// Enters the logged-in console user's NTFS impersonation token on the
    /// current thread (Windows real service mode only; returns `Ok(None)` in
    /// fake-probe tests or non-Windows builds).
    pub fn enter_user_impersonation(&self) -> Result<Option<Box<dyn std::any::Any>>, String> {
        #[cfg(windows)]
        {
            let use_impersonation = {
                #[cfg(test)]
                {
                    !self.has_fake_probe()
                }
                #[cfg(not(test))]
                {
                    true
                }
            };
            if use_impersonation {
                let guard = yq_platform_windows::sysinfo::ConsoleUserImpersonationGuard::enter(
                    self.console_session_id,
                )?;
                return Ok(Some(Box::new(guard)));
            }
        }
        Ok(None)
    }

    /// Builds a [`yq_core::file::engine::FileIoGuardFactory`] that enters this
    /// service context's console-user impersonation token around every file
    /// engine I/O call so `SYSTEM` never bypasses user NTFS ACLs.
    pub fn make_io_impersonation_guard(&self) -> yq_core::file::engine::FileIoGuardFactory {
        let ctx = self.clone();
        std::sync::Arc::new(move || {
            let _ = ctx.ensure_unlocked_user_desktop()?;
            match ctx.enter_user_impersonation()? {
                Some(guard) => Ok(guard),
                None => Ok(Box::new(())),
            }
        })
    }

    /// Enforces service-mode file boundary rules for `raw_path`:
    /// 1. Rejects `%ProgramData%\YQdesk\{private,gnb}` (and ancestor pulls).
    /// 2. Rejects NTFS reparse points on `target` and every ancestor between
    ///    `profile_dir` and `target`.
    /// 3. Confines access strictly inside `profile_dir` (the logged-in desktop
    ///    user's home directory).
    /// 4. In real Windows service mode, probes the existing path (or nearest
    ///    existing ancestor) under [`ConsoleUserImpersonationGuard`] so `SYSTEM`
    ///    never bypasses the logged-in user's NTFS permissions.
    pub fn check_user_profile_boundary(
        &self,
        raw_path: &str,
        profile_dir: &Path,
        is_pull: bool,
    ) -> Result<(), String> {
        self.check_file_path_allowed(raw_path, profile_dir, is_pull)?;

        let trimmed = raw_path.trim();
        let target = if trimmed.is_empty() {
            profile_dir.to_path_buf()
        } else {
            let pb = PathBuf::from(trimmed);
            if pb.is_absolute() {
                pb
            } else {
                profile_dir.join(pb)
            }
        };

        ensure_not_reparse_point(profile_dir)?;
        ensure_not_reparse_point(&target)?;

        // Check every intermediate path segment inside `profile_dir` for junctions/symlinks.
        let mut cursor = target.as_path();
        while cursor != profile_dir {
            ensure_not_reparse_point(cursor)?;
            match cursor.parent() {
                Some(p) if p != cursor => cursor = p,
                _ => break,
            }
        }

        let prof_comps = normalize_comparable_components(profile_dir);
        let target_comps = normalize_comparable_components(&target);
        if prof_comps.is_empty()
            || target_comps.len() < prof_comps.len()
            || !target_comps.starts_with(&prof_comps)
        {
            return Err(SERVICE_PROFILE_BOUNDARY_REFUSAL_MSG.to_owned());
        }

        #[cfg(windows)]
        {
            let use_impersonation = {
                #[cfg(test)]
                {
                    !self.has_fake_probe()
                }
                #[cfg(not(test))]
                {
                    true
                }
            };
            if use_impersonation {
                let _imp = yq_platform_windows::sysinfo::ConsoleUserImpersonationGuard::enter(
                    self.console_session_id,
                )?;
                let mut probe_path = target.as_path();
                while !probe_path.exists() {
                    match probe_path.parent() {
                        Some(p) if p != probe_path => probe_path = p,
                        _ => break,
                    }
                }
                if probe_path.exists() {
                    let md = std::fs::symlink_metadata(probe_path)
                        .map_err(|e| format!("当前登录用户无权访问该路径：{e}"))?;
                    if is_metadata_reparse_or_symlink(&md) {
                        return Err(format!(
                            "检测到重解析点或符号链接，已拒绝访问：{}",
                            probe_path.display()
                        ));
                    }
                    if md.is_dir() {
                        let _ = std::fs::read_dir(probe_path)
                            .map_err(|e| format!("当前登录用户无权读取目录：{e}"))?;
                    } else if is_pull {
                        let _ = std::fs::File::open(probe_path)
                            .map_err(|e| format!("当前登录用户无权读取文件：{e}"))?;
                    }
                }
            }
        }

        Ok(())
    }

    /// Enforces that `raw_path` (resolved against `browse_root` when empty)
    /// neither points into `%ProgramData%\YQdesk\{private,gnb}` (or
    /// `self.private_dir` / sibling `gnb`) nor (when `is_pull == true`) pulls an
    /// ancestor folder containing them.
    pub fn check_file_path_allowed(
        &self,
        raw_path: &str,
        browse_root: &Path,
        is_pull: bool,
    ) -> Result<(), String> {
        let trimmed = raw_path.trim();
        let target = if trimmed.is_empty() {
            browse_root.to_path_buf()
        } else {
            PathBuf::from(trimmed)
        };
        let default_root = program_data_root();
        let default_private = service_private_dir(&default_root);
        let default_gnb = service_gnb_dir(&default_root);
        let sibling_gnb = self.private_dir.parent().map(service_gnb_dir);
        for protected in [&self.private_dir, &default_private, &default_gnb] {
            if is_path_blocked_against_private(&target, protected, is_pull) {
                return Err(SERVICE_PRIVATE_PATH_REFUSAL_MSG.to_owned());
            }
        }
        if let Some(ref gnb_dir) = sibling_gnb
            && is_path_blocked_against_private(&target, gnb_dir, is_pull)
        {
            return Err(SERVICE_PRIVATE_PATH_REFUSAL_MSG.to_owned());
        }
        Ok(())
    }
}

/// Normalizes a filesystem path into comparable components (resolving any
/// existing prefix via `std::fs::canonicalize` to defeat 8.3 short names,
/// symlinks, junctions, and `\\?\` extended prefixes, then lexically folding
/// remaining `.` / `..` suffix components).
pub fn normalize_comparable_components(path: &Path) -> Vec<String> {
    let mut tail_rev: Vec<String> = Vec::new();
    let mut cursor: Option<&Path> = Some(path);
    let mut canonical_base: Option<PathBuf> = None;

    while let Some(cur) = cursor {
        if !cur.as_os_str().is_empty()
            && let Ok(canon) = std::fs::canonicalize(cur)
        {
            canonical_base = Some(canon);
            break;
        }
        if let Some(name) = cur.file_name() {
            tail_rev.push(name.to_string_lossy().into_owned());
            cursor = cur.parent();
        } else {
            break;
        }
    }

    let resolved = match canonical_base {
        Some(mut base) => {
            for seg in tail_rev.into_iter().rev() {
                base.push(seg);
            }
            base
        }
        None => path.to_path_buf(),
    };

    let raw_str = resolved.to_string_lossy();
    let stripped = if let Some(unc) = raw_str
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| raw_str.strip_prefix(r"\\?\unc\"))
    {
        format!(r"\\{unc}")
    } else if let Some(plain) = raw_str.strip_prefix(r"\\?\") {
        plain.to_owned()
    } else {
        raw_str.into_owned()
    };

    let unified = if cfg!(windows) {
        stripped.replace('/', r"\")
    } else {
        stripped
    };

    let mut comps: Vec<String> = Vec::new();
    for comp in Path::new(&unified).components() {
        match comp {
            Component::Prefix(p) => {
                let s = p.as_os_str().to_string_lossy();
                comps.push(fold_case(&s));
            }
            Component::RootDir => {
                if comps.is_empty() {
                    comps.push("/".to_owned());
                }
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if comps.len() > 1 {
                    comps.pop();
                }
            }
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                let trimmed_seg = if cfg!(windows) {
                    s.trim_end_matches([' ', '.'])
                } else {
                    s.as_ref()
                };
                if !trimmed_seg.is_empty() {
                    comps.push(fold_case(trimmed_seg));
                }
            }
        }
    }
    comps
}

fn fold_case(s: &str) -> String {
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s.to_owned()
    }
}

pub fn is_path_blocked_against_private(
    target: &Path,
    private_dir: &Path,
    block_ancestors: bool,
) -> bool {
    if private_dir.as_os_str().is_empty() {
        return false;
    }
    let target_c = normalize_comparable_components(target);
    let priv_c = normalize_comparable_components(private_dir);
    if target_c.is_empty() || priv_c.is_empty() {
        return false;
    }
    // Target is `private_dir` itself or inside `private_dir`.
    if target_c.len() >= priv_c.len() && target_c[..priv_c.len()] == priv_c[..] {
        return true;
    }
    // When pulling a folder, block pulling an ancestor directory that contains
    // `private_dir` so `.yqdir` recursive bundling cannot pack service secrets.
    if block_ancestors && priv_c.len() >= target_c.len() && priv_c[..target_c.len()] == target_c[..]
    {
        return true;
    }
    false
}

// ===========================================================================
// Current user SID, local hardware health, and device tag/health projection
// ===========================================================================

/// Returns the calling process user's Windows SID (`S-1-...`), if available.
pub fn current_process_user_sid() -> Option<String> {
    #[cfg(windows)]
    {
        yq_platform_windows::sysinfo::current_process_user_sid().ok()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Samples a lightweight `<= 160`-char hardware health summary for this machine.
pub fn collect_local_health() -> String {
    #[cfg(windows)]
    {
        yq_platform_windows::sysinfo::collect_local_health_summary()
    }
    #[cfg(not(windows))]
    {
        let cores = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1);
        format!("{cores}核")
    }
}

/// Enriches `devices` with persisted `device_tags` and `device_health_cache`
/// from `data_dir` (always using live `local_health` for `is_self` rows).
pub fn enrich_devices_tags_and_health(
    data_dir: Option<&Path>,
    local_health: &str,
    devices: &mut [DeviceSnapshot],
) {
    let settings = data_dir
        .and_then(|dir| SettingsStore::open(dir).and_then(|s| s.load()).ok())
        .unwrap_or_default();

    for dev in devices {
        let norm_id = normalize_device_id(&dev.id);
        let lan_key = dev.lan_target.trim();

        let tags = settings
            .device_tags
            .get(&norm_id)
            .or_else(|| settings.device_tags.get(dev.id.trim()))
            .or_else(|| {
                (!lan_key.is_empty())
                    .then(|| settings.device_tags.get(lan_key))
                    .flatten()
            })
            .cloned()
            .unwrap_or_default();
        dev.tags = tags;

        if dev.is_self {
            dev.health_summary = local_health.to_owned();
        } else {
            dev.health_summary = settings
                .device_health_cache
                .get(&norm_id)
                .or_else(|| settings.device_health_cache.get(dev.id.trim()))
                .or_else(|| {
                    (!lan_key.is_empty())
                        .then(|| settings.device_health_cache.get(lan_key))
                        .flatten()
                })
                .cloned()
                .unwrap_or_default();
        }
    }
}

/// Sanitizes and persists `tags` for `id` in `settings.json`, then immediately
/// updates matching entries in `state.devices`.
pub fn set_device_tags_and_sync(
    data_dir: &Path,
    state: &Arc<AppState>,
    id: &str,
    tags: &[String],
) -> Result<Vec<String>, String> {
    let key = normalize_device_id(id);
    if key.is_empty() {
        return Err("设备 ID 不能为空".to_owned());
    }
    let saved = {
        let _guard = lock_settings_rmw();
        let store = SettingsStore::open(data_dir).map_err(|e| format!("设置存储：{e}"))?;
        store
            .set_device_tags(&key, tags)
            .map_err(|e| format!("保存设备标签失败：{e}"))?
    };

    state.update(|s| {
        for dev in &mut s.devices {
            if normalize_device_id(&dev.id) == key
                || dev.id.trim() == key
                || (!dev.lan_target.is_empty() && dev.lan_target.trim() == key)
            {
                dev.tags = saved.clone();
            }
        }
    });
    Ok(saved)
}

/// Caches an incoming `ControlMessage::SystemHealth` summary (`<= 160` chars)
/// under `target_keys` in `settings.json` and updates `state.devices` live.
pub fn cache_remote_health_and_sync(
    data_dir: &Path,
    state: &Arc<AppState>,
    target_keys: &[String],
    raw_summary: &str,
) {
    let cleaned = sanitize_health_summary(raw_summary);
    if cleaned.is_empty() {
        return;
    }
    let normalized_keys: Vec<String> = target_keys
        .iter()
        .map(|k| normalize_device_id(k))
        .filter(|k| !k.is_empty())
        .collect();
    if normalized_keys.is_empty() {
        return;
    }

    {
        let _guard = lock_settings_rmw();
        if let Ok(store) = SettingsStore::open(data_dir)
            && let Ok(mut settings) = store.load()
        {
            let mut changed = false;
            for key in &normalized_keys {
                if settings.device_health_cache.get(key) != Some(&cleaned) {
                    settings.cache_device_health(key, &cleaned);
                    changed = true;
                }
            }
            if changed {
                let _ = store.save(&settings);
            }
        }
    }

    state.update(|s| {
        for dev in &mut s.devices {
            if dev.is_self {
                continue;
            }
            let dev_key = normalize_device_id(&dev.id);
            let lan_key = dev.lan_target.trim();
            if normalized_keys
                .iter()
                .any(|k| k == &dev_key || (!lan_key.is_empty() && k == lan_key))
            {
                dev.health_summary = cleaned.clone();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::{mpsc, watch};
    use yq_core::settings::AccountSessionFile;

    fn dummy_controlled_bridge() -> (
        ControlledBridge,
        watch::Receiver<bool>,
        mpsc::UnboundedReceiver<crate::controlled_host::ControlledCommand>,
        watch::Receiver<u64>,
    ) {
        let (allow_tx, allow_rx) = watch::channel(true);
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (presence_reload_tx, presence_reload_rx) = watch::channel(0u64);
        let (shutdown_tx, _shutdown_rx) = watch::channel(false);
        let bridge = ControlledBridge {
            allow_tx,
            cmd_tx,
            pending_prompt: Default::default(),
            presence_reload_tx,
            shutdown_tx,
            host_task: Mutex::new(None),
            #[cfg(windows)]
            overlay: None,
        };
        (bridge, allow_rx, cmd_rx, presence_reload_rx)
    }

    #[test]
    fn prompt_reply_is_bound_to_one_pending_request_and_never_grants_trust() {
        use crate::controlled_host::PendingPrompt;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (controlled, ..) = dummy_controlled_bridge();
        let (reply, mut rx) = tokio::sync::oneshot::channel();
        *controlled.pending_prompt.lock().unwrap() = Some(PendingPrompt {
            request_id: "current".to_owned(),
            reply,
        });
        assert!(record_owner_prompt_reply(root, "current", PromptAnswer::Control).is_err());
        write_owner_control(root, &OwnerControlFile::default()).unwrap();
        record_owner_prompt_reply(root, "old", PromptAnswer::Control).unwrap();
        let old = read_owner_control(root).unwrap().prompt_reply.unwrap();
        assert!(consume_owner_prompt_reply(root, &old, Some("current"), &controlled).is_err());
        assert!(read_owner_control(root).unwrap().prompt_reply.is_none());
        assert!(rx.try_recv().is_err());

        record_owner_prompt_reply(root, "current", PromptAnswer::View).unwrap();
        assert!(record_owner_prompt_reply(root, "current", PromptAnswer::Control).is_err());
        // A delayed reader cannot erase a newer answer or unrelated owner changes.
        record_owner_overlay_show(root, false).unwrap();
        assert!(consume_owner_prompt_reply(root, &old, Some("old"), &controlled).is_err());
        let answer = read_owner_control(root).unwrap().prompt_reply.unwrap();
        consume_owner_prompt_reply(root, &answer, Some("current"), &controlled).unwrap();
        assert_eq!(rx.try_recv().unwrap(), (PromptAnswer::View, false));
        let saved = read_owner_control(root).unwrap();
        assert!(saved.prompt_reply.is_none());
        assert_eq!(saved.overlay_show, Some(false));
        assert!(consume_owner_prompt_reply(root, &answer, Some("current"), &controlled).is_err());

        // A replay with an otherwise valid timestamp cannot answer a new request.
        let (reply, mut next) = tokio::sync::oneshot::channel();
        *controlled.pending_prompt.lock().unwrap() = Some(PendingPrompt {
            request_id: "next".to_owned(),
            reply,
        });
        update_owner_control(root, |c| c.prompt_reply = Some(answer.clone())).unwrap();
        assert!(consume_owner_prompt_reply(root, &answer, Some("current"), &controlled).is_err());
        assert!(next.try_recv().is_err());
        let expired = OwnerPromptReply {
            request_id: "next".to_owned(),
            answer: PromptAnswer::Control,
            answered_unix_ms: 1,
        };
        update_owner_control(root, |c| c.prompt_reply = Some(expired.clone())).unwrap();
        assert!(consume_owner_prompt_reply(root, &expired, Some("next"), &controlled).is_err());
        assert!(next.try_recv().is_err());
        record_owner_prompt_reply(root, "next", PromptAnswer::Reject).unwrap();
        let reject = read_owner_control(root).unwrap().prompt_reply.unwrap();
        consume_owner_prompt_reply(root, &reject, Some("next"), &controlled).unwrap();
        assert_eq!(next.try_recv().unwrap(), (PromptAnswer::Reject, false));
    }

    #[test]
    fn owner_revocation_withdraws_unconsumed_answers() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_owner_control(root, &OwnerControlFile::default()).unwrap();
        for revoke in [record_owner_disconnect, record_owner_logout] {
            record_owner_prompt_reply(root, "request", PromptAnswer::Control).unwrap();
            assert!(revoke(root).unwrap().prompt_reply.is_none());
        }
        record_owner_prompt_reply(root, "request", PromptAnswer::Control).unwrap();
        assert!(
            record_owner_allow_remote(root, false)
                .unwrap()
                .prompt_reply
                .is_none()
        );
        assert!(record_owner_prompt_reply(root, "request", PromptAnswer::Control).is_err());
    }

    #[test]
    fn owner_control_round_trip_tracker_diff_and_action_application() {
        let root = tempfile::tempdir().unwrap();
        let private_dir = service_private_dir(root.path());
        std::fs::create_dir_all(&private_dir).unwrap();

        // Seed logged-in account & peers inside private_dir.
        AccountSessionStore::open(&private_dir)
            .unwrap()
            .save(&AccountSessionFile {
                server_url: "http://127.0.0.1:8710".into(),
                username: "alice".into(),
                session_token: "tok-1".into(),
                expires_unix_ms: 99_999,
                device_bound: true,
            })
            .unwrap();
        AccountPeersStore::open(&private_dir)
            .unwrap()
            .save(&yq_core::settings::AccountPeersFile {
                server_url: "http://127.0.0.1:8710".into(),
                username: "alice".into(),
                this_device_bound: true,
                updated_unix_ms: 1_000,
                peer_endpoint_ids: vec!["peer1".into()],
            })
            .unwrap();

        let state = Arc::new(AppState::default());
        state.update(|s| {
            s.allow_remote = true;
            s.being_controlled = true;
            s.overlay_show = true;
            s.account.logged_in = true;
            s.account.username = "alice".into();
            s.account.this_device_bound = true;
            s.account.peer_count = 1;
        });

        let (controlled, allow_rx, mut cmd_rx, mut reload_rx) = dummy_controlled_bridge();
        let mut tracker = OwnerControlTracker::from_initial(None, true, true);

        // 1. Toggle allow_remote = false, overlay_show = false, disconnect, and logout.
        record_owner_allow_remote(root.path(), false).unwrap();
        record_owner_overlay_show(root.path(), false).unwrap();
        record_owner_disconnect(root.path()).unwrap();
        let written = record_owner_logout(root.path()).unwrap();
        assert_eq!(written.allow_remote, Some(false));
        assert_eq!(written.overlay_show, Some(false));
        assert_eq!(written.disconnect_seq, 1);
        assert_eq!(written.logout_seq, 1);

        let loaded = read_owner_control(root.path()).unwrap();
        assert_eq!(loaded, written);

        let actions = tracker.diff(&loaded);
        assert_eq!(
            actions,
            OwnerControlActions {
                set_allow_remote: Some(false),
                set_overlay_show: Some(false),
                disconnect: true,
                logout: true,
                account_sync: None,
            }
        );

        // Second poll of unchanged file emits zero actions.
        assert!(!tracker.diff(&loaded).any());

        apply_owner_control_actions(&actions, &private_dir, &state, &controlled);
        assert!(!*allow_rx.borrow());
        assert!(cmd_rx.try_recv().is_ok());
        assert!(*reload_rx.borrow_and_update() > 0);

        let snap = state.snapshot();
        assert!(!snap.allow_remote);
        assert!(!snap.being_controlled);
        assert!(!snap.overlay_show);
        assert!(!snap.account.logged_in);
        assert!(snap.account.username.is_empty());
        assert!(!snap.account.this_device_bound);
        assert_eq!(snap.account.peer_count, 0);

        // Disk files in private_dir must be cleared.
        assert!(
            !AccountSessionStore::open(&private_dir)
                .unwrap()
                .load()
                .unwrap()
                .is_logged_in()
        );
        assert!(
            !AccountPeersStore::open(&private_dir)
                .unwrap()
                .load()
                .unwrap()
                .this_device_bound
        );
        assert!(
            !SettingsStore::open(&private_dir)
                .unwrap()
                .load()
                .unwrap()
                .overlay_show
        );
    }

    #[test]
    fn private_path_guard_blocks_direct_traversal_extended_prefix_and_parent_pull() {
        let tmp = tempfile::tempdir().unwrap();
        let svc_root = tmp.path().join("YQdesk");
        let priv_dir = svc_root.join("private");
        let user_home = tmp.path().join("Users").join("Alice");
        std::fs::create_dir_all(&priv_dir).unwrap();
        std::fs::create_dir_all(&user_home).unwrap();
        std::fs::write(priv_dir.join("node.key"), b"secret").unwrap();

        let ctx = ServiceAgentContext::new(1, priv_dir.clone());

        // Allowed normal user paths.
        assert!(ctx.check_file_path_allowed("", &user_home, false).is_ok());
        assert!(
            ctx.check_file_path_allowed(&user_home.to_string_lossy(), &user_home, true)
                .is_ok()
        );

        // Direct private dir & child file (mixed case, forward slashes, `..`, non-existent child).
        assert!(
            ctx.check_file_path_allowed(&priv_dir.to_string_lossy(), &user_home, false)
                .is_err()
        );
        assert!(
            ctx.check_file_path_allowed(
                &priv_dir.join("node.key").to_string_lossy(),
                &user_home,
                true
            )
            .is_err()
        );
        assert!(
            ctx.check_file_path_allowed(
                &priv_dir.join("nonexistent_sub").to_string_lossy(),
                &user_home,
                false
            )
            .is_err()
        );
        let traversal = format!(r"{}\..\private\account.json", priv_dir.display());
        assert!(
            ctx.check_file_path_allowed(&traversal, &user_home, true)
                .is_err()
        );

        #[cfg(windows)]
        {
            let ext_upper = format!(
                r"\\?\{}",
                priv_dir.join("NODE.KEY").to_string_lossy().to_uppercase()
            );
            assert!(
                ctx.check_file_path_allowed(&ext_upper, &user_home, true)
                    .is_err()
            );
        }

        // Browsing `svc_root` (parent of `private`) is allowed single-level,
        // whereas pulling `svc_root` as a folder bundle MUST be blocked!
        assert!(
            ctx.check_file_path_allowed(&svc_root.to_string_lossy(), &user_home, false)
                .is_ok()
        );
        assert!(
            ctx.check_file_path_allowed(&svc_root.to_string_lossy(), &user_home, true)
                .is_err()
        );

        // Sibling `gnb\` directory (holding `gnb.map` keys and `staged_conf`) must also be blocked!
        let gnb_dir = svc_root.join("gnb");
        std::fs::create_dir_all(&gnb_dir).unwrap();
        std::fs::write(gnb_dir.join("gnb.map"), b"secret-ctl-block").unwrap();
        assert!(
            ctx.check_file_path_allowed(&gnb_dir.to_string_lossy(), &user_home, false)
                .is_err()
        );
        assert!(
            ctx.check_file_path_allowed(
                &gnb_dir.join("gnb.map").to_string_lossy(),
                &user_home,
                true
            )
            .is_err()
        );
    }

    #[test]
    fn owner_control_account_sync_propagates_same_account_trust_without_uac() {
        let root = tempfile::tempdir().unwrap();
        let user_dir = tempfile::tempdir().unwrap();
        let private_dir = service_private_dir(root.path());
        std::fs::create_dir_all(&private_dir).unwrap();

        // Pre-existing owner_control.json created during service install.
        write_owner_control(root.path(), &OwnerControlFile::default()).unwrap();

        // Service private dir starts with legacy server URL and zero account files.
        let svc_settings_store = SettingsStore::open(&private_dir).unwrap();
        let mut svc_settings = svc_settings_store.load().unwrap();
        svc_settings.server_url = "http://107.172.127.175:8710".to_owned();
        svc_settings_store.save(&svc_settings).unwrap();

        // GUI user dir is logged into `nightcat` with bound peer `YQ-AMD`.
        let peer_key = iroh::SecretKey::generate();
        let peer_id = peer_key.public();
        let user_settings_store = SettingsStore::open(user_dir.path()).unwrap();
        let mut user_settings = user_settings_store.load().unwrap();
        user_settings.server_url = "https://desktop.homedns.net".to_owned();
        user_settings.registration_code = "reg-live".to_owned();
        user_settings.account_auto_trust = true;
        user_settings.account_require_password = false;
        user_settings.auth_dual = false;
        user_settings_store.save(&user_settings).unwrap();

        AccountSessionStore::open(user_dir.path())
            .unwrap()
            .save(&yq_core::settings::AccountSessionFile {
                server_url: "https://desktop.homedns.net".to_owned(),
                username: "nightcat".to_owned(),
                session_token: "tok-nightcat".to_owned(),
                expires_unix_ms: u64::MAX / 2,
                device_bound: true,
            })
            .unwrap();
        AccountPeersStore::open(user_dir.path())
            .unwrap()
            .save(&yq_core::settings::AccountPeersFile {
                server_url: "https://desktop.homedns.net".to_owned(),
                username: "nightcat".to_owned(),
                this_device_bound: true,
                updated_unix_ms: 12_345,
                peer_endpoint_ids: vec![peer_id.to_string()],
            })
            .unwrap();

        // Sync from GUI user_dir -> owner_control.json (zero UAC).
        sync_owner_account_from_user_dir(user_dir.path(), root.path());
        let ctrl = read_owner_control(root.path()).unwrap();

        // Service agent starts up AFTER owner_control.json was written and applies diff.
        let state = Arc::new(AppState::default());
        let (controlled, _allow_rx, _cmd_rx, mut reload_rx) = dummy_controlled_bridge();
        let mut tracker = OwnerControlTracker::from_initial(Some(&ctrl), true, true);
        let actions = tracker.diff(&ctrl);
        assert!(
            actions.any(),
            "startup tracker must apply pre-existing owner account sync"
        );
        apply_owner_control_actions(&actions, &private_dir, &state, &controlled);

        assert!(
            crate::account_host::is_same_account_trusted_peer(&private_dir, &peer_id),
            "service private_dir must admit bound same-account peer passwordlessly"
        );
        let snap = state.snapshot();
        assert!(snap.account.logged_in);
        assert_eq!(snap.account.username, "nightcat");
        assert!(snap.account.this_device_bound);
        assert_eq!(snap.account.peer_count, 1);
        assert!(*reload_rx.borrow_and_update() > 0);
    }

    #[test]
    fn owner_sync_migrates_and_tracks_same_account_prompt_independently() {
        let root = tempfile::tempdir().unwrap();
        let user_dir = tempfile::tempdir().unwrap();
        let private_dir = service_private_dir(root.path());
        write_owner_control(root.path(), &OwnerControlFile::default()).unwrap();
        let gui = SettingsStore::open(user_dir.path()).unwrap();
        let service = SettingsStore::open(&private_dir).unwrap();
        let state = Arc::new(AppState::default());
        let (controlled, _allow_rx, _cmd_rx, _reload_rx) = dummy_controlled_bridge();
        let mut tracker = OwnerControlTracker::from_initial(None, true, true);
        let mut settings = gui.load().unwrap();
        settings.auth_dual = true;
        for (choice, expected) in [(None, true), (Some(false), false), (Some(true), true)] {
            settings.account_prompt_only = choice;
            gui.save(&settings).unwrap();
            sync_owner_account_from_user_dir(user_dir.path(), root.path());
            let ctrl = read_owner_control(root.path()).unwrap();
            let actions = tracker.diff(&ctrl);
            assert_eq!(
                actions.account_sync.as_ref().unwrap().account_prompt_only,
                choice
            );
            apply_owner_control_actions(&actions, &private_dir, &state, &controlled);
            let saved = service.load().unwrap();
            assert!(saved.auth_dual);
            assert_eq!(saved.account_prompt_only, Some(expected));
            assert_eq!(state.snapshot().security.account_prompt_only, expected);
        }
    }

    #[test]
    fn update_owner_control_refuses_to_wipe_corrupted_file() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(owner_control_path(root.path()), b"{corrupted-json").unwrap();
        let err = record_owner_allow_remote(root.path(), false).unwrap_err();
        assert!(err.contains("已中止更新"), "unexpected err: {err}");
        assert_eq!(
            std::fs::read_to_string(owner_control_path(root.path())).unwrap(),
            "{corrupted-json"
        );
    }
}
